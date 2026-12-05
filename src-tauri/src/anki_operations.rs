use crate::ankideck::{self, Selection, Snapshot, SyncSummary};
use crate::models::{ImportInspection, ImportMapping, ImportSummary};
use crate::{db, to_err};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

const SETTINGS_CHANGED: &str = "AnkiConnect settings changed; try again";
const LAST_RESULT: &str = "ankiconnect_last_result";

enum ConnectedWrite<'a> {
    Sync(Option<Vec<String>>),
    MappingReview(&'a ImportInspection, &'a ImportMapping),
}

#[derive(Default)]
pub(crate) struct Operations {
    busy: AtomicBool,
    revision: AtomicU64,
}

pub(crate) struct ExclusiveOperation<'a>(&'a AtomicBool);

impl Drop for ExclusiveOperation<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Operations {
    pub(crate) fn begin(&self) -> Result<ExclusiveOperation<'_>, String> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "Another AnkiConnect operation is in progress".to_string())?;
        Ok(ExclusiveOperation(&self.busy))
    }

    /// Call while holding SQLite so a writer cannot validate between the change and its revision.
    pub(crate) fn invalidate(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn with_snapshot<Plan, Output>(
        &self,
        database: &Mutex<Connection>,
        prepare: impl FnOnce(Option<&Selection>) -> Result<Plan, String>,
        fetch: impl FnOnce(&Plan) -> anyhow::Result<Snapshot>,
        finish: impl FnOnce(&mut Connection, &Plan, anyhow::Result<Snapshot>) -> Result<Output, String>,
    ) -> Result<Output, String> {
        let _operation = self.begin()?;
        let (original, revision, plan) = {
            let conn = database.lock().map_err(to_err)?;
            if !db::load_settings(&conn)
                .map_err(to_err)?
                .ankiconnect_enabled
            {
                return Err("Enable AnkiConnect first".into());
            }
            let original = ankideck::load_selection(&conn).map_err(to_err)?;
            let plan = prepare(original.as_ref())?;
            (original, self.revision.load(Ordering::Relaxed), plan)
        };

        let snapshot = fetch(&plan);

        let mut conn = database.lock().map_err(to_err)?;
        if self.revision.load(Ordering::Relaxed) != revision
            || !db::load_settings(&conn)
                .map_err(to_err)?
                .ankiconnect_enabled
            || ankideck::load_selection(&conn).map_err(to_err)? != original
        {
            return Err(SETTINGS_CHANGED.into());
        }
        finish(&mut conn, &plan, snapshot)
    }

    pub(crate) fn synchronize(
        &self,
        database: &Mutex<Connection>,
        decks: Option<Vec<String>>,
        fetch: impl FnOnce(&Selection) -> anyhow::Result<Snapshot>,
    ) -> Result<SyncSummary, String> {
        self.connected_write(database, ConnectedWrite::Sync(decks), fetch)
    }

    pub(crate) fn review_mappings(
        &self,
        database: &Mutex<Connection>,
        inspection: &ImportInspection,
        mapping: &ImportMapping,
        fetch: impl FnOnce(&Selection) -> anyhow::Result<Snapshot>,
    ) -> Result<SyncSummary, String> {
        self.connected_write(
            database,
            ConnectedWrite::MappingReview(inspection, mapping),
            fetch,
        )
    }

    pub(crate) fn import(
        &self,
        database: &Mutex<Connection>,
        fetch: impl FnOnce() -> anyhow::Result<Snapshot>,
        apply: impl FnOnce(&mut Connection, &Snapshot) -> anyhow::Result<ImportSummary>,
    ) -> Result<ImportSummary, String> {
        self.with_snapshot(
            database,
            |_| Ok(()),
            |_| fetch(),
            |conn, (), snapshot| {
                let summary = apply(conn, &snapshot.map_err(to_err)?).map_err(to_err)?;
                record_import_audio_pending(conn, &summary)?;
                Ok(summary)
            },
        )
    }

    fn connected_write(
        &self,
        database: &Mutex<Connection>,
        write: ConnectedWrite<'_>,
        fetch: impl FnOnce(&Selection) -> anyhow::Result<Snapshot>,
    ) -> Result<SyncSummary, String> {
        self.with_snapshot(
            database,
            |original| {
                let mut selection = original.cloned().ok_or("No connected deck")?;
                if let ConnectedWrite::Sync(Some(decks)) = &write {
                    let known = selection.known_decks();
                    if decks.iter().any(|deck| !known.contains(deck)) {
                        return Err("Import and map new decks before selecting them".into());
                    }
                    selection.known_decks = Some(known);
                    selection.decks = Some(decks.clone());
                }
                Ok(selection)
            },
            fetch,
            |conn, selection, snapshot| match snapshot {
                Ok(snapshot) => {
                    let tx = conn.transaction().map_err(to_err)?;
                    let summary = match &write {
                        ConnectedWrite::Sync(_) => {
                            ankideck::apply_snapshot(&tx, selection, &snapshot)
                        }
                        ConnectedWrite::MappingReview(inspection, mapping) => {
                            ankideck::apply_mapping_review(
                                &tx, selection, &snapshot, inspection, mapping,
                            )
                        }
                    }
                    .map_err(to_err)?;
                    save_result(&tx, json!({ "summary": summary, "successful_sync": true }))
                        .map_err(to_err)?;
                    tx.commit().map_err(to_err)?;
                    Ok(summary)
                }
                Err(error) => {
                    let message = to_err(error);
                    if matches!(write, ConnectedWrite::Sync(Some(_)))
                        && message.starts_with("Cannot reach AnkiConnect")
                    {
                        let tx = conn.transaction().map_err(to_err)?;
                        let summary =
                            ankideck::apply_offline_selection(&tx, selection).map_err(to_err)?;
                        save_result(&tx, json!({ "error": message })).map_err(to_err)?;
                        tx.commit().map_err(to_err)?;
                        return Ok(summary);
                    }
                    save_result(conn, json!({ "error": message })).map_err(to_err)?;
                    Err(message)
                }
            },
        )
    }
}

