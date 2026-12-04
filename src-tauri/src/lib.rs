mod ankiconnect;
mod ankideck;
mod anki_projection;
mod db;
mod i18n;
mod import;
mod media;
mod models;
mod scheduler;
mod shell;
mod text;
mod tray;

use models::{
    AnswerResult, Bootstrap, Challenge, ImportSummary, ReviewHistoryPage, ReviewHistoryQuery,
    Settings, Stats,
};
use chrono::TimeZone;
use rusqlite::OptionalExtension;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{Emitter, Manager, State};

pub struct AppState {
    pub db: Mutex<rusqlite::Connection>,
    pub db_path: PathBuf,
    pub media_dir: PathBuf,
    pub popup_visible: AtomicBool,
    pub widget_visible: AtomicBool,
    pub challenges: Mutex<std::collections::HashMap<String, models::Challenge>>,
    pub anki_busy: AtomicBool,
}

struct AnkiOperation<'a>(&'a AtomicBool);

impl<'a> AnkiOperation<'a> {
    fn begin(flag: &'a AtomicBool) -> Result<Self, String> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "Another AnkiConnect operation is in progress".to_string())?;
        Ok(Self(flag))
    }
}

impl Drop for AnkiOperation<'_> {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

fn to_err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

const ANKI_SYNC_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

fn next_anki_delay(elapsed: std::time::Duration) -> std::time::Duration {
    ANKI_SYNC_INTERVAL.saturating_sub(elapsed)
}

fn anki_schedule_step(now: impl Fn() -> std::time::Duration, mut sync: impl FnMut(), mut sleep: impl FnMut(std::time::Duration)) {
    let started = now();
    sync();
    sleep(next_anki_delay(now().saturating_sub(started)));
}

#[cfg(test)]
mod anki_schedule_tests {
    use super::*;
    #[test]
    fn interval_accounts_for_time_spent_synchronizing() {
        assert_eq!(next_anki_delay(std::time::Duration::ZERO), std::time::Duration::from_secs(900));
        assert_eq!(next_anki_delay(std::time::Duration::from_secs(20)), std::time::Duration::from_secs(880));
        assert_eq!(next_anki_delay(std::time::Duration::from_secs(901)), std::time::Duration::ZERO);
    }

    #[test]
    fn runs_immediately_and_at_fifteen_minute_intervals() {
        use std::cell::{Cell, RefCell};
        let clock = Cell::new(std::time::Duration::ZERO);
        let calls = RefCell::new(Vec::new());
        for _ in 0..3 {
            anki_schedule_step(|| clock.get(), || calls.borrow_mut().push(clock.get()), |delay| clock.set(clock.get() + delay));
        }
        assert_eq!(*calls.borrow(), vec![std::time::Duration::ZERO, std::time::Duration::from_secs(900), std::time::Duration::from_secs(1800)]);
    }
}

/// Alternates the direction relative to the last answer.
fn alternate_direction(last: Option<&str>) -> &'static str {
    match last {
        Some("jp_to_es") => "es_to_jp",
        _ => "jp_to_es",
    }
}

/// SM-2 quality based on correctness, latency and empty answer.
fn review_quality(correct: bool, answer: &str, latency_ms: i64) -> u8 {
    if correct {
        if latency_ms <= 5_000 {
            5
        } else {
            4
        }
    } else if answer.trim().is_empty() {
        1
    } else {
        2
    }
}

#[tauri::command]
fn bootstrap(state: State<AppState>) -> Result<Bootstrap, String> {
    let conn = state.db.lock().map_err(to_err)?;
    let item_count = db::count_items(&conn).map_err(to_err)?;
    let settings = db::load_settings(&conn).map_err(to_err)?;
    let stats = db::stats(
        &conn,
        settings.include_patterns,
        settings.weekly_goal,
        settings.lesson_mastery_percent,
        settings.new_per_day,
    )
    .map_err(to_err)?;
    Ok(Bootstrap {
        item_count,
        settings,
        stats,
        dev_build: cfg!(debug_assertions),
    })
}

#[tauri::command]
async fn check_ankiconnect() -> Result<ankiconnect::ConnectionStatus, String> {
    tauri::async_runtime::spawn_blocking(ankiconnect::check).await.map_err(to_err)?
}

#[tauri::command]
fn ankiconnect_selection(state: State<AppState>) -> Result<Option<ankideck::Selection>, String> {
    let conn = state.db.lock().map_err(to_err)?;
    ankideck::load_selection(&conn).map_err(to_err)
}

#[tauri::command]
async fn ankiconnect_decks(profile: String) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || ankideck::decks(&profile).map_err(to_err)).await.map_err(to_err)?
}

#[tauri::command]
async fn inspect_ankiconnect(app: tauri::AppHandle, profile: String, deck: String) -> Result<models::ImportInspection, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        {
            let conn = state.db.lock().map_err(to_err)?;
            if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable and save AnkiConnect first".into()); }
        }
        let snapshot = ankideck::fetch(&profile, &deck).map_err(to_err)?;
        let conn = state.db.lock().map_err(to_err)?;
        if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("AnkiConnect was disabled".into()); }
        ankideck::inspect(&conn, &profile, &deck, &snapshot).map_err(to_err)
    }).await.map_err(to_err)?
}

#[tauri::command]
async fn preview_ankiconnect_replacement(app: tauri::AppHandle, profile: String, deck: String, mapping: models::ImportMapping) -> Result<Vec<ankideck::ReplacementMatch>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        {
            let conn = state.db.lock().map_err(to_err)?;
            if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable and save AnkiConnect first".into()); }
        }
        let snapshot = ankideck::fetch(&profile, &deck).map_err(to_err)?;
        let conn = state.db.lock().map_err(to_err)?;
        if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("AnkiConnect was disabled".into()); }
        ankideck::preview_replacement(&conn, &profile, &deck, &snapshot, &mapping).map_err(to_err)
    }).await.map_err(to_err)?
}

#[tauri::command]
async fn replace_ankiconnect_import(app: tauri::AppHandle, profile: String, deck: String, inspection: models::ImportInspection, mapping: models::ImportMapping, expected: Vec<ankideck::ReplacementMatch>, choices: Vec<ankideck::ReplacementChoice>) -> Result<ImportSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _operation = AnkiOperation::begin(&state.anki_busy)?;
        {
            let conn = state.db.lock().map_err(to_err)?;
            if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable and save AnkiConnect first".into()); }
        }
        let mut snapshot = ankideck::fetch(&profile, &deck).map_err(to_err)?;
        ankideck::fetch_import_audio(&mut snapshot, &profile, &deck, &inspection, &mapping, &active_media_dir(&state.media_dir)).map_err(to_err)?;
        let mut conn = state.db.lock().map_err(to_err)?;
        if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("AnkiConnect was disabled".into()); }
        let summary = ankideck::replace_imported(&mut conn, &profile, &deck, &snapshot, &inspection, &mapping, &expected, &choices).map_err(to_err)?;
        record_import_audio_pending(&conn, &summary)?;
        Ok(summary)
    }).await.map_err(to_err)?
}

#[tauri::command]
async fn import_ankiconnect(app: tauri::AppHandle, profile: String, deck: String, inspection: models::ImportInspection, mapping: models::ImportMapping) -> Result<ImportSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _operation = AnkiOperation::begin(&state.anki_busy)?;
        {
            let conn = state.db.lock().map_err(to_err)?;
            if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable and save AnkiConnect first".into()); }
        }
        let mut snapshot = ankideck::fetch(&profile, &deck).map_err(to_err)?;
        ankideck::fetch_import_audio(&mut snapshot, &profile, &deck, &inspection, &mapping, &active_media_dir(&state.media_dir)).map_err(to_err)?;
        let mut conn = state.db.lock().map_err(to_err)?;
        if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("AnkiConnect was disabled".into()); }
        let summary = ankideck::import(&mut conn, &profile, &deck, &snapshot, &inspection, &mapping).map_err(to_err)?;
        record_import_audio_pending(&conn, &summary)?;
        Ok(summary)
    }).await.map_err(to_err)?
}

