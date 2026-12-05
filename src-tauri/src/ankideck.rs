//! Read-only snapshots and conservative initial imports from AnkiConnect.
use crate::{
    anki_projection::{project, ProjectedWord}, db, import, media,
    models::{FieldMapping, ImportInspection, ImportMapping, ImportSummary, NoteTypeInfo},
    text,
};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

const URL: &str = "http://127.0.0.1:8765";
const CONFIG_KEY: &str = "ankiconnect_import";
const MEMBERSHIP_KEY: &str = "ankiconnect_membership";
const AUDIO_WARNING: &str = "Some audio could not be retrieved; it will be retried during synchronization.";
const AUDIO_CONFLICT_WARNING: &str = "Audio differs between active sources.";

/// Existing imported content that might correspond to a connected note.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReplacementCandidate {
    pub item_id: i64,
    pub reading: String,
    pub meaning: String,
    pub kanji: Option<String>,
    pub kanji_gloss: Option<String>,
    pub audio_file: Option<String>,
    pub lesson: String,
    pub category: String,
    pub tags: String,
    pub sources: Vec<String>,
    pub active_sources: Vec<String>,
    pub reps: i64,
    pub lapses: i64,
    pub interval_minutes: i64,
    pub ease: f64,
    pub due_at: i64,
    pub reviews: i64,
}

#[derive(Default)]
struct CandidateIndex {
    items: BTreeMap<i64, ReplacementCandidate>,
    keys: BTreeMap<String, BTreeSet<i64>>,
    readings: BTreeMap<String, BTreeSet<i64>>,
    sources: BTreeMap<String, BTreeSet<i64>>,
}

impl CandidateIndex {
fn load(conn: &Connection) -> Result<Self> {
    let mut index = Self::default();
    let mut stmt = conn.prepare("SELECT i.id, i.reading, i.meaning, COALESCE(s.reps, 0), COALESCE(s.lapses, 0), COALESCE(s.interval_minutes, 10), COALESCE(s.ease, 2.5), COALESCE(s.due_at, 0), COALESCE(r.reviews, 0), i.kanji, i.kanji_gloss, i.audio_file, i.lesson, i.category, i.tags, i.dedup_key FROM items i LEFT JOIN srs_state s ON s.item_id = i.id LEFT JOIN (SELECT item_id, COUNT(*) AS reviews FROM review_log GROUP BY item_id) r ON r.item_id = i.id ORDER BY i.id")?;
    let rows = stmt.query_map([], |r| Ok((ReplacementCandidate {
        item_id: r.get(0)?, reading: r.get(1)?, meaning: r.get(2)?, sources: Vec::new(), active_sources: Vec::new(),
        reps: r.get(3)?, lapses: r.get(4)?, interval_minutes: r.get(5)?, ease: r.get(6)?, due_at: r.get(7)?, reviews: r.get(8)?,
        kanji: r.get(9)?, kanji_gloss: r.get(10)?, audio_file: r.get(11)?, lesson: r.get(12)?, category: r.get(13)?, tags: r.get(14)?,
    }, r.get::<_, String>(15)?)))?;
    for row in rows {
        let (candidate, key) = row?;
        index.keys.entry(key).or_default().insert(candidate.item_id);
        index.readings.entry(candidate.reading.clone()).or_default().insert(candidate.item_id);
        index.items.insert(candidate.item_id, candidate);
    }
    let mut stmt = conn.prepare("SELECT item_id, source_uid FROM item_sources WHERE source_uid NOT IN (SELECT source_uid FROM retired_sources) ORDER BY item_id, source_uid")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, source) = row?;
        if let Some(item) = index.items.get_mut(&id) {
            item.active_sources.push(source.clone());
            if !source.starts_with("ankiconnect:") { item.sources.push(source.clone()); }
            index.sources.entry(source).or_default().insert(id);
        }
    }
    Ok(index)
}

fn find(&self, key: &str, reading: &str, uid: &str, fallback: &str) -> Vec<ReplacementCandidate> {
    let mut ids = BTreeSet::new();
    for matches in [self.keys.get(key), self.readings.get(reading), self.sources.get(uid), self.sources.get(fallback)].into_iter().flatten() { ids.extend(matches); }
    ids.into_iter().filter_map(|id| self.items.get(id)).filter(|item| !item.sources.is_empty()).cloned().collect()
}
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct ReplacementMatch {
    pub note_id: i64,
    pub missing: bool,
    pub uncertain: bool,
    pub reading: String,
    pub meaning: String,
    pub note_snapshot: String,
    pub connected_fields: Vec<(String, String)>,
    pub candidates: Vec<ReplacementCandidate>,
}

#[derive(Debug, Deserialize)]
pub struct ReplacementChoice {
    pub note_id: i64,
    pub item_id: i64,
    pub source_uid: String,
}

/// Apply only the preview the user saw, or roll back the complete import.
pub fn replace_imported(
    conn: &mut Connection, profile: &str, deck: &str, snapshot: &Snapshot,
    inspection: &ImportInspection, mapping: &ImportMapping,
    expected: &[ReplacementMatch], choices: &[ReplacementChoice],
) -> Result<ImportSummary> {
    conn.execute_batch("SAVEPOINT replace_imported")?;
    let result = (|| -> Result<ImportSummary> {
        let current = preview_replacement(conn, profile, deck, snapshot, mapping)?;
        if current != expected { bail!("The replacement preview changed; review it again"); }
        if choices.len() != current.len() { bail!("Choose an imported source for every matching note"); }
        let mut used_notes = BTreeSet::new();
        let mut used_sources = BTreeSet::new();
        let mut used_items = BTreeSet::new();
        for choice in choices {
            if !used_notes.insert(choice.note_id) {
                bail!("A replacement was selected more than once");
            }
            let candidate = current.iter().find(|item| item.note_id == choice.note_id)
                .and_then(|item| item.candidates.iter().find(|candidate| candidate.item_id == choice.item_id && (candidate.sources.contains(&choice.source_uid) || choice.source_uid.is_empty())))
                .context("Invalid replacement selection")?;
            if choice.source_uid.is_empty() { continue; }
            if !used_items.insert(choice.item_id) || !used_sources.insert((choice.item_id, choice.source_uid.clone())) {
                bail!("A replacement was selected more than once");
            }
            let uid = format!("ankiconnect:{profile}:{}", choice.note_id);
            let source_count: i64 = conn.query_row("SELECT COUNT(DISTINCT item_id) FROM item_sources WHERE source_uid = ?1", [&choice.source_uid], |r| r.get(0))?;
            if source_count != 1 { bail!("This imported source belongs to multiple words and cannot be replaced safely"); }
            let existing: Option<i64> = conn.query_row("SELECT item_id FROM item_sources WHERE source_uid = ?1", [&uid], |r| r.get(0)).optional()?;
            if existing.is_some_and(|id| id != candidate.item_id) { bail!("This Anki note is already connected to a different word; review the selection again"); }
            seed_source_content(conn, candidate.item_id)?;
            conn.execute("INSERT OR IGNORE INTO retired_sources (source_uid) VALUES (?1)", [&choice.source_uid])?;
            let shared: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM item_sources s WHERE s.item_id = ?1 AND NOT EXISTS (SELECT 1 FROM retired_sources r WHERE r.source_uid = s.source_uid))", [candidate.item_id], |r| r.get(0))?;
            if !shared {
                conn.execute("INSERT INTO study_resets (item_id, after_review_id) VALUES (?1, COALESCE((SELECT MAX(id) FROM review_log WHERE item_id = ?1), 0)) ON CONFLICT(item_id) DO UPDATE SET after_review_id = excluded.after_review_id", [candidate.item_id])?;
                conn.execute("DELETE FROM srs_state WHERE item_id = ?1", [candidate.item_id])?;
                if choice.note_id < 0 { continue; }
                let note = snapshot.notes.iter().find(|note| note.id == choice.note_id).context("Missing note")?;
                let mid = snapshot.model_ids.get(&note.model).context("Unknown note type")?;
                let map = &mapping.note_types.iter().find(|kind| kind.mid == *mid).context("Missing mapping")?.mapping;
                let (_, values) = ordered_fields(note)?;
                let actual_deck = snapshot.decks.get(&note.id).context("Missing card deck")?;
                let ProjectedWord { kanji, reading, meaning, meaning_plain, gloss, lesson, category, tags, is_pattern, irregular, dedup_key } = project(&values, map, &note.tags, actual_deck);
                let collision: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE dedup_key = ?1 AND id <> ?2)", params![dedup_key, candidate.item_id], |r| r.get(0))?;
                if collision { bail!("The connected word conflicts with another word; review the replacement"); }
                conn.execute("UPDATE items SET kanji = ?1, reading = ?2, meaning = ?3, meaning_plain = ?4, kanji_gloss = ?5, lesson = ?6, category = ?7, tags = ?8, is_pattern = ?9, irregular = ?10, dedup_key = ?11 WHERE id = ?12", params![(!kanji.is_empty()).then_some(kanji.as_str()), reading, meaning, meaning_plain, (!gloss.is_empty() && gloss != meaning).then_some(gloss.as_str()), lesson, category, tags, is_pattern, irregular, dedup_key, candidate.item_id])?;
            }
            if choice.note_id < 0 { continue; }
            if existing.is_none() {
                conn.execute("INSERT INTO item_sources (item_id, source_uid, lesson, category) SELECT item_id, ?1, lesson, category FROM item_sources WHERE item_id = ?2 AND source_uid = ?3", params![uid, candidate.item_id, choice.source_uid])?;
            }
        }
        let mut summary = import(conn, profile, deck, snapshot, inspection, mapping)?;
        for choice in choices.iter().filter(|choice| choice.note_id >= 0 && !choice.source_uid.is_empty()) {
            let uid = format!("ankiconnect:{profile}:{}", choice.note_id);
            seed_source_content(conn, choice.item_id)?;
            let value: String = conn.query_row("SELECT content FROM anki_source_content WHERE item_id = ?1 AND source_uid = ?2", params![choice.item_id, uid], |r| r.get(0))?;
            let mut content: SourceContent = serde_json::from_str(&value)?;
            match snapshot.audio.get(&choice.note_id) {
                Some(AudioResult::Ready(filename, is_new)) => {
                    content.audio_file = Some(filename.clone());
                    if *is_new { summary.audio_extracted += 1; } else { summary.audio_reused += 1; }
                },
                Some(AudioResult::Missing) => summary.audio_missing += 1,
                Some(AudioResult::Absent) => content.audio_file = None,
                None => (),
            }
            conn.execute("UPDATE anki_source_content SET content = ?1 WHERE item_id = ?2 AND source_uid = ?3", params![serde_json::to_string(&content)?, choice.item_id, uid])?;
            let sources = sources_for_item(conn, choice.item_id)?;
            let chosen = chosen_source(conn, choice.item_id)?;
            if let SourceDecision::Selected(source) = reconcile_sources(&sources, chosen.as_deref()) {
                apply_source_content(conn, choice.item_id, &source.content)?;
            }
        }
        summary.audio_conflicts = pending_audio_conflicts(conn)?;
        if summary.audio_missing > 0 && !summary.warnings.iter().any(|warning| warning == AUDIO_WARNING) {
            summary.warnings.push(AUDIO_WARNING.into());
        }
        if summary.audio_conflicts > 0 { summary.warnings.push(AUDIO_CONFLICT_WARNING.into()); }
        Ok(summary)
    })();
    match result {
        Ok(summary) => { conn.execute_batch("RELEASE replace_imported")?; Ok(summary) }
        Err(error) => { conn.execute_batch("ROLLBACK TO replace_imported; RELEASE replace_imported")?; Err(error) }
    }
}