fn save_result(conn: &Connection, mut result: Value) -> rusqlite::Result<()> {
    result["time"] = json!(chrono::Utc::now().to_rfc3339());
    let selection = selection_identity(conn);
    if let Some(selection) = &selection {
        result["selection"] = selection.clone();
    }
    let previous: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [LAST_RESULT],
            |row| row.get(0),
        )
        .optional()?;
    let previous = previous.and_then(|value| serde_json::from_str::<Value>(&value).ok());
    if result["successful_sync"] == true {
        result["last_success"] = result["time"].clone();
    } else if let Some(previous) = previous {
        let same_selection = previous.get("selection") == selection.as_ref();
        if previous.get("selection").is_some() && (!same_selection || result["kind"] == "import") {
            let summary = &previous["summary"];
            let audio = summary["audio_pending"].as_i64().unwrap_or(0);
            let other = summary["pending"].as_i64().unwrap_or(0)
                - audio
                - summary["conflicts_pending"].as_i64().unwrap_or(0)
                - summary["collisions_pending"].as_i64().unwrap_or(0);
            if audio > 0 || previous["unverified_audio_pending"] == true {
                result["unverified_audio_pending"] = json!(true);
            }
            if other > 0 || previous["unverified_pending"] == true {
                result["unverified_pending"] = json!(true);
            }
        }
        if same_selection {
            for key in ["unverified_audio_pending", "unverified_pending"] {
                if previous[key] == true {
                    result[key] = json!(true);
                }
            }
            if let Some(last_success) = previous.get("last_success") {
                result["last_success"] = last_success.clone();
            }
            if result.get("error").is_some() {
                if let Some(summary) = previous.get("summary") {
                    result["summary"] = summary.clone();
                }
                if previous["summary_from_import"] == true || previous["kind"] == "import" {
                    result["summary_from_import"] = json!(true);
                }
            }
            if result["kind"] == "import" && previous["kind"] != "import" {
                for key in ["time", "error", "successful_sync"] {
                    if let Some(value) = previous.get(key) {
                        result[key] = value.clone();
                    }
                }
                result.as_object_mut().unwrap().remove("kind");
                result["summary_from_import"] = json!(true);
            }
        }
    }
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [LAST_RESULT, &result.to_string()],
    )?;
    Ok(())
}

pub(crate) fn last_result(conn: &Connection) -> Result<Option<Value>, String> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [LAST_RESULT],
            |row| row.get(0),
        )
        .optional()
        .map_err(to_err)?;
    let result: Option<Value> = value
        .map(|value| serde_json::from_str(&value).map_err(to_err))
        .transpose()?;
    Ok(result.filter(|result| result.get("selection") == selection_identity(conn).as_ref()))
}

fn selection_identity(conn: &Connection) -> Option<Value> {
    let selection = ankideck::load_selection(conn).ok().flatten()?;
    let mut decks = selection.selected_decks();
    decks.sort();
    Some(json!({"profile": selection.profile, "decks": decks}))
}

fn record_import_audio_pending(conn: &Connection, summary: &ImportSummary) -> Result<(), String> {
    // A changed selection cannot attribute old aggregate counts to its decks.
    let previous: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [LAST_RESULT],
            |row| row.get(0),
        )
        .optional()
        .map_err(to_err)?;
    let previous = previous.and_then(|value| serde_json::from_str::<Value>(&value).ok());
    let changed_with_pending = previous.as_ref().is_some_and(|previous| {
        previous.get("selection").is_some()
            && previous.get("selection") != selection_identity(conn).as_ref()
            && (previous["summary"]["pending"].as_i64().unwrap_or(0) > 0
                || previous["unverified_audio_pending"] == true
                || previous["unverified_pending"] == true)
    });
    if summary.audio_missing > 0 || summary.audio_conflicts > 0 || changed_with_pending {
        let conflicts = ankideck::pending_conflict_notes(conn).map_err(to_err)?;
        let collisions = ankideck::list_collisions(conn).map_err(to_err)?.len() as i64;
        save_result(conn, json!({ "kind": "import", "summary": {
            "added": summary.items_inserted, "updated": 0, "retired": 0,
            "pending": summary.audio_missing + conflicts + collisions, "audio_pending": summary.audio_missing,
            "audio_conflicts": summary.audio_conflicts, "conflicts_pending": conflicts, "collisions_pending": collisions
        }})).map_err(to_err)?;
    }
    Ok(())
}