#[tauri::command]
async fn synchronize_ankiconnect(app: tauri::AppHandle) -> Result<ankideck::SyncSummary, String> {
    tauri::async_runtime::spawn_blocking(move || sync_anki(&app, None)).await.map_err(to_err)?
}

#[tauri::command]
async fn inspect_ankiconnect_mappings(app: tauri::AppHandle) -> Result<models::ImportInspection, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _operation = AnkiOperation::begin(&state.anki_busy)?;
        let selection = {
            let conn = state.db.lock().map_err(to_err)?;
            if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable AnkiConnect first".into()); }
            ankideck::load_selection(&conn).map_err(to_err)?.ok_or("No connected deck")?
        };
        let snapshot = ankideck::fetch_selection(&selection).map_err(to_err)?;
        let conn = state.db.lock().map_err(to_err)?;
        if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled || serde_json::to_value(ankideck::load_selection(&conn).map_err(to_err)?).map_err(to_err)? != serde_json::to_value(Some(&selection)).map_err(to_err)? { return Err("AnkiConnect settings changed; try again".into()); }
        ankideck::inspect(&conn, &selection.profile, &selection.deck, &snapshot).map_err(to_err)
    }).await.map_err(to_err)?
}

#[tauri::command]
async fn review_ankiconnect_mappings(app: tauri::AppHandle, inspection: models::ImportInspection, mapping: models::ImportMapping) -> Result<ankideck::SyncSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _operation = AnkiOperation::begin(&state.anki_busy)?;
        let selection = {
            let conn = state.db.lock().map_err(to_err)?;
            if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable AnkiConnect first".into()); }
            ankideck::load_selection(&conn).map_err(to_err)?.ok_or("No connected deck")?
        };
        let mut snapshot = ankideck::fetch_selection(&selection).map_err(to_err)?;
        ankideck::fetch_import_audio(&mut snapshot, &selection.profile, &selection.deck, &inspection, &mapping, &active_media_dir(&state.media_dir)).map_err(to_err)?;
        let mut conn = state.db.lock().map_err(to_err)?;
        if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled || serde_json::to_value(ankideck::load_selection(&conn).map_err(to_err)?).map_err(to_err)? != serde_json::to_value(Some(&selection)).map_err(to_err)? { return Err("AnkiConnect settings changed; try again".into()); }
        let summary = ankideck::review_mappings(&mut conn, &selection, &snapshot, &inspection, &mapping).map_err(to_err)?;
        if let Err(error) = save_anki_result(&conn, serde_json::json!({"time": chrono::Utc::now().to_rfc3339(), "summary": summary})) {
            log::warn!("Could not save AnkiConnect sync result after committing the library: {error}");
        }
        Ok(summary)
    }).await.map_err(to_err)?
}

#[tauri::command]
fn ankiconnect_conflicts(state: State<AppState>) -> Result<Vec<ankideck::SourceConflict>, String> {
    let conn = state.db.lock().map_err(to_err)?;
    ankideck::list_conflicts(&conn).map_err(to_err)
}

#[tauri::command]
fn ankiconnect_collisions(state: State<AppState>) -> Result<Vec<ankideck::SourceCollision>, String> {
    let conn = state.db.lock().map_err(to_err)?;
    ankideck::list_collisions(&conn).map_err(to_err)
}

#[tauri::command]
fn resolve_ankiconnect_collision(state: State<AppState>, expected: ankideck::SourceCollision, selected_item_id: i64) -> Result<(), String> {
    let _operation = AnkiOperation::begin(&state.anki_busy)?;
    let mut conn = state.db.lock().map_err(to_err)?;
    if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable AnkiConnect first".into()); }
    ankideck::resolve_collision(&mut conn, &expected, selected_item_id).map_err(to_err)
}

#[tauri::command]
fn resolve_ankiconnect_conflict(state: State<AppState>, expected: ankideck::SourceConflict, source_uid: String) -> Result<(), String> {
    let _operation = AnkiOperation::begin(&state.anki_busy)?;
    let mut conn = state.db.lock().map_err(to_err)?;
    if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable AnkiConnect first".into()); }
    ankideck::resolve_conflict(&mut conn, &expected, &source_uid).map_err(to_err)
}

#[tauri::command]
async fn set_ankiconnect_decks(app: tauri::AppHandle, decks: Vec<String>) -> Result<ankideck::SyncSummary, String> {
    tauri::async_runtime::spawn_blocking(move || sync_anki(&app, Some(decks))).await.map_err(to_err)?
}

fn sync_anki(app: &tauri::AppHandle, decks: Option<Vec<String>>) -> Result<ankideck::SyncSummary, String> {
        let state = app.state::<AppState>();
        sync_anki_with(&state, decks, |selection| ankideck::fetch_selection_with_audio(selection, &active_media_dir(&state.media_dir)))
}

fn scheduled_anki_sync(app: &tauri::AppHandle) -> Result<(), String> {
    sync_anki(app, None)?;
    let _ = app.emit("library:changed", ());
    Ok(())
}

#[cfg(feature = "tauri-plugin-wdio-webdriver")]
#[tauri::command]
async fn e2e_scheduled_anki_sync(app: tauri::AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || scheduled_anki_sync(&app)).await.map_err(to_err)?
}

fn record_import_audio_pending(conn: &rusqlite::Connection, summary: &ImportSummary) -> Result<(), String> {
    if summary.audio_missing > 0 || summary.audio_conflicts > 0 {
        let conflicts = ankideck::pending_conflict_notes(conn).map_err(to_err)?;
        let collisions = ankideck::list_collisions(conn).map_err(to_err)?.len() as i64;
        save_anki_result(conn, serde_json::json!({"time": chrono::Utc::now().to_rfc3339(), "summary": {
            "added": summary.items_inserted, "updated": 0, "retired": 0,
            "pending": summary.audio_missing + conflicts + collisions, "audio_pending": summary.audio_missing,
            "audio_conflicts": summary.audio_conflicts, "conflicts_pending": conflicts, "collisions_pending": collisions
        }}))?;
    }
    Ok(())
}

fn sync_anki_with(state: &AppState, decks: Option<Vec<String>>, fetch: impl FnOnce(&ankideck::Selection) -> anyhow::Result<ankideck::Snapshot>) -> Result<ankideck::SyncSummary, String> {
        let _operation = AnkiOperation::begin(&state.anki_busy)?;
        let original = {
            let conn = state.db.lock().map_err(to_err)?;
            if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled { return Err("Enable AnkiConnect first".into()); }
            ankideck::load_selection(&conn).map_err(to_err)?.ok_or("No connected deck")?
        };
        let changing_selection = decks.is_some();
        let mut selection = original.clone();
        if let Some(decks) = decks {
            if decks.iter().any(|deck| !original.known_decks().contains(deck)) { return Err("Import and map new decks before selecting them".into()); }
            selection.known_decks = Some(original.known_decks());
            selection.decks = Some(decks);
        }
        let snapshot = match fetch(&selection) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let message = to_err(error);
                let mut conn = state.db.lock().map_err(to_err)?;
                if changing_selection && message.starts_with("Cannot reach AnkiConnect") && db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled && serde_json::to_value(ankideck::load_selection(&conn).map_err(to_err)?).map_err(to_err)? == serde_json::to_value(Some(&original)).map_err(to_err)? {
                    let summary = ankideck::select_offline(&mut conn, &selection).map_err(to_err)?;
                    save_anki_result(&conn, serde_json::json!({"time": chrono::Utc::now().to_rfc3339(), "error": message}))?;
                    return Ok(summary);
                }
                if db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled {
                    save_anki_result(&conn, serde_json::json!({"time": chrono::Utc::now().to_rfc3339(), "error": message}))?;
                }
                return Err(message);
            }
        };
        let mut conn = state.db.lock().map_err(to_err)?;
        if !db::load_settings(&conn).map_err(to_err)?.ankiconnect_enabled || serde_json::to_value(ankideck::load_selection(&conn).map_err(to_err)?).map_err(to_err)? != serde_json::to_value(Some(&original)).map_err(to_err)? {
            return Err("AnkiConnect settings changed during synchronization; try again".into());
        }
        let summary = ankideck::synchronize(&mut conn, &selection, &snapshot).map_err(to_err)?;
        save_anki_result(&conn, serde_json::json!({"time": chrono::Utc::now().to_rfc3339(), "summary": summary}))?;
        Ok(summary)
}