/// Inspect a complete snapshot without changing the library or connection settings.
pub fn preview_replacement(conn: &Connection, profile: &str, deck: &str, snapshot: &Snapshot, mapping: &ImportMapping) -> Result<Vec<ReplacementMatch>> {
    let inspection = inspect(conn, profile, deck, snapshot)?;
    let snapshot_digest = hex::encode(Sha1::digest(serde_json::to_vec(snapshot)?));
    let index = CandidateIndex::load(conn)?;
    let mut result = Vec::new();
    for note in &snapshot.notes {
        let mid = *snapshot.model_ids.get(&note.model).context("Unknown note type")?;
        let matching: Vec<_> = mapping.note_types.iter().filter(|m| m.mid == mid).collect();
        if matching.len() != 1 { bail!("A mapping is required for every note type"); }
        let (field_names, fields) = ordered_fields(note)?;
        let map = &matching[0].mapping;
        let field = |index: Option<usize>| -> Result<String> {
            let value = fields.get(index.context("Reading and meaning are required")?).context("Invalid field mapping")?;
            Ok(text::clean_display(&import::reveal_cloze(value)))
        };
        // Preserve preview's strict mapping validation before projecting the note.
        let preview_reading = field(map.reading)?;
        if preview_reading.is_empty() {
            if let Some(index) = map.kanji { field(Some(index))?; }
        }
        field(map.meaning)?;
        let word = project(&fields, map, &note.tags, snapshot.decks.get(&note.id).map(String::as_str).unwrap_or(""));
        let reading = word.reading;
        let meaning = word.meaning;
        if reading.is_empty() || meaning.is_empty() { continue; }
        let key = word.dedup_key;
        let uid = match map.uid { Some(index) => fields.get(index).context("Invalid field mapping")?.trim(), None => "" };
        // File imports without an explicit UID use the exported deck name and Anki note ID.
        let deck_name = snapshot.decks.get(&note.id).context("Missing card deck")?.replace("::", "\u{1f}");
        let fallback_uid = format!("{deck_name}::{}", note.id);
        let candidates = index.find(&key, &reading, uid, &fallback_uid);
        if !candidates.is_empty() { result.push(ReplacementMatch { note_id: note.id, missing: false, uncertain: false, reading, meaning, note_snapshot: snapshot_digest.clone(), connected_fields: field_names.into_iter().zip(fields).collect(), candidates }); }
    }
    // Only UIDs generated from an exported deck name can establish membership for
    // notes no longer in Anki. Other legacy UIDs do not carry that information.
    let matched: BTreeSet<i64> = result.iter().flat_map(|entry| entry.candidates.iter().map(|candidate| candidate.item_id)).collect();
    let prefix = deck.replace("::", "\u{1f}");
    let mut missing: BTreeMap<i64, (ReplacementCandidate, bool)> = BTreeMap::new();
    for (source, ids) in &index.sources {
        if source.starts_with("ankiconnect:") { continue; }
        let identified = source.rsplit_once("::").is_some_and(|(source_deck, id)| {
            let source_deck = source_deck.strip_suffix("::txt").unwrap_or(source_deck);
            !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && (source_deck == prefix || source_deck.starts_with(&format!("{prefix}\u{1f}")))
        });
        for item_id in ids {
            let Some(mut candidate) = index.items.get(item_id).cloned() else { continue };
            if matched.contains(&candidate.item_id) || !candidate.sources.contains(source) { continue; }
            candidate.sources.retain(|uid| uid == source);
            missing.entry(candidate.item_id).and_modify(|(entry, uncertain)| { if !entry.sources.contains(source) { entry.sources.push(source.clone()); } *uncertain &= !identified; }).or_insert((candidate, !identified));
        }
    }
    for (candidate, uncertain) in missing.into_values() {
        result.push(ReplacementMatch { note_id: -candidate.item_id, missing: true, uncertain, reading: candidate.reading.clone(), meaning: candidate.meaning.clone(), note_snapshot: snapshot_digest.clone(), connected_fields: Vec::new(), candidates: vec![candidate] });
    }
    if inspection.note_types.iter().any(|kind| !mapping.note_types.iter().any(|m| m.mid == kind.mid)) { bail!("A mapping is required for every note type"); }
    Ok(result)
}

