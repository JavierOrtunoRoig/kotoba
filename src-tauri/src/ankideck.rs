//! Read-only snapshots and conservative initial imports from AnkiConnect.
use crate::{
    db, import,
    models::{FieldMapping, ImportInspection, ImportMapping, ImportSummary, NoteTypeInfo},
    text,
};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

const URL: &str = "http://127.0.0.1:8765";
const CONFIG_KEY: &str = "ankiconnect_import";
const MEMBERSHIP_KEY: &str = "ankiconnect_membership";

pub(crate) fn endpoint() -> String {
    #[cfg(feature = "tauri-plugin-wdio")]
    if let Ok(url) = std::env::var("KOTOBA_E2E_ANKI_URL") {
        return url;
    }
    URL.into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Selection {
    pub profile: String,
    pub deck: String,
    #[serde(default)]
    pub decks: Option<Vec<String>>,
    #[serde(default)]
    pub known_decks: Option<Vec<String>>,
    pub types: Vec<SavedType>,
}

impl Selection {
    pub fn selected_decks(&self) -> Vec<String> {
        self.decks.clone().unwrap_or_else(|| vec![self.deck.clone()])
    }
    pub fn known_decks(&self) -> Vec<String> {
        self.known_decks.clone().unwrap_or_else(|| self.selected_decks())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedType {
    pub mid: i64,
    pub name: String,
    pub fields: Vec<String>,
    pub mapping: FieldMapping,
}

#[derive(Debug, Deserialize)]
struct Card {
    #[serde(rename = "cardId")]
    card_id: i64,
    note: i64,
    #[serde(rename = "deckName")]
    deck_name: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Field {
    value: String,
    order: usize,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Note {
    #[serde(rename = "noteId")]
    id: i64,
    #[serde(rename = "modelName")]
    model: String,
    tags: Vec<String>,
    fields: BTreeMap<String, Field>,
}

pub(crate) struct Snapshot {
    notes: Vec<Note>,
    decks: BTreeMap<i64, String>,
    model_ids: BTreeMap<String, i64>,
    membership: BTreeMap<String, BTreeSet<i64>>,
}

struct Client {
    http: reqwest::blocking::Client,
    url: String,
}

impl Client {
    fn new(url: &str) -> Result<Self> {
        Ok(Self {
            http: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(15))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            url: url.into(),
        })
    }

    fn call<T: serde::de::DeserializeOwned>(&self, action: &str, params: Value) -> Result<T> {
        let response: Value = self
            .http
            .post(&self.url)
            .json(&json!({"action": action, "version": 6, "params": params}))
            .send()
            .context("Cannot reach AnkiConnect. Start Anki and try again")?
            .error_for_status()
            .context("AnkiConnect HTTP error")?
            .json()
            .context("Invalid AnkiConnect response")?;
        if !response.get("error").is_some_and(Value::is_null) {
            bail!(
                "AnkiConnect error: {}",
                response.get("error").unwrap_or(&Value::Null)
            );
        }
        serde_json::from_value(
            response
                .get("result")
                .cloned()
                .context("Missing AnkiConnect result")?,
        )
        .context("Invalid AnkiConnect result")
    }

    fn profile(&self) -> Result<String> {
        let version: u64 = self.call("version", json!({}))?;
        if version < 6 {
            bail!("AnkiConnect API version 6 is required");
        }
        let profile: String = self
            .call("getActiveProfile", json!({}))
            .context("Cannot identify the active Anki profile")?;
        if profile.trim().is_empty() {
            bail!("Cannot identify the active Anki profile");
        }
        Ok(profile)
    }

    fn require_profile(&self, expected: &str) -> Result<()> {
        if self.profile()? != expected {
            bail!("The active Anki profile changed. Confirm the correct profile before importing.");
        }
        Ok(())
    }

    fn decks(&self) -> Result<Vec<String>> {
        self.call("deckNames", json!({}))
    }

    fn snapshot(&self, profile: &str, deck: &str) -> Result<Snapshot> {
        self.snapshot_with_missing(profile, deck, false)
    }

    fn snapshot_with_missing(&self, profile: &str, deck: &str, allow_missing: bool) -> Result<Snapshot> {
        self.require_profile(profile)?;
        if !self.decks()?.iter().any(|name| name == deck) {
            if allow_missing {
                self.require_profile(profile)?;
                return Ok(Snapshot { notes: Vec::new(), decks: BTreeMap::new(), model_ids: BTreeMap::new(), membership: BTreeMap::new() });
            }
            bail!("Selected deck no longer exists");
        }
        // Anki's deck search includes descendants. Quoting protects spaces, quotes and backslashes.
        let query = format!(
            "\"deck:{}\"",
            deck.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let ids: Vec<i64> = self.call("findCards", json!({"query": query}))?;
        let unique: BTreeSet<_> = ids.iter().copied().collect();
        if unique.len() != ids.len() {
            bail!("Duplicate card IDs in AnkiConnect response");
        }
        let mut decks = BTreeMap::new();
        let mut found = BTreeSet::new();
        let prefix = format!("{deck}::");
        for chunk in ids.chunks(200) {
            let cards: Vec<Card> = self.call("cardsInfo", json!({"cards": chunk}))?;
            if cards.len() != chunk.len() {
                bail!("Incomplete card response");
            }
            for card in cards {
                if !unique.contains(&card.card_id) || !found.insert(card.card_id) {
                    bail!("Invalid card response");
                }
                if card.deck_name != deck && !card.deck_name.starts_with(&prefix) {
                    bail!("Card outside the selected deck");
                }
                decks.entry(card.note).or_insert(card.deck_name);
            }
        }
        let note_ids: Vec<i64> = decks.keys().copied().collect();
        let mut notes = Vec::new();
        let mut found_notes = BTreeSet::new();
        for chunk in note_ids.chunks(200) {
            let batch: Vec<Note> = self.call("notesInfo", json!({"notes": chunk}))?;
            if batch.len() != chunk.len() {
                bail!("Incomplete note response");
            }
            for note in batch {
                if !decks.contains_key(&note.id) || !found_notes.insert(note.id) {
                    bail!("Invalid note response");
                }
                ordered_fields(&note)?;
                notes.push(note);
            }
        }
        let model_ids: BTreeMap<String, i64> = self.call("modelNamesAndIds", json!({}))?;
        if notes
            .iter()
            .any(|note| !model_ids.contains_key(&note.model))
        {
            bail!("Unknown Anki note type");
        }
        self.require_profile(profile)?;
        Ok(Snapshot {
            notes,
            decks,
            model_ids,
            membership: BTreeMap::new(),
        })
    }
}

fn ordered_fields(note: &Note) -> Result<(Vec<String>, Vec<String>)> {
    let mut ordered: Vec<_> = note.fields.iter().collect();
    ordered.sort_by_key(|(_, field)| field.order);
    if ordered
        .iter()
        .enumerate()
        .any(|(index, (_, field))| index != field.order)
    {
        bail!("Invalid field order for note {}", note.id);
    }
    Ok((
        ordered.iter().map(|(name, _)| (*name).clone()).collect(),
        ordered
            .iter()
            .map(|(_, field)| field.value.clone())
            .collect(),
    ))
}

fn inspect_snapshot(
    snapshot: &Snapshot,
    deck: &str,
    saved: Option<&Selection>,
) -> Result<ImportInspection> {
    let mut types: BTreeMap<i64, NoteTypeInfo> = BTreeMap::new();
    for note in &snapshot.notes {
        let mid = snapshot.model_ids[&note.model];
        let (fields, values) = ordered_fields(note)?;
        let info = types.entry(mid).or_insert_with(|| {
            let suggested = saved
                .and_then(|s| {
                    s.types
                        .iter()
                        .find(|t| t.mid == mid && t.name == note.model && t.fields == fields)
                })
                .map(|t| t.mapping.clone())
                .unwrap_or_else(|| import::suggest_apkg_mapping(&fields, fields.len()));
            NoteTypeInfo {
                mid,
                name: note.model.clone(),
                fields: fields.clone(),
                suggested,
                ..Default::default()
            }
        });
        if info.name != note.model || info.fields != fields {
            bail!("Inconsistent note type fields");
        }
        info.count += 1;
        if info.sample.len() < 2 {
            info.sample.push(
                values
                    .iter()
                    .map(|v| {
                        text::clean_display(&import::reveal_cloze(v))
                            .chars()
                            .take(80)
                            .collect()
                    })
                    .collect(),
            );
        }
    }
    Ok(ImportInspection {
        kind: "apkg".into(),
        deck_name: deck.into(),
        total_notes: snapshot.notes.len() as i64,
        note_types: types.into_values().collect(),
        ..Default::default()
    })
}

pub fn load_selection(conn: &Connection) -> Result<Option<Selection>> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [CONFIG_KEY],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|v| serde_json::from_str(&v).context("Invalid saved AnkiConnect selection"))
        .transpose()
}

fn load_membership(conn: &Connection) -> Result<BTreeMap<String, BTreeSet<i64>>> {
    let value: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = ?1", [MEMBERSHIP_KEY], |row| row.get(0)).optional()?;
    value.map(|value| serde_json::from_str(&value).map_err(Into::into)).transpose().map(|value| value.unwrap_or_default())
}

fn save_membership(conn: &Connection, updates: &BTreeMap<String, BTreeSet<i64>>) -> Result<()> {
    let mut membership = load_membership(conn)?;
    let before: BTreeSet<i64> = updates.keys().flat_map(|deck| membership.get(deck).into_iter().flatten().copied()).collect();
    let after: BTreeSet<i64> = updates.values().flatten().copied().collect();
    let removed: BTreeSet<i64> = before.difference(&after).copied().collect();
    membership.retain(|deck, notes| updates.contains_key(deck) || notes.is_disjoint(&removed));
    membership.extend(updates.clone());
    conn.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![MEMBERSHIP_KEY, serde_json::to_string(&membership)?])?;
    Ok(())
}

pub fn select_offline(conn: &mut Connection, selection: &Selection) -> Result<SyncSummary> {
    let membership = load_membership(conn)?;
    if selection.known_decks().iter().any(|deck| !membership.contains_key(deck)) {
        bail!("Connect to Anki once to update deck membership before changing selections offline");
    }
    let selected = selection.selected_decks();
    let active: BTreeSet<i64> = selected.iter().flat_map(|deck| membership.get(deck).into_iter().flatten().copied()).collect();
    let known: BTreeSet<i64> = membership.values().flatten().copied().collect();
    let tx = conn.transaction()?;
    let mut summary = SyncSummary::default();
    for id in known {
        let uid = format!("ankiconnect:{}:{}", selection.profile, id);
        if active.contains(&id) {
            tx.execute("DELETE FROM retired_sources WHERE source_uid = ?1", [&uid])?;
        } else {
            summary.retired += tx.execute("INSERT OR IGNORE INTO retired_sources (source_uid) VALUES (?1)", [&uid])? as i64;
        }
    }
    tx.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![CONFIG_KEY, serde_json::to_string(selection)?])?;
    tx.commit()?;
    Ok(summary)
}

pub fn decks(profile: &str) -> Result<Vec<String>> {
    let client = Client::new(&endpoint())?;
    client.require_profile(profile)?;
    let decks = client.decks()?;
    client.require_profile(profile)?;
    Ok(decks)
}

pub fn fetch(profile: &str, deck: &str) -> Result<Snapshot> {
    Client::new(&endpoint())?.snapshot(profile, deck)
}

pub fn fetch_selection(selection: &Selection) -> Result<Snapshot> {
    fetch_selection_at(selection, &endpoint())
}

fn fetch_selection_at(selection: &Selection, url: &str) -> Result<Snapshot> {
    let client = Client::new(url)?;
    client.require_profile(&selection.profile)?;
    let mut combined = Snapshot { notes: Vec::new(), decks: BTreeMap::new(), model_ids: BTreeMap::new(), membership: BTreeMap::new() };
    let mut seen: BTreeMap<i64, usize> = BTreeMap::new();
    for deck in selection.selected_decks() {
        let snapshot = client.snapshot_with_missing(&selection.profile, &deck, true)?;
        combined.membership.insert(deck, snapshot.notes.iter().map(|note| note.id).collect());
        for note in snapshot.notes {
            if let Some(index) = seen.get(&note.id) {
                if combined.notes[*index] != note { bail!("Anki note changed while reading selected decks; try again"); }
            } else {
                seen.insert(note.id, combined.notes.len());
                combined.notes.push(note);
            }
        }
        combined.decks.extend(snapshot.decks);
        for (name, id) in snapshot.model_ids {
            if combined.model_ids.get(&name).is_some_and(|previous| *previous != id) {
                bail!("Anki note types changed while reading selected decks; try again");
            }
            combined.model_ids.insert(name, id);
        }
    }
    client.require_profile(&selection.profile)?;
    Ok(combined)
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncSummary {
    pub added: i64,
    pub updated: i64,
    pub retired: i64,
    pub pending: i64,
}

pub fn synchronize(
    conn: &mut Connection,
    selection: &Selection,
    snapshot: &Snapshot,
) -> Result<SyncSummary> {
    let mut summary = SyncSummary::default();
    let tx = conn.transaction()?;
    tx.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![CONFIG_KEY, serde_json::to_string(selection)?])?;
    save_membership(&tx, &snapshot.membership)?;
    let prefix = format!("ankiconnect:{}:", selection.profile);
    let seen: BTreeSet<String> = snapshot
        .notes
        .iter()
        .map(|n| format!("{prefix}{}", n.id))
        .collect();
    let previous: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT source_uid FROM item_sources WHERE substr(source_uid, 1, ?1) = ?2",
        )?;
        let rows = stmt.query_map(params![prefix.len() as i64, prefix], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for uid in previous {
        if !seen.contains(&uid) {
            summary.retired += tx.execute(
                "INSERT OR IGNORE INTO retired_sources (source_uid) VALUES (?1)",
                [&uid],
            )? as i64;
        }
    }
    for note in &snapshot.notes {
        let uid = format!("{prefix}{}", note.id);
        let existing: Option<i64> = tx
            .query_row(
                "SELECT item_id FROM item_sources WHERE source_uid = ?1",
                [&uid],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_some() {
            tx.execute("DELETE FROM retired_sources WHERE source_uid = ?1", [&uid])?;
        }
        let mid = snapshot.model_ids[&note.model];
        let (fields, values) = ordered_fields(note)?;
        let Some(kind) = selection
            .types
            .iter()
            .find(|t| t.mid == mid && t.name == note.model && t.fields == fields)
        else {
            summary.pending += 1;
            continue;
        };
        let map = &kind.mapping;
        let get = |index: Option<usize>| {
            index
                .and_then(|i| values.get(i))
                .map(String::as_str)
                .unwrap_or("")
        };
        let clean = |value: &str| text::clean_display(&import::reveal_cloze(value));
        let kanji = clean(get(map.kanji));
        let mut reading = clean(get(map.reading));
        if reading.is_empty() {
            reading = kanji.clone();
        }
        let meaning = clean(get(map.meaning));
        if reading.is_empty() || meaning.is_empty() {
            summary.pending += 1;
            continue;
        }
        let actual_deck = snapshot.decks.get(&note.id).context("Missing card deck")?;
        let (mut lesson, mut category) = import::parse_deck(&actual_deck.replace("::", "\u{1f}"));
        let mapped_lesson = clean(get(map.lesson));
        if !mapped_lesson.is_empty() {
            lesson = mapped_lesson;
        }
        let mapped_category = clean(get(map.category));
        if !mapped_category.is_empty() {
            category = mapped_category;
        }
        let mapped_tags = clean(get(map.tags));
        let mut tags: Vec<&str> = note.tags.iter().map(String::as_str).collect();
        for tag in mapped_tags.split_whitespace() {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        let tags = tags.join(" ");
        let gloss = clean(get(map.gloss));
        let (is_pattern, irregular) = import::classify_word(&reading, &meaning);
        let meaning_plain = text::normalize_key(&meaning);
        let dedup_key = format!("{}|{}", text::normalize_key(&reading), meaning_plain);
        if let Some(id) = existing {
            let shared: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM item_sources WHERE item_id = ?1 AND source_uid <> ?2 AND source_uid NOT IN (SELECT source_uid FROM retired_sources))", params![id, uid], |r| r.get(0))?;
            let collision: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM items WHERE dedup_key = ?1 AND id <> ?2)",
                params![dedup_key, id],
                |r| r.get(0),
            )?;
            if shared || collision {
                let unchanged: bool = tx.query_row("SELECT kanji IS ?1 AND reading = ?2 AND meaning = ?3 AND kanji_gloss IS ?4 AND lesson = ?5 AND category = ?6 AND tags = ?7 FROM items WHERE id = ?8", params![(!kanji.is_empty()).then_some(kanji.as_str()), reading, meaning, (!gloss.is_empty() && gloss != meaning).then_some(gloss.as_str()), lesson, category, tags, id], |r| r.get(0))?;
                if !unchanged {
                    summary.pending += 1;
                }
                continue;
            }
            summary.updated += tx.execute("UPDATE items SET kanji = ?1, reading = ?2, meaning = ?3, meaning_plain = ?4, kanji_gloss = ?5, lesson = ?6, category = ?7, tags = ?8, is_pattern = ?9, irregular = ?10, dedup_key = ?11 WHERE id = ?12 AND (kanji IS NOT ?1 OR reading <> ?2 OR meaning <> ?3 OR kanji_gloss IS NOT ?5 OR lesson <> ?6 OR category <> ?7 OR tags <> ?8)", params![(!kanji.is_empty()).then_some(kanji.as_str()), reading, meaning, meaning_plain, (!gloss.is_empty() && gloss != meaning).then_some(gloss.as_str()), lesson, category, tags, is_pattern, irregular, dedup_key, id])? as i64;
            tx.execute("UPDATE item_sources SET lesson = ?1, category = ?2 WHERE item_id = ?3 AND source_uid = ?4", params![lesson, category, id, uid])?;
        } else {
            let conflict: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE dedup_key = ?1 AND (kanji IS NOT ?2 OR kanji_gloss IS NOT ?3 OR lesson <> ?4 OR category <> ?5 OR tags <> ?6))", params![dedup_key, (!kanji.is_empty()).then_some(kanji.as_str()), (!gloss.is_empty() && gloss != meaning).then_some(gloss.as_str()), lesson, category, tags], |r| r.get(0))?;
            if conflict {
                summary.pending += 1;
                continue;
            }
            let item = db::NewItem {
                source_uid: &uid,
                kanji: (!kanji.is_empty()).then_some(kanji.as_str()),
                reading: &reading,
                meaning: &meaning,
                meaning_plain: &meaning_plain,
                kanji_gloss: (!gloss.is_empty() && gloss != meaning).then_some(gloss.as_str()),
                audio_file: None,
                lesson: &lesson,
                category: &category,
                tags: &tags,
                is_pattern,
                irregular,
                dedup_key: &dedup_key,
            };
            match db::insert_item(&tx, &item)? {
                db::InsertOutcome::Inserted | db::InsertOutcome::Merged => summary.added += 1,
                db::InsertOutcome::Skipped => summary.pending += 1,
            }
        }
    }
    tx.commit()?;
    Ok(summary)
}