fn save_anki_result(conn: &rusqlite::Connection, result: serde_json::Value) -> Result<(), String> {
    conn.execute("INSERT INTO settings (key, value) VALUES ('ankiconnect_last_result', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value", [result.to_string()]).map_err(to_err)?;
    Ok(())
}

#[tauri::command]
fn ankiconnect_last_result(state: State<AppState>) -> Result<Option<serde_json::Value>, String> {
    let conn = state.db.lock().map_err(to_err)?;
    let value: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = 'ankiconnect_last_result'", [], |row| row.get(0)).optional().map_err(to_err)?;
    value.map(|value| serde_json::from_str(&value).map_err(to_err)).transpose()
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> Result<Settings, String> {
    let conn = state.db.lock().map_err(to_err)?;
    db::load_settings(&conn).map_err(to_err)
}

#[tauri::command]
fn update_settings(
    app: tauri::AppHandle,
    state: State<AppState>,
    settings: Settings,
) -> Result<Settings, String> {
    let (previous_mode, previous_language, previous_scale, saved) = {
        let conn = state.db.lock().map_err(to_err)?;
        let previous = db::load_settings(&conn).map_err(to_err)?;
        let saved = db::save_settings(&conn, &settings).map_err(to_err)?;
        (
            previous.mode,
            previous.language,
            previous.font_scale,
            saved,
        )
    };

    if previous_mode != saved.mode {
        let handle = app.clone();
        let mode = saved.mode.clone();
        std::thread::spawn(move || shell::apply_mode(&handle, &mode));
    }
    if previous_language != saved.language {
        crate::tray::sync_language(&app, &saved.language);
    }
    if previous_scale != saved.font_scale {
        shell::apply_font_scale(&app);
    }
    let _ = app.emit("settings:changed", &saved);
    Ok(saved)
}

#[tauri::command]
fn get_stats(state: State<AppState>) -> Result<Stats, String> {
    let conn = state.db.lock().map_err(to_err)?;
    let settings = db::load_settings(&conn).map_err(to_err)?;
    db::stats(
        &conn,
        settings.include_patterns,
        settings.weekly_goal,
        settings.lesson_mastery_percent,
        settings.new_per_day,
    )
    .map_err(to_err)
}

#[tauri::command]
fn import_deck(
    app: tauri::AppHandle,
    state: State<AppState>,
    path: String,
    mapping: Option<models::ImportMapping>,
) -> Result<ImportSummary, String> {
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err(format!("No existe el archivo {}", path.display()));
    }
    log::info!("importando {}", path.display());

    let window = app.get_webview_window("main");
    let mut progress = |phase: &str, current: i64, total: i64| {
        if let Some(window) = &window {
            let _ = window.emit(
                "import:progress",
                models::ImportProgress {
                    phase: phase.to_string(),
                    current,
                    total,
                },
            );
        }
    };

    let mut conn = state.db.lock().map_err(to_err)?;
    let summary = import::import_file(
        &path,
        &mut conn,
        &active_media_dir(&state.media_dir),
        &mut progress,
        mapping.as_ref(),
    )
    .map_err(to_err)?;
    let _ = db::cleanup_media(&conn, &active_media_dir(&state.media_dir));
    log::info!(
        "importación completada: {} notas, {} ítems, {} audios",
        summary.notes,
        summary.items_inserted,
        summary.audio_extracted
    );
    Ok(summary)
}

#[tauri::command]
fn inspect_import(path: String) -> Result<models::ImportInspection, String> {
    import::inspect_file(&PathBuf::from(path)).map_err(to_err)
}

#[tauri::command]
fn next_challenge(
    state: State<AppState>,
    window: tauri::WebviewWindow,
    exclude_id: Option<i64>,
) -> Result<Option<Challenge>, String> {
    let conn = state.db.lock().map_err(to_err)?;
    let settings = db::load_settings(&conn).map_err(to_err)?;
    let Some(item) = db::next_item(
        &conn,
        exclude_id.unwrap_or(0),
        settings.include_patterns,
        settings.new_per_day,
        settings.new_mix_percent,
    )
    .map_err(to_err)?
    else {
        state.challenges.lock().map_err(to_err)?.remove(window.label());
        return Ok(None);
    };

    let direction = if settings.direction_mode == "alternate" {
        alternate_direction(db::last_direction(&conn).map_err(to_err)?.as_deref())
    } else if rand::random::<bool>() {
        "jp_to_es"
    } else {
        "es_to_jp"
    };

    let due_count = db::due_count(&conn, settings.include_patterns).map_err(to_err)?;
    let new_count = db::new_count(&conn, settings.include_patterns).map_err(to_err)?;
    let next_due_seconds =
        db::next_due_in_seconds(&conn, settings.include_patterns).map_err(to_err)?;
    let challenge = Challenge {
        item,
        direction: direction.to_string(),
        due_count,
        new_count,
        next_due_seconds,
    };
    state.challenges.lock().map_err(to_err)?.insert(window.label().to_string(), challenge.clone());
    Ok(Some(challenge))
}

fn take_challenge(challenges: &mut std::collections::HashMap<String, Challenge>, window: &str, item_id: i64, direction: &str) -> Option<models::Item> {
    challenges.remove(window).filter(|challenge| challenge.item.id == item_id && challenge.direction == direction).map(|challenge| challenge.item)
}