pub(crate) fn endpoint() -> String {
    #[cfg(feature = "tauri-plugin-wdio")]
    if let Ok(url) = std::env::var("KOTOBA_E2E_ANKI_URL") {
        return url;
    }
    URL.into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Field {
    value: String,
    order: usize,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Note {
    #[serde(rename = "noteId")]
    id: i64,
    #[serde(rename = "modelName")]
    model: String,
    tags: Vec<String>,
    fields: BTreeMap<String, Field>,
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    notes: Vec<Note>,
    decks: BTreeMap<i64, String>,
    model_ids: BTreeMap<String, i64>,
    membership: BTreeMap<String, BTreeSet<i64>>,
    #[serde(skip)]
    audio: BTreeMap<i64, AudioResult>,
}

#[derive(Clone)]
enum AudioResult {
    Ready(String, bool),
    Missing,
    Absent,
}

struct Client {
    http: reqwest::blocking::Client,
    url: String,
}

impl Client {
    fn load_audio(&self, snapshot: &mut Snapshot, selection: &Selection, media_dir: &Path) -> Result<()> {
        let mut cache: BTreeMap<String, AudioResult> = BTreeMap::new();
        for note in &snapshot.notes {
            let (fields, values) = ordered_fields(note)?;
            let Some(kind) = selection.types.iter().find(|kind| {
                snapshot.model_ids.get(&note.model) == Some(&kind.mid)
                    && kind.name == note.model && kind.fields == fields
            }) else { continue };
            let Some(index) = kind.mapping.audio else { continue };
            let Some(value) = values.get(index) else { continue };
            let Some(name) = import::sound_name(value) else {
                snapshot.audio.insert(note.id, AudioResult::Absent);
                continue;
            };
            let audio = if let Some(cached) = cache.get(&name) {
                match cached { AudioResult::Ready(filename, _) => AudioResult::Ready(filename.clone(), false), AudioResult::Missing => AudioResult::Missing, AudioResult::Absent => unreachable!() }
            } else {
                let retrieved = (|| -> Result<(String, bool)> {
                    let encoded: String = self.call("retrieveMediaFile", json!({"filename": name}))?;
                    let bytes = STANDARD.decode(encoded).context("Invalid audio data")?;
                    if bytes.is_empty() { bail!("Empty audio data"); }
                    media::store_bytes(&bytes, &name, None, media_dir)?.context("Audio was not stored")
                })();
                let result = match retrieved { Ok((filename, is_new)) => AudioResult::Ready(filename, is_new), Err(_) => AudioResult::Missing };
                cache.insert(name, result.clone());
                result
            };
            snapshot.audio.insert(note.id, audio);
        }
        if !cache.is_empty() {
            match self.profile() {
                Ok(profile) if profile != selection.profile => bail!("The active Anki profile changed. Confirm the correct profile before importing."),
                Err(_) => for result in snapshot.audio.values_mut() { if matches!(result, AudioResult::Ready(..)) { *result = AudioResult::Missing; } },
                _ => (),
            }
        }
        Ok(())
    }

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
                return Ok(Snapshot { notes: Vec::new(), decks: BTreeMap::new(), model_ids: BTreeMap::new(), membership: BTreeMap::new(), audio: BTreeMap::new() });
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
            audio: BTreeMap::new(),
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

pub(crate) fn apply_offline_selection(tx: &rusqlite::Transaction<'_>, selection: &Selection) -> Result<SyncSummary> {
    let membership = load_membership(tx)?;
    if selection.known_decks().iter().any(|deck| !membership.contains_key(deck)) {
        bail!("Connect to Anki once to update deck membership before changing selections offline");
    }
    let selected = selection.selected_decks();
    let active: BTreeSet<i64> = selected.iter().flat_map(|deck| membership.get(deck).into_iter().flatten().copied()).collect();
    let known: BTreeSet<i64> = membership.values().flatten().copied().collect();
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
    Ok(summary)
}

#[cfg(test)]
fn select_offline(conn: &mut Connection, selection: &Selection) -> Result<SyncSummary> {
    let tx = conn.transaction()?;
    let summary = apply_offline_selection(&tx, selection)?;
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

pub fn fetch_selection_with_audio(selection: &Selection, media_dir: &Path) -> Result<Snapshot> {
    fetch_selection_with_audio_at(selection, media_dir, &endpoint())
}

pub fn fetch_selection(selection: &Selection) -> Result<Snapshot> {
    fetch_selection_at(selection, &endpoint())
}

fn fetch_selection_with_audio_at(selection: &Selection, media_dir: &Path, url: &str) -> Result<Snapshot> {
    let mut snapshot = fetch_selection_at(selection, url)?;
    Client::new(url)?.load_audio(&mut snapshot, selection, media_dir)?;
    Ok(snapshot)
}

fn selection_for_audio(profile: &str, deck: &str, inspection: &ImportInspection, mapping: &ImportMapping) -> Selection {
    Selection {
        profile: profile.into(), deck: deck.into(), decks: None, known_decks: None,
        types: inspection.note_types.iter().filter_map(|info| {
            mapping.note_types.iter().find(|entry| entry.mid == info.mid).map(|entry| SavedType {
                mid: info.mid, name: info.name.clone(), fields: info.fields.clone(), mapping: entry.mapping.clone(),
            })
        }).collect(),
    }
}

pub fn fetch_import_audio(snapshot: &mut Snapshot, profile: &str, deck: &str, inspection: &ImportInspection, mapping: &ImportMapping, media_dir: &Path) -> Result<()> {
    let selection = selection_for_audio(profile, deck, inspection, mapping);
    Client::new(&endpoint())?.load_audio(snapshot, &selection, media_dir)
}

fn fetch_selection_at(selection: &Selection, url: &str) -> Result<Snapshot> {
    let client = Client::new(url)?;
    client.require_profile(&selection.profile)?;
    let mut combined = Snapshot { notes: Vec::new(), decks: BTreeMap::new(), model_ids: BTreeMap::new(), membership: BTreeMap::new(), audio: BTreeMap::new() };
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
    #[serde(default)]
    pub audio_pending: i64,
    #[serde(default)]
    pub audio_conflicts: i64,
    #[serde(default)]
    pub conflicts_pending: i64,
    #[serde(default)]
    pub collisions_pending: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceContent {
    pub kanji: Option<String>,
    pub reading: String,
    pub meaning: String,
    pub gloss: Option<String>,
    pub lesson: String,
    pub category: String,
    pub tags: String,
    #[serde(default)]
    pub audio_file: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConflictSource {
    pub source_uid: String,
    pub content: SourceContent,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceConflict {
    pub item_id: i64,
    pub sources: Vec<ConflictSource>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SourceCollision {
    pub item_id: i64,
    pub other_item_id: i64,
    pub current: SourceContent,
    pub incoming: ConflictSource,
    pub other: SourceContent,
    pub current_progress: CollisionProgress,
    pub other_progress: CollisionProgress,
    pub revision: String,
}

fn collision_revision(conn: &Connection, ids: [i64; 2]) -> Result<String> {
    let mut state = Vec::new();
    for id in ids {
        let item: (String, Option<String>) = conn.query_row("SELECT source_uid, audio_file FROM items WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut stmt = conn.prepare("SELECT s.source_uid, s.lesson, s.category, EXISTS(SELECT 1 FROM retired_sources r WHERE r.source_uid = s.source_uid), c.content FROM item_sources s LEFT JOIN anki_source_content c ON c.item_id = s.item_id AND c.source_uid = s.source_uid WHERE s.item_id = ?1 ORDER BY s.source_uid")?;
        let rows = stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?, r.get::<_, Option<String>>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        state.push(json!({"item": item, "sources": rows, "choice": chosen_source(conn, id)?}));
    }
    Ok(hex::encode(Sha1::digest(serde_json::to_vec(&state)?)))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CollisionProgress {
    pub reps: i64,
    pub lapses: i64,
    pub interval_minutes: i64,
    pub reviews: i64,
    pub ease: f64,
    pub due_at: i64,
    pub max_interval_minutes: i64,
}

fn collision_progress(conn: &Connection, id: i64) -> Result<CollisionProgress> {
    Ok(conn.query_row("SELECT COALESCE(s.reps, 0), COALESCE(s.lapses, 0), COALESCE(s.interval_minutes, 10), (SELECT COUNT(*) FROM review_log WHERE item_id = i.id), COALESCE(s.ease, 2.5), COALESCE(s.due_at, 0), COALESCE(s.max_interval_minutes, 0) FROM items i LEFT JOIN srs_state s ON s.item_id = i.id WHERE i.id = ?1", [id], |r| Ok(CollisionProgress { reps: r.get(0)?, lapses: r.get(1)?, interval_minutes: r.get(2)?, reviews: r.get(3)?, ease: r.get(4)?, due_at: r.get(5)?, max_interval_minutes: r.get(6)? }))?)
}

fn item_content(conn: &Connection, id: i64) -> Result<SourceContent> {
    Ok(conn.query_row("SELECT kanji, reading, meaning, kanji_gloss, lesson, category, tags, audio_file FROM items WHERE id = ?1", [id], |r| Ok(SourceContent { kanji: r.get(0)?, reading: r.get(1)?, meaning: r.get(2)?, gloss: r.get(3)?, lesson: r.get(4)?, category: r.get(5)?, tags: r.get(6)?, audio_file: r.get(7)? }))?)
}

fn seed_source_content(conn: &Connection, id: i64) -> Result<()> {
    let content = serde_json::to_string(&item_content(conn, id)?)?;
    conn.execute("INSERT OR IGNORE INTO anki_source_content (source_uid, item_id, content) SELECT source_uid, item_id, ?1 FROM item_sources WHERE item_id = ?2", params![content, id])?;
    conn.execute("UPDATE anki_source_content SET content = json_set(content, '$.audio_file', (SELECT audio_file FROM items WHERE id = ?1)) WHERE item_id = ?1 AND json_type(content, '$.audio_file') IS NULL", [id])?;
    Ok(())
}

fn sources_for_item(conn: &Connection, id: i64) -> Result<Vec<ConflictSource>> {
    let mut stmt = conn.prepare("SELECT c.source_uid, c.content FROM anki_source_content c JOIN item_sources s ON s.item_id = c.item_id AND s.source_uid = c.source_uid WHERE c.item_id = ?1 AND NOT EXISTS (SELECT 1 FROM retired_sources r WHERE r.source_uid = c.source_uid) ORDER BY c.source_uid")?;
    let rows = stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let current_audio = item_content(conn, id)?.audio_file;
    rows.map(|row| {
        let (source_uid, value) = row?;
        let json: Value = serde_json::from_str(&value)?;
        let mut content: SourceContent = serde_json::from_value(json.clone())?;
        if json.get("audio_file").is_none() { content.audio_file = current_audio.clone(); }
        Ok(ConflictSource { source_uid, content })
    }).collect()
}

fn source_key(content: &SourceContent) -> String {
    format!("{}|{}", text::normalize_key(&content.reading), text::normalize_key(&content.meaning))
}

fn source_key_index(conn: &Connection) -> Result<BTreeMap<String, BTreeSet<(i64, String)>>> {
    let mut stmt = conn.prepare("SELECT c.item_id, c.source_uid, c.content FROM anki_source_content c JOIN item_sources s ON s.item_id = c.item_id AND s.source_uid = c.source_uid WHERE NOT EXISTS (SELECT 1 FROM retired_sources r WHERE r.source_uid = c.source_uid)")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    let mut index: BTreeMap<String, BTreeSet<(i64, String)>> = BTreeMap::new();
    for row in rows {
        let (id, uid, value) = row?;
        let content: SourceContent = serde_json::from_str(&value)?;
        index.entry(source_key(&content)).or_default().insert((id, uid));
    }
    Ok(index)
}

fn chosen_source(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT source_uid FROM anki_source_choices WHERE item_id = ?1", [id], |r| r.get(0)).optional()?)
}

fn apply_source_content(conn: &Connection, id: i64, content: &SourceContent) -> Result<usize> {
    let meaning_plain = text::normalize_key(&content.meaning);
    let dedup_key = format!("{}|{}", text::normalize_key(&content.reading), meaning_plain);
    let (is_pattern, irregular) = import::classify_word(&content.reading, &content.meaning);
    let collision: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE dedup_key = ?1 AND id <> ?2)", params![dedup_key, id], |r| r.get(0))?;
    if collision { bail!("The chosen content belongs to another word; review the conflicting sources first"); }
    Ok(conn.execute("UPDATE items SET kanji = ?1, reading = ?2, meaning = ?3, meaning_plain = ?4, kanji_gloss = ?5, lesson = ?6, category = ?7, tags = ?8, is_pattern = ?9, irregular = ?10, dedup_key = ?11, audio_file = ?13 WHERE id = ?12 AND (kanji IS NOT ?1 OR reading <> ?2 OR meaning <> ?3 OR kanji_gloss IS NOT ?5 OR lesson <> ?6 OR category <> ?7 OR tags <> ?8 OR audio_file IS NOT ?13)", params![content.kanji, content.reading, content.meaning, meaning_plain, content.gloss, content.lesson, content.category, content.tags, is_pattern, irregular, dedup_key, id, content.audio_file])?)
}

// A missing explicit choice remains pending even if the remaining sources agree.
// This preserves the user's decision until they review the available sources again.
enum SourceDecision<'a> {
    Empty,
    Selected(&'a ConflictSource),
    NeedsChoice,
}

fn reconcile_sources<'a>(sources: &'a [ConflictSource], choice: Option<&str>) -> SourceDecision<'a> {
    if sources.is_empty() {
        return SourceDecision::Empty;
    }
    if let Some(uid) = choice {
        return sources.iter().find(|source| source.source_uid == uid)
            .map_or(SourceDecision::NeedsChoice, SourceDecision::Selected);
    }
    if sources.iter().all(|source| source.content == sources[0].content) {
        SourceDecision::Selected(&sources[0])
    } else {
        SourceDecision::NeedsChoice
    }
}

fn pending_audio_conflicts(conn: &Connection) -> Result<i64> {
    Ok(list_conflicts(conn)?.iter().filter(|conflict| {
        conflict.sources.first().is_some_and(|first| conflict.sources.iter().any(|source| source.content.audio_file != first.content.audio_file))
    }).count() as i64)
}

pub fn list_conflicts(conn: &Connection) -> Result<Vec<SourceConflict>> {
    let mut stmt = conn.prepare("SELECT DISTINCT item_id FROM anki_source_content ORDER BY item_id")?;
    let ids = stmt.query_map([], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut conflicts = Vec::new();
    for id in ids {
        let sources = sources_for_item(conn, id)?;
        let choice = chosen_source(conn, id)?;
        if matches!(reconcile_sources(&sources, choice.as_deref()), SourceDecision::NeedsChoice) {
            conflicts.push(SourceConflict { item_id: id, sources });
        }
    }
    Ok(conflicts)
}

pub fn pending_conflict_notes(conn: &Connection) -> Result<i64> {
    let mut pending = 0;
    for conflict in list_conflicts(conn)? {
        let current = item_content(conn, conflict.item_id)?;
        let notes = conflict.sources.iter().filter(|source| source.source_uid.starts_with("ankiconnect:") && source.content != current).count();
        pending += notes.max(1) as i64;
    }
    Ok(pending)
}

pub fn list_collisions(conn: &Connection) -> Result<Vec<SourceCollision>> {
    let mut stmt = conn.prepare("SELECT DISTINCT item_id FROM anki_source_content ORDER BY item_id")?;
    let ids = stmt.query_map([], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut collisions = Vec::new();
    for id in ids {
        let sources = sources_for_item(conn, id)?;
        let choice = chosen_source(conn, id)?;
        if let SourceDecision::Selected(incoming) = reconcile_sources(&sources, choice.as_deref()) {
            let other: Option<i64> = conn.query_row("SELECT id FROM items WHERE dedup_key = ?1 AND id <> ?2", params![source_key(&incoming.content), id], |r| r.get(0)).optional()?;
            if let Some(other_item_id) = other {
                collisions.push(SourceCollision { item_id: id, other_item_id, current: item_content(conn, id)?, incoming: incoming.clone(), other: item_content(conn, other_item_id)?, current_progress: collision_progress(conn, id)?, other_progress: collision_progress(conn, other_item_id)?, revision: collision_revision(conn, [id, other_item_id])? });
            }
        }
    }
    Ok(collisions)
}

pub fn resolve_conflict(conn: &mut Connection, expected: &SourceConflict, source_uid: &str) -> Result<()> {
    let tx = conn.transaction()?;
    seed_source_content(&tx, expected.item_id)?;
    let current = list_conflicts(&tx)?.into_iter().find(|conflict| conflict.item_id == expected.item_id).context("Conflict is no longer available")?;
    if current != *expected { bail!("Conflict changed; review the current sources"); }
    let source = current.sources.iter().find(|source| source.source_uid == source_uid).context("Choose one of the available sources")?;
    let collision: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE dedup_key = ?1 AND id <> ?2)", params![source_key(&source.content), current.item_id], |r| r.get(0))?;
    if !collision { apply_source_content(&tx, current.item_id, &source.content)?; }
    tx.execute("INSERT INTO anki_source_choices (item_id, source_uid) VALUES (?1, ?2) ON CONFLICT(item_id) DO UPDATE SET source_uid = excluded.source_uid", params![current.item_id, source_uid])?;
    refresh_pending_conflicts(&tx)?;
    tx.commit()?;
    Ok(())
}

pub fn resolve_collision(conn: &mut Connection, expected: &SourceCollision, selected_item_id: i64) -> Result<()> {
    let tx = conn.transaction()?;
    let current = list_collisions(&tx)?.into_iter().find(|collision| collision.item_id == expected.item_id && collision.other_item_id == expected.other_item_id).context("Collision is no longer available")?;
    if current != *expected { bail!("Collision changed; review the current words"); }
    if selected_item_id != current.item_id && selected_item_id != current.other_item_id { bail!("Choose one of the conflicting words"); }
    let archived = if selected_item_id == current.item_id { current.other_item_id } else { current.item_id };
    for id in [selected_item_id, archived] {
        tx.execute("INSERT OR IGNORE INTO item_sources (item_id, source_uid, lesson, category) SELECT id, source_uid, lesson, category FROM items WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM item_sources WHERE item_id = ?1)", [id])?;
        seed_source_content(&tx, id)?;
    }
    let (original_uid, original_key): (String, String) = tx.query_row("SELECT source_uid, dedup_key FROM items WHERE id = ?1", [archived], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let archive_uid = format!("kotoba:archived-word:{archived}");
    let archive_key = format!("kotoba:archived-word:{archived}");
    let duplicate: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM anki_source_content a JOIN anki_source_content b ON a.source_uid = b.source_uid AND a.item_id = ?1 AND b.item_id = ?2 WHERE a.content <> b.content)", params![selected_item_id, archived], |r| r.get(0))?;
    if duplicate { bail!("These words have a shared source with different content; review the source before merging"); }
    let chosen = if selected_item_id == current.item_id {
        current.incoming.clone()
    } else {
        sources_for_item(&tx, selected_item_id)?.into_iter().find(|source| source.content == current.other).context("The selected word has no active source for its current content")?
    };
    tx.execute("INSERT INTO archived_anki_words (item_id, survivor_item_id, original_source_uid, original_dedup_key, archived_at) VALUES (?1, ?2, ?3, ?4, ?5)", params![archived, selected_item_id, original_uid, original_key, chrono::Utc::now().timestamp()])?;
    tx.execute("UPDATE items SET source_uid = ?1, dedup_key = ?2 WHERE id = ?3", params![archive_uid, archive_key, archived])?;
    tx.execute("INSERT OR IGNORE INTO item_sources (item_id, source_uid, lesson, category) SELECT ?1, source_uid, lesson, category FROM item_sources WHERE item_id = ?2", params![selected_item_id, archived])?;
    tx.execute("INSERT OR IGNORE INTO anki_source_content (item_id, source_uid, content) SELECT ?1, source_uid, content FROM anki_source_content WHERE item_id = ?2", params![selected_item_id, archived])?;
    tx.execute("DELETE FROM anki_source_content WHERE item_id = ?1", [archived])?;
    tx.execute("DELETE FROM item_sources WHERE item_id = ?1", [archived])?;
    tx.execute("DELETE FROM anki_source_choices WHERE item_id = ?1", [archived])?;
    tx.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (?1, ?2)", params![archived, archive_uid])?;
    tx.execute("INSERT INTO retired_sources (source_uid) VALUES (?1)", [&archive_uid])?;
    apply_source_content(&tx, selected_item_id, &chosen.content)?;
    tx.execute("INSERT INTO anki_source_choices (item_id, source_uid) VALUES (?1, ?2) ON CONFLICT(item_id) DO UPDATE SET source_uid = excluded.source_uid", params![selected_item_id, chosen.source_uid])?;
    refresh_pending_conflicts(&tx)?;
    tx.commit()?;
    Ok(())
}

fn refresh_pending_conflicts(conn: &Connection) -> Result<()> {
    let saved: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = 'ankiconnect_last_result'", [], |row| row.get(0)).optional()?;
    if let Some(mut result) = saved.and_then(|value| serde_json::from_str::<Value>(&value).ok()) {
        if let Some(summary) = result.get_mut("summary") {
            if let (Some(pending), Some(old_conflicts)) = (summary.get("pending").and_then(Value::as_i64), summary.get("conflicts_pending").and_then(Value::as_i64)) {
                let conflicts = pending_conflict_notes(conn)?;
                let old_collisions = summary.get("collisions_pending").and_then(Value::as_i64).unwrap_or(0);
                let collisions = list_collisions(conn)?.len() as i64;
                summary["pending"] = json!((pending - old_conflicts - old_collisions).max(0) + conflicts + collisions);
                summary["conflicts_pending"] = json!(conflicts);
                summary["collisions_pending"] = json!(collisions);
                summary["audio_conflicts"] = json!(pending_audio_conflicts(conn)?);
                conn.execute("UPDATE settings SET value = ?1 WHERE key = 'ankiconnect_last_result'", [result.to_string()])?;
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_snapshot(
    tx: &rusqlite::Transaction<'_>,
    selection: &Selection,
    snapshot: &Snapshot,
) -> Result<SyncSummary> {
    let mut summary = SyncSummary::default();
    let mut updated_items = BTreeSet::new();
    let mut new_items = BTreeSet::new();
    tx.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![CONFIG_KEY, serde_json::to_string(selection)?])?;
    save_membership(tx, &snapshot.membership)?;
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
    // All sources in this complete snapshot are active before comparing shared audio.
    for uid in &seen {
        tx.execute("DELETE FROM retired_sources WHERE source_uid = ?1 AND EXISTS (SELECT 1 FROM item_sources WHERE source_uid = ?1)", [uid])?;
    }
    let mut touched = BTreeSet::new();
    let mut keys = source_key_index(tx)?;
    for note in &snapshot.notes {
        let uid = format!("{prefix}{}", note.id);
        let existing: Option<i64> = tx
            .query_row(
                "SELECT item_id FROM item_sources WHERE source_uid = ?1",
                [&uid],
                |r| r.get(0),
            )
            .optional()?;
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
        let ProjectedWord { kanji, reading, meaning, meaning_plain, gloss, lesson, category, tags, is_pattern, irregular, dedup_key } = project(&values, map, &note.tags, snapshot.decks.get(&note.id).map(String::as_str).unwrap_or(""));
        if reading.is_empty() || meaning.is_empty() {
            summary.pending += 1;
            continue;
        }
        snapshot.decks.get(&note.id).context("Missing card deck")?;
        if matches!(snapshot.audio.get(&note.id), Some(AudioResult::Missing)) { summary.pending += 1; summary.audio_pending += 1; }
        let mut content = SourceContent { kanji: (!kanji.is_empty()).then_some(kanji), reading: reading.clone(), meaning: meaning.clone(), gloss: (!gloss.is_empty() && gloss != meaning).then_some(gloss), lesson: lesson.clone(), category: category.clone(), tags: tags.clone(), audio_file: None };
        let matching = if existing.is_none() {
            match tx.query_row("SELECT id FROM items WHERE dedup_key = ?1", [&dedup_key], |r| r.get::<_, i64>(0)).optional()? {
                Some(id) => Some(id),
                None => {
                    let matches: BTreeSet<_> = keys.get(&dedup_key).into_iter().flatten().map(|(id, _)| *id).collect();
                    if matches.len() > 1 { summary.pending += 1; continue; }
                    matches.into_iter().next()
                },
            }
        } else { None };
        let id = if let Some(id) = existing {
            id
        } else if let Some(id) = matching {
            seed_source_content(tx, id)?;
            tx.execute("INSERT OR IGNORE INTO item_sources (item_id, source_uid, lesson, category) VALUES (?1, ?2, ?3, ?4)", params![id, uid, lesson, category])?;
            summary.added += 1;
            id
        } else {
            let item = db::NewItem { source_uid: &uid, kanji: content.kanji.as_deref(), reading: &reading, meaning: &meaning, meaning_plain: &meaning_plain, kanji_gloss: content.gloss.as_deref(), audio_file: None, lesson: &lesson, category: &category, tags: &tags, is_pattern, irregular, dedup_key: &dedup_key };
            match db::insert_item(tx, &item)? {
                outcome @ (db::InsertOutcome::Inserted | db::InsertOutcome::Merged) => {
                    summary.added += 1;
                    let id: i64 = tx.query_row("SELECT item_id FROM item_sources WHERE source_uid = ?1", [&uid], |row| row.get(0))?;
                    if matches!(outcome, db::InsertOutcome::Inserted) { new_items.insert(id); }
                },
                db::InsertOutcome::Skipped => summary.pending += 1,
            }
            tx.query_row("SELECT item_id FROM item_sources WHERE source_uid = ?1", [&uid], |r| r.get(0))?
        };
        seed_source_content(tx, id)?;
        let previous_content: Option<String> = tx.query_row("SELECT content FROM anki_source_content WHERE item_id = ?1 AND source_uid = ?2", params![id, uid], |r| r.get(0)).optional()?;
        let previous_audio = previous_content.as_deref().map(serde_json::from_str::<SourceContent>).transpose()?.and_then(|old| old.audio_file);
        content.audio_file = match snapshot.audio.get(&note.id) {
            Some(AudioResult::Ready(filename, _)) => Some(filename.clone()),
            Some(AudioResult::Absent) => None,
            _ => previous_audio,
        };
        if let Some(previous_content) = previous_content {
            let old: SourceContent = serde_json::from_str(&previous_content)?;
            if let Some(entries) = keys.get_mut(&source_key(&old)) { entries.remove(&(id, uid.clone())); }
        }
        keys.entry(source_key(&content)).or_default().insert((id, uid.clone()));
        tx.execute("INSERT INTO anki_source_content (source_uid, item_id, content) VALUES (?1, ?2, ?3) ON CONFLICT(item_id, source_uid) DO UPDATE SET content = excluded.content", params![uid, id, serde_json::to_string(&content)?])?;
        tx.execute("UPDATE item_sources SET lesson = ?1, category = ?2 WHERE item_id = ?3 AND source_uid = ?4", params![lesson, category, id, uid])?;
        touched.insert(id);
    }
    for id in touched {
        let sources = sources_for_item(tx, id)?;
        let choice = chosen_source(tx, id)?;
        if let SourceDecision::Selected(source) = reconcile_sources(&sources, choice.as_deref()) {
            let key = format!("{}|{}", text::normalize_key(&source.content.reading), text::normalize_key(&source.content.meaning));
            let collision: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE dedup_key = ?1 AND id <> ?2)", params![key, id], |r| r.get(0))?;
            if !collision {
                if apply_source_content(tx, id, &source.content)? > 0 && !new_items.contains(&id) { updated_items.insert(id); }
            }
        }
    }
    summary.updated = updated_items.len() as i64;
    summary.conflicts_pending = pending_conflict_notes(tx)?;
    summary.collisions_pending = list_collisions(tx)?.len() as i64;
    summary.audio_conflicts = pending_audio_conflicts(tx)?;
    summary.pending += summary.conflicts_pending + summary.collisions_pending;
    Ok(summary)
}

#[cfg(test)]
fn synchronize(conn: &mut Connection, selection: &Selection, snapshot: &Snapshot) -> Result<SyncSummary> {
    let tx = conn.transaction()?;
    let summary = apply_snapshot(&tx, selection, snapshot)?;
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

pub(crate) fn apply_mapping_review(tx: &rusqlite::Transaction<'_>, selection: &Selection, snapshot: &Snapshot, inspection: &ImportInspection, mapping: &ImportMapping) -> Result<SyncSummary> {
    let current = inspect_snapshot(snapshot, &inspection.deck_name, Some(selection))?;
    if current.note_types.len() != inspection.note_types.len() || current.note_types.iter().any(|kind| !inspection.note_types.iter().any(|old| old.mid == kind.mid && old.name == kind.name && old.fields == kind.fields)) {
        bail!("Note types changed since inspection. Inspect again.");
    }
    let mut updated = selection.clone();
    for info in &current.note_types {
        let matches: Vec<_> = mapping.note_types.iter().filter(|m| m.mid == info.mid).collect();
        if matches.len() != 1 { bail!("A mapping is required for every note type"); }
        let map = &matches[0].mapping;
        let indexes = [map.reading, map.kanji, map.meaning, map.gloss, map.audio, map.uid, map.tags, map.lesson, map.category];
        if map.reading.is_none() || map.meaning.is_none() || indexes.into_iter().flatten().any(|i| i >= info.fields.len()) { bail!("Invalid field mapping"); }
        updated.types.retain(|kind| kind.mid != info.mid);
        updated.types.push(SavedType { mid: info.mid, name: info.name.clone(), fields: info.fields.clone(), mapping: map.clone() });
    }
    apply_snapshot(tx, &updated, snapshot)
}

#[cfg(test)]
fn review_mappings(conn: &mut Connection, selection: &Selection, snapshot: &Snapshot, inspection: &ImportInspection, mapping: &ImportMapping) -> Result<SyncSummary> {
    let tx = conn.transaction()?;
    let summary = apply_mapping_review(&tx, selection, snapshot, inspection, mapping)?;
    tx.commit()?;
    Ok(summary)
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
    let tx = conn.savepoint()?;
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
        let ProjectedWord { kanji, reading, meaning, meaning_plain, gloss, lesson, category, tags, is_pattern, irregular, dedup_key } = project(&values, map, &note.tags, snapshot.decks.get(&note.id).map(String::as_str).unwrap_or(""));
        if reading.is_empty() || meaning.is_empty() {
            invalid_notes += 1;
            continue;
        }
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
        snapshot.decks.get(&note.id).context("Missing card deck")?;
        let audio = match snapshot.audio.get(&note.id) {
            Some(AudioResult::Ready(filename, is_new)) => {
                if *is_new { summary.audio_extracted += 1; } else { summary.audio_reused += 1; }
                Some(filename.as_str())
            },
            Some(AudioResult::Missing) => { summary.audio_missing += 1; None },
            Some(AudioResult::Absent) => None,
            None => None,
        };
        let item = db::NewItem {
            source_uid: &source_uid,
            kanji: (!kanji.is_empty()).then_some(kanji.as_str()),
            reading: &reading,
            meaning: &meaning,
            meaning_plain: &meaning_plain,
            kanji_gloss: (!gloss.is_empty() && gloss != meaning).then_some(gloss.as_str()),
            audio_file: audio,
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
    if summary.audio_missing > 0 {
        summary.warnings.push(AUDIO_WARNING.into());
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
    fn mapped_note_agrees_across_import_sync_preview_and_confirmation() {
        let (url, server) = fake_anki(snapshot_responses());
        let mut snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        snapshot.notes.retain(|note| note.id == 201);
        let note = &mut snapshot.notes[0];
        note.fields.get_mut("Front").unwrap().value = "".into();
        note.fields.get_mut("Back").unwrap().value = "<i>Cat</i>".into();
        for (name, value, order) in [("Kanji", "<b>{{c1::neko::hint}}</b>", 2), ("Gloss", "feline", 3), ("Lesson", "L03", 4), ("Category", "Nouns", 5), ("ExtraTags", "animal new", 6)] {
            note.fields.insert(name.into(), Field { value: value.into(), order });
        }
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), kanji: Some(2), gloss: Some(3), lesson: Some(4), category: Some(5), tags: Some(6), ..Default::default() } }], ..Default::default() };
        let mut imported = database();
        let inspection = inspect(&imported, "Japanese", "Japanese", &snapshot).unwrap();
        import(&mut imported, "Japanese", "Japanese", &snapshot, &inspection, &mapping).unwrap();
        let row = |conn: &Connection| conn.query_row("SELECT reading, meaning, lesson, category, tags, dedup_key, kanji, kanji_gloss, meaning_plain, is_pattern, irregular FROM items WHERE id = 1", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, Option<String>>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, String>(8)?, r.get::<_, bool>(9)?, r.get::<_, bool>(10)?))).unwrap();
        let expected = row(&imported);
        assert_eq!(expected.0, "neko");
        assert_eq!(expected.1, "Cat");
        assert_eq!(expected.5, "neko|cat");
        let selection = load_selection(&imported).unwrap().unwrap();
        snapshot.notes[0].fields.get_mut("Back").unwrap().value = "different".into();
        synchronize(&mut imported, &selection, &snapshot).unwrap();
        assert_eq!(row(&imported).1, "different");
        snapshot.notes[0].fields.get_mut("Back").unwrap().value = "<i>Cat</i>".into();
        synchronize(&mut imported, &selection, &snapshot).unwrap();
        assert_eq!(row(&imported), expected);

        let mut linked = database();
        linked.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('old', 'neko', 'old', 'old', 'neko|old', 0)", []).unwrap();
        linked.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old')", []).unwrap();
        let inspection = inspect(&linked, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&linked, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!((&preview[0].reading, &preview[0].meaning), (&expected.0, &expected.1));
        let choices = [ReplacementChoice { note_id: 201, item_id: 1, source_uid: "old".into() }];
        replace_imported(&mut linked, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(row(&linked), expected);
    }

    #[test]
    fn mapping_review_recovers_pending_notes_without_replacing_progress() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 7)", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Extra"] = json!({"value":"", "order":2});
        changed[5][1]["fields"]["Extra"] = json!({"value":"", "order":2});
        let (url, server) = fake_anki(changed);
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let selection = load_selection(&conn).unwrap().unwrap();
        assert_eq!(synchronize(&mut conn, &selection, &snapshot).unwrap().pending, 2);
        let inspection = inspect_snapshot(&snapshot, "Japanese", Some(&selection)).unwrap();
        review_mappings(&mut conn, &selection, &snapshot, &inspection, &mapping).unwrap();
        let selection = load_selection(&conn).unwrap().unwrap();
        assert_eq!(synchronize(&mut conn, &selection, &snapshot).unwrap().pending, 0);
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
    }

    #[test]
    fn shared_source_conflict_requires_choice_and_remembers_it_across_changes() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        let mut shared = snapshot_responses();
        shared[3].as_array_mut().unwrap().push(json!(103));
        shared[4].as_array_mut().unwrap().push(json!({"cardId":103,"note":203,"deckName":"Japanese::Lesson 1"}));
        let mut second = shared[5][0].clone();
        second["noteId"] = json!(203);
        shared[5].as_array_mut().unwrap().push(second);
        let (url, server) = fake_anki(shared.clone());
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 0);
        server.join().unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 7)", []).unwrap();
        shared[5][2]["fields"]["Back"]["value"] = json!("feline");
        let (url, server) = fake_anki(shared.clone());
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 1);
        server.join().unwrap();
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "cat");
        let conflicts = list_conflicts(&conn).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].sources.len(), 2);
        resolve_conflict(&mut conn, &conflicts[0], "ankiconnect:Japanese:203").unwrap();
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "feline");
        shared[3].as_array_mut().unwrap().push(json!(104));
        shared[4].as_array_mut().unwrap().push(json!({"cardId":104,"note":204,"deckName":"Japanese::Lesson 1"}));
        let mut third = shared[5][0].clone();
        third["noteId"] = json!(204);
        shared[5].as_array_mut().unwrap().push(third);
        let (url, server) = fake_anki(shared.clone());
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 0);
        server.join().unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        shared[5][0]["fields"]["Back"]["value"] = json!("other change");
        let (url, server) = fake_anki(shared.clone());
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 0);
        server.join().unwrap();
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "feline");
        shared[5][2]["fields"]["Back"]["value"] = json!("chosen change");
        let (url, server) = fake_anki(shared);
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 0);
        server.join().unwrap();
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "chosen change");
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
    }

    #[test]
    fn retiring_chosen_source_requires_review_even_when_one_source_remains() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'file:original')", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Back"]["value"] = json!("feline");
        let (url, server) = fake_anki(changed.clone());
        sync_at(&mut conn, &url).unwrap();
        server.join().unwrap();
        let conflict = list_conflicts(&conn).unwrap().remove(0);
        resolve_conflict(&mut conn, &conflict, "ankiconnect:Japanese:201").unwrap();
        changed[3].as_array_mut().unwrap().remove(0);
        changed[4].as_array_mut().unwrap().remove(0);
        changed[5].as_array_mut().unwrap().remove(0);
        let (url, server) = fake_anki(changed);
        let summary = sync_at(&mut conn, &url).unwrap();
        server.join().unwrap();
        assert_eq!(summary.conflicts_pending, 1);
        assert_eq!(list_conflicts(&conn).unwrap()[0].sources.len(), 1);
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "feline");
    }
    #[test]
    fn new_type_waits_for_mapping_while_other_notes_update() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["modelName"] = json!("New Type");
        changed[5][0]["fields"]["Back"]["value"] = json!("feline");
        changed[5][1]["fields"]["Back"]["value"] = json!("canine");
        changed[6] = json!({"Basic":123, "New Type":456});
        let (url, server) = fake_anki(changed);
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let selection = load_selection(&conn).unwrap().unwrap();
        let result = synchronize(&mut conn, &selection, &snapshot).unwrap();
        assert_eq!((result.pending, result.updated), (1, 1));
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "cat");
        assert_eq!(db::item_by_id(&conn, 2).unwrap().meaning, "canine");
        let inspection = inspect_snapshot(&snapshot, "Japanese", Some(&selection)).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: mapping.note_types[0].mapping.clone() }, crate::models::NoteTypeMapping { mid: 456, mapping: mapping.note_types[0].mapping.clone() }], ..Default::default() };
        assert_eq!(review_mappings(&mut conn, &selection, &snapshot, &inspection, &mapping).unwrap().pending, 0);
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "feline");
    }

    #[test]
    fn changed_or_retired_conflict_sources_cannot_be_chosen_from_a_stale_preview() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'file:original')", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Back"]["value"] = json!("feline");
        let (url, server) = fake_anki(changed.clone());
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 1);
        server.join().unwrap();
        let preview = list_conflicts(&conn).unwrap().remove(0);
        changed[5][0]["fields"]["Back"]["value"] = json!("changed again");
        let (url, server) = fake_anki(changed);
        sync_at(&mut conn, &url).unwrap();
        server.join().unwrap();
        assert!(resolve_conflict(&mut conn, &preview, "ankiconnect:Japanese:201").is_err());
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "cat");
        let current = list_conflicts(&conn).unwrap().remove(0);
        resolve_conflict(&mut conn, &current, "ankiconnect:Japanese:201").unwrap();
        conn.execute("INSERT INTO retired_sources (source_uid) VALUES ('ankiconnect:Japanese:201')", []).unwrap();
        let available = list_conflicts(&conn).unwrap().remove(0);
        assert_eq!(available.sources.len(), 1);
        assert_eq!(available.sources[0].source_uid, "file:original");
        resolve_conflict(&mut conn, &available, "file:original").unwrap();
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "cat");
    }

    #[test]
    fn changed_source_colliding_with_another_word_reports_both_without_losing_progress() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 7), (2, 4)", []).unwrap();
        conn.execute("INSERT INTO review_log (item_id, shown_at, result, direction) VALUES (1, 1, 1, 'jp_to_es'), (2, 2, 0, 'jp_to_es')", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Front"]["value"] = json!("いぬ");
        changed[5][0]["fields"]["Back"]["value"] = json!("dog");
        let (url, server) = fake_anki(changed);
        let summary = sync_at(&mut conn, &url).unwrap();
        assert_eq!(summary.pending, 1);
        conn.execute("INSERT INTO settings (key, value) VALUES ('ankiconnect_last_result', ?1)", [json!({"summary": summary}).to_string()]).unwrap();
        server.join().unwrap();
        let collisions = list_collisions(&conn).unwrap();
        assert_eq!(collisions.len(), 1);
        assert_eq!((collisions[0].item_id, collisions[0].other_item_id), (1, 2));
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "cat");
        assert_eq!(db::item_by_id(&conn, 2).unwrap().meaning, "dog");
        assert_eq!(conn.query_row("SELECT SUM(reps) FROM srs_state", [], |r| r.get::<_, i64>(0)).unwrap(), 11);
        resolve_collision(&mut conn, &collisions[0], 1).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 1);
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "dog");
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
        assert_eq!(conn.query_row("SELECT survivor_item_id FROM archived_anki_words WHERE item_id = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM review_log WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM review_log WHERE item_id = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert!(list_collisions(&conn).unwrap().is_empty());
        let status: String = conn.query_row("SELECT value FROM settings WHERE key = 'ankiconnect_last_result'", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&status).unwrap()["summary"]["pending"], 0);
    }

    #[test]
    fn collision_can_keep_the_other_progress_and_reject_stale_decisions() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 7), (2, 4)", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Front"]["value"] = json!("いぬ");
        changed[5][0]["fields"]["Back"]["value"] = json!("dog");
        let (url, server) = fake_anki(changed.clone());
        sync_at(&mut conn, &url).unwrap();
        server.join().unwrap();
        let stale = list_collisions(&conn).unwrap().remove(0);
        conn.execute("UPDATE srs_state SET reps = 5 WHERE item_id = 2", []).unwrap();
        assert!(resolve_collision(&mut conn, &stale, 2).is_err());
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        let stale_sources = list_collisions(&conn).unwrap().remove(0);
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'file:new-source')", []).unwrap();
        assert!(resolve_collision(&mut conn, &stale_sources, 2).is_err());
        assert_eq!(db::count_items(&conn).unwrap(), 2);
        let current = list_collisions(&conn).unwrap().remove(0);
        resolve_collision(&mut conn, &current, 2).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 5);
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
        let (url, server) = fake_anki(changed);
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 0);
        server.join().unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 1);
        assert_eq!(db::item_by_id(&conn, 2).unwrap().meaning, "dog");
    }

    #[test]
    fn choosing_a_shared_source_that_matches_another_word_requests_progress_choice() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'file:original')", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Front"]["value"] = json!("いぬ");
        changed[5][0]["fields"]["Back"]["value"] = json!("dog");
        let (url, server) = fake_anki(changed);
        let summary = sync_at(&mut conn, &url).unwrap();
        server.join().unwrap();
        assert_eq!(summary.pending, 1);
        conn.execute("INSERT INTO settings (key, value) VALUES ('ankiconnect_last_result', ?1)", [json!({"summary": summary}).to_string()]).unwrap();
        let conflict = list_conflicts(&conn).unwrap().remove(0);
        resolve_conflict(&mut conn, &conflict, "ankiconnect:Japanese:201").unwrap();
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "cat");
        assert_eq!(list_collisions(&conn).unwrap().len(), 1);
        let status: String = conn.query_row("SELECT value FROM settings WHERE key = 'ankiconnect_last_result'", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&status).unwrap()["summary"]["pending"], 1);
        let collision = list_collisions(&conn).unwrap().remove(0);
        resolve_collision(&mut conn, &collision, 2).unwrap();
        assert_eq!(db::count_items(&conn).unwrap(), 1);
        let status: String = conn.query_row("SELECT value FROM settings WHERE key = 'ankiconnect_last_result'", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&status).unwrap()["summary"]["pending"], 0);
    }

    #[test]
    fn source_choice_survives_reopening_the_database() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.sqlite");
        let mut conn = Connection::open(&path).unwrap();
        db::migrate(&mut conn).unwrap();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'file:original')", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Back"]["value"] = json!("feline");
        let (url, server) = fake_anki(changed.clone());
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 1);
        server.join().unwrap();
        let conflict = list_conflicts(&conn).unwrap().remove(0);
        resolve_conflict(&mut conn, &conflict, "file:original").unwrap();
        drop(conn);
        let mut reopened = Connection::open(&path).unwrap();
        db::migrate(&mut reopened).unwrap();
        changed[5][0]["fields"]["Back"]["value"] = json!("changed after restart");
        let (url, server) = fake_anki(changed);
        assert_eq!(sync_at(&mut reopened, &url).unwrap().pending, 0);
        server.join().unwrap();
        assert_eq!(db::item_by_id(&reopened, 1).unwrap().meaning, "cat");
        assert!(list_conflicts(&reopened).unwrap().is_empty());
    }

    #[test]
    fn restoring_the_chosen_source_keeps_the_choice_after_retirement() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'file:original')", []).unwrap();
        let mut changed = snapshot_responses();
        changed[5][0]["fields"]["Back"]["value"] = json!("feline");
        let (url, server) = fake_anki(changed.clone());
        sync_at(&mut conn, &url).unwrap();
        server.join().unwrap();
        let conflict = list_conflicts(&conn).unwrap().remove(0);
        resolve_conflict(&mut conn, &conflict, "ankiconnect:Japanese:201").unwrap();
        conn.execute("INSERT INTO retired_sources (source_uid) VALUES ('ankiconnect:Japanese:201')", []).unwrap();
        assert_eq!(list_conflicts(&conn).unwrap().len(), 1);
        let (url, server) = fake_anki(changed);
        assert_eq!(sync_at(&mut conn, &url).unwrap().pending, 0);
        server.join().unwrap();
        assert!(list_conflicts(&conn).unwrap().is_empty());
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "feline");
    }

    #[test]
    fn pending_count_includes_each_conflicting_note_on_a_shared_word() {
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        let mut changed = snapshot_responses();
        for (card, note) in [(103, 203), (104, 204)] {
            changed[3].as_array_mut().unwrap().push(json!(card));
            changed[4].as_array_mut().unwrap().push(json!({"cardId":card,"note":note,"deckName":"Japanese::Lesson 1"}));
            let mut source = changed[5][0].clone();
            source["noteId"] = json!(note);
            source["tags"] = json!(["different"]);
            changed[5].as_array_mut().unwrap().push(source);
        }
        let (url, server) = fake_anki(changed);
        let summary = sync_at(&mut conn, &url).unwrap();
        server.join().unwrap();
        assert_eq!(summary.pending, 2);
        assert_eq!(list_conflicts(&conn).unwrap().len(), 1);
        conn.execute("INSERT INTO settings (key, value) VALUES ('ankiconnect_last_result', ?1)", [json!({"summary":{"pending":3,"conflicts_pending":2}}).to_string()]).unwrap();
        let conflict = list_conflicts(&conn).unwrap().remove(0);
        resolve_conflict(&mut conn, &conflict, "ankiconnect:Japanese:201").unwrap();
        assert_eq!(pending_conflict_notes(&conn).unwrap(), 0);
        let status: String = conn.query_row("SELECT value FROM settings WHERE key = 'ankiconnect_last_result'", [], |r| r.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&status).unwrap()["summary"]["pending"], 1);
    }

    #[test]
    fn replacement_candidates_show_all_imported_sources_and_progress() {
        let conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('legacy-a', 'neko', 'cat', 'cat', 'neko|cat', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'legacy-a'), (1, 'legacy-b'), (1, 'ankiconnect:Japanese:201')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps, lapses, interval_minutes, ease, due_at) VALUES (1, 7, 2, 1440, 2.3, 123)", []).unwrap();
        let candidates = CandidateIndex::load(&conn).unwrap().find("neko|cat", "neko", "", "");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].sources, vec!["legacy-a", "legacy-b"]);
        assert_eq!(candidates[0].reps, 7);
        assert_eq!(candidates[0].lapses, 2);
        assert_eq!(candidates[0].interval_minutes, 1440);
    }

    #[test]
    fn replacement_preview_is_read_only_and_exposes_ambiguous_sources() {
        let conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('old-1', 'ねこ', 'cat', 'cat', 'ねこ|cat', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old-1'), (1, 'old-2')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 4)", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].note_id, 201);
        assert_eq!(preview[0].candidates[0].sources, vec!["old-1", "old-2"]);
        assert_eq!(preview[0].candidates[0].reps, 4);
        assert!(load_selection(&conn).unwrap().is_none());
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
    }

    #[test]
    fn confirmed_replacement_resets_only_unshared_progress() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('old-1', 'ねこ', 'cat', 'cat', 'ねこ|cat', 0), ('old-2', 'いぬ', 'dog', 'dog', 'いぬ|dog', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old-1'), (2, 'old-2'), (2, 'other')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 4), (2, 8)", []).unwrap();
        conn.execute("INSERT INTO review_log (item_id, shown_at, result, direction) VALUES (1, 1, 1, 'jp_to_es')", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        let choices = vec![ReplacementChoice { note_id: 201, item_id: 1, source_uid: "old-1".into() }, ReplacementChoice { note_id: 202, item_id: 2, source_uid: "old-2".into() }];
        replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM review_log WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        conn.execute("UPDATE review_log SET answered_at = 1 WHERE item_id = 1", []).unwrap();
        conn.execute("INSERT INTO review_log (item_id, shown_at, answered_at, result, direction) VALUES (1, ?1, ?1, 1, 'jp_to_es')", [chrono::Utc::now().timestamp()]).unwrap();
        assert_eq!(db::new_today_count(&conn).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 8);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM item_sources WHERE source_uid LIKE 'ankiconnect:%'", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn linking_and_sync_preserve_chosen_source_history_and_lesson_maturity() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, lesson, created_at) VALUES ('old-1', 'ねこ', 'cat', 'cat', 'ねこ|cat', 'L1', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old-1'), (1, 'other')", []).unwrap();
        conn.execute("INSERT INTO anki_source_choices (item_id, source_uid) VALUES (1, 'other')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps, interval_minutes, max_interval_minutes) VALUES (1, 8, 30240, 30240)", []).unwrap();
        conn.execute("INSERT INTO review_log (item_id, shown_at, result, direction) VALUES (1, 1, 1, 'jp_to_es')", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        let choices = vec![ReplacementChoice { note_id: 201, item_id: 1, source_uid: "old-1".into() }];
        replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        let selection = load_selection(&conn).unwrap().unwrap();
        assert_eq!(synchronize(&mut conn, &selection, &snapshot).unwrap().conflicts_pending, 0);
        assert_eq!(chosen_source(&conn, 1).unwrap().as_deref(), Some("other"));
        assert_eq!(db::item_by_id(&conn, 1).unwrap().meaning, "cat");
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 8);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM review_log WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        let stats = db::stats(&conn, false, 30, 80, 10).unwrap();
        let lesson = stats.lessons.iter().find(|lesson| lesson.lesson == "L1").unwrap();
        assert_eq!((lesson.total, lesson.mature_count, lesson.dominance_percent, lesson.is_dominated), (1, 1, 100.0, true));
    }
    #[test]
    fn replacement_keeps_progress_when_the_note_is_already_connected() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('old-1', 'ねこ', 'cat', 'cat', 'ねこ|cat', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old-1'), (1, 'ankiconnect:Japanese:201')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 9)", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        let choices = vec![ReplacementChoice { note_id: 201, item_id: 1, source_uid: "old-1".into() }];
        replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 9);
    }

    #[test]
    fn stale_replacement_preview_rolls_back_without_changing_progress() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('old-1', 'ねこ', 'cat', 'cat', 'ねこ|cat', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old-1')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 4)", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        conn.execute("UPDATE srs_state SET reps = 5 WHERE item_id = 1", []).unwrap();
        let choices = vec![ReplacementChoice { note_id: 201, item_id: 1, source_uid: "old-1".into() }];
        assert!(replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).is_err());
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 5);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM retired_sources", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert!(load_selection(&conn).unwrap().is_none());
    }

    #[test]
    fn replacement_can_link_an_import_with_changed_meaning() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('old-1', 'ねこ', 'old meaning', 'old meaning', 'ねこ|old meaning', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old-1')", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!(preview[0].candidates[0].meaning, "old meaning");
        let choices = vec![ReplacementChoice { note_id: 201, item_id: 1, source_uid: "old-1".into() }];
        replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(conn.query_row("SELECT meaning FROM items WHERE id = 1", [], |r| r.get::<_, String>(0)).unwrap(), "cat");
    }

    #[test]
    fn replacement_identifies_exported_note_even_when_its_text_changed() {
        let conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('JapaneseLesson 1::201', 'old reading', 'old meaning', 'old meaning', 'old reading|old meaning', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'JapaneseLesson 1::201')", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].candidates[0].reading, "old reading");
    }

    #[test]
    fn preview_includes_missing_exported_words_and_allows_keeping_them() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('JapaneseLesson 1::999', 'old', 'removed', 'removed', 'old|removed', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'JapaneseLesson 1::999')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 5)", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!(preview.len(), 1);
        assert!(preview[0].missing);
        let choices = vec![ReplacementChoice { note_id: -1, item_id: 1, source_uid: String::new() }];
        replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 5);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM retired_sources", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn unidentifiable_imported_source_requires_explicit_selection() {
        let conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('custom-guid', 'old', 'removed', 'removed', 'old|removed', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'custom-guid')", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!(preview.len(), 1);
        assert!(preview[0].missing && preview[0].uncertain);
        assert_eq!(preview[0].candidates[0].sources, vec!["custom-guid"]);
    }

    #[test]
    fn retiring_missing_exported_words_preserves_shared_progress() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('JapaneseLesson 1::998', 'old-a', 'removed', 'removed', 'old-a|removed', 0), ('JapaneseLesson 1::999', 'old-b', 'removed', 'removed', 'old-b|removed', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'JapaneseLesson 1::998'), (2, 'JapaneseLesson 1::999'), (2, 'another deck')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 4), (2, 5)", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!(preview.len(), 2);
        let choices: Vec<_> = preview.iter().map(|entry| ReplacementChoice { note_id: entry.note_id, item_id: entry.candidates[0].item_id, source_uid: entry.candidates[0].sources[0].clone() }).collect();
        replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 2", [], |r| r.get::<_, i64>(0)).unwrap(), 5);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM retired_sources", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn invalid_second_selection_rolls_back_the_first_replacement() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('old-1', 'ねこ', 'cat', 'cat', 'ねこ|cat', 0), ('old-2', 'いぬ', 'dog', 'dog', 'いぬ|dog', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'old-1'), (2, 'old-2')", []).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (1, 4), (2, 8)", []).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        let choices = vec![ReplacementChoice { note_id: 201, item_id: 1, source_uid: "old-1".into() }, ReplacementChoice { note_id: 202, item_id: 2, source_uid: "invalid".into() }];
        assert!(replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).is_err());
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = 1", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM retired_sources", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM item_sources WHERE source_uid LIKE 'ankiconnect:%'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn replaces_a_real_anki_export_after_preview() {
        let mut conn = database();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/apkg/basic.apkg");
        let file_inspection = import::inspect_file(&path).unwrap();
        let file_mapping = ImportMapping { note_types: file_inspection.note_types.into_iter().map(|kind| crate::models::NoteTypeMapping { mid: kind.mid, mapping: kind.suggested }).collect(), ..Default::default() };
        let media = tempfile::tempdir().unwrap();
        import::import_file(&path, &mut conn, media.path(), &mut |_, _, _| {}, Some(&file_mapping)).unwrap();
        let item_id: i64 = conn.query_row("SELECT id FROM items", [], |r| r.get(0)).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, reps) VALUES (?1, 6)", [item_id]).unwrap();
        let (url, server) = fake_anki(snapshot_responses());
        let snapshot = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].candidates[0].reps, 6);
        // Closing the preview performs no write.
        assert_eq!(conn.query_row("SELECT reps FROM srs_state WHERE item_id = ?1", [item_id], |r| r.get::<_, i64>(0)).unwrap(), 6);
        let choices = vec![ReplacementChoice { note_id: 201, item_id, source_uid: preview[0].candidates[0].sources[0].clone() }];
        replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM srs_state WHERE item_id = ?1", [item_id], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM item_sources WHERE item_id = ?1 AND source_uid = 'ankiconnect:Japanese:201'", [item_id], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn scheduled_refresh_respects_settings_selection_and_connection_failures() {
        use std::cell::Cell;
        use std::sync::Mutex;
        let mut conn = database();
        let (url, server) = fake_anki([snapshot_responses(), snapshot_responses()].concat());
        let inspection = inspect_at(&conn, &url, "Japanese", "Japanese").unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), ..Default::default() } }], ..Default::default() };
        import_at(&mut conn, &url, "Japanese", "Japanese", &inspection, &mapping).unwrap();
        server.join().unwrap();
        let mut settings = db::load_settings(&conn).unwrap();
        settings.ankiconnect_enabled = true;
        db::save_settings(&conn, &settings).unwrap();
        conn.execute("INSERT INTO settings (key, value) VALUES ('ankiconnect_last_result', ?1)",
            [json!({"time":"2020-01-01T00:00:00Z", "summary":{"pending":0}}).to_string()]).unwrap();
        assert!(crate::anki_operations::last_result(&conn).unwrap().is_none());
        let database = Mutex::new(conn);
        let operations = crate::anki_operations::Operations::default();
        let clock = Cell::new(std::time::Duration::ZERO);
        let (url, server) = fake_anki([vec![json!(6), json!("Japanese")], snapshot_responses(), vec![json!(6), json!("Japanese")]].concat());
        crate::anki_schedule_step(|| clock.get(), || { operations.synchronize(&database, None, |selection| fetch_selection_at(selection, &url)).unwrap(); }, |delay| clock.set(clock.get() + delay));
        server.join().unwrap();
        let successful = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(successful["last_success"], successful["time"]);
        assert_eq!(clock.get().as_secs(), 900);
        {
            let conn = database.lock().unwrap();
            settings.ankiconnect_enabled = false;
            db::save_settings(&conn, &settings).unwrap();
        }
        crate::anki_schedule_step(|| clock.get(), || { assert!(operations.synchronize(&database, None, |_| panic!("disabled sync contacted Anki")).is_err()); }, |delay| clock.set(clock.get() + delay));
        {
            let conn = database.lock().unwrap();
            settings.ankiconnect_enabled = true;
            db::save_settings(&conn, &settings).unwrap();
        }
        let (url, server) = fake_anki(vec![json!(6), json!("Other")]);
        crate::anki_schedule_step(|| clock.get(), || { assert!(operations.synchronize(&database, None, |selection| fetch_selection_at(selection, &url)).is_err()); }, |delay| clock.set(clock.get() + delay));
        server.join().unwrap();
        let wrong_profile = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(wrong_profile["last_success"], successful["time"]);
        assert!(wrong_profile["error"].as_str().unwrap().contains("profile"));
        crate::anki_schedule_step(|| clock.get(), || { assert!(operations.synchronize(&database, None, |selection| fetch_selection_at(selection, &url)).is_err()); }, |delay| clock.set(clock.get() + delay));
        let offline = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(offline["last_success"], successful["time"]);
        assert!(offline["error"].as_str().unwrap().contains("Cannot reach AnkiConnect"));
        assert_eq!(clock.get().as_secs(), 3600);
        assert_eq!(db::count_items(&database.lock().unwrap()).unwrap(), 2);
        let (recovery_url, recovery_server) = fake_anki([vec![json!(6), json!("Japanese")], snapshot_responses(), vec![json!(6), json!("Japanese")]].concat());
        operations.synchronize(&database, None, |selection| fetch_selection_at(selection, &recovery_url)).unwrap();
        recovery_server.join().unwrap();
        let recovered = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(recovered["last_success"], recovered["time"]);
        assert!(recovered.get("error").is_none());
        operations.synchronize(&database, Some(vec![]), |selection| fetch_selection_at(selection, &url)).unwrap();
        let changed_selection = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert!(changed_selection.get("last_success").is_none());
        assert_eq!(db::count_items(&database.lock().unwrap()).unwrap(), 0);
        let (url, server) = fake_anki(vec![json!(6), json!("Japanese"), json!(6), json!("Japanese")]);
        crate::anki_schedule_step(|| clock.get(), || { operations.synchronize(&database, None, |selection| fetch_selection_at(selection, &url)).unwrap(); }, |delay| clock.set(clock.get() + delay));
        server.join().unwrap();
        assert_eq!(db::count_items(&database.lock().unwrap()).unwrap(), 0);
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
    fn synchronized_audio_is_available_for_offline_practice() {
        let mut conn = database();
        let media = tempfile::tempdir().unwrap();
        let mut responses = snapshot_responses();
        for note in responses[5].as_array_mut().unwrap() {
            note["fields"]["Audio"] = json!({"value":"[sound:cat.mp3]","order":2});
        }
        let (url, server) = fake_anki([responses.clone(), responses, vec![json!("YXVkaW8="), json!(6), json!("Japanese")]].concat());
        let client = Client::new(&url).unwrap();
        let initial = client.snapshot("Japanese", "Japanese").unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &initial).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping {
            mid: 123, mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        import(&mut conn, "Japanese", "Japanese", &initial, &inspection, &mapping).unwrap();
        let selection = load_selection(&conn).unwrap().unwrap();
        let mut snapshot = client.snapshot("Japanese", "Japanese").unwrap();
        client.load_audio(&mut snapshot, &selection, media.path()).unwrap();
        let result = synchronize(&mut conn, &selection, &snapshot).unwrap();
        assert_eq!(result.pending, 0);
        server.join().unwrap(); // Anki is no longer running.
        let item = db::next_item(&conn, 0, false, 10, 0).unwrap().unwrap();
        assert!(item.has_audio);
        let filename: String = conn.query_row("SELECT audio_file FROM items WHERE id = ?1", [item.id], |row| row.get(0)).unwrap();
        assert_eq!(std::fs::read(media.path().join(filename)).unwrap(), b"audio");
    }

    #[test]
    fn media_failure_preserves_audio_adds_words_and_recovers_on_retry() {
        let mut conn = database();
        let media = tempfile::tempdir().unwrap();
        let mut initial = snapshot_responses();
        for note in initial[5].as_array_mut().unwrap() {
            note["fields"]["Audio"] = json!({"value":"[sound:old.mp3]","order":2});
        }
        let mut changed = initial.clone();
        changed[3].as_array_mut().unwrap().push(json!(103));
        changed[4].as_array_mut().unwrap().push(json!({"cardId":103,"note":203,"deckName":"Japanese"}));
        for note in changed[5].as_array_mut().unwrap() {
            note["fields"]["Audio"]["value"] = json!("[sound:new.mp3]");
        }
        changed[5].as_array_mut().unwrap().push(json!({"noteId":203,"modelName":"Basic","tags":[],"fields":{
            "Front":{"value":"horse","order":0},"Back":{"value":"equine","order":1},"Audio":{"value":"[sound:new.mp3]","order":2}
        }}));
        let (url, server) = fake_anki([initial, vec![json!("b2xk"),json!(6),json!("Japanese")], changed.clone(), vec![json!(false),json!(6),json!("Japanese")], changed, vec![json!("bmV3"),json!(6),json!("Japanese")]].concat());
        let client = Client::new(&url).unwrap();
        let mut first = client.snapshot("Japanese", "Japanese").unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &first).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123,
            mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        let selection = selection_for_audio("Japanese", "Japanese", &inspection, &mapping);
        client.load_audio(&mut first, &selection, media.path()).unwrap();
        let imported = import(&mut conn, "Japanese", "Japanese", &first, &inspection, &mapping).unwrap();
        assert_eq!(imported.audio_extracted + imported.audio_reused, 2);
        let old_file: String = conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get(0)).unwrap();
        let mut failed = client.snapshot("Japanese", "Japanese").unwrap();
        client.load_audio(&mut failed, &selection, media.path()).unwrap();
        let result = synchronize(&mut conn, &selection, &failed).unwrap();
        assert_eq!((result.added, result.pending), (1, 3));
        assert_eq!(conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get::<_, String>(0)).unwrap(), old_file);
        assert!(!db::all_items(&conn).unwrap().iter().find(|item| item.reading == "horse").unwrap().has_audio);
        let mut retry = client.snapshot("Japanese", "Japanese").unwrap();
        client.load_audio(&mut retry, &selection, media.path()).unwrap();
        let recovered = synchronize(&mut conn, &selection, &retry).unwrap();
        assert_eq!(recovered.pending, 0);
        server.join().unwrap();
        assert!(db::all_items(&conn).unwrap().iter().all(|item| item.has_audio));
        let filename: String = conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(std::fs::read(media.path().join(filename)).unwrap(), b"new");
    }

    #[test]
    fn coordinator_records_audio_failure_and_clears_it_after_recovery() {
        use std::sync::Mutex;
        let mut conn = database();
        let media = tempfile::tempdir().unwrap();
        let mut responses = snapshot_responses();
        for note in responses[5].as_array_mut().unwrap() {
            note["fields"]["Audio"] = json!({"value":"[sound:voice.mp3]","order":2});
        }
        let (url, server) = fake_anki(responses.clone());
        let initial = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &initial).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123,
            mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        import(&mut conn, "Japanese", "Japanese", &initial, &inspection, &mapping).unwrap();
        let mut settings = db::load_settings(&conn).unwrap();
        settings.ankiconnect_enabled = true;
        db::save_settings(&conn, &settings).unwrap();
        let database = Mutex::new(conn);
        let operations = crate::anki_operations::Operations::default();
        let sync_responses = |result: Value| [vec![json!(6),json!("Japanese")], responses.clone(), vec![json!(6),json!("Japanese"), result, json!(6),json!("Japanese")]].concat();
        let (url, server) = fake_anki([
            sync_responses(json!(false)),
            sync_responses(json!("YXVkaW8=")),
            sync_responses(json!("YXVkaW8=")),
        ].concat());
        let failed = operations.synchronize(&database, None, |selection| fetch_selection_with_audio_at(selection, media.path(), &url)).unwrap();
        assert_eq!((failed.pending, failed.audio_pending), (2, 2));
        let status = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(status["summary"]["audio_pending"], 2);

        let (wrong_profile_url, wrong_profile_server) = fake_anki(vec![json!(6), json!("Other")]);
        let mapping_error = operations.review_mappings(&database, &inspection, &mapping, |selection| {
            fetch_selection_at(selection, &wrong_profile_url)
        });
        assert!(mapping_error.is_err());
        wrong_profile_server.join().unwrap();
        let failed_review = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(failed_review["last_success"], status["last_success"]);
        assert_eq!(failed_review["summary"]["audio_pending"], 2);
        assert!(failed_review["error"].as_str().unwrap().contains("profile"));
        {
            let conn = database.lock().unwrap();
            conn.execute_batch(
                "CREATE TEMP TRIGGER fail_sync_status BEFORE UPDATE ON settings
                 WHEN NEW.key = 'ankiconnect_last_result'
                 BEGIN SELECT RAISE(FAIL, 'could not store sync outcome'); END;",
            ).unwrap();
        }
        let persistence_failure = operations.synchronize(&database, None, |selection| {
            fetch_selection_with_audio_at(selection, media.path(), &url)
        });
        assert_eq!(persistence_failure.unwrap_err(), "could not store sync outcome");
        {
            let conn = database.lock().unwrap();
            assert_eq!(crate::anki_operations::last_result(&conn).unwrap(), Some(failed_review));
            assert!(db::all_items(&conn).unwrap().iter().all(|item| !item.has_audio));
            conn.execute_batch("DROP TRIGGER fail_sync_status;").unwrap();
        }
        let recovered = operations.synchronize(&database, None, |selection| fetch_selection_with_audio_at(selection, media.path(), &url)).unwrap();
        assert_eq!((recovered.pending, recovered.audio_pending), (0, 0));
        let requests = server.join().unwrap();
        assert!(requests.iter().all(|request| ["version", "getActiveProfile", "deckNames", "findCards", "cardsInfo", "notesInfo", "modelNamesAndIds", "retrieveMediaFile"].contains(&request["action"].as_str().unwrap())));
        let status = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(status["summary"]["audio_pending"], 0);
        assert!(db::all_items(&database.lock().unwrap()).unwrap().iter().all(|item| item.has_audio));
    }

    #[test]
    fn initial_import_reports_missing_audio_without_losing_words() {
        let conn = database();
        let media = tempfile::tempdir().unwrap();
        let mut responses = snapshot_responses();
        for note in responses[5].as_array_mut().unwrap() {
            note["fields"]["Audio"] = json!({"value":"[sound:broken.mp3]","order":2});
        }
        let (url, server) = fake_anki([responses, vec![json!("invalid base64"),json!(6),json!("Japanese")]].concat());
        let client = Client::new(&url).unwrap();
        let mut snapshot = client.snapshot("Japanese", "Japanese").unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123,
            mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        let selection = selection_for_audio("Japanese", "Japanese", &inspection, &mapping);
        client.load_audio(&mut snapshot, &selection, media.path()).unwrap();
        let mut settings = db::load_settings(&conn).unwrap();
        settings.ankiconnect_enabled = true;
        db::save_settings(&conn, &settings).unwrap();
        let database = std::sync::Mutex::new(conn);
        let operations = crate::anki_operations::Operations::default();
        let summary = operations.import(&database, || Ok(snapshot), |conn, snapshot| {
            import(conn, "Japanese", "Japanese", snapshot, &inspection, &mapping)
        }).unwrap();
        assert_eq!((summary.items_inserted, summary.audio_missing), (2, 2));
        assert!(summary.warnings.iter().any(|warning| warning == AUDIO_WARNING));
        let conn = database.lock().unwrap();
        let status = crate::anki_operations::last_result(&conn).unwrap().unwrap();
        assert_eq!(status["summary"]["audio_pending"], 2);
        server.join().unwrap();
        assert!(db::next_item(&conn, 0, false, 10, 0).unwrap().is_some());
        drop(conn);

        // Re-importing a selected deck can only report on that import, not all
        // earlier missing audio in the connected selection.
        let mut responses = snapshot_responses();
        responses[3] = json!([103]);
        responses[4] = json!([{ "cardId":103, "note":203, "deckName":"Japanese" }]);
        responses[5] = json!([{ "noteId":203, "modelName":"Basic", "tags":[], "fields": {
            "Front":{"value":"とり","order":0}, "Back":{"value":"bird","order":1}, "Audio":{"value":"[sound:missing.mp3]","order":2}
        }}]);
        let (url, server) = fake_anki(responses);
        let mut reimport = Client::new(&url).unwrap().snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        reimport.audio.insert(203, AudioResult::Missing);
        let inspection = inspect(&database.lock().unwrap(), "Japanese", "Japanese", &reimport).unwrap();
        operations.import(&database, || Ok(reimport), |conn, snapshot| {
            import(conn, "Japanese", "Japanese", snapshot, &inspection, &mapping)
        }).unwrap();
        let status = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(status["summary"]["audio_pending"], 1);
        assert_eq!(status["unverified_audio_pending"], true);

        // Adding a clean deck must not hide missing audio in the first deck.
        let mut responses = snapshot_responses();
        responses[2] = json!(["Japanese", "Other"]);
        responses[3] = json!([104]);
        responses[4] = json!([{ "cardId":104, "note":204, "deckName":"Other" }]);
        responses[5] = json!([{ "noteId":204, "modelName":"Basic", "tags":[], "fields": {
            "Front":{"value":"さかな","order":0}, "Back":{"value":"fish","order":1}, "Audio":{"value":"","order":2}
        }}]);
        let (url, server) = fake_anki(responses);
        let second = Client::new(&url).unwrap().snapshot("Japanese", "Other").unwrap();
        server.join().unwrap();
        let inspection = inspect(&database.lock().unwrap(), "Japanese", "Other", &second).unwrap();
        let added = operations.import(&database, || Ok(second), |conn, snapshot| {
            import(conn, "Japanese", "Other", snapshot, &inspection, &mapping)
        }).unwrap();
        assert_eq!(added.audio_missing, 0);
        let status = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(status["summary"]["audio_pending"], 0);
        assert_eq!(status["unverified_audio_pending"], true);
        assert!(status.get("last_success").is_none());
        operations.synchronize(&database, Some(vec!["Japanese".into()]), |_| {
            anyhow::bail!("Cannot reach AnkiConnect")
        }).unwrap();
        let offline = crate::anki_operations::last_result(&database.lock().unwrap()).unwrap().unwrap();
        assert_eq!(offline["unverified_audio_pending"], true);
    }

    #[test]
    fn removing_mapped_audio_updates_an_unshared_word() {
        let mut conn = database();
        let media = tempfile::tempdir().unwrap();
        let mut responses = snapshot_responses();
        for note in responses[5].as_array_mut().unwrap() {
            note["fields"]["Audio"] = json!({"value":"","order":2});
        }
        let (url, server) = fake_anki(responses);
        let client = Client::new(&url).unwrap();
        let mut snapshot = client.snapshot("Japanese", "Japanese").unwrap();
        server.join().unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123,
            mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        import(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping).unwrap();
        conn.execute("UPDATE items SET audio_file = 'old.mp3' WHERE id = 1", []).unwrap();
        let selection = load_selection(&conn).unwrap().unwrap();
        client.load_audio(&mut snapshot, &selection, media.path()).unwrap();
        let result = synchronize(&mut conn, &selection, &snapshot).unwrap();
        assert_eq!((result.updated, result.pending), (1, 0));
        assert!(!db::item_by_id(&conn, 1).unwrap().has_audio);
    }

    #[test]
    fn shared_audio_conflicts_are_reported_and_matching_sources_can_recover() {
        let mut conn = database();
        let media = tempfile::tempdir().unwrap();
        let mut initial = snapshot_responses();
        initial[4][0]["deckName"] = json!("Japanese");
        initial[5][1]["fields"]["Front"]["value"] = initial[5][0]["fields"]["Front"]["value"].clone();
        initial[5][1]["fields"]["Back"]["value"] = initial[5][0]["fields"]["Back"]["value"].clone();
        initial[5][1]["tags"] = initial[5][0]["tags"].clone();
        for note in initial[5].as_array_mut().unwrap() {
            note["fields"]["Audio"] = json!({"value":"[sound:a.mp3]","order":2});
        }
        let mut conflicting = initial.clone();
        conflicting[5][0]["fields"]["Audio"]["value"] = json!("[sound:b.mp3]");
        let mut matching = conflicting.clone();
        matching[5][1]["fields"]["Audio"]["value"] = json!("[sound:b.mp3]");
        let mut removed = matching.clone();
        for note in removed[5].as_array_mut().unwrap() { note["fields"]["Audio"]["value"] = json!(""); }
        let (url, server) = fake_anki([
            initial, vec![json!("YQ=="),json!(6),json!("Japanese")],
            conflicting, vec![json!("Yg=="),json!("YQ=="),json!(6),json!("Japanese")],
            matching, vec![json!("Yg=="),json!(6),json!("Japanese")], removed,
        ].concat());
        let client = Client::new(&url).unwrap();
        let mut first = client.snapshot("Japanese", "Japanese").unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &first).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123,
            mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        let selection = selection_for_audio("Japanese", "Japanese", &inspection, &mapping);
        client.load_audio(&mut first, &selection, media.path()).unwrap();
        import(&mut conn, "Japanese", "Japanese", &first, &inspection, &mapping).unwrap();
        synchronize(&mut conn, &selection, &first).unwrap();
        let original: String = conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get(0)).unwrap();
        conn.execute("INSERT INTO retired_sources (source_uid) VALUES ('ankiconnect:Japanese:202')", []).unwrap();
        let mut conflict = client.snapshot("Japanese", "Japanese").unwrap();
        client.load_audio(&mut conflict, &selection, media.path()).unwrap();
        assert_eq!(synchronize(&mut conn, &selection, &conflict).unwrap().pending, 1);
        assert_eq!(conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get::<_, String>(0)).unwrap(), original);
        let conflict_preview = list_conflicts(&conn).unwrap();
        assert_eq!(conflict_preview.len(), 1);
        resolve_conflict(&mut conn, &conflict_preview[0], "ankiconnect:Japanese:201").unwrap();
        let immediately_chosen: String = conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(std::fs::read(media.path().join(immediately_chosen)).unwrap(), b"b");
        db::cleanup_media(&conn, media.path()).unwrap();
        assert!(media.path().join(&original).exists(), "the alternative source audio must survive cleanup");
        assert_eq!(synchronize(&mut conn, &selection, &conflict).unwrap().pending, 0);
        let chosen: String = conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(std::fs::read(media.path().join(chosen)).unwrap(), b"b");
        conn.execute("DELETE FROM anki_source_choices WHERE item_id = 1", []).unwrap();
        let mut agreement = client.snapshot("Japanese", "Japanese").unwrap();
        client.load_audio(&mut agreement, &selection, media.path()).unwrap();
        assert_eq!(synchronize(&mut conn, &selection, &agreement).unwrap().pending, 0);
        let updated: String = conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(std::fs::read(media.path().join(updated)).unwrap(), b"b");
        let mut no_audio = client.snapshot("Japanese", "Japanese").unwrap();
        client.load_audio(&mut no_audio, &selection, media.path()).unwrap();
        assert_eq!(synchronize(&mut conn, &selection, &no_audio).unwrap().pending, 0);
        assert!(!db::item_by_id(&conn, 1).unwrap().has_audio);
        server.join().unwrap();
    }

    #[test]
    fn replacing_an_import_reports_conflicting_audio_from_another_source() {
        let mut conn = database();
        let media = tempfile::tempdir().unwrap();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, audio_file, created_at) VALUES ('legacy', 'ねこ', 'cat', 'cat', 'ねこ|cat', 'old.mp3', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'legacy'), (1, 'other')", []).unwrap();
        let mut responses = snapshot_responses();
        for note in responses[5].as_array_mut().unwrap() {
            note["fields"]["Audio"] = json!({"value":"[sound:new.mp3]","order":2});
        }
        let (url, server) = fake_anki([responses, vec![json!("bmV3"),json!(6),json!("Japanese")]].concat());
        let client = Client::new(&url).unwrap();
        let mut snapshot = client.snapshot("Japanese", "Japanese").unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &snapshot).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123,
            mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        let selection = selection_for_audio("Japanese", "Japanese", &inspection, &mapping);
        client.load_audio(&mut snapshot, &selection, media.path()).unwrap();
        let preview = preview_replacement(&conn, "Japanese", "Japanese", &snapshot, &mapping).unwrap();
        let choices = vec![ReplacementChoice { note_id: 201, item_id: 1, source_uid: "legacy".into() }];
        let summary = replace_imported(&mut conn, "Japanese", "Japanese", &snapshot, &inspection, &mapping, &preview, &choices).unwrap();
        assert_eq!(summary.audio_conflicts, 1);
        assert_eq!(list_conflicts(&conn).unwrap().len(), 1);
        assert_eq!(conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get::<_, String>(0)).unwrap(), "old.mp3");
        server.join().unwrap();
    }

    #[test]
    fn resolving_an_existing_conflict_preserves_audio_before_first_sync_after_upgrade() {
        let mut conn = database();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, audio_file, created_at) VALUES ('legacy', 'neko', 'cat', 'cat', 'neko|cat', 'old.mp3', 0)", []).unwrap();
        conn.execute("INSERT INTO item_sources (item_id, source_uid) VALUES (1, 'legacy'), (1, 'ankiconnect:Japanese:201')", []).unwrap();
        for (uid, meaning) in [("legacy", "cat"), ("ankiconnect:Japanese:201", "feline")] {
            let old_content = json!({"kanji":null,"reading":"neko","meaning":meaning,"gloss":null,"lesson":"","category":"","tags":""});
            conn.execute("INSERT INTO anki_source_content (item_id, source_uid, content) VALUES (1, ?1, ?2)", params![uid, old_content.to_string()]).unwrap();
        }
        let conflicts = list_conflicts(&conn).unwrap();
        assert_eq!(conflicts.len(), 1);
        resolve_conflict(&mut conn, &conflicts[0], "ankiconnect:Japanese:201").unwrap();
        assert_eq!(conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get::<_, String>(0)).unwrap(), "old.mp3");
    }

    #[test]
    fn new_duplicate_cannot_overwrite_prior_audio_before_conflict_is_detected() {
        let mut conn = database();
        let media = tempfile::tempdir().unwrap();
        let mut changed = snapshot_responses();
        changed[4][0]["deckName"] = json!("Japanese");
        changed[5][1]["fields"]["Front"]["value"] = changed[5][0]["fields"]["Front"]["value"].clone();
        changed[5][1]["fields"]["Back"]["value"] = changed[5][0]["fields"]["Back"]["value"].clone();
        changed[5][1]["tags"] = changed[5][0]["tags"].clone();
        changed[5][0]["fields"]["Audio"] = json!({"value":"[sound:b.mp3]","order":2});
        changed[5][1]["fields"]["Audio"] = json!({"value":"[sound:c.mp3]","order":2});
        let mut first = changed.clone();
        first[3] = json!([101]);
        first[4].as_array_mut().unwrap().pop();
        first[5].as_array_mut().unwrap().pop();
        first[5][0]["fields"]["Audio"]["value"] = json!("[sound:a.mp3]");
        let (url, server) = fake_anki([first, vec![json!("YQ=="),json!(6),json!("Japanese")], changed, vec![json!("Yg=="),json!("Yw=="),json!(6),json!("Japanese")]].concat());
        let client = Client::new(&url).unwrap();
        let mut initial = client.snapshot("Japanese", "Japanese").unwrap();
        let inspection = inspect(&conn, "Japanese", "Japanese", &initial).unwrap();
        let mapping = ImportMapping { note_types: vec![crate::models::NoteTypeMapping { mid: 123,
            mapping: FieldMapping { reading: Some(0), meaning: Some(1), audio: Some(2), ..Default::default() }
        }], ..Default::default() };
        let selection = selection_for_audio("Japanese", "Japanese", &inspection, &mapping);
        client.load_audio(&mut initial, &selection, media.path()).unwrap();
        import(&mut conn, "Japanese", "Japanese", &initial, &inspection, &mapping).unwrap();
        let old: String = conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get(0)).unwrap();
        let mut next = client.snapshot("Japanese", "Japanese").unwrap();
        client.load_audio(&mut next, &selection, media.path()).unwrap();
        let summary = synchronize(&mut conn, &selection, &next).unwrap();
        assert_eq!((summary.added, summary.audio_conflicts), (1, 1));
        assert_eq!(conn.query_row("SELECT audio_file FROM items WHERE id = 1", [], |r| r.get::<_, String>(0)).unwrap(), old);
        server.join().unwrap();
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