#[cfg(test)]
fn sync_at(conn: &mut Connection, url: &str) -> Result<SyncSummary> {
    let selection = load_selection(conn)?.context("No connected deck")?;
    let snapshot = Client::new(url)?.snapshot(&selection.profile, &selection.deck)?;
    synchronize(conn, &selection, &snapshot)
}

#[cfg(test)]
fn inspect_at(conn: &Connection, url: &str, profile: &str, deck: &str) -> Result<ImportInspection> {
    let snapshot = Client::new(url)?.snapshot(profile, deck)?;
    inspect(conn, profile, deck, &snapshot)
}

pub fn inspect(
    conn: &Connection,
    profile: &str,
    deck: &str,
    snapshot: &Snapshot,
) -> Result<ImportInspection> {
    let saved = load_selection(conn)?;
    if saved.as_ref().is_some_and(|s| s.profile != profile) {
        bail!("A different Anki profile is already connected");
    }
    inspect_snapshot(snapshot, deck, saved.as_ref())
}

pub fn import(
    conn: &mut Connection,
    profile: &str,
    deck: &str,
    snapshot: &Snapshot,
    inspection: &ImportInspection,
    mapping: &ImportMapping,
) -> Result<ImportSummary> {
    let saved = load_selection(conn)?;
    if saved.as_ref().is_some_and(|s| s.profile != profile) {
        bail!("A different Anki profile is already connected");
    }
    let current = inspect_snapshot(snapshot, deck, saved.as_ref())?;
    if inspection.deck_name != deck
        || current.note_types.len() != inspection.note_types.len()
        || current.note_types.iter().any(|t| {
            !inspection
                .note_types
                .iter()
                .any(|old| old.mid == t.mid && old.name == t.name && old.fields == t.fields)
        })
    {
        bail!("Note types changed since inspection. Inspect the deck again.");
    }
    let mut types = saved.as_ref().map(|s| s.types.clone()).unwrap_or_default();
    for info in &current.note_types {
        let matches: Vec<_> = mapping
            .note_types
            .iter()
            .filter(|m| m.mid == info.mid)
            .collect();
        if matches.len() != 1 {
            bail!("A mapping is required for every note type");
        }
        let map = &matches[0].mapping;
        let indexes = [
            map.reading,
            map.kanji,
            map.meaning,
            map.gloss,
            map.audio,
            map.uid,
            map.tags,
            map.lesson,
            map.category,
        ];
        if map.reading.is_none()
            || map.meaning.is_none()
            || indexes
                .into_iter()
                .flatten()
                .any(|i| i >= info.fields.len())
        {
            bail!("Invalid field mapping");
        }
        types.retain(|previous| previous.mid != info.mid);
        types.push(SavedType {
            mid: info.mid,
            name: info.name.clone(),
            fields: info.fields.clone(),
            mapping: map.clone(),
        });
    }
    let selection = Selection {
        profile: profile.into(),
        deck: deck.into(),
        decks: Some({ let mut decks = saved.as_ref().map(Selection::selected_decks).unwrap_or_default(); if !decks.iter().any(|d| d == deck) { decks.push(deck.into()); } decks }),
        known_decks: Some({ let mut decks = saved.as_ref().map(Selection::known_decks).unwrap_or_default(); if !decks.iter().any(|d| d == deck) { decks.push(deck.into()); } decks }),
        types,
    };
    let mut summary = ImportSummary {
        notes: snapshot.notes.len() as i64,
        deck_name: deck.into(),
        ..Default::default()
    };
    let mut invalid_notes = 0;
    if current.note_types.iter().any(|info| {
        selection
            .types
            .iter()
            .any(|kind| kind.mid == info.mid && kind.mapping.audio.is_some())
    }) {
        summary.warnings.push("Audio is not imported yet.".into());
    }
    let tx = conn.transaction()?;
    // Compare normalized forms as well as the exact dedup key. A legacy import may
    save_membership(&tx, &BTreeMap::from([(deck.to_string(), snapshot.notes.iter().map(|note| note.id).collect())]))?;
    // lack Anki note IDs, so even a possible match must wait for replacement.
    let mut known_forms = {
        let mut stmt = tx.prepare("SELECT reading, kanji FROM items")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut forms = BTreeSet::new();
        for row in rows {
            let (reading, kanji) = row?;
            for value in [Some(reading), kanji].into_iter().flatten() {
                let key = text::normalize_key(&value);
                if !key.is_empty() {
                    forms.insert(key);
                }
            }
        }
        forms
    };
    for note in &snapshot.notes {
        let mid = snapshot.model_ids[&note.model];
        let map = &selection
            .types
            .iter()
            .find(|t| t.mid == mid)
            .ok_or_else(|| anyhow!("Missing mapping"))?
            .mapping;
        let (_, values) = ordered_fields(note)?;
        let get = |index: Option<usize>| {
            index
                .and_then(|i| values.get(i))
                .map(String::as_str)
                .unwrap_or("")
        };
        let clean = |value: &str| text::clean_display(&import::reveal_cloze(value));
        let kanji = clean(get(map.kanji));
        let mut reading = clean(get(map.reading));
        if reading.is_empty() {
            reading = kanji.clone();
        }
        let meaning = clean(get(map.meaning));
        if reading.is_empty() || meaning.is_empty() {
            invalid_notes += 1;
            continue;
        }
        let dedup_key = format!(
            "{}|{}",
            text::normalize_key(&reading),
            text::normalize_key(&meaning)
        );
        let source_uid = format!("ankiconnect:{}:{}", profile, note.id);
        let reading_key = text::normalize_key(&reading);
        let kanji_key = text::normalize_key(&kanji);
        let existing: bool = known_forms.contains(&reading_key)
            || (!kanji_key.is_empty() && known_forms.contains(&kanji_key))
            || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM items WHERE source_uid = ?1 OR dedup_key = ?2)",
                params![source_uid, dedup_key],
                |row| row.get(0),
            )?;
        if existing {
            summary.items_merged += 1;
            continue;
        }
        let actual_deck = snapshot.decks.get(&note.id).context("Missing card deck")?;
        let (mut lesson, mut category) = import::parse_deck(&actual_deck.replace("::", "\u{1f}"));
        let mapped_lesson = clean(get(map.lesson));
        if !mapped_lesson.is_empty() {
            lesson = mapped_lesson;
        }
        let mapped_category = clean(get(map.category));
        if !mapped_category.is_empty() {
            category = mapped_category;
        }
        let mapped_tags = clean(get(map.tags));
        let mut tags: Vec<&str> = note.tags.iter().map(String::as_str).collect();
        for tag in mapped_tags.split_whitespace() {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        let tags = tags.join(" ");
        let gloss = clean(get(map.gloss));
        let (is_pattern, irregular) = import::classify_word(&reading, &meaning);
        let meaning_plain = text::normalize_key(&meaning);
        let item = db::NewItem {
            source_uid: &source_uid,
            kanji: (!kanji.is_empty()).then_some(kanji.as_str()),
            reading: &reading,
            meaning: &meaning,
            meaning_plain: &meaning_plain,
            kanji_gloss: (!gloss.is_empty() && gloss != meaning).then_some(gloss.as_str()),
            audio_file: None,
            lesson: &lesson,
            category: &category,
            tags: &tags,
            is_pattern,
            irregular,
            dedup_key: &dedup_key,
        };
        if matches!(db::insert_item(&tx, &item)?, db::InsertOutcome::Inserted) {
            summary.items_inserted += 1;
            summary.sources += 1;
            if !reading_key.is_empty() {
                known_forms.insert(reading_key);
            }
            if !kanji_key.is_empty() {
                known_forms.insert(kanji_key);
            }
        }
    }
    if invalid_notes > 0 {
        summary.warnings.push(format!(
            "{invalid_notes} notes were skipped because they have no reading or meaning."
        ));
    }
    if summary.items_merged > 0 {
        summary.warnings.push(
            "Existing or ambiguous words were skipped. Linking them requires the replacement flow."
                .into(),
        );
    }
    tx.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![CONFIG_KEY, serde_json::to_string(&selection)?])?;
    tx.commit()?;
    Ok(summary)
}