#[tauri::command]
fn submit_answer(
    app: tauri::AppHandle,
    state: State<AppState>,
    window: tauri::WebviewWindow,
    item_id: i64,
    direction: String,
    answer: String,
    latency_ms: i64,
) -> Result<AnswerResult, String> {
    let mut conn = state.db.lock().map_err(to_err)?;
    let item = {
        let mut challenges = state.challenges.lock().map_err(to_err)?;
        take_challenge(&mut challenges, window.label(), item_id, &direction).ok_or("Challenge has expired")?
    };
    let settings = db::load_settings(&conn).map_err(to_err)?;
    let week_before = db::reviews_this_week(&conn).map_err(to_err)?;

    let correct = if direction == "jp_to_es" {
        text::check_jp_to_es(&answer, &item)
    } else {
        text::check_es_to_jp(&answer, &item)
    };

    let quality = review_quality(correct, &answer, latency_ms);

    let outcome = db::record_review(&mut conn, item_id, quality, &direction, latency_ms)
        .map_err(to_err)?;
    if let Some(day) = db::maintain_streak(&conn, settings.streak_repair).map_err(to_err)? {
        log::info!("racha reparada con salvavidas: {day}");
    }
    let week_after = db::reviews_this_week(&conn).map_err(to_err)?;
    let mut saver_earned = false;
    if settings.weekly_goal > 0
        && week_before < settings.weekly_goal
        && week_after >= settings.weekly_goal
    {
        db::bump_weekly_goals_done(&conn).map_err(to_err)?;
        saver_earned = db::add_streak_saver(&conn).map_err(to_err)?;
    }
    let unlocked = db::sync_achievements(&conn, settings.lesson_mastery_percent, settings.include_patterns).map_err(to_err)?;
    drop(conn);

    let allow_notifications = settings.milestone_notifications
        && !settings.paused
        && !scheduler::in_dnd(&settings)
        && !(settings.suppress_fullscreen && shell::fullscreen_or_busy());

    if allow_notifications
        && settings.weekly_goal > 0
        && week_before < settings.weekly_goal
        && week_after >= settings.weekly_goal
    {
        let body = i18n::weekly_body(&settings.language, week_after, saver_earned);
        shell::show_notification(
            &app,
            i18n::weekly_title(&settings.language),
            &body,
        );
        log::info!("objetivo semanal completado: {week_after} repasos");
    }

    if allow_notifications && !unlocked.is_empty() {
        let body = if unlocked.len() == 1 {
            let title = i18n::achievement_name(&settings.language, &unlocked[0].key);
            i18n::achievement_body_one(&settings.language, &title)
        } else {
            i18n::achievement_body_many(&settings.language, unlocked.len())
        };
        shell::show_notification(
            &app,
            i18n::achievement_title(&settings.language),
            &body,
        );
        let keys: Vec<&str> = unlocked.iter().map(|a| a.key.as_str()).collect();
        log::info!("logros desbloqueados: {}", keys.join(", "));
    }

    let expected = if direction == "jp_to_es" {
        text::meaning_variants(&item)
    } else {
        text::japanese_variants(&item)
    };

    Ok(AnswerResult {
        correct,
        expected,
        reading: item.reading,
        meaning: item.meaning,
        kanji_gloss: item.kanji_gloss,
        has_audio: item.has_audio,
        next_interval_minutes: outcome.next_interval_minutes,
        xp_gained: outcome.xp_gained,
        xp_total: outcome.xp_total,
        level: outcome.level,
        leveled_up: outcome.leveled_up,
        unlocked,
        saver_earned,
    })
}

#[tauri::command]
fn get_audio(state: State<AppState>, item_id: i64) -> Result<Option<Vec<u8>>, String> {
    let conn = state.db.lock().map_err(to_err)?;
    let audio_file: Option<String> = conn
        .query_row(
            "SELECT audio_file FROM items WHERE id = ?1",
            [item_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(to_err)?;
    if let Some(file) = audio_file.filter(|value| !value.is_empty()) {
        let path = active_media_dir(&state.media_dir).join(file);
        if path.exists() {
            return std::fs::read(path).map(Some).map_err(to_err);
        }
    }
    Ok(None)
}

#[tauri::command]
fn reset_progress(state: State<AppState>) -> Result<Stats, String> {
    let conn = state.db.lock().map_err(to_err)?;
    db::reset_progress(&conn).map_err(to_err)?;
    let settings = db::load_settings(&conn).map_err(to_err)?;
    db::stats(
        &conn,
        settings.include_patterns,
        settings.weekly_goal,
        settings.lesson_mastery_percent,
        settings.new_per_day,
    )
    .map_err(to_err)
}

#[tauri::command]
fn clear_library(state: State<AppState>) -> Result<(), String> {
    let mut conn = state.db.lock().map_err(to_err)?;
    db::clear_library(&mut conn).map_err(to_err)?;
    state.challenges.lock().map_err(to_err)?.clear();
    let _ = db::cleanup_media(&conn, &active_media_dir(&state.media_dir));
    Ok(())
}

#[tauri::command]
fn export_backup(state: State<AppState>, destination: String) -> Result<String, String> {
    let destination = PathBuf::from(destination);
    if !destination.is_dir() {
        return Err("La carpeta de destino no existe".to_string());
    }

    let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let folder = destination.join(format!("kotoba-backup-{timestamp}"));
    std::fs::create_dir_all(&folder).map_err(to_err)?;
    log::info!("exportando copia a {}", folder.display());

    let conn = state.db.lock().map_err(to_err)?;
    let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    std::fs::copy(active_database_path(&state.db_path), folder.join("kotoba.sqlite3")).map_err(to_err)?;
    copy_media(&active_media_dir(&state.media_dir), &folder.join("media")).map_err(to_err)?;

    Ok(folder.to_string_lossy().to_string())
}

fn copy_media(source: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    if !source.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), target.join(entry.file_name())).map_err(|error| {
                std::io::Error::new(error.kind(), format!("{}: {error}", entry.path().display()))
            })?;
        }
    }
    Ok(())
}

// During an incomplete rollback, the preceding library can still be used in place.
fn previous_database_path(db_path: &std::path::Path) -> PathBuf {
    let saved = db_path.parent().unwrap().join(".restore-recovery/kotoba.sqlite3");
    if saved.is_file() { saved } else { db_path.to_path_buf() }
}

fn active_database_path(db_path: &std::path::Path) -> PathBuf {
    let data_dir = db_path.parent().unwrap();
    if data_dir.join(".restore-session-active").is_dir() && !data_dir.join(".restore-completed").exists() {
        data_dir.join(".restore-session.sqlite3")
    } else {
        previous_database_path(db_path)
    }
}

fn active_media_dir(media_dir: &std::path::Path) -> PathBuf {
    let saved = media_dir.parent().unwrap().join(".restore-recovery/media");
    if saved.is_dir() { saved } else { media_dir.to_path_buf() }
}

fn reopen_previous_library(conn: &mut rusqlite::Connection, db_path: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let path = previous_database_path(db_path);
    anyhow::ensure!(path.is_file(), "previous database is missing: {}", path.display());
    let previous = db::open(&path).context("reopening the previous library")?;
    db::count_items(&previous).context("validating the previous library")?;
    // Until the marker is gone the snapshot remains authoritative. Do not
    // switch connections if removing it fails.
    let marker = db_path.parent().unwrap().join(".restore-session-active");
    match std::fs::remove_dir(marker) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    *conn = previous;
    Ok(())
}

// Keep a durable, independent connection while the database files are switched.
// If even reopening the old file fails, the session can keep recording reviews here.
fn prepare_restore_session(conn: &mut rusqlite::Connection, data_dir: &std::path::Path) -> anyhow::Result<()> {
    let snapshot = data_dir.join(".restore-session.sqlite3");
    if snapshot.exists() { std::fs::remove_file(&snapshot)?; }
    remove_sqlite_sidecars(&snapshot)?;
    checkpoint(conn)?;
    conn.execute("VACUUM INTO ?1", [snapshot.to_string_lossy().as_ref()])?;
    let fallback = db::open(&snapshot)?;
    // The marker must exist before this connection can become visible: if
    // marking fails, the original connection remains untouched.
    mark_restore_session_active(data_dir)?;
    drop(std::mem::replace(conn, fallback));
    Ok(())
}

fn cleanup_restore_session(data_dir: &std::path::Path) -> anyhow::Result<()> {
    match std::fs::remove_dir(data_dir.join(".restore-session-active")) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    for path in [data_dir.join(".restore-session.sqlite3")] {
        match std::fs::remove_file(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    remove_sqlite_sidecars(&data_dir.join(".restore-session.sqlite3"))?;
    Ok(())
}

fn mark_restore_session_active(data_dir: &std::path::Path) -> anyhow::Result<()> {
    std::fs::create_dir(data_dir.join(".restore-session-active"))?;
    Ok(())
}

// A flagged snapshot is the authoritative library, including reviews performed
// after a failed rollback. Copy it back before finishing the pending rollback.
fn sync_restore_session(data_dir: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    if !data_dir.join(".restore-session-active").is_dir() { return Ok(()); }
    let snapshot = data_dir.join(".restore-session.sqlite3");
    anyhow::ensure!(snapshot.is_file(), "restore session database is missing");
    let session = db::open(&snapshot)?;
    checkpoint(&session)?;
    drop(session);
    let target = previous_database_path(&data_dir.join("kotoba.sqlite3"));
    anyhow::ensure!(target.is_file(), "previous database is missing: {}", target.display());
    remove_sqlite_sidecars(&target)?;
    std::fs::copy(&snapshot, &target).context("saving reviews from the recovery session")?;
    Ok(())
}

// An existing recovery directory means activation did not commit. The old files are
// moved back one at a time; the procedure is safe to repeat after another interruption.
fn recover_restore(data_dir: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    // A committed marker wins over the session marker. The new library was
    // already activated; the session is just an obsolete safety copy.
    if data_dir.join(".restore-completed").exists() {
        return Ok(());
    }
    sync_restore_session(data_dir)?;
    let recovery = data_dir.join(".restore-recovery");
    if !recovery.exists() {
        return Ok(());
    }
    let old_db = recovery.join("kotoba.sqlite3");
    let live_db = data_dir.join("kotoba.sqlite3");
    if old_db.exists() {
        // The recovered library may have accepted reviews before a previous
        // recovery attempt was interrupted. Include its WAL before moving it.
        let saved = db::open(&old_db).context("opening the saved database")?;
        checkpoint(&saved).context("saving recovered reviews")?;
        drop(saved);
        remove_sqlite_sidecars(&old_db)?;
        remove_sqlite_sidecars(&live_db)?;
        if live_db.exists() {
            std::fs::remove_file(&live_db).context("removing the interrupted database")?;
        }
        std::fs::rename(&old_db, &live_db).context("recovering the previous database")?;
    }
    let old_media = recovery.join("media");
    let live_media = data_dir.join("media");
    if old_media.exists() {
        if live_media.exists() {
            std::fs::remove_dir_all(&live_media).context("removing interrupted media")?;
        }
        std::fs::rename(&old_media, &live_media).context("recovering previous media")?;
    }
    std::fs::remove_dir(&recovery).context("removing the recovery marker")?;
    Ok(())
}

fn remove_sqlite_sidecars(path: &std::path::Path) -> anyhow::Result<()> {
    for suffix in ["sqlite3-wal", "sqlite3-shm"] {
        let sidecar = path.with_extension(suffix);
        match std::fs::remove_file(&sidecar) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn checkpoint(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    let (busy, _, _): (i64, i64, i64) = conn.query_row(
        "PRAGMA wal_checkpoint(TRUNCATE)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    anyhow::ensure!(busy == 0, "database is busy and cannot be checkpointed");
    Ok(())
}

fn restore_library(
    source: &std::path::Path,
    db_path: &std::path::Path,
    media_dir: &std::path::Path,
    conn: &mut rusqlite::Connection,
) -> Result<Settings, String> {
    restore_library_inner(source, db_path, media_dir, conn, || Ok(()))
        .map_err(|error| format!("No se pudo restaurar la copia: {error:#}. Cierra las aplicaciones que puedan estar usando esos archivos y vuelve a intentarlo."))
}

fn restore_library_inner(
    source: &std::path::Path,
    db_path: &std::path::Path,
    media_dir: &std::path::Path,
    conn: &mut rusqlite::Connection,
    after_replacement: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<Settings> {
    use anyhow::Context;
    let data_dir = db_path.parent().context("missing data directory")?;
    if data_dir.join(".restore-recovery").exists() || data_dir.join(".restore-session-active").is_dir() {
        let already_active = data_dir.join(".restore-session-active").is_dir();
        if !already_active {
            prepare_restore_session(conn, data_dir).context("saving a recovery session")?;
        }
        if let Err(error) = recover_restore(data_dir) {
            return Err(error.context("the previous library is usable, but its files are still locked"));
        }
        // Keep the durable session open if reopening the previous file still fails.
        if let Err(error) = reopen_previous_library(conn, db_path) {
            return Err(error);
        }
        cleanup_restore_session(data_dir)?;
    }
    let backup_db = source.join("kotoba.sqlite3");
    anyhow::ensure!(backup_db.is_file(), "la carpeta no contiene kotoba.sqlite3");
    anyhow::ensure!(std::fs::canonicalize(&backup_db)? != std::fs::canonicalize(db_path)?,
        "no se puede restaurar la base de datos activa");
    let stage = tempfile::Builder::new().prefix(".restore-stage-").tempdir_in(data_dir)?;
    let staged_db = stage.path().join("kotoba.sqlite3");
    std::fs::copy(&backup_db, &staged_db).context("reading the backup database")?;
    {
        let test = rusqlite::Connection::open_with_flags(&staged_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .context("opening the backup database")?;
        let integrity: String = test.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        anyhow::ensure!(integrity == "ok", "backup database failed integrity check: {integrity}");
        test.query_row("SELECT COUNT(*) FROM items", [], |_| Ok(()))
            .context("the backup database has no valid items table")?;
    }
    {
        let staged = db::open(&staged_db).context("migrating the backup database")?;
        db::count_items(&staged).context("validating the backup library")?;
        db::load_settings(&staged).context("validating backup settings")?;
        checkpoint(&staged)?;
    }
    remove_sqlite_sidecars(&staged_db)?;
    let backup_media = source.join("media");
    let staged_media = stage.path().join("media");
    // Backups predating media exports leave the existing media untouched.
    let media_source = match std::fs::metadata(&backup_media) {
        Ok(metadata) if metadata.is_dir() => &backup_media,
        Ok(_) => anyhow::bail!("backup media is not a directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => media_dir,
        Err(error) => return Err(error).context("accessing backup audio"),
    };
    copy_media(media_source, &staged_media).context("reading backup audio")?;
    // Always retain a media directory in the recovery journal, even if it was
    // removed externally while the application was running.
    std::fs::create_dir_all(media_dir).context("preparing the current media directory")?;

    let completed = data_dir.join(".restore-completed");
    if completed.exists() {
        std::fs::remove_dir_all(&completed).context("cleaning up a previous restore")?;
    }
    anyhow::ensure!(!data_dir.join(".restore-recovery").exists(),
        "a previous restore requires recovery; restart the application");
    prepare_restore_session(conn, data_dir).context("saving the current library")?;

    let activation = (|| -> anyhow::Result<(rusqlite::Connection, Settings)> {
        remove_sqlite_sidecars(db_path)?;
        let recovery = data_dir.join(".restore-recovery");
        std::fs::create_dir(&recovery)?;
        std::fs::rename(db_path, recovery.join("kotoba.sqlite3"))?;
        if media_dir.exists() {
            std::fs::rename(media_dir, recovery.join("media"))?;
        }
        std::fs::rename(&staged_db, db_path)?;
        std::fs::rename(&staged_media, media_dir)?;
        after_replacement()?;
        let new_conn = db::open(db_path)?;
        db::count_items(&new_conn)?;
        let settings = db::load_settings(&new_conn)?;
        // Renaming the marker commits the pair before its old files are discarded.
        std::fs::rename(&recovery, &completed)?;
        Ok((new_conn, settings))
    })();
    match activation {
        Ok((new_conn, settings)) => {
            *conn = new_conn;
            match cleanup_restore_session(data_dir) {
                Ok(()) => {
                    if let Err(error) = std::fs::remove_dir_all(&completed) {
                        log::warn!("could not remove previous library after restore: {error}");
                    }
                }
                Err(error) => log::warn!("could not remove the restore session: {error}"),
            }
            Ok(settings)
        }
        Err(error) => {
            if let Err(recovery_error) = recover_restore(data_dir) {
                return Err(error.context(format!("the previous library remains usable in a recovery session; recovery is incomplete: {recovery_error:#}")));
            }
            if let Err(reopen_error) = reopen_previous_library(conn, db_path) {
                return Err(error.context(format!("the previous library remains usable in a recovery session; reopening its files failed: {reopen_error:#}")));
            }
            if let Err(cleanup_error) = cleanup_restore_session(data_dir) {
                log::warn!("could not remove the restore session: {cleanup_error}");
            }
            Err(error.context("activating the backup; the previous library was recovered"))
        }
    }
}

#[tauri::command]
fn restore_backup(
    app: tauri::AppHandle,
    state: State<AppState>,
    source: String,
) -> Result<Settings, String> {
    let source = PathBuf::from(source);
    let _operation = AnkiOperation::begin(&state.anki_busy)?;
    let mut conn = state.db.lock().map_err(to_err)?;
    let settings = restore_library(&source, &state.db_path, &state.media_dir, &mut conn)?;
    state.challenges.lock().map_err(to_err)?.clear();
    drop(conn);

    shell::close_popup(&app);
    shell::hide_widget(&app);
    crate::tray::sync_mode(&app, &settings.mode);
    crate::tray::sync_pause(&app, settings.paused);
    shell::apply_mode(&app, &settings.mode);
    let _ = app.emit("settings:changed", &settings);
    let _ = app.emit("library:changed", ());
    log::info!("copia restaurada desde {}", source.display());
    Ok(settings)
}

#[tauri::command]
fn export_history(state: State<AppState>, destination: String) -> Result<String, String> {
    let destination = PathBuf::from(destination);
    if let Some(parent) = destination.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err("La carpeta de destino no existe".to_string());
        }
    }
    log::info!("exportando historial a {}", destination.display());

    let conn = state.db.lock().map_err(to_err)?;
    let mut stmt = conn
        .prepare(
            "SELECT r.answered_at, r.item_id, i.reading, i.meaning, r.direction,
                    r.result, r.quality, r.latency_ms
             FROM review_log r
             JOIN items i ON i.id = r.item_id
             ORDER BY r.answered_at",
        )
        .map_err(to_err)?;
    let mut rows = stmt.query([]).map_err(to_err)?;

    let mut csv = String::from(
        "answered_at,item_id,reading,meaning,direction,result,quality,latency_ms\n",
    );
    while let Some(row) = rows.next().map_err(to_err)? {
        let answered_at: i64 = row.get(0).map_err(to_err)?;
        let item_id: i64 = row.get(1).map_err(to_err)?;
        let reading: String = row.get(2).map_err(to_err)?;
        let meaning: String = row.get(3).map_err(to_err)?;
        let direction: String = row.get(4).map_err(to_err)?;
        let result: i64 = row.get(5).map_err(to_err)?;
        let quality: i64 = row.get(6).map_err(to_err)?;
        let latency_ms: i64 = row.get(7).map_err(to_err)?;

        let answered = chrono::Local
            .timestamp_opt(answered_at, 0)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| answered_at.to_string());

        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{}\n",
            csv_escape(&answered),
            item_id,
            csv_escape(&reading),
            csv_escape(&meaning),
            csv_escape(&direction),
            result,
            quality,
            latency_ms
        ));
    }

    std::fs::write(&destination, csv).map_err(to_err)?;
    Ok(destination.to_string_lossy().to_string())
}

fn csv_escape(value: &str) -> String {
    if value.chars().any(|c| matches!(c, ',' | '"' | '\n' | '\r')) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

#[tauri::command]
fn review_history(
    state: State<AppState>,
    page: Option<i64>,
    per_page: Option<i64>,
    direction: Option<String>,
    result: Option<bool>,
    from_ts: Option<i64>,
    to_ts: Option<i64>,
) -> Result<ReviewHistoryPage, String> {
    let query = ReviewHistoryQuery {
        page: page.unwrap_or(0),
        per_page: per_page.unwrap_or(25),
        direction,
        result,
        from_ts,
        to_ts,
    };
    let conn = state.db.lock().map_err(to_err)?;
    db::review_history(&conn, &query).map_err(to_err)
}

#[tauri::command]
fn practice_now(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mode = {
        let conn = state.db.lock().map_err(to_err)?;
        db::load_settings(&conn).map_err(to_err)?.mode
    };

    // Creating windows from the command thread can block the webview.
    std::thread::spawn(move || match mode.as_str() {
        "widget" => {
            let _ = shell::show_widget(&app);
        }
        "toast" => shell::show_toast(&app),
        _ => {
            let _ = shell::show_popup(&app);
        }
    });
    Ok(())
}

#[tauri::command]
fn close_popup(app: tauri::AppHandle) {
    shell::close_popup(&app);
}

#[tauri::command]
fn hide_widget(app: tauri::AppHandle) {
    shell::hide_widget(&app);
}

#[tauri::command]
fn show_main_window(app: tauri::AppHandle) {
    shell::show_main(&app);
}

#[tauri::command]
fn open_logs(app: tauri::AppHandle) -> Result<(), String> {
    let dir = app.path().app_log_dir().map_err(to_err)?;
    std::fs::create_dir_all(&dir).map_err(to_err)?;
    std::process::Command::new("explorer")
        .arg(&dir)
        .spawn()
        .map_err(to_err)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(feature = "tauri-plugin-wdio-webdriver")]
    let log_target = tauri_plugin_log::TargetKind::Stdout;
    #[cfg(not(feature = "tauri-plugin-wdio-webdriver"))]
    let log_target = tauri_plugin_log::TargetKind::LogDir { file_name: Some("kotoba".into()) };
    let builder = tauri::Builder::default();
    let builder = builder
        // Must go before the other plugins: on Windows and Linux this is what detects a
        // second instance. The first one receives the notice and brings its main window to the front;
        // the second one passes on the arguments and exits without opening the database or the scheduler.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            shell::show_main(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(
            tauri_plugin_log::Builder::new()
                .target(tauri_plugin_log::Target::new(
                    log_target,
                ))
                .level(log::LevelFilter::Info)
                .build(),
        );
    #[cfg(feature = "tauri-plugin-wdio-webdriver")]
    let builder = builder.plugin(tauri_plugin_wdio_webdriver::init());
    #[cfg(feature = "tauri-plugin-wdio")]
    let builder = builder.plugin(tauri_plugin_wdio::init());
    builder.plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .setup(|app| {
            #[cfg(feature = "tauri-plugin-wdio-webdriver")]
            let data_dir = PathBuf::from(std::env::var("KOTOBA_E2E_PROFILE")?);
            #[cfg(not(feature = "tauri-plugin-wdio-webdriver"))]
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            recover_restore(&data_dir)?;
            cleanup_restore_session(&data_dir)?;
            let media_dir = data_dir.join("media");
            std::fs::create_dir_all(&media_dir)?;

            let db_path = data_dir.join("kotoba.sqlite3");
            let conn = db::open(&db_path)?;
            #[cfg(not(feature = "tauri-plugin-wdio-webdriver"))]
            let has_items = db::count_items(&conn)? > 0;
            #[cfg(not(feature = "tauri-plugin-wdio-webdriver"))]
            let settings = db::load_settings(&conn)?;

            app.manage(AppState {
                db: Mutex::new(conn),
                db_path,
                media_dir,
                popup_visible: AtomicBool::new(false),
                widget_visible: AtomicBool::new(false),
                challenges: Mutex::new(std::collections::HashMap::new()),
                anki_busy: AtomicBool::new(false),
            });

            {
                use tauri_plugin_notification::NotificationExt;
                let handle = app.handle().clone();
                app.notification().on_action(move |action| {
                    if action.action_id() == "tap" {
                        let _ = shell::show_popup(&handle);
                    }
                })?;
            }

            tray::setup(app.handle())?;
            scheduler::start(app.handle().clone());
            let anki_app = app.handle().clone();
            std::thread::spawn(move || {
                let origin = std::time::Instant::now();
                loop {
                    anki_schedule_step(|| origin.elapsed(), || { let _ = scheduled_anki_sync(&anki_app); }, std::thread::sleep);
                }
            });

            #[cfg(not(feature = "tauri-plugin-wdio-webdriver"))]
            if !has_items {
                shell::show_main(app.handle());
            } else if settings.mode == "widget" {
                let _ = shell::show_widget(app.handle());
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if matches!(window.label(), "main" | "popup" | "widget") {
                    api.prevent_close();
                    let _ = window.hide();
                    if let Some(state) = window.app_handle().try_state::<AppState>() {
                        match window.label() {
                            "popup" => state.popup_visible.store(false, Ordering::Relaxed),
                            "widget" => state.widget_visible.store(false, Ordering::Relaxed),
                            _ => {}
                        }
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            get_settings,
            check_ankiconnect,
            ankiconnect_selection,
            ankiconnect_last_result,
            ankiconnect_decks,
            inspect_ankiconnect,
            preview_ankiconnect_replacement,
            replace_ankiconnect_import,
            import_ankiconnect,
            synchronize_ankiconnect,
            #[cfg(feature = "tauri-plugin-wdio-webdriver")]
            e2e_scheduled_anki_sync,
            inspect_ankiconnect_mappings,
            review_ankiconnect_mappings,
            ankiconnect_conflicts,
            ankiconnect_collisions,
            resolve_ankiconnect_collision,
            resolve_ankiconnect_conflict,
            set_ankiconnect_decks,
            update_settings,
            get_stats,
            import_deck,
            inspect_import,
            next_challenge,
            submit_answer,
            get_audio,
            reset_progress,
            clear_library,
            export_backup,
            restore_backup,
            export_history,
            review_history,
            practice_now,
            close_popup,
            hide_widget,
            show_main_window,
            open_logs,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    #[test]
    fn answer_uses_the_word_shown_before_a_content_change() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&mut conn).unwrap();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('a', 'neko', 'cat', 'cat', 'neko|cat', 0)", []).unwrap();
        let item = crate::db::item_by_id(&conn, 1).unwrap();
        let challenge = crate::models::Challenge { item, direction: "jp_to_es".into(), due_count: 0, new_count: 0, next_due_seconds: None };
        let mut displayed = std::collections::HashMap::from([("main".to_string(), challenge)]);
        conn.execute("UPDATE items SET meaning = 'dog' WHERE id = 1", []).unwrap();
        let shown = super::take_challenge(&mut displayed, "main", 1, "jp_to_es").unwrap();
        assert!(crate::text::check_jp_to_es("cat", &shown));
        assert!(!crate::text::check_jp_to_es("dog", &shown));
        assert!(super::take_challenge(&mut displayed, "main", 1, "jp_to_es").is_none());
    }
    use super::*;
    use std::fs;

    #[test]
    fn alternates_against_the_last_direction() {
        assert_eq!(alternate_direction(Some("jp_to_es")), "es_to_jp");
        assert_eq!(alternate_direction(Some("es_to_jp")), "jp_to_es");
    }

    #[test]
    fn alternate_defaults_to_japanese_to_spanish() {
        assert_eq!(alternate_direction(None), "jp_to_es");
        assert_eq!(alternate_direction(Some("")), "jp_to_es");
        assert_eq!(alternate_direction(Some("unknown")), "jp_to_es");
    }

    #[test]
    fn fast_correct_answers_get_top_quality() {
        assert_eq!(review_quality(true, "四", 0), 5);
        assert_eq!(review_quality(true, "四", 5_000), 5);
    }

    #[test]
    fn slow_correct_answers_lose_one_point() {
        assert_eq!(review_quality(true, "四", 5_001), 4);
        assert_eq!(review_quality(true, "四", 60_000), 4);
    }

    #[test]
    fn empty_wrong_answers_get_lowest_quality() {
        assert_eq!(review_quality(false, "", 1_000), 1);
        assert_eq!(review_quality(false, "   ", 1_000), 1);
        assert_eq!(review_quality(false, "\n\t", 1_000), 1);
    }

    #[test]
    fn wrong_answers_get_quality_two() {
        assert_eq!(review_quality(false, "ご", 1_000), 2);
        assert_eq!(review_quality(false, "ご", 60_000), 2);
    }

    #[test]
    fn correct_answer_wins_over_empty_check() {
        assert_eq!(review_quality(true, "", 1_000), 5);
    }

    #[test]
    fn csv_escape_keeps_simple_values() {
        assert_eq!(csv_escape("escuela"), "escuela");
        assert_eq!(csv_escape(""), "");
        assert_eq!(csv_escape("日本語"), "日本語");
    }

    #[test]
    fn csv_escape_quotes_separators_and_newlines() {
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("a\nb"), "\"a\nb\"");
        assert_eq!(csv_escape("a\rb"), "\"a\rb\"");
    }

    #[test]
    fn csv_escape_doubles_inner_quotes() {
        assert_eq!(csv_escape("decir \"hola\""), "\"decir \"\"hola\"\"\"");
    }

    fn library_fixture(dir: &std::path::Path, word: &str, limit: i64, audio: &[u8]) -> rusqlite::Connection {
        fs::create_dir_all(dir.join("media")).unwrap();
        let conn = db::open(&dir.join("kotoba.sqlite3")).unwrap();
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at, audio_file) VALUES (?1, ?1, ?1, ?1, ?1, 0, 'audio.mp3')", [word]).unwrap();
        conn.execute("INSERT INTO review_log (item_id, shown_at, answered_at, result, direction) VALUES (1, ?1, ?1, 1, 'jp_to_es')", [limit]).unwrap();
        let mut settings = db::load_settings(&conn).unwrap();
        settings.new_per_day = limit;
        db::save_settings(&conn, &settings).unwrap();
        fs::write(dir.join("media/audio.mp3"), audio).unwrap();
        conn
    }

    fn assert_library(conn: &rusqlite::Connection, dir: &std::path::Path, word: &str, limit: i64, audio: &[u8]) {
        assert_eq!(conn.query_row("SELECT reading FROM items", [], |row| row.get::<_, String>(0)).unwrap(), word);
        assert_eq!(conn.query_row("SELECT answered_at FROM review_log", [], |row| row.get::<_, i64>(0)).unwrap(), limit);
        assert_eq!(db::load_settings(conn).unwrap().new_per_day, limit);
        assert_eq!(fs::read(dir.join("media/audio.mp3")).unwrap(), audio);
    }

    #[test]
    fn restore_recovers_after_activation_failure_and_can_retry() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        let db_path = live.join("kotoba.sqlite3");
        let media = live.join("media");
        let result = restore_library_inner(&backup, &db_path, &media, &mut conn, || anyhow::bail!("activation failure"));
        assert!(result.is_err());
        assert_library(&conn, &live, "live", 7, b"live");
        restore_library(&backup, &db_path, &media, &mut conn).unwrap();
        assert_library(&conn, &live, "backup", 0, b"backup");
    }

    #[test]
    fn interrupted_activation_recovers_library_on_next_launch() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        let db_path = live.join("kotoba.sqlite3");
        let media = live.join("media");
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = restore_library_inner(&backup, &db_path, &media, &mut conn, || panic!("interrupted"));
        }));
        drop(conn);
        recover_restore(&live).unwrap();
        cleanup_restore_session(&live).unwrap();
        let conn = db::open(&db_path).unwrap();
        assert_library(&conn, &live, "live", 7, b"live");
        recover_restore(&live).unwrap();
    }

    #[test]
    fn older_backup_without_media_keeps_available_audio() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        fs::remove_dir_all(backup.join("media")).unwrap();
        restore_library(&backup, &live.join("kotoba.sqlite3"), &live.join("media"), &mut conn).unwrap();
        assert_library(&conn, &live, "backup", 0, b"live");
    }

    #[test]
    fn restores_and_migrates_an_older_database() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        let old = library_fixture(&backup, "backup", 0, b"backup");
        old.execute_batch("ALTER TABLE srs_state DROP COLUMN max_interval_minutes; PRAGMA user_version = 4;").unwrap();
        drop(old);
        restore_library(&backup, &live.join("kotoba.sqlite3"), &live.join("media"), &mut conn).unwrap();
        assert_library(&conn, &live, "backup", 0, b"backup");
        assert_eq!(conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0)).unwrap(), 5);
    }

    #[test]
    fn committed_restore_takes_precedence_over_a_stale_session_marker() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let old = dir.path().join("old");
        let conn = library_fixture(&live, "backup", 0, b"backup");
        let previous = library_fixture(&old, "live", 7, b"live");
        drop(previous);
        fs::copy(old.join("kotoba.sqlite3"), live.join(".restore-session.sqlite3")).unwrap();
        fs::create_dir(live.join(".restore-session-active")).unwrap();
        fs::create_dir(live.join(".restore-completed")).unwrap();
        let db_path = live.join("kotoba.sqlite3");
        assert_eq!(active_database_path(&db_path), db_path);
        drop(conn);
        recover_restore(&live).unwrap();
        cleanup_restore_session(&live).unwrap();
        let conn = db::open(&db_path).unwrap();
        assert_library(&conn, &live, "backup", 0, b"backup");
    }

    #[test]
    fn failure_to_mark_recovery_session_keeps_live_connection() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        fs::write(live.join(".restore-session-active"), b"blocked").unwrap();
        let db_path = live.join("kotoba.sqlite3");
        let media = live.join("media");
        assert!(restore_library(&backup, &db_path, &media, &mut conn).is_err());
        assert_library(&conn, &live, "live", 7, b"live");
        assert_eq!(active_database_path(&db_path), db_path);
    }

    #[cfg(windows)]
    #[test]
    fn locked_previous_database_uses_durable_recovery_session() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        let db_path = live.join("kotoba.sqlite3");
        let media = live.join("media");
        let mut locked = None;
        let result = restore_library_inner(&backup, &db_path, &media, &mut conn, || {
            locked = Some(fs::OpenOptions::new().read(true).share_mode(0)
                .open(live.join(".restore-recovery/kotoba.sqlite3"))?);
            anyhow::bail!("activation failure")
        });
        assert!(result.is_err());
        assert!(live.join(".restore-session-active").is_dir());
        assert_eq!(db::load_settings(&conn).unwrap().new_per_day, 7);
        assert_eq!(fs::read(active_media_dir(&media).join("audio.mp3")).unwrap(), b"live");
        let mut settings = db::load_settings(&conn).unwrap();
        settings.new_per_day = 9;
        db::save_settings(&conn, &settings).unwrap();
        assert!(restore_library(&backup, &db_path, &media, &mut conn).is_err());
        assert_eq!(db::load_settings(&conn).unwrap().new_per_day, 9);
        drop(locked);
        // Simulate exit before retry: startup must retain the change made while
        // the original database was locked.
        drop(conn);
        recover_restore(&live).unwrap();
        cleanup_restore_session(&live).unwrap();
        let mut conn = db::open(&db_path).unwrap();
        assert_eq!(conn.query_row("SELECT reading FROM items", [], |row| row.get::<_, String>(0)).unwrap(), "live");
        assert_eq!(conn.query_row("SELECT answered_at FROM review_log", [], |row| row.get::<_, i64>(0)).unwrap(), 7);
        assert_eq!(fs::read(media.join("audio.mp3")).unwrap(), b"live");
        assert_eq!(db::load_settings(&conn).unwrap().new_per_day, 9);
        restore_library(&backup, &db_path, &media, &mut conn).unwrap();
        assert_library(&conn, &live, "backup", 0, b"backup");
    }

    #[cfg(windows)]
    #[test]
    fn recovery_session_can_retry_without_restart() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        let db_path = live.join("kotoba.sqlite3");
        let media = live.join("media");
        let mut locked = None;
        assert!(restore_library_inner(&backup, &db_path, &media, &mut conn, || {
            locked = Some(fs::OpenOptions::new().read(true).share_mode(0)
                .open(live.join(".restore-recovery/kotoba.sqlite3"))?);
            anyhow::bail!("activation failure")
        }).is_err());
        let mut settings = db::load_settings(&conn).unwrap();
        settings.new_per_day = 9;
        db::save_settings(&conn, &settings).unwrap();
        drop(locked);
        // Recovery completes first; the missing source then leaves the recovered
        // library available in the very same connection.
        assert!(restore_library(&dir.path().join("missing"), &db_path, &media, &mut conn).is_err());
        assert_eq!(db::load_settings(&conn).unwrap().new_per_day, 9);
        assert_eq!(fs::read(media.join("audio.mp3")).unwrap(), b"live");
        restore_library(&backup, &db_path, &media, &mut conn).unwrap();
        assert_library(&conn, &live, "backup", 0, b"backup");
    }

    #[cfg(windows)]
    #[test]
    fn locked_replacement_during_rollback_keeps_previous_library_usable() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        let db_path = live.join("kotoba.sqlite3");
        let media = live.join("media");
        let mut locked = None;
        let result = restore_library_inner(&backup, &db_path, &media, &mut conn, || {
            locked = Some(fs::OpenOptions::new().read(true).share_mode(0).open(media.join("audio.mp3"))?);
            anyhow::bail!("activation failure")
        });
        assert!(result.is_err());
        assert_eq!(db::load_settings(&conn).unwrap().new_per_day, 7);
        assert_eq!(fs::read(active_media_dir(&media).join("audio.mp3")).unwrap(), b"live");
        let mut settings = db::load_settings(&conn).unwrap();
        settings.new_per_day = 9;
        db::save_settings(&conn, &settings).unwrap();
        assert!(restore_library(&backup, &db_path, &media, &mut conn).is_err());
        assert_eq!(db::load_settings(&conn).unwrap().new_per_day, 9);
        drop(locked);
        restore_library(&backup, &db_path, &media, &mut conn).unwrap();
        assert_library(&conn, &live, "backup", 0, b"backup");
    }

    #[cfg(windows)]
    #[test]
    fn locked_backup_audio_preserves_live_library_and_allows_retry() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        let backup = dir.path().join("backup");
        let db_path = live.join("kotoba.sqlite3");
        let mut conn = library_fixture(&live, "live", 7, b"live");
        drop(library_fixture(&backup, "backup", 0, b"backup"));
        let locked = fs::OpenOptions::new().read(true).share_mode(0)
            .open(backup.join("media/audio.mp3")).unwrap();

        let error = restore_library(&backup, &db_path, &live.join("media"), &mut conn).unwrap_err();
        assert!(error.contains("audio.mp3"));
        assert!(error.contains("vuelve a intentarlo"));
        assert_library(&conn, &live, "live", 7, b"live");
        drop(locked);
        restore_library(&backup, &db_path, &live.join("media"), &mut conn).unwrap();
        assert_library(&conn, &live, "backup", 0, b"backup");
    }

    #[test]
    fn copy_media_copies_top_level_files() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("a.mp3"), b"audio").unwrap();
        fs::write(source.join("b.png"), b"image").unwrap();

        copy_media(&source, &target).unwrap();

        assert_eq!(fs::read(target.join("a.mp3")).unwrap(), b"audio");
        assert_eq!(fs::read(target.join("b.png")).unwrap(), b"image");
    }

    #[test]
    fn copy_media_skips_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested").join("c.mp3"), b"audio").unwrap();
        fs::write(source.join("top.mp3"), b"audio").unwrap();

        copy_media(&source, &target).unwrap();

        assert!(target.join("top.mp3").is_file());
        assert!(!target.join("nested").exists());
    }

    #[test]
    fn copy_media_handles_missing_source() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");

        copy_media(&dir.path().join("missing"), &target).unwrap();

        assert!(target.is_dir());
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn copy_media_creates_nested_target() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("a").join("b");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("x.mp3"), b"audio").unwrap();

        copy_media(&source, &target).unwrap();

        assert_eq!(fs::read(target.join("x.mp3")).unwrap(), b"audio");
    }
}