#[cfg(test)]
fn import_at(
    conn: &mut Connection,
    url: &str,
    profile: &str,
    deck: &str,
    inspection: &ImportInspection,
    mapping: &ImportMapping,
) -> Result<ImportSummary> {
    let snapshot = Client::new(url)?.snapshot(profile, deck)?;
    import(conn, profile, deck, &snapshot, inspection, mapping)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn fake_anki(responses: Vec<Value>) -> (String, std::thread::JoinHandle<Vec<Value>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for result in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut data = Vec::new();
                let mut buffer = [0; 4096];
                let (end, length) = loop {
                    let n = stream.read(&mut buffer).unwrap();
                    assert_ne!(n, 0);
                    data.extend_from_slice(&buffer[..n]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&data[..end]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|n| n.trim().parse::<usize>().ok())
                            })
                            .unwrap();
                        if data.len() >= end + 4 + length {
                            break (end, length);
                        }
                    }
                };
                requests.push(serde_json::from_slice(&data[end + 4..end + 4 + length]).unwrap());
                let response = json!({"result": result, "error": null}).to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(),
                    response
                )
                .unwrap();
            }
            requests
        });
        (url, handle)
    }

    fn snapshot_responses() -> Vec<Value> {
        vec![
            json!(6),
            json!("Japanese"),
            json!(["Japanese", "Japanese::Lesson 1"]),
            json!([101, 102]),
            json!([{ "cardId":101, "note":201, "deckName":"Japanese::Lesson 1" }, { "cardId":102, "note":202, "deckName":"Japanese" }]),
            json!([
                { "noteId":201, "modelName":"Basic", "tags":["animal"], "fields": {"Front":{"value":"ねこ","order":0}, "Back":{"value":"cat","order":1}} },
                { "noteId":202, "modelName":"Basic", "tags":["known"], "fields": {"Front":{"value":"いぬ","order":0}, "Back":{"value":"dog","order":1}} }
            ]),
            json!({"Basic": 123}),
            json!(6),
            json!("Japanese"),
        ]
    }

    fn database() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        db::migrate(&mut conn).unwrap();
        conn
    }

    #[test]
    fn scheduled_refresh_respects_settings_selection_and_connection_failures() {
        use std::cell::Cell;
        use std::sync::{Mutex, atomic::AtomicBool};
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        let mut settings = db::load_settings(&conn).unwrap();
        settings.ankiconnect_enabled = true;
        db::save_settings(&conn, &settings).unwrap();
        let state = crate::AppState { db: Mutex::new(conn), db_path: Default::default(), media_dir: Default::default(), popup_visible: AtomicBool::new(false), widget_visible: AtomicBool::new(false), challenges: Mutex::new(Default::default()), anki_busy: AtomicBool::new(false) };
        let clock = Cell::new(std::time::Duration::ZERO);
        let (url, server) = fake_anki([vec![json!(6), json!("Japanese")], snapshot_responses(), vec![json!(6), json!("Japanese")]].concat());
        crate::anki_schedule_step(|| clock.get(), || { crate::sync_anki_with(&state, None, |selection| fetch_selection_at(selection, &url)).unwrap(); }, |delay| clock.set(clock.get() + delay));
        server.join().unwrap();
        assert_eq!(clock.get().as_secs(), 900);
        {
            let conn = state.db.lock().unwrap();
            settings.ankiconnect_enabled = false;
            db::save_settings(&conn, &settings).unwrap();
        }
        crate::anki_schedule_step(|| clock.get(), || { assert!(crate::sync_anki_with(&state, None, |_| panic!("disabled sync contacted Anki")).is_err()); }, |delay| clock.set(clock.get() + delay));
        {
            let conn = state.db.lock().unwrap();
            settings.ankiconnect_enabled = true;
            db::save_settings(&conn, &settings).unwrap();
        }
        let (url, server) = fake_anki(vec![json!(6), json!("Other")]);
        crate::anki_schedule_step(|| clock.get(), || { assert!(crate::sync_anki_with(&state, None, |selection| fetch_selection_at(selection, &url)).is_err()); }, |delay| clock.set(clock.get() + delay));
        server.join().unwrap();
        crate::anki_schedule_step(|| clock.get(), || { assert!(crate::sync_anki_with(&state, None, |selection| fetch_selection_at(selection, &url)).is_err()); }, |delay| clock.set(clock.get() + delay));
        assert_eq!(clock.get().as_secs(), 3600);
        assert_eq!(db::count_items(&state.db.lock().unwrap()).unwrap(), 2);
        crate::sync_anki_with(&state, Some(vec![]), |selection| fetch_selection_at(selection, &url)).unwrap();
        assert_eq!(db::count_items(&state.db.lock().unwrap()).unwrap(), 0);
        let (url, server) = fake_anki(vec![json!(6), json!("Japanese"), json!(6), json!("Japanese")]);
        crate::anki_schedule_step(|| clock.get(), || { crate::sync_anki_with(&state, None, |selection| fetch_selection_at(selection, &url)).unwrap(); }, |delay| clock.set(clock.get() + delay));
        server.join().unwrap();
        assert_eq!(db::count_items(&state.db.lock().unwrap()).unwrap(), 0);
    }

    #[test]
    fn overlapping_decks_are_combined_and_partial_reads_fail() {
        let mut child = snapshot_responses();
        child[3] = json!([101]);
        child[4] = json!([{ "cardId":101, "note":201, "deckName":"Japanese::Lesson 1" }]);
        child[5] = json!([{ "noteId":201, "modelName":"Basic", "tags":["animal"], "fields": {"Front":{"value":"ねこ","order":0}, "Back":{"value":"cat","order":1}} }]);
        let selection = Selection { profile: "Japanese".into(), deck: "Japanese".into(), decks: Some(vec!["Japanese".into(), "Japanese::Lesson 1".into()]), known_decks: None, types: vec![] };
        let (url, server) = fake_anki([vec![json!(6), json!("Japanese")], snapshot_responses(), child, vec![json!(6), json!("Japanese")]].concat());
        let snapshot = fetch_selection_at(&selection, &url).unwrap();
        assert_eq!(snapshot.notes.len(), 2);
        assert_eq!(snapshot.decks.len(), 2);
        server.join().unwrap();

        let (url, server) = fake_anki([vec![json!(6), json!("Japanese")], snapshot_responses(), vec![json!(6), json!("Other")]].concat());
        assert!(fetch_selection_at(&selection, &url).is_err());
        server.join().unwrap();
    }

    #[test]
    fn missing_deck_does_not_block_other_selected_decks() {
        let selection = Selection { profile: "Japanese".into(), deck: "Japanese".into(), decks: Some(vec!["Japanese".into(), "Deleted".into()]), known_decks: None, types: vec![] };
        let (url, server) = fake_anki([
            vec![json!(6), json!("Japanese")], snapshot_responses(),
            vec![json!(6), json!("Japanese"), json!(["Japanese"]), json!(6), json!("Japanese")],
            vec![json!(6), json!("Japanese")],
        ].concat());
        let snapshot = fetch_selection_at(&selection, &url).unwrap();
        assert_eq!(snapshot.notes.len(), 2);
        server.join().unwrap();
    }

    #[test]
    fn deselection_and_reselection_preserve_progress() {
        let mut conn = database();
        let (url, server) = fake_anki([
            snapshot_responses(), snapshot_responses(),
            vec![json!(6), json!("Japanese"), json!(6), json!("Japanese")],
            [vec![json!(6), json!("Japanese")], snapshot_responses(), vec![json!(6), json!("Japanese")]].concat(),
        ].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping {
            mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() }
        }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (1, 1440, 1440)", []).unwrap();
        let mut selection = load_selection(&conn).unwrap().unwrap();
        selection.decks = Some(vec![]);
        let snapshot = fetch_selection_at(&selection, &url).unwrap();
        synchronize(&mut conn, &selection, &snapshot).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 0);
        selection.decks = Some(vec!["Japanese".into()]);
        let snapshot = fetch_selection_at(&selection, &url).unwrap();
        synchronize(&mut conn, &selection, &snapshot).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        let interval: i64 = conn.query_row("SELECT interval_minutes FROM srs_state WHERE item_id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(interval, 1440);
        server.join().unwrap();
    }

    #[test]
    fn offline_selection_retains_shared_notes_and_restores_progress() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (1, 1440, 1440)", []).unwrap();
        save_membership(&conn, &BTreeMap::from([("Child".into(), BTreeSet::from([201]))])).unwrap();
        let mut selection = load_selection(&conn).unwrap().unwrap();
        selection.known_decks = Some(vec!["Japanese".into(), "Child".into()]);
        selection.decks = Some(vec!["Child".into()]);
        select_offline(&mut conn, &selection).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 1);
        selection.decks = Some(vec!["Japanese".into()]);
        select_offline(&mut conn, &selection).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        let interval: i64 = conn.query_row("SELECT interval_minutes FROM srs_state WHERE item_id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(interval, 1440);
    }

    #[test]
    fn offline_selection_without_complete_membership_leaves_library_unchanged() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        let mut selection = load_selection(&conn).unwrap().unwrap();
        selection.known_decks = Some(vec!["Japanese".into(), "Unknown".into()]);
        selection.decks = Some(vec![]);
        assert!(select_offline(&mut conn, &selection).is_err());
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        assert_eq!(load_selection(&conn).unwrap().unwrap().selected_decks(), vec!["Japanese"]);
    }

    #[test]
    fn changed_shared_membership_requires_refresh_before_offline_reselection() {
        let conn = database();
        save_membership(&conn, &BTreeMap::from([("A".into(), BTreeSet::from([201])), ("B".into(), BTreeSet::from([201]))])).unwrap();
        save_membership(&conn, &BTreeMap::from([("A".into(), BTreeSet::new())])).unwrap();
        let membership = load_membership(&conn).unwrap();
        assert_eq!(membership.get("A"), Some(&BTreeSet::new()));
        assert!(!membership.contains_key("B"));
    }

    #[test]
    fn sync_retires_and_restores_words_without_losing_progress() {
        let mut conn = database();
        let mut empty = snapshot_responses();
        empty[3] = json!([]);
        empty.remove(5);
        empty.remove(4);
        let (url, server) = fake_anki(
            [
                snapshot_responses(),
                snapshot_responses(),
                empty,
                snapshot_responses(),
            ]
            .concat(),
        );
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping {
            note_types: vec![crate::models::NoteTypeMapping {
                mid: 123,
                mapping: FieldMapping {
                    reading: Some(0),
                    meaning: Some(1),
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        import_at(
            &mut conn,
            &url,
            "Japanese",
            "Japanese",
            &inspection,
            &mapping,
        )
        .unwrap();
        conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (1, 1440, 1440)", []).unwrap();
        sync_at(&mut conn, &url).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 0);
        assert!(db::next_item(&conn, 0, false, 10, 0).unwrap().is_none());
        sync_at(&mut conn, &url).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        let interval: i64 = conn
            .query_row(
                "SELECT interval_minutes FROM srs_state WHERE item_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(interval, 1440);
        server.join().unwrap();
    }

    #[test]
    fn sync_applies_edits_and_new_subdecks_and_ignores_incomplete_reads() {
        let mut conn = database();
        let mut changed = snapshot_responses();
        changed[2] = json!(["Japanese", "Japanese::Lesson 1", "Japanese::Lesson 2"]);
        changed[3] = json!([101, 102, 103]);
        changed[4]
            .as_array_mut()
            .unwrap()
            .push(json!({"cardId":103,"note":203,"deckName":"Japanese::Lesson 2"}));
        changed[5][0]["fields"]["Back"]["value"] = json!("feline");
        changed[5].as_array_mut().unwrap().push(json!({"noteId":203,"modelName":"Basic","tags":[],"fields":{"Front":{"value":"horse","order":0},"Back":{"value":"horse meaning","order":1}}}));
        let mut broken = snapshot_responses();
        broken.truncate(5);
        broken[4] = json!([{ "cardId":101, "note":201, "deckName":"Japanese::Lesson 1" }]);
        let (url, server) =
            fake_anki([snapshot_responses(), snapshot_responses(), changed, broken].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping {
            note_types: vec![crate::models::NoteTypeMapping {
                mid: 123,
                mapping: FieldMapping {
                    reading: Some(0),
                    meaning: Some(1),
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        import_at(
            &mut conn,
            &url,
            "Japanese",
            "Japanese",
            &inspection,
            &mapping,
        )
        .unwrap();
        conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (1, 1440, 1440)", []).unwrap();
        let result = sync_at(&mut conn, &url).unwrap();
        assert_eq!((result.added, result.updated, result.retired), (1, 1, 0));
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "feline");
        assert!(
            db::all_items(&conn)
                .unwrap()
                .iter()
                .any(|item| item.reading == "horse" && item.lesson == "Lesson 2")
        );
        assert!(sync_at(&mut conn, &url).is_err());
        assert_eq!(db::count_items(&conn).unwrap(), 3);
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "feline");
        let interval: i64 = conn
            .query_row(
                "SELECT interval_minutes FROM srs_state WHERE item_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(interval, 1440);
        let requests = server.join().unwrap();
        assert!(requests.iter().all(|r| {
            [
                "version",
                "getActiveProfile",
                "deckNames",
                "findCards",
                "cardsInfo",
                "notesInfo",
                "modelNamesAndIds",
            ]
            .contains(&r["action"].as_str().unwrap())
        }));
    }

    #[test]
    fn retired_note_remains_eligible_with_another_source() {
        let mut conn = database();
        let mut empty = snapshot_responses();
        empty[3] = json!([]);
        empty.remove(5);
        empty.remove(4);
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses(), empty].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping {
            note_types: vec![crate::models::NoteTypeMapping {
                mid: 123,
                mapping: FieldMapping {
                    reading: Some(0),
                    meaning: Some(1),
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        import_at(
            &mut conn,
            &url,
            "Japanese",
            "Japanese",
            &inspection,
            &mapping,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'file:other')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (1, 30240, 30240)", []).unwrap();
        sync_at(&mut conn, &url).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 1);
        let stats = db::stats(&conn, false, 10, 80, 10).unwrap();
        assert_eq!(stats.mature, 1);
        assert_eq!(stats.lessons.iter().map(|l| l.total).sum::<i64>(), 1);
        assert_eq!(
            db::next_item(&conn, 0, false, 10, 0).unwrap().unwrap().id,
            1
        );
        server.join().unwrap();
    }

    #[test]
    fn sync_links_matching_sources_and_adds_distinct_meanings() {
        let mut conn = database();
        let mut later = snapshot_responses();
        later[3] = json!([101, 102, 103, 104]);
        later[4].as_array_mut().unwrap().extend([
            json!({"cardId":103,"note":203,"deckName":"Japanese::Lesson 1"}),
            json!({"cardId":104,"note":204,"deckName":"Japanese::Lesson 1"}),
        ]);
        let mut matching = later[5][0].clone();
        matching["noteId"] = json!(203);
        let mut different = matching.clone();
        different["noteId"] = json!(204);
        different["fields"]["Back"]["value"] = json!("another meaning");
        later[5]
            .as_array_mut()
            .unwrap()
            .extend([matching, different]);
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses(), later].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping {
            note_types: vec![crate::models::NoteTypeMapping {
                mid: 123,
                mapping: FieldMapping {
                    reading: Some(0),
                    meaning: Some(1),
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        import_at(
            &mut conn,
            &url,
            "Japanese",
            "Japanese",
            &inspection,
            &mapping,
        )
        .unwrap();
        let result = sync_at(&mut conn, &url).unwrap();
        assert_eq!((result.added, result.pending), (2, 0));
        assert_eq!(db::count_items(&conn).unwrap(), 3);
        let linked: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM item_sources WHERE item_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(linked, 2);
        server.join().unwrap();
    }

    #[test]
    fn imports_subdeck_words_without_touching_existing_progress_and_remembers_mapping() {
        let mut conn = database();
        let tx = conn.transaction().unwrap();
        let prior = db::NewItem {
            source_uid: "file:dog",
            kanji: None,
            reading: "いぬ",
            meaning: "dog",
            meaning_plain: "dog",
            kanji_gloss: None,
            audio_file: None,
            lesson: "Old",
            category: "",
            tags: "old",
            is_pattern: false,
            irregular: false,
            dedup_key: "いぬ|dog",
        };
        db::insert_item(&tx, &prior).unwrap();
        tx.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (1, 1440, 1440)", []).unwrap();
        tx.commit().unwrap();
        let mut later = snapshot_responses();
        later[2] = json!(["Japanese", "Japanese::Lesson 1", "Japanese::Lesson 2"]);
        later[3] = json!([101, 102, 103]);
        later[4]
            .as_array_mut()
            .unwrap()
            .push(json!({"cardId":103,"note":203,"deckName":"Japanese::Lesson 2"}));
        later[5].as_array_mut().unwrap().push(json!({"noteId":203,"modelName":"Basic","tags":["new"],"fields":{"Front":{"value":"うま","order":0},"Back":{"value":"horse","order":1}}}));
        let responses = [
            snapshot_responses(),
            snapshot_responses(),
            snapshot_responses(),
            later,
        ]
        .concat();
        let (url, server) = fake_anki(responses);
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        assert_eq!(inspection.total_notes, 2);
        let mapping = ImportMapping {
            note_types: vec![crate::models::NoteTypeMapping {
                mid: 123,
                mapping: FieldMapping {
                    reading: Some(0),
                    meaning: Some(1),
                    tags: Some(1),
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        let result = import_at(
            &mut conn,
            &url,
            "Japanese",
            "Japanese",
            &inspection,
            &mapping,
        )
        .unwrap();
        assert_eq!((result.items_inserted, result.items_merged), (1, 1));
        assert!(result.warnings.iter().any(|s| s.contains("replacement")));
        let items = db::all_items(&conn).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].lesson, "Old");
        assert_eq!(items[1].reading, "ねこ");
        assert_eq!(items[1].lesson, "Lesson 1");
        let tags: String = conn
            .query_row("SELECT tags FROM items WHERE reading = 'ねこ'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(tags, "animal cat");
        let interval: i64 = conn
            .query_row(
                "SELECT interval_minutes FROM srs_state WHERE item_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(interval, 1440);
        assert!(db::next_item(&conn, 0, false, 10, 0).unwrap().is_some());
        let again = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        assert_eq!(again.note_types[0].suggested.reading, Some(0));
        assert_eq!(again.note_types[0].suggested.meaning, Some(1));
        assert_eq!(again.note_types[0].suggested.tags, Some(1));
        let next = import_at(&mut conn, &url, "Japanese", "Japanese", &again, &mapping).unwrap();
        assert_eq!(next.items_inserted, 1);
        assert!(
            db::all_items(&conn)
                .unwrap()
                .iter()
                .any(|item| item.reading == "うま" && item.lesson == "Lesson 2")
        );
        let requests = server.join().unwrap();
        let allowed = [
            "version",
            "getActiveProfile",
            "deckNames",
            "findCards",
            "cardsInfo",
            "notesInfo",
            "modelNamesAndIds",
        ];
        assert!(
            requests
                .iter()
                .all(|r| allowed.contains(&r["action"].as_str().unwrap()))
        );
        assert!(
            requests
                .iter()
                .any(|r| r["action"] == "findCards" && r["params"]["query"] == "\"deck:Japanese\"")
        );
    }

    #[test]
    fn incomplete_snapshot_and_unavailable_anki_do_not_change_library() {
        let mut conn = database();
        let mut broken = snapshot_responses();
        broken.truncate(5);
        broken[4] = json!([{ "cardId":101, "note":201, "deckName":"Japanese::Lesson 1" }]);
        let (url, server) = fake_anki(broken);
        let inspection = ImportInspection {
            deck_name: "Japanese".into(),
            ..Default::default()
        };
        assert!(
            import_at(
                &mut conn,
                &url,
                "Japanese",
                "Japanese",
                &inspection,
                &ImportMapping::default()
            )
            .is_err()
        );
        server.join().unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 0);
        assert!(load_selection(&conn).unwrap().is_none());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let unavailable = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(
            import_at(
                &mut conn,
                &unavailable,
                "Japanese",
                "Japanese",
                &inspection,
                &ImportMapping::default()
            )
            .is_err()
        );
        assert_eq!(db::count_items(&conn).unwrap(), 0);
    }

    #[test]
    fn changed_profile_is_rejected_before_library_changes() {
        let mut conn = database();
        let (url, server) = fake_anki(vec![json!(6), json!("Other")]);
        let inspection = ImportInspection {
            deck_name: "Japanese".into(),
            ..Default::default()
        };
        assert!(
            import_at(
                &mut conn,
                &url,
                "Japanese",
                "Japanese",
                &inspection,
                &ImportMapping::default()
            )
            .is_err()
        );
        server.join().unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 0);
        assert!(load_selection(&conn).unwrap().is_none());
    }

    #[test]
    fn selection_refresh_rejects_changed_profile_and_disconnection() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses(), vec![json!(6), json!("Other")]].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping {
            mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() }
        }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        let selection = load_selection(&conn).unwrap().unwrap();
        assert!(fetch_selection_at(&selection, &url).is_err());
        server.join().unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        assert!(fetch_selection_at(&selection, &url).is_err());
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        assert_eq!(load_selection(&conn).unwrap().unwrap().selected_decks(), vec!["Japanese"]);
    }

    #[test]
    fn changed_note_schema_requires_a_new_inspection() {
        let mut conn = database();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["New"] = json!({"value":"extra", "order":2});
        changed[5][1]["fields"]["New"] = json!({"value":"extra", "order":2});
        let (url, server) = fake_anki([snapshot_responses(), changed].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping {
            note_types: vec![crate::models::NoteTypeMapping {
                mid: 123,
                mapping: FieldMapping {
                    reading: Some(0),
                    meaning: Some(1),
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        assert!(
            import_at(
                &mut conn,
                &url,
                "Japanese",
                "Japanese",
                &inspection,
                &mapping
            )
            .is_err()
        );
        server.join().unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 0);
        assert!(load_selection(&conn).unwrap().is_none());
    }
}
