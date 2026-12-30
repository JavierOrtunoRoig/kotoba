use crate::models::{
    Achievement, Item, ReviewHistoryPage, ReviewHistoryQuery, ReviewLogEntry, Settings, Stats,
};
use anyhow::Result;
use chrono::{Local, NaiveDate, TimeZone};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Learning intervals before entering the SM-2 cycle.
const LEARNING_INTERVAL_MINUTES: i64 = 10;
const FIRST_REVIEW_INTERVAL_MINUTES: i64 = 1440;
pub const MAX_QUALITY: u8 = 5;

/// Maximum interval: 10 years, to avoid absurd intervals and overflows.
const MAX_INTERVAL_MINUTES: i64 = 3650 * 1440;
const DAY_MINUTES: i64 = 1440;
const MATURE_MINUTES: i64 = 21 * DAY_MINUTES;

/// Stackable streak savers.
pub const MAX_STREAK_SAVERS: i64 = 2;

/// Computes the next SM-2 state.
///
/// `quality`: 0-5 (5 = fast correct, 4 = correct, 2 = wrong, 1 = don't know).
/// Returns `(reps, interval_minutes, ease)`.
///
/// The learning ladder has two steps: 10 minutes and 1 day. Each correct answer climbs at most one
/// step, and the interval is only multiplied by `ease` once there is a real daily interval. Practicing
/// a word several times in a row before it is due does not push it to days.
pub fn sm2_next(
    quality: u8,
    reps: i64,
    interval_minutes: i64,
    ease: f64,
) -> (i64, i64, f64) {
    let q = quality.min(MAX_QUALITY) as f64;
    let ease = (ease + (0.1 - (5.0 - q) * (0.08 + (5.0 - q) * 0.02))).max(1.3);

    if quality < 3 {
        return (0, LEARNING_INTERVAL_MINUTES, ease);
    }

    // Learning step: until there is a daily interval, it only advances to the next step.
    if interval_minutes < FIRST_REVIEW_INTERVAL_MINUTES {
        if interval_minutes < LEARNING_INTERVAL_MINUTES {
            return (reps + 1, LEARNING_INTERVAL_MINUTES, ease);
        }
        return (reps + 1, FIRST_REVIEW_INTERVAL_MINUTES, ease);
    }

    let days = (interval_minutes as f64 / 1440.0) * ease;
    let interval = (days * 1440.0).round().max(1440.0) as i64;
    (reps + 1, interval.min(MAX_INTERVAL_MINUTES), ease)
}

/// XP per correct answer based on the SM-2 quality. A wrong answer gives no XP.
pub fn xp_for_quality(quality: u8) -> i64 {
    match quality {
        5 => 3,
        4 => 2,
        3 => 1,
        _ => 0,
    }
}

/// Absolute XP thresholds for each level.
const LEVEL_THRESHOLDS: [i64; 12] = [
    0, 80, 200, 380, 650, 1000, 1450, 2000, 2700, 3500, 4500, 5800,
];

/// Name of the level tier. Adds context without introducing new mechanics.
pub fn level_title(level: i64) -> &'static str {
    match level {
        1..=2 => "Semilla",
        3..=4 => "Brote",
        5..=6 => "Raíz",
        7..=8 => "Rama",
        9..=10 => "Árbol",
        _ => "Bosque",
    }
}

pub fn level_for_xp(xp: i64) -> i64 {
    LEVEL_THRESHOLDS
        .iter()
        .rposition(|threshold| xp >= *threshold)
        .map(|index| index as i64 + 1)
        .unwrap_or(1)
}

/// Returns `(level, progress 0-100, XP for the next level)`.
pub fn level_progress(xp: i64) -> (i64, f64, Option<i64>) {
    let level = level_for_xp(xp);
    let current = LEVEL_THRESHOLDS[(level - 1) as usize];
    let next = LEVEL_THRESHOLDS.get(level as usize).copied();
    let progress = match next {
        Some(next) => {
            let span = (next - current).max(1) as f64;
            ((xp - current) as f64 / span * 100.0).clamp(0.0, 100.0)
        }
        None => 100.0,
    };
    (level, progress, next)
}

pub struct ReviewOutcome {
    pub next_interval_minutes: i64,
    pub xp_gained: i64,
    pub xp_total: i64,
    pub level: i64,
    pub leveled_up: bool,
}

/// Metric that drives each achievement.
#[derive(Clone, Copy)]
enum AchievementMetric {
    Reviews,
    MatureWords,
    Streak,
    LessonsMastered,
    Level,
    WeeklyGoals,
}

struct AchievementDef {
    key: &'static str,
    title: &'static str,
    description: &'static str,
    metric: AchievementMetric,
    target: i64,
}

/// Achievement catalog. The order is the presentation order.
const ACHIEVEMENT_CATALOG: [AchievementDef; 16] = [
    AchievementDef {
        key: "first_step",
        title: "Primer paso",
        description: "Completa tu primer repaso.",
        metric: AchievementMetric::Reviews,
        target: 1,
    },
    AchievementDef {
        key: "reviews_25",
        title: "Calentando",
        description: "Completa 25 repasos.",
        metric: AchievementMetric::Reviews,
        target: 25,
    },
    AchievementDef {
        key: "reviews_100",
        title: "Cien repasos",
        description: "Completa 100 repasos.",
        metric: AchievementMetric::Reviews,
        target: 100,
    },
    AchievementDef {
        key: "reviews_250",
        title: "Constancia",
        description: "Completa 250 repasos.",
        metric: AchievementMetric::Reviews,
        target: 250,
    },
    AchievementDef {
        key: "reviews_500",
        title: "Medio millar",
        description: "Completa 500 repasos.",
        metric: AchievementMetric::Reviews,
        target: 500,
    },
    AchievementDef {
        key: "mastered_1",
        title: "Primera semilla",
        description: "Consigue una palabra madura con un intervalo de 21 días o más.",
        metric: AchievementMetric::MatureWords,
        target: 1,
    },
    AchievementDef {
        key: "mastered_10",
        title: "Diez semillas",
        description: "Consigue 10 palabras maduras.",
        metric: AchievementMetric::MatureWords,
        target: 10,
    },
    AchievementDef {
        key: "mastered_25",
        title: "Veinticinco semillas",
        description: "Consigue 25 palabras maduras.",
        metric: AchievementMetric::MatureWords,
        target: 25,
    },
    AchievementDef {
        key: "mastered_50",
        title: "Cincuenta semillas",
        description: "Consigue 50 palabras maduras.",
        metric: AchievementMetric::MatureWords,
        target: 50,
    },
    AchievementDef {
        key: "streak_3",
        title: "Tres días",
        description: "Repasa 3 días seguidos.",
        metric: AchievementMetric::Streak,
        target: 3,
    },
    AchievementDef {
        key: "streak_7",
        title: "Una semana",
        description: "Repasa 7 días seguidos.",
        metric: AchievementMetric::Streak,
        target: 7,
    },
    AchievementDef {
        key: "streak_30",
        title: "Un mes",
        description: "Repasa 30 días seguidos.",
        metric: AchievementMetric::Streak,
        target: 30,
    },
    AchievementDef {
        key: "lesson_1",
        title: "Lección dominada",
        description: "Domina una lección sin palabras nuevas y con el porcentaje requerido de palabras maduras.",
        metric: AchievementMetric::LessonsMastered,
        target: 1,
    },
    AchievementDef {
        key: "lesson_5",
        title: "Cinco lecciones",
        description: "Domina cinco lecciones sin palabras nuevas y con el porcentaje requerido de palabras maduras.",
        metric: AchievementMetric::LessonsMastered,
        target: 5,
    },
    AchievementDef {
        key: "level_5",
        title: "Nivel 5",
        description: "Alcanza el nivel 5.",
        metric: AchievementMetric::Level,
        target: 5,
    },
    AchievementDef {
        key: "weekly_goal_1",
        title: "Objetivo cumplido",
        description: "Completa un objetivo semanal.",
        metric: AchievementMetric::WeeklyGoals,
        target: 1,
    },
];

pub fn open(path: &Path) -> Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    migrate(&mut conn)?;
    Ok(conn)
}

pub fn migrate(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS items (
            id           INTEGER PRIMARY KEY AUTOINCREMENT,
            source_uid   TEXT NOT NULL UNIQUE,
            kanji        TEXT,
            reading      TEXT NOT NULL,
            meaning      TEXT NOT NULL,
            meaning_plain TEXT NOT NULL,
            kanji_gloss  TEXT,
            audio_file   TEXT,
            lesson       TEXT NOT NULL DEFAULT '',
            category     TEXT NOT NULL DEFAULT '',
            tags         TEXT NOT NULL DEFAULT '',
            is_pattern   INTEGER NOT NULL DEFAULT 0,
            irregular    INTEGER NOT NULL DEFAULT 0,
            dedup_key    TEXT NOT NULL UNIQUE,
            created_at   INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS item_sources (
            item_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
            source_uid  TEXT NOT NULL,
            lesson      TEXT NOT NULL DEFAULT '',
            category    TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (item_id, source_uid)
        );

        CREATE TABLE IF NOT EXISTS retired_sources (
            source_uid TEXT PRIMARY KEY
        );

        CREATE TABLE IF NOT EXISTS anki_source_content (
            source_uid TEXT NOT NULL,
            item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
            content TEXT NOT NULL,
            PRIMARY KEY (item_id, source_uid)
        );

        CREATE TABLE IF NOT EXISTS anki_source_choices (
            item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
            source_uid TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS archived_anki_words (
            item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
            survivor_item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
            original_source_uid TEXT NOT NULL,
            original_dedup_key TEXT NOT NULL,
            archived_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS study_resets (
            item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
            after_review_id INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS review_log (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            item_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
            shown_at    INTEGER NOT NULL,
            answered_at INTEGER,
            result      INTEGER NOT NULL,
            quality     INTEGER NOT NULL DEFAULT 0,
            latency_ms  INTEGER NOT NULL DEFAULT 0,
            direction   TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS srs_state (
            item_id          INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
            interval_minutes INTEGER NOT NULL DEFAULT 10,
            ease             REAL NOT NULL DEFAULT 2.5,
            due_at           INTEGER NOT NULL DEFAULT 0,
            reps             INTEGER NOT NULL DEFAULT 0,
            lapses           INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS settings (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS profile (
            id                INTEGER PRIMARY KEY CHECK (id = 1),
            xp_total          INTEGER NOT NULL DEFAULT 0,
            level             INTEGER NOT NULL DEFAULT 1,
            streak_best       INTEGER NOT NULL DEFAULT 0,
            weekly_goals_done INTEGER NOT NULL DEFAULT 0,
            streak_savers     INTEGER NOT NULL DEFAULT 0
        );

        INSERT OR IGNORE INTO profile (id, xp_total, level, streak_best)
        VALUES (1, 0, 1, 0);

        CREATE TABLE IF NOT EXISTS achievements (
            key         TEXT PRIMARY KEY,
            unlocked_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS streak_repairs (
            day        TEXT PRIMARY KEY,
            created_at INTEGER NOT NULL
        );

        CREATE VIEW IF NOT EXISTS eligible_items AS
        SELECT i.* FROM items i
        WHERE (EXISTS (SELECT 1 FROM item_sources src WHERE src.item_id = i.id AND NOT EXISTS (SELECT 1 FROM retired_sources retired WHERE retired.source_uid = src.source_uid)) OR NOT EXISTS (SELECT 1 FROM item_sources src WHERE src.item_id = i.id));

        CREATE INDEX IF NOT EXISTS idx_srs_due ON srs_state(due_at);
        CREATE INDEX IF NOT EXISTS idx_review_answered ON review_log(answered_at);
        CREATE INDEX IF NOT EXISTS idx_review_item ON review_log(item_id);
        CREATE INDEX IF NOT EXISTS idx_items_pattern ON items(is_pattern);
        CREATE INDEX IF NOT EXISTS idx_item_sources_uid ON item_sources(source_uid);
        "#,
    )?;

    // Incremental migrations. `user_version` starts at 0 in new and old databases.
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < 1 {
        ensure_column(conn, "review_log", "quality", "INTEGER NOT NULL DEFAULT 0")?;
        conn.pragma_update(None, "user_version", 1)?;
    }
    if version < 2 {
        let current = streak_days(conn)?;
        conn.execute(
            "UPDATE profile SET streak_best = MAX(streak_best, ?1) WHERE id = 1",
            [current],
        )?;
        conn.pragma_update(None, "user_version", 2)?;
    }
    if version < 3 {
        ensure_column(
            conn,
            "profile",
            "weekly_goals_done",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        conn.pragma_update(None, "user_version", 3)?;
    }
    if version < 4 {
        ensure_column(conn, "profile", "streak_savers", "INTEGER NOT NULL DEFAULT 0")?;
        conn.pragma_update(None, "user_version", 4)?;
    }
    if version < 5 {
        let tx = conn.transaction()?;
        ensure_column(&tx, "srs_state", "max_interval_minutes", "INTEGER NOT NULL DEFAULT 0")?;
        tx.execute("UPDATE srs_state SET max_interval_minutes = interval_minutes", [])?;
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
    }

    if version < 6 {
        let tx = conn.transaction()?;
        ensure_column(&tx, "profile", "last_reward_week", "INTEGER")?;
        tx.pragma_update(None, "user_version", 6)?;
        tx.commit()?;
    }

    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
        params![table, column],
        |row| row.get(0),
    )?;
    if exists == 0 {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"))?;
    }
    Ok(())
}

pub fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn today_start_ts() -> i64 {
    let now = Local::now();
    let start = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).single())
        .unwrap_or(now);
    start.timestamp()
}

/// Monday at 00:00 local time.
pub fn week_start_ts() -> i64 {
    use chrono::Datelike;

    let today = Local::now().date_naive();
    let days_from_monday = today.weekday().num_days_from_monday() as i64;
    let monday = today - chrono::Duration::days(days_from_monday);
    monday
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).single())
        .map(|dt| dt.timestamp())
        .unwrap_or_else(today_start_ts)
}

pub fn reviews_since(conn: &Connection, since: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM review_log WHERE answered_at >= ?1",
        [since],
        |row| row.get(0),
    )?)
}

pub fn reviews_this_week(conn: &Connection) -> Result<i64> {
    reviews_since(conn, week_start_ts())
}

pub fn profile(conn: &Connection) -> Result<(i64, i64, i64)> {
    Ok(conn.query_row(
        "SELECT xp_total, level, streak_best FROM profile WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

pub fn weekly_goals_done(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT weekly_goals_done FROM profile WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

pub fn streak_savers(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT streak_savers FROM profile WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

/// Adds a streak saver if the maximum has not been reached. Returns whether it was added.
pub fn add_streak_saver(conn: &Connection) -> Result<bool> {
    let current = streak_savers(conn)?;
    if current >= MAX_STREAK_SAVERS {
        return Ok(false);
    }
    conn.execute(
        "UPDATE profile SET streak_savers = streak_savers + 1 WHERE id = 1",
        [],
    )?;
    Ok(true)
}

pub fn streak_repairs_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM streak_repairs", [], |row| {
        row.get(0)
    })?)
}

/// Days with activity: real reviews plus days repaired with a streak saver.
fn active_days(conn: &Connection) -> Result<HashSet<NaiveDate>> {
    let mut stmt = conn.prepare(
        "SELECT day FROM (
             SELECT DISTINCT date(answered_at, 'unixepoch', 'localtime') AS day
             FROM review_log WHERE answered_at IS NOT NULL
             UNION
             SELECT day FROM streak_repairs
         )",
    )?;
    let days = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .filter_map(|row| row.ok())
        .filter_map(|value| NaiveDate::parse_from_str(&value, "%Y-%m-%d").ok())
        .collect();
    Ok(days)
}

fn day_ts(date: NaiveDate) -> Option<i64> {
    date.and_hms_opt(12, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).single())
        .map(|dt| dt.timestamp())
}

/// Repairs at most the most recent gap in the streak using a streak saver.
///
/// Only acts if there is a missed day between the current streak and earlier activity.
/// Returns the repaired day.
pub fn maintain_streak(conn: &Connection, enabled: bool) -> Result<Option<String>> {
    if !enabled || streak_savers(conn)? <= 0 {
        return Ok(None);
    }

    let days = active_days(conn)?;
    if days.is_empty() {
        return Ok(None);
    }

    let today = Local::now().date_naive();
    let mut cursor = if days.contains(&today) {
        today
    } else {
        match today.pred_opt() {
            Some(yesterday) if days.contains(&yesterday) => yesterday,
            _ => return Ok(None),
        }
    };

    while days.contains(&cursor) {
        match cursor.pred_opt() {
            Some(previous) => cursor = previous,
            None => return Ok(None),
        }
    }

    let has_older_activity = cursor
        .pred_opt()
        .map(|date| days.contains(&date))
        .unwrap_or(false);
    if !has_older_activity {
        return Ok(None);
    }

    let Some(repaired_at) = day_ts(cursor) else {
        return Ok(None);
    };
    let day = cursor.format("%Y-%m-%d").to_string();
    conn.execute(
        "INSERT OR IGNORE INTO streak_repairs (day, created_at) VALUES (?1, ?2)",
        params![day, repaired_at],
    )?;
    conn.execute(
        "UPDATE profile SET streak_savers = MAX(streak_savers - 1, 0) WHERE id = 1",
        [],
    )?;
    let current = streak_days(conn)?;
    conn.execute(
        "UPDATE profile SET streak_best = MAX(streak_best, ?1) WHERE id = 1",
        [current],
    )?;
    Ok(Some(day))
}

/// Adds one completed weekly goal. Called when the threshold is crossed.
/// None means already rewarded. Some(false) counts the goal with a full saver inventory.
pub fn award_weekly_goal(conn: &mut Connection, week: i64) -> Result<Option<bool>> {
    let tx = conn.transaction()?;
    let updated = tx.execute(
        "UPDATE profile
         SET weekly_goals_done = weekly_goals_done + 1, last_reward_week = ?1
         WHERE id = 1 AND (last_reward_week IS NULL OR last_reward_week < ?1)",
        [week],
    )?;
    if updated == 0 {
        return Ok(None);
    }
    let earned = add_streak_saver(&tx)?;
    tx.commit()?;
    Ok(Some(earned))
}

/// Full catalog with current progress and whether it is already unlocked.
pub fn achievements(conn: &Connection, mastery_percent: i64, include_patterns: bool) -> Result<Vec<Achievement>> {
    let (xp_total, _stored_level, stored_best) = profile(conn).unwrap_or((0, 1, 0));
    let level = level_for_xp(xp_total);
    let total_reviews: i64 =
        conn.query_row("SELECT COUNT(*) FROM review_log", [], |row| row.get(0))?;
    let mature_words: i64 = conn.query_row(
        "SELECT COUNT(*) FROM srs_state s JOIN eligible_items i ON i.id = s.item_id WHERE s.interval_minutes >= ?1 AND (?2 OR i.is_pattern = 0)",
        params![MATURE_MINUTES, include_patterns],
        |row| row.get(0),
    )?;
    let streak_best = stored_best.max(streak_days(conn)?);
    let lessons_mastered = lessons(conn, mastery_percent, include_patterns)?
        .iter()
        .filter(|lesson| lesson.is_dominated)
        .count() as i64;
    let weekly_goals = weekly_goals_done(conn)?;

    let mut unlocked_stmt = conn.prepare("SELECT key, unlocked_at FROM achievements")?;
    let unlocked: HashMap<String, i64> = unlocked_stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?
        .filter_map(|row| row.ok())
        .collect();

    let mut out = Vec::with_capacity(ACHIEVEMENT_CATALOG.len());
    for def in ACHIEVEMENT_CATALOG.iter() {
        let value = match def.metric {
            AchievementMetric::Reviews => total_reviews,
            AchievementMetric::MatureWords => mature_words,
            AchievementMetric::Streak => streak_best,
            AchievementMetric::LessonsMastered => lessons_mastered,
            AchievementMetric::Level => level,
            AchievementMetric::WeeklyGoals => weekly_goals,
        };
        let unlocked_at = unlocked.get(def.key).copied();
        out.push(Achievement {
            key: def.key.to_string(),
            title: def.title.to_string(),
            description: def.description.to_string(),
            unlocked: unlocked_at.is_some(),
            unlocked_at,
            progress: value.clamp(0, def.target),
            target: def.target,
        });
    }
    Ok(out)
}

/// Unlocks achievements that already meet their target and returns only the new ones.
pub fn sync_achievements(conn: &Connection, mastery_percent: i64, include_patterns: bool) -> Result<Vec<Achievement>> {
    let now = now_ts();
    let mut newly = Vec::new();
    for mut achievement in achievements(conn, mastery_percent, include_patterns)? {
        if !achievement.unlocked && achievement.progress >= achievement.target {
            conn.execute(
                "INSERT OR IGNORE INTO achievements (key, unlocked_at) VALUES (?1, ?2)",
                params![achievement.key, now],
            )?;
            achievement.unlocked = true;
            achievement.unlocked_at = Some(now);
            newly.push(achievement);
        }
    }
    Ok(newly)
}

pub fn count_items(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COUNT(*) FROM eligible_items", [], |row| row.get(0))?)
}

pub fn load_settings(conn: &Connection) -> Result<Settings> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = 'settings'", [], |row| {
            row.get(0)
        })
        .optional()?;
    let settings = raw
        .and_then(|json| serde_json::from_str::<Settings>(&json).ok())
        .unwrap_or_default()
        .sanitize();
    Ok(settings)
}

pub fn save_settings(conn: &Connection, settings: &Settings) -> Result<Settings> {
    let settings = settings.clone().sanitize();
    let json = serde_json::to_string(&settings)?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('settings', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [json],
    )?;
    Ok(settings)
}

fn map_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    let audio_file: Option<String> = row.get(9)?;
    Ok(Item {
        id: row.get(0)?,
        kanji: row.get(1)?,
        reading: row.get(2)?,
        meaning: row.get(3)?,
        kanji_gloss: row.get(4)?,
        lesson: row.get(5)?,
        category: row.get(6)?,
        is_pattern: row.get::<_, i64>(7)? != 0,
        irregular: row.get::<_, i64>(8)? != 0,
        has_audio: audio_file.map(|f| !f.is_empty()).unwrap_or(false),
    })
}

const ITEM_COLUMNS: &str =
    "i.id, i.kanji, i.reading, i.meaning, i.kanji_gloss, i.lesson, i.category, i.is_pattern, i.irregular, i.audio_file";

pub fn item_by_id(conn: &Connection, id: i64) -> Result<Item> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM items i WHERE i.id = ?1");
    Ok(conn.query_row(&sql, [id], map_item)?)
}

#[cfg(test)]
pub fn all_items(conn: &Connection) -> Result<Vec<Item>> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM items i ORDER BY i.id");
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map([], map_item)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

/// Returns the next item that is due for review.
///
fn mix_new(rng: &mut impl rand::Rng, percent: i64) -> bool {
    use rand::RngExt;
    rng.random_range(0..100) < percent
}

/// Priority: due reviews before new words. `new_mix_percent` allows mixing in
/// new words when there are due reviews as well. New words follow deck order:
/// lesson, subsection and import order.
///
/// Never returns a word whose review is not due yet (`due_at` in the future):
/// that would break spaced repetition and repeat the same word over and over.
/// If there is nothing to practice, returns `None`.
pub fn next_item(
    conn: &Connection,
    exclude_id: i64,
    include_patterns: bool,
    new_per_day: i64,
    new_mix_percent: i64,
) -> Result<Option<Item>> {
    let due_reviews = due_count(conn, include_patterns)?;
    let new_available = new_count(conn, include_patterns)?;
    let introduced_today = new_today_count(conn)?;
    let new_remaining = (new_per_day - introduced_today).max(0);
    let can_new = new_available > 0 && new_remaining > 0;

    let pick_new = can_new
        && (due_reviews == 0
            || (new_mix_percent > 0 && mix_new(&mut rand::rng(), new_mix_percent)));

    if pick_new {
        if let Some(item) = query_new(conn, exclude_id, include_patterns)? {
            return Ok(Some(item));
        }
    }

    if due_reviews > 0 {
        if let Some(item) = query_due(conn, exclude_id, include_patterns)? {
            return Ok(Some(item));
        }
    }

    if can_new {
        if let Some(item) = query_new(conn, exclude_id, include_patterns)? {
            return Ok(Some(item));
        }
    }

    Ok(None)
}

/// Seconds until the next scheduled review. `None` if no seen words remain.
pub fn next_due_in_seconds(conn: &Connection, include_patterns: bool) -> Result<Option<i64>> {
    let due_at: Option<i64> = conn
        .query_row(
            r#"
            SELECT MIN(s.due_at)
            FROM eligible_items i
            JOIN srs_state s ON s.item_id = i.id
            WHERE (?1 = 1 OR i.is_pattern = 0)
            "#,
            params![include_patterns as i32],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(due_at.map(|due_at| (due_at - now_ts()).max(0)))
}

fn new_item_sql() -> String {
    format!(
        r#"
        SELECT {ITEM_COLUMNS}
        FROM eligible_items i
        LEFT JOIN srs_state s ON s.item_id = i.id
        WHERE (?1 = 1 OR i.is_pattern = 0)
          AND i.id <> ?2
          AND s.item_id IS NULL
        ORDER BY i.lesson ASC, i.category ASC, i.id ASC
        LIMIT 1
        "#
    )
}

fn query_new(
    conn: &Connection,
    exclude_id: i64,
    include_patterns: bool,
) -> Result<Option<Item>> {
    Ok(conn
        .query_row(
            &new_item_sql(),
            params![include_patterns as i32, exclude_id],
            map_item,
        )
        .optional()?)
}

fn query_due(
    conn: &Connection,
    exclude_id: i64,
    include_patterns: bool,
) -> Result<Option<Item>> {
    let sql = format!(
        r#"
        SELECT {ITEM_COLUMNS}
        FROM eligible_items i
        JOIN srs_state s ON s.item_id = i.id
        WHERE (?1 = 1 OR i.is_pattern = 0)
          AND i.id <> ?2
          AND s.due_at <= ?3
        ORDER BY s.due_at ASC, RANDOM()
        LIMIT 1
        "#
    );
    Ok(conn
        .query_row(
            &sql,
            params![include_patterns as i32, exclude_id, now_ts()],
            map_item,
        )
        .optional()?)
}

/// Due reviews, not counting new words.
pub fn due_count(conn: &Connection, include_patterns: bool) -> Result<i64> {
    Ok(conn.query_row(
        r#"
        SELECT COUNT(*)
        FROM eligible_items i
        JOIN srs_state s ON s.item_id = i.id
        WHERE (?1 = 1 OR i.is_pattern = 0)
          AND s.due_at <= ?2
        "#,
        params![include_patterns as i32, now_ts()],
        |row| row.get(0),
    )?)
}

/// Words that have never been shown yet.
pub fn new_count(conn: &Connection, include_patterns: bool) -> Result<i64> {
    Ok(conn.query_row(
        r#"
        SELECT COUNT(*)
        FROM eligible_items i
        LEFT JOIN srs_state s ON s.item_id = i.id
        WHERE (?1 = 1 OR i.is_pattern = 0)
          AND s.item_id IS NULL
        "#,
        params![include_patterns as i32],
        |row| row.get(0),
    )?)
}

/// Words whose first answer was today.
pub fn new_today_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        r#"
        SELECT COUNT(*) FROM (
            SELECT r.item_id, MIN(r.answered_at) AS first_seen
            FROM review_log r
            LEFT JOIN study_resets reset ON reset.item_id = r.item_id
            WHERE r.answered_at IS NOT NULL AND r.id > COALESCE(reset.after_review_id, 0)
            GROUP BY r.item_id
        )
        WHERE first_seen >= ?1
        "#,
        [today_start_ts()],
        |row| row.get(0),
    )?)
}

pub fn reviews_today(conn: &Connection) -> Result<i64> {
    reviews_since(conn, today_start_ts())
}

/// Page of the history, from newest to oldest.
///
/// Direction and result filters are ignored if they carry an unknown value; the date range
/// is `[from_ts, to_ts)`.
pub fn review_history(
    conn: &Connection,
    query: &ReviewHistoryQuery,
) -> Result<ReviewHistoryPage> {
    let per_page = query.per_page.clamp(1, 100);
    let page = query.page.max(0);

    let mut where_sql = String::from(" WHERE r.answered_at IS NOT NULL");
    let mut values: Vec<Value> = Vec::new();

    if let Some(direction) = query.direction.as_deref() {
        if matches!(direction, "jp_to_es" | "es_to_jp") {
            where_sql.push_str(" AND r.direction = ?");
            values.push(Value::Text(direction.to_string()));
        }
    }
    if let Some(result) = query.result {
        where_sql.push_str(" AND r.result = ?");
        values.push(Value::Integer(result as i64));
    }
    if let Some(from_ts) = query.from_ts {
        where_sql.push_str(" AND r.answered_at >= ?");
        values.push(Value::Integer(from_ts));
    }
    if let Some(to_ts) = query.to_ts {
        where_sql.push_str(" AND r.answered_at < ?");
        values.push(Value::Integer(to_ts));
    }

    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM review_log r{where_sql}"),
        params_from_iter(values.iter()),
        |row| row.get(0),
    )?;

    let entries_sql = format!(
        "SELECT r.answered_at, i.reading, i.meaning, r.direction, r.result, r.quality, r.latency_ms
         FROM review_log r
         JOIN items i ON i.id = r.item_id
         {where_sql}
         ORDER BY r.answered_at DESC, r.id DESC
         LIMIT ? OFFSET ?"
    );
    let mut entries_values = values;
    entries_values.push(Value::Integer(per_page));
    entries_values.push(Value::Integer(page * per_page));

    let mut stmt = conn.prepare(&entries_sql)?;
    let mut rows = stmt.query(params_from_iter(entries_values.iter()))?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let answered_at: i64 = row.get(0)?;
        let answered_at_local = Local
            .timestamp_opt(answered_at, 0)
            .single()
            .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| answered_at.to_string());
        entries.push(ReviewLogEntry {
            answered_at,
            answered_at_local,
            reading: row.get(1)?,
            meaning: row.get(2)?,
            direction: row.get(3)?,
            result: row.get::<_, i64>(4)? != 0,
            quality: row.get(5)?,
            latency_ms: row.get(6)?,
        });
    }

    let has_more = page * per_page + (entries.len() as i64) < total;
    Ok(ReviewHistoryPage {
        entries,
        total,
        page,
        per_page,
        has_more,
    })
}

pub fn last_direction(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT direction FROM review_log ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn record_review(
    conn: &mut Connection,
    item_id: i64,
    quality: u8,
    direction: &str,
    latency_ms: i64,
) -> Result<ReviewOutcome> {
    let now = now_ts();
    let correct = quality >= 3;
    let xp_gained = xp_for_quality(quality);
    let tx = conn.transaction()?;

    tx.execute(
        "INSERT INTO review_log
         (item_id, shown_at, answered_at, result, quality, latency_ms, direction)
         VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6)",
        params![
            item_id,
            now,
            correct as i32,
            quality as i32,
            latency_ms.max(0),
            direction
        ],
    )?;

    let (current_reps, current_interval, current_ease): (i64, i64, f64) = tx
        .query_row(
            "SELECT reps, interval_minutes, ease FROM srs_state WHERE item_id = ?1",
            [item_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .unwrap_or((0, 0, 2.5));

    let (reps, interval, ease) = sm2_next(quality, current_reps, current_interval, current_ease);
    let lapses = if quality < 3 { 1 } else { 0 };
    let due_at = now + interval * 60;

    tx.execute(
        r#"
        INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes, ease, due_at, reps, lapses)
        VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(item_id) DO UPDATE SET
            interval_minutes = excluded.interval_minutes,
            max_interval_minutes = MAX(srs_state.max_interval_minutes, excluded.interval_minutes),
            ease = excluded.ease,
            due_at = excluded.due_at,
            reps = excluded.reps,
            lapses = srs_state.lapses + excluded.lapses
        "#,
        params![item_id, interval, ease, due_at, reps, lapses],
    )?;

    let (old_xp, old_level, old_best): (i64, i64, i64) = tx
        .query_row(
            "SELECT xp_total, level, streak_best FROM profile WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .unwrap_or((0, 1, 0));

    let xp_total = old_xp + xp_gained;
    let level = level_for_xp(xp_total);
    let current_streak = streak_days(&tx)?;
    let streak_best = old_best.max(current_streak);

    tx.execute(
        "UPDATE profile SET xp_total = ?1, level = ?2, streak_best = ?3 WHERE id = 1",
        params![xp_total, level, streak_best],
    )?;

    tx.commit()?;
    Ok(ReviewOutcome {
        next_interval_minutes: interval,
        xp_gained,
        xp_total,
        level,
        leveled_up: level > old_level,
    })
}

pub fn stats(
    conn: &Connection,
    include_patterns: bool,
    weekly_goal: i64,
    lesson_mastery_percent: i64,
    new_per_day: i64,
) -> Result<Stats> {
    sync_achievements(conn, lesson_mastery_percent, include_patterns)?;
    let total_items = count_items(conn)?;
    let total_reviews: i64 =
        conn.query_row("SELECT COUNT(*) FROM review_log", [], |row| row.get(0))?;
    let start = today_start_ts();
    let (reviewed_today, correct_today): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(result), 0) FROM review_log WHERE answered_at >= ?1",
        [start],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let accuracy_today = if reviewed_today > 0 {
        correct_today as f64 / reviewed_today as f64 * 100.0
    } else {
        0.0
    };
    let mastered: i64 = conn.query_row(
        "SELECT COUNT(*) FROM srs_state s JOIN eligible_items i ON i.id = s.item_id WHERE s.interval_minutes >= ?2 AND (?1 OR i.is_pattern = 0)",
        params![include_patterns, MATURE_MINUTES],
        |row| row.get(0),
    )?;
    let due_now = due_count(conn, include_patterns)?;
    let new_available = new_count(conn, include_patterns)?;
    let new_today = new_today_count(conn)?;
    let next_due_seconds = next_due_in_seconds(conn, include_patterns)?;

    let (xp_total, _stored_level, stored_best) = profile(conn).unwrap_or((0, 1, 0));
    let (level, level_progress_value, next_level_xp) = level_progress(xp_total);
    let current_streak = streak_days(conn)?;
    let streak_best = stored_best.max(current_streak);
    let week_reviews = reviews_this_week(conn)?;
    let savers = streak_savers(conn)?;
    let repairs = streak_repairs_count(conn)?;

    Ok(Stats {
        total_items,
        total_reviews,
        reviewed_today,
        correct_today,
        accuracy_today,
        streak_days: current_streak,
        mature: mastered,
        due_now,
        new_available,
        new_today,
        new_per_day,
        next_due_seconds,
        activity: activity(conn)?,
        lessons: lessons(conn, lesson_mastery_percent, include_patterns)?,
        difficult: difficult(conn)?,
        xp_total,
        level,
        level_title: level_title(level).to_string(),
        level_progress: level_progress_value,
        next_level_xp,
        streak_best,
        streak_savers: savers,
        streak_savers_max: MAX_STREAK_SAVERS,
        streak_repairs: repairs,
        week_reviews,
        weekly_goal,
        lesson_mastery_percent,
        achievements: achievements(conn, lesson_mastery_percent, include_patterns)?,
    })
}

fn lessons(conn: &Connection, mastery_percent: i64, include_patterns: bool) -> Result<Vec<crate::models::LessonStat>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT i.lesson,
               COUNT(DISTINCT CASE WHEN (?1 OR i.is_pattern = 0) THEN i.id END) AS total,
               COUNT(DISTINCT CASE WHEN (?1 OR i.is_pattern = 0) AND s.item_id IS NOT NULL THEN i.id END) AS reviewed,
               COUNT(DISTINCT CASE WHEN (?1 OR i.is_pattern = 0) AND s.item_id IS NULL THEN i.id END) AS new,
               COUNT(DISTINCT CASE WHEN (?1 OR i.is_pattern = 0) AND s.item_id IS NOT NULL AND s.interval_minutes < ?2 AND s.max_interval_minutes < ?2 THEN i.id END) AS learning,
               COUNT(DISTINCT CASE WHEN (?1 OR i.is_pattern = 0) AND s.interval_minutes < ?2 AND s.max_interval_minutes >= ?2 THEN i.id END) AS relearning,
               COUNT(DISTINCT CASE WHEN (?1 OR i.is_pattern = 0) AND s.interval_minutes >= ?2 AND s.interval_minutes < ?3 THEN i.id END) AS young,
               COUNT(DISTINCT CASE WHEN (?1 OR i.is_pattern = 0) AND s.interval_minutes >= ?3 THEN i.id END) AS mastered,
               COUNT(r.id) AS reviews,
               COALESCE(SUM(r.result), 0) AS correct
        FROM items i
        LEFT JOIN srs_state s ON s.item_id = i.id
        LEFT JOIN review_log r ON r.item_id = i.id
        WHERE i.id IN (SELECT id FROM eligible_items)
        GROUP BY i.lesson
        ORDER BY i.lesson
        "#,
    )?;
    let rows = stmt.query_map(params![include_patterns, DAY_MINUTES, MATURE_MINUTES], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
            row.get::<_, i64>(7)?,
            row.get::<_, i64>(8)?,
            row.get::<_, i64>(9)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (lesson, total, reviewed, new, learning, relearning, young, mastered, reviews, correct) = row?;
        let accuracy = if reviews > 0 {
            correct as f64 / reviews as f64 * 100.0
        } else {
            0.0
        };
        let mastery = if total > 0 {
            mastered as f64 / total as f64 * 100.0
        } else {
            0.0
        };
        out.push(crate::models::LessonStat {
            lesson: if lesson.is_empty() {
                "Sin lección".to_string()
            } else {
                lesson
            },
            total,
            reviewed,
            new_count: new,
            learning_count: learning,
            relearning_count: relearning,
            young_count: young,
            mature_count: mastered,
            reviews,
            correct,
            accuracy,
            dominance_percent: mastery,
            is_dominated: total > 0 && reviewed == total && mastery >= mastery_percent as f64,
        });
    }
    Ok(out)
}

fn difficult(conn: &Connection) -> Result<Vec<crate::models::DifficultItem>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT i.id, i.kanji, i.reading, i.meaning,
               COUNT(r.id) AS attempts,
               SUM(CASE WHEN r.result = 0 THEN 1 ELSE 0 END) AS failures,
               COALESCE(s.lapses, 0) AS lapses
        FROM items i
        JOIN review_log r ON r.item_id = i.id
        LEFT JOIN srs_state s ON s.item_id = i.id
        WHERE i.id IN (SELECT id FROM eligible_items)
        GROUP BY i.id
        HAVING failures > 0
        ORDER BY failures DESC, attempts DESC
        LIMIT 5
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (id, kanji, reading, meaning, attempts, failures, lapses) = row?;
        let japanese = kanji
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(reading);
        out.push(crate::models::DifficultItem {
            id,
            japanese,
            meaning,
            attempts,
            failures,
            lapses,
        });
    }
    Ok(out)
}

fn activity(conn: &Connection) -> Result<Vec<crate::models::DayCount>> {
    use chrono::Duration;

    let today = Local::now().date_naive();
    let start = today - Duration::days(13);
    let since = start
        .and_hms_opt(0, 0, 0)
        .and_then(|dt| Local.from_local_datetime(&dt).single())
        .map(|dt| dt.timestamp())
        .unwrap_or(0);

    let mut stmt = conn.prepare(
        "SELECT date(answered_at, 'unixepoch', 'localtime') AS day,
                COUNT(*), COALESCE(SUM(result), 0)
         FROM review_log
         WHERE answered_at >= ?1
         GROUP BY day",
    )?;
    let rows = stmt.query_map([since], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut counts: HashMap<String, (i64, i64)> = HashMap::new();
    for row in rows {
        let (day, total, correct) = row?;
        counts.insert(day, (total, correct));
    }

    let mut result = Vec::with_capacity(14);
    for offset in 0..14 {
        let day = start + Duration::days(offset);
        let key = day.format("%Y-%m-%d").to_string();
        let (total, correct) = counts.get(&key).copied().unwrap_or((0, 0));
        result.push(crate::models::DayCount {
            date: key,
            total,
            correct,
        });
    }
    Ok(result)
}

fn streak_days(conn: &Connection) -> Result<i64> {
    let days = active_days(conn)?;
    if days.is_empty() {
        return Ok(0);
    }

    let today = Local::now().date_naive();
    let mut cursor = if days.contains(&today) {
        today
    } else {
        today.pred_opt().unwrap_or(today)
    };
    let mut streak = 0;
    while days.contains(&cursor) {
        streak += 1;
        match cursor.pred_opt() {
            Some(previous) => cursor = previous,
            None => break,
        }
    }
    Ok(streak)
}

pub fn reset_progress(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM review_log;
         DELETE FROM srs_state;
         DELETE FROM achievements;
         DELETE FROM streak_repairs;
         UPDATE profile
         SET xp_total = 0, level = 1, streak_best = 0, weekly_goals_done = 0,
             streak_savers = 0, last_reward_week = NULL
         WHERE id = 1;",
    )?;
    Ok(())
}

pub fn clear_library(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM review_log;
         DELETE FROM srs_state;
         DELETE FROM item_sources;
         DELETE FROM retired_sources;
         DELETE FROM items;
         DELETE FROM achievements;
         DELETE FROM streak_repairs;
         UPDATE profile
         SET xp_total = 0, level = 1, streak_best = 0, weekly_goals_done = 0,
             streak_savers = 0, last_reward_week = NULL
         WHERE id = 1;",
    )?;
    Ok(())
}

/// Deletes the files in `media/` that no item references anymore.
pub fn cleanup_media(conn: &Connection, media_dir: &Path) -> Result<usize> {
    let mut stmt =
        conn.prepare("SELECT audio_file FROM items WHERE audio_file IS NOT NULL AND audio_file <> ''")?;
    let mut referenced: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .filter_map(|row| row.ok())
        .collect();
    // Unselected source content must remain available if the user selects it later.
    let mut stmt = conn.prepare("SELECT json_extract(content, '$.audio_file') FROM anki_source_content WHERE json_type(content, '$.audio_file') = 'text'")?;
    for filename in stmt.query_map([], |row| row.get::<_, String>(0))? {
        referenced.insert(filename?);
    }

    if !media_dir.exists() {
        return Ok(0);
    }

    let mut removed = 0usize;
    for entry in std::fs::read_dir(media_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !referenced.contains(&name) {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Data to insert an item from the importer.
pub struct NewItem<'a> {
    pub source_uid: &'a str,
    pub kanji: Option<&'a str>,
    pub reading: &'a str,
    pub meaning: &'a str,
    pub meaning_plain: &'a str,
    pub kanji_gloss: Option<&'a str>,
    pub audio_file: Option<&'a str>,
    pub lesson: &'a str,
    pub category: &'a str,
    pub tags: &'a str,
    pub is_pattern: bool,
    pub irregular: bool,
    pub dedup_key: &'a str,
}

pub enum InsertOutcome {
    Inserted,
    Merged,
    Skipped,
}

pub fn insert_item(tx: &rusqlite::Connection, item: &NewItem<'_>) -> Result<InsertOutcome> {
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM items WHERE source_uid = ?1",
            [item.source_uid],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        tx.execute(
            "INSERT OR IGNORE INTO item_sources (item_id, source_uid, lesson, category)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, item.source_uid, item.lesson, item.category],
        )?;
        return Ok(InsertOutcome::Skipped);
    }

    tx.execute(
        "INSERT INTO items
         (source_uid, kanji, reading, meaning, meaning_plain, kanji_gloss, audio_file,
          lesson, category, tags, is_pattern, irregular, dedup_key, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(dedup_key) DO NOTHING",
        params![
            item.source_uid,
            item.kanji,
            item.reading,
            item.meaning,
            item.meaning_plain,
            item.kanji_gloss,
            item.audio_file,
            item.lesson,
            item.category,
            item.tags,
            item.is_pattern as i32,
            item.irregular as i32,
            item.dedup_key,
            now_ts(),
        ],
    )?;

    let inserted = tx.changes() > 0;
    let id: i64 = if inserted {
        tx.last_insert_rowid()
    } else {
        tx.query_row(
            "SELECT id FROM items WHERE dedup_key = ?1",
            [item.dedup_key],
            |row| row.get(0),
        )?
    };

    tx.execute(
        "INSERT OR IGNORE INTO item_sources (item_id, source_uid, lesson, category)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, item.source_uid, item.lesson, item.category],
    )?;

    Ok(if inserted {
        InsertOutcome::Inserted
    } else {
        InsertOutcome::Merged
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lesson_dominance_requires_no_new_words() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        for index in 0..5 {
            let id = insert_order_item(&conn, &format!("dominance{index}"), "L1", "words");
            if index < 4 {
                conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (?1, 30240, 30240)", [id]).unwrap();
            }
        }
        let result = stats(&conn, false, 30, 80, 10).unwrap();
        assert_eq!(result.lessons[0].mature_count, 4);
        assert!(!result.lessons[0].is_dominated);
    }

    #[test]
    fn statistics_unlock_dominated_lesson_after_settings_change() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let mature = insert_order_item(&conn, "sync-mature", "L1", "");
        let pattern = insert_order_item(&conn, "sync-pattern", "L1", "");
        conn.execute("UPDATE items SET is_pattern = 1 WHERE id = ?1", [pattern]).unwrap();
        conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (?1, 30240, 30240)", [mature]).unwrap();
        let before = stats(&conn, true, 30, 80, 10).unwrap();
        assert!(!before.lessons[0].is_dominated);
        assert!(!before.achievements.iter().find(|a| a.key == "lesson_1").unwrap().unlocked);
        let after = stats(&conn, false, 30, 80, 10).unwrap();
        assert!(after.lessons[0].is_dominated);
        assert!(after.achievements.iter().find(|a| a.key == "lesson_1").unwrap().unlocked);
    }

    #[test]
    fn statistics_classify_maturity_and_respect_patterns() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        for (index, state) in [None, Some((1439, 1439)), Some((1439, 1440)), Some((1440, 1440)), Some((30239, 30239)), Some((30240, 30240))].iter().enumerate() {
            let id = insert_order_item(&conn, &format!("state{index}"), "L1", "words");
            if let Some((interval, maximum)) = state {
                conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (?1, ?2, ?3)", params![id, interval, maximum]).unwrap();
            }
        }
        let pattern = insert_order_item(&conn, "pattern", "L1", "words");
        conn.execute("UPDATE items SET is_pattern = 1 WHERE id = ?1", [pattern]).unwrap();
        let without = stats(&conn, false, 30, 80, 10).unwrap();
        let lesson = &without.lessons[0];
        assert_eq!((lesson.total, lesson.new_count, lesson.learning_count, lesson.relearning_count, lesson.young_count, lesson.mature_count), (6, 1, 1, 1, 2, 1));
        assert_eq!(without.mature, 1);
        let with = stats(&conn, true, 30, 80, 10).unwrap();
        assert_eq!((with.lessons[0].total, with.lessons[0].new_count), (7, 2));
    }

    #[test]
    fn lesson_achievement_progress_matches_dominated_lessons_and_patterns() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        for index in 0..5 {
            let lesson = format!("L{index}");
            let mature = insert_order_item(&conn, &format!("m{index}"), &lesson, "words");
            conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (?1, 30240, 30240)", [mature]).unwrap();
            let pattern = insert_order_item(&conn, &format!("p{index}"), &lesson, "words");
            conn.execute("UPDATE items SET is_pattern = 1 WHERE id = ?1", [pattern]).unwrap();
        }
        for (include_patterns, expected) in [(false, 5), (true, 0)] {
            let result = stats(&conn, include_patterns, 30, 80, 10).unwrap();
            assert_eq!(result.lessons.iter().filter(|lesson| lesson.is_dominated).count(), expected);
            for (key, target) in [("lesson_1", 1), ("lesson_5", 5)] {
                assert_eq!(result.achievements.iter().find(|a| a.key == key).unwrap().progress, (expected as i64).min(target));
            }
        }
    }

    #[test]
    fn pattern_only_lesson_remains_visible_when_patterns_disabled() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let item = insert_order_item(&conn, "pattern-only", "L1", "words");
        conn.execute("UPDATE items SET is_pattern = 1 WHERE id = ?1", [item]).unwrap();
        record_review(&mut conn, item, 5, "es_to_jp", 1000).unwrap();
        let result = stats(&conn, false, 30, 80, 10).unwrap();
        assert_eq!(result.lessons.len(), 1);
        assert_eq!((result.lessons[0].total, result.lessons[0].reviews, result.lessons[0].correct), (0, 1, 1));
        assert!(!result.lessons[0].is_dominated);
    }

    #[test]
    fn unlabeled_lesson_badge_matches_achievement_progress() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let item = insert_order_item(&conn, "unlabeled", "", "words");
        conn.execute("INSERT INTO srs_state (item_id, interval_minutes, max_interval_minutes) VALUES (?1, 30240, 30240)", [item]).unwrap();
        let result = stats(&conn, false, 30, 80, 10).unwrap();
        assert!(result.lessons[0].is_dominated);
        assert_eq!(result.achievements.iter().find(|a| a.key == "lesson_1").unwrap().progress, 1);
    }

    #[test]
    fn migration_backfills_maximum_review_interval() {
        let mut conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE srs_state (
                item_id INTEGER PRIMARY KEY, interval_minutes INTEGER NOT NULL DEFAULT 10,
                ease REAL NOT NULL DEFAULT 2.5, due_at INTEGER NOT NULL DEFAULT 0,
                reps INTEGER NOT NULL DEFAULT 0, lapses INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO srs_state (item_id, interval_minutes) VALUES (1, 1440), (2, 10);
             PRAGMA user_version = 4;",
        ).expect("old schema");
        migrate(&mut conn).expect("migrate");
        let values: Vec<i64> = conn
            .prepare("SELECT max_interval_minutes FROM srs_state ORDER BY item_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(values, [1440, 10]);
        migrate(&mut conn).expect("migrate again");
    }

    #[test]
    fn review_maximum_interval_never_decreases() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("fresh migration");
        let item = insert_order_item(&conn, "max", "L1", "words");
        for (quality, expected_interval, expected_max) in
            [(5, 10, 10), (5, 1440, 1440), (2, 10, 1440), (5, 1440, 1440)]
        {
            let outcome = record_review(&mut conn, item, quality, "es_to_jp", 1000).expect("review");
            assert_eq!(outcome.next_interval_minutes, expected_interval);
            let maximum: i64 = conn.query_row(
                "SELECT max_interval_minutes FROM srs_state WHERE item_id = ?1",
                [item], |row| row.get(0),
            ).expect("maximum");
            assert_eq!(maximum, expected_max);
        }
    }

    #[test]
    fn sm2_learning_step() {
        let (reps, interval, ease) = sm2_next(5, 0, 0, 2.5);
        assert_eq!(reps, 1);
        assert_eq!(interval, 10);
        assert!((ease - 2.6).abs() < 1e-9);
    }

    #[test]
    fn sm2_first_day_and_growth() {
        // Learning step consumed: now it does jump to the first daily interval.
        let (reps, interval, ease) = sm2_next(4, 2, 10, 2.5);
        assert_eq!((reps, interval), (3, 1440));
        assert!((ease - 2.5).abs() < 1e-9);

        let (reps, interval, ease) = sm2_next(4, 3, 1440, 2.5);
        assert_eq!(reps, 4);
        assert_eq!(interval, 3600);
        assert!((ease - 2.5).abs() < 1e-9);
    }

    /// The learning ladder has two steps and never skips any.
    #[test]
    fn sm2_learning_ladder_advances_one_step_at_a_time() {
        let (reps, interval, _) = sm2_next(5, 0, 0, 2.6);
        assert_eq!((reps, interval), (1, 10));

        // Still on the 10-minute step: the next correct answer moves to one day, no further.
        let (reps, interval, _) = sm2_next(5, reps, interval, 2.6);
        assert_eq!((reps, interval), (2, 1440));
    }

    #[test]
    fn sm2_lapse_resets_to_learning_step() {
        let (reps, interval, ease) = sm2_next(2, 4, 10080, 2.5);
        assert_eq!((reps, interval), (0, 10));
        assert!((ease - 2.18).abs() < 1e-9);
    }

    /// A correct answer on a word due in 2 days grows from those 2 days (2 × 2.6 ≈ 5.2 d),
    /// not from the learning step.
    #[test]
    fn sm2_grows_from_the_real_interval_once_it_is_daily() {
        let (reps, interval, _) = sm2_next(4, 1, 2880, 2.6);
        assert_eq!((reps, interval), (2, 7488));
    }

    /// Regression: answering a word correctly must not schedule it *earlier* than it already was.
    #[test]
    fn sm2_never_shrinks_interval_on_a_correct_answer() {
        for interval in [1440, 2880, 10080, MAX_INTERVAL_MINUTES] {
            let (_, next_interval, _) = sm2_next(5, 3, interval, 2.5);
            assert!(next_interval >= interval, "{next_interval} < {interval}");
        }
    }

    #[test]
    fn sm2_ease_floor() {
        let (_, _, ease) = sm2_next(0, 3, 1440, 1.35);
        assert!((ease - 1.3).abs() < 1e-9);
    }

    #[test]
    fn sm2_caps_interval() {
        let (_, interval, _) = sm2_next(5, 40, MAX_INTERVAL_MINUTES, 2.5);
        assert_eq!(interval, MAX_INTERVAL_MINUTES);
    }

    #[test]
    fn cleans_unreferenced_media() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        let dir = tempfile::tempdir().expect("tempdir");

        std::fs::write(dir.path().join("keep.mp3"), b"keep").expect("keep");
        std::fs::write(dir.path().join("orphan.mp3"), b"orphan").expect("orphan");

        conn.execute(
            "INSERT INTO items
             (source_uid, reading, meaning, meaning_plain, audio_file, dedup_key, created_at)
             VALUES ('u1', 'a', 'b', 'b', 'keep.mp3', 'a|b', 0)",
            [],
        )
        .expect("item");

        let removed = cleanup_media(&conn, dir.path()).expect("cleanup");
        assert_eq!(removed, 1);
        assert!(dir.path().join("keep.mp3").exists());
        assert!(!dir.path().join("orphan.mp3").exists());
    }

    #[test]
    fn xp_only_for_correct_quality() {
        assert_eq!(xp_for_quality(5), 3);
        assert_eq!(xp_for_quality(4), 2);
        assert_eq!(xp_for_quality(3), 1);
        assert_eq!(xp_for_quality(2), 0);
        assert_eq!(xp_for_quality(1), 0);
    }

    #[test]
    fn levels_scale_with_xp() {
        assert_eq!(level_for_xp(0), 1);
        assert_eq!(level_for_xp(79), 1);
        assert_eq!(level_for_xp(80), 2);
        assert_eq!(level_for_xp(199), 2);
        assert_eq!(level_for_xp(200), 3);
        assert_eq!(level_for_xp(5800), 12);
        assert_eq!(level_for_xp(99999), 12);

        assert_eq!(level_title(1), "Semilla");
        assert_eq!(level_title(4), "Brote");
        assert_eq!(level_title(5), "Raíz");
        assert_eq!(level_title(7), "Rama");
        assert_eq!(level_title(9), "Árbol");
        assert_eq!(level_title(11), "Bosque");
    }

    #[test]
    fn records_xp_and_levels_up() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        conn.execute(
            "INSERT INTO items
             (source_uid, reading, meaning, meaning_plain, dedup_key, created_at)
             VALUES ('u1', 'a', 'b', 'b', 'a|b', 0)",
            [],
        )
        .expect("item");

        let outcome = record_review(&mut conn, 1, 5, "es_to_jp", 1000).expect("review");
        assert_eq!(outcome.xp_gained, 3);
        assert_eq!(outcome.xp_total, 3);
        assert_eq!(outcome.level, 1);
        assert!(!outcome.leveled_up);

        let mut last = outcome;
        for _ in 0..26 {
            last = record_review(&mut conn, 1, 5, "es_to_jp", 1000).expect("review");
        }

        assert_eq!(last.xp_total, 81);
        assert_eq!(last.level, 2);
        assert!(last.leveled_up);

        let (xp, level, best) = profile(&conn).expect("profile");
        assert_eq!(xp, 81);
        assert_eq!(level, 2);
        assert_eq!(best, 1);
    }

    #[test]
    fn practice_mix_matches_configured_probability() {
        use rand::SeedableRng;
        let mut rng = rand::rngs::StdRng::seed_from_u64(102);
        for percent in [0, 10, 50, 100] {
            let count = (0..100_000).filter(|_| mix_new(&mut rng, percent)).count() as i64;
            let tolerance = if matches!(percent, 0 | 100) { 0 } else { 1000 };
            assert!((count - percent * 1000).abs() <= tolerance, "{percent}%: {count}");
        }
    }

    #[test]
    fn practice_weekly_reward_survives_restart_and_resets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let mut conn = open(&path).unwrap();
        let week = week_start_ts();
        assert_eq!(award_weekly_goal(&mut conn, week).unwrap(), Some(true));
        drop(conn);
        let mut conn = open(&path).unwrap();
        assert_eq!(award_weekly_goal(&mut conn, week).unwrap(), None);
        assert_eq!(weekly_goals_done(&conn).unwrap(), 1);
        assert_eq!(streak_savers(&conn).unwrap(), 1);
        assert_eq!(award_weekly_goal(&mut conn, week + 604800).unwrap(), Some(true));
        assert_eq!(award_weekly_goal(&mut conn, week + 1209600).unwrap(), Some(false));
        reset_progress(&conn).unwrap();
        assert_eq!(award_weekly_goal(&mut conn, week + 1209600).unwrap(), Some(true));
        clear_library(&mut conn).unwrap();
        assert_eq!(award_weekly_goal(&mut conn, week + 1209600).unwrap(), Some(true));
    }

    #[test]
    fn caps_streak_savers() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");

        assert!(add_streak_saver(&conn).expect("saver"));
        assert!(add_streak_saver(&conn).expect("saver"));
        assert!(!add_streak_saver(&conn).expect("saver"));
        assert_eq!(streak_savers(&conn).expect("count"), MAX_STREAK_SAVERS);
    }

    #[test]
    fn repairs_a_single_streak_gap() {
        use chrono::Duration;

        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        conn.execute(
            "INSERT INTO items
             (source_uid, reading, meaning, meaning_plain, dedup_key, created_at)
             VALUES ('u1', 'a', 'b', 'b', 'a|b', 0)",
            [],
        )
        .expect("item");

        let today = Local::now().date_naive();
        for offset in [0, 2] {
            let date = today - Duration::days(offset);
            let answered_at = date
                .and_hms_opt(12, 0, 0)
                .and_then(|dt| Local.from_local_datetime(&dt).single())
                .expect("timestamp")
                .timestamp();
            conn.execute(
                "INSERT INTO review_log
                 (item_id, shown_at, answered_at, result, quality, latency_ms, direction)
                 VALUES (1, ?1, ?1, 1, 5, 1000, 'jp_to_es')",
                [answered_at],
            )
            .expect("review");
        }

        add_streak_saver(&conn).expect("saver");
        assert!(maintain_streak(&conn, false).expect("disabled").is_none());
        assert_eq!(streak_savers(&conn).expect("count"), 1);

        let repaired = maintain_streak(&conn, true).expect("repair");
        let yesterday = (today - Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        assert_eq!(repaired, Some(yesterday));
        assert_eq!(streak_days(&conn).expect("streak"), 3);
        assert_eq!(streak_savers(&conn).expect("count"), 0);
        assert_eq!(streak_repairs_count(&conn).expect("repairs"), 1);
        assert!(maintain_streak(&conn, true).expect("repair").is_none());
    }

    #[test]
    fn word_achievements_count_mature_words_and_preserve_unlocks() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        conn.execute("INSERT INTO items (source_uid, reading, meaning, meaning_plain, dedup_key, created_at) VALUES ('u1', 'a', 'b', 'b', 'a|b', 0)", []).expect("item");
        conn.execute(
            "INSERT INTO srs_state (item_id, interval_minutes) VALUES (1, 10080)",
            [],
        )
        .expect("state");
        conn.execute(
            "INSERT INTO achievements (key, unlocked_at) VALUES ('mastered_10', 123)",
            [],
        )
        .expect("existing unlock");

        let catalog = achievements(&conn, 90, false).expect("catalog");
        let first = catalog.iter().find(|a| a.key == "mastered_1").unwrap();
        assert_eq!(first.progress, 0);
        assert!(!first.unlocked);
        let previous = catalog.iter().find(|a| a.key == "mastered_10").unwrap();
        assert_eq!(previous.progress, 0);
        assert_eq!(previous.unlocked_at, Some(123));
        assert!(previous.unlocked);
        assert!(
            !sync_achievements(&conn, 90, false)
                .unwrap()
                .iter()
                .any(|a| a.key == "mastered_1")
        );

        conn.execute(
            "UPDATE srs_state SET interval_minutes = 30240 WHERE item_id = 1",
            [],
        )
        .unwrap();
        let newly = sync_achievements(&conn, 90, false).unwrap();
        assert!(
            newly
                .iter()
                .any(|a| a.key == "mastered_1" && a.progress == 1)
        );
        assert!(!newly.iter().any(|a| a.key == "mastered_10"));
    }

    #[test]
    fn unlocks_achievements_once() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        conn.execute(
            "INSERT INTO items
             (source_uid, reading, meaning, meaning_plain, dedup_key, created_at)
             VALUES ('u1', 'a', 'b', 'b', 'a|b', 0)",
            [],
        )
        .expect("item");

        assert!(sync_achievements(&conn, 90, false).expect("sync").is_empty());

        record_review(&mut conn, 1, 5, "es_to_jp", 1000).expect("review");
        let newly = sync_achievements(&conn, 90, false).expect("sync");
        assert_eq!(newly.len(), 1);
        assert_eq!(newly[0].key, "first_step");
        assert!(newly[0].unlocked_at.is_some());

        assert!(sync_achievements(&conn, 90, false).expect("sync").is_empty());

        let catalog = achievements(&conn, 90, false).expect("achievements");
        let first = catalog
            .iter()
            .find(|achievement| achievement.key == "first_step")
            .expect("first_step");
        assert!(first.unlocked);
        assert_eq!(first.progress, 1);
    }

    #[test]
    fn migrates_v2_profile_in_place() {
        let mut conn = Connection::open_in_memory().expect("db");
        conn.execute_batch(
            "CREATE TABLE profile (
                 id          INTEGER PRIMARY KEY CHECK (id = 1),
                 xp_total    INTEGER NOT NULL DEFAULT 0,
                 level       INTEGER NOT NULL DEFAULT 1,
                 streak_best INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO profile (id, xp_total, level, streak_best) VALUES (1, 42, 3, 2);
             PRAGMA user_version = 2;",
        )
        .expect("old schema");

        migrate(&mut conn).expect("migrate");
        assert_eq!(profile(&conn).expect("profile"), (42, 3, 2));
        assert_eq!(weekly_goals_done(&conn).expect("weekly goals"), 0);
        assert_eq!(streak_savers(&conn).expect("savers"), 0);
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("version");
        assert_eq!(version, 6);
    }

    #[test]
    fn lesson_mastery_uses_threshold() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        for index in 0..10 {
            conn.execute(
                "INSERT INTO items
                 (source_uid, reading, meaning, meaning_plain, lesson, dedup_key, created_at)
                 VALUES (?1, 'a', 'b', 'b', 'L1', ?2, 0)",
                params![format!("u{index}"), format!("a|b|{index}")],
            )
            .expect("item");
            {
                conn.execute(
                    "INSERT INTO srs_state (item_id, interval_minutes, ease, due_at, reps)
                     VALUES (?1, ?2, 2.5, 0, 3)",
                    params![index + 1, if index < 9 { 30240 } else { 1440 }],
                )
                .expect("srs");
            }
        }

        let strict = lessons(&conn, 95, false).expect("lessons");
        assert_eq!(strict.len(), 1);
        assert!(!strict[0].is_dominated);
        assert!((strict[0].dominance_percent - 90.0).abs() < 1e-9);

        let relaxed = lessons(&conn, 90, false).expect("lessons");
        assert!(relaxed[0].is_dominated);
    }

    fn insert_order_item(
        conn: &Connection,
        uid: &str,
        lesson: &str,
        category: &str,
    ) -> i64 {
        conn.execute(
            "INSERT INTO items
             (source_uid, reading, meaning, meaning_plain, lesson, category, dedup_key, created_at)
             VALUES (?1, 'a', 'b', 'b', ?2, ?3, ?4, 0)",
            params![uid, lesson, category, format!("{uid}|b")],
        )
        .expect("item");
        conn.last_insert_rowid()
    }

    fn mark_seen(conn: &Connection, id: i64, due_at: i64) {
        conn.execute(
            "INSERT INTO srs_state
             (item_id, interval_minutes, ease, due_at, reps)
             VALUES (?1, 1440, 2.5, ?2, 2)",
            params![id, due_at],
        )
        .expect("srs");
    }

    #[test]
    fn new_words_follow_deck_order() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        let later_lesson = insert_order_item(&conn, "u3", "L02", "01 Vocabulario");
        let later_subsection = insert_order_item(&conn, "u2", "L01", "02 Saludos");
        let first_word = insert_order_item(&conn, "u1", "L01", "01 Vocabulario");

        let first = next_item(&conn, 0, false, 10, 0)
            .expect("query")
            .expect("item");
        assert_eq!(first.id, first_word);

        mark_seen(&conn, first_word, now_ts() + 60);
        let second = next_item(&conn, 0, false, 10, 0)
            .expect("query")
            .expect("item");
        assert_eq!(second.id, later_subsection);

        mark_seen(&conn, later_subsection, now_ts() + 60);
        let third = next_item(&conn, 0, false, 10, 0)
            .expect("query")
            .expect("item");
        assert_eq!(third.id, later_lesson);
    }

    #[test]
    fn reviews_come_before_new_words_unless_mixed() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        let new_word = insert_order_item(&conn, "new", "L01", "01 Vocabulario");
        let review_word = insert_order_item(&conn, "due", "L01", "02 Saludos");
        mark_seen(&conn, review_word, now_ts() - 60);

        let review = next_item(&conn, 0, false, 10, 0)
            .expect("query")
            .expect("item");
        assert_eq!(review.id, review_word);

        let mixed = next_item(&conn, 0, false, 10, 100)
            .expect("query")
            .expect("item");
        assert_eq!(mixed.id, new_word);
    }

    #[test]
    fn respects_daily_new_limit_and_stops_when_nothing_is_due() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        let seen = insert_order_item(&conn, "seen", "L01", "01 Vocabulario");
        let new_word = insert_order_item(&conn, "new", "L01", "02 Saludos");
        mark_seen(&conn, seen, now_ts() + 3600);
        conn.execute(
            "INSERT INTO review_log
             (item_id, shown_at, answered_at, result, quality, latency_ms, direction)
             VALUES (?1, ?2, ?2, 1, 5, 900, 'jp_to_es')",
            params![seen, now_ts()],
        )
        .expect("review");
        assert_eq!(new_today_count(&conn).expect("new today"), 1);

        assert!(next_item(&conn, 0, false, 1, 0)
            .expect("query")
            .is_none());

        // The seen word comes back when due, not before.
        assert_eq!(
            next_due_in_seconds(&conn, false).expect("next due"),
            Some(3600)
        );
        conn.execute("UPDATE srs_state SET due_at = ?1", [now_ts() - 1])
            .expect("due now");
        let due_again = next_item(&conn, 0, false, 1, 0)
            .expect("query")
            .expect("due");
        assert_eq!(due_again.id, seen);

        let next_new = next_item(&conn, seen, false, 2, 0)
            .expect("query")
            .expect("new");
        assert_eq!(next_new.id, new_word);
    }

    /// Regression: practicing repeatedly repeated the same word, because words were served
    /// whose review was not due for days (or even minutes).
    #[test]
    fn never_serves_words_before_they_are_due() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        let item = insert_order_item(&conn, "later", "L01", "01 Vocabulario");
        mark_seen(&conn, item, now_ts() + 2 * 1440 * 60);

        for _ in 0..10 {
            assert!(next_item(&conn, 0, false, 10, 0)
                .expect("query")
                .is_none());
            assert!(next_item(&conn, item, false, 10, 0)
                .expect("query")
                .is_none());
        }
        assert_eq!(due_count(&conn, false).expect("due"), 0);
        assert_eq!(
            next_due_in_seconds(&conn, false).expect("next due"),
            Some(2 * 1440 * 60)
        );
    }

    #[test]
    fn practice_stats_match_selection_for_pattern_inclusion() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let pattern = insert_order_item(&conn, "pattern-availability", "L01", "words");
        conn.execute("UPDATE items SET is_pattern = 1 WHERE id = ?1", [pattern]).unwrap();
        for include in [false, true] {
            let summary = stats(&conn, include, 30, 80, 0).unwrap();
            assert_eq!(summary.new_available, if include { 1 } else { 0 });
            assert!(next_item(&conn, 0, include, 0, 0).unwrap().is_none());
            assert_eq!(next_item(&conn, 0, include, 1, 0).unwrap().is_some(), include);
        }
        mark_seen(&conn, pattern, now_ts() + 3600);
        assert_eq!(stats(&conn, false, 30, 80, 0).unwrap().next_due_seconds, None);
        assert!(stats(&conn, true, 30, 80, 0).unwrap().next_due_seconds.unwrap() > 0);
    }

    #[test]
    fn counts_due_reviews_and_new_words_separately() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        insert_order_item(&conn, "new", "L01", "01 Vocabulario");
        let due = insert_order_item(&conn, "due", "L01", "02 Saludos");
        let future = insert_order_item(&conn, "future", "L02", "01 Vocabulario");
        mark_seen(&conn, due, now_ts() - 60);
        mark_seen(&conn, future, now_ts() + 3600);

        assert_eq!(due_count(&conn, false).expect("due"), 1);
        assert_eq!(new_count(&conn, false).expect("new"), 1);
    }

    fn insert_review(
        conn: &Connection,
        item_id: i64,
        answered_at: i64,
        result: bool,
        direction: &str,
    ) {
        conn.execute(
            "INSERT INTO review_log
             (item_id, shown_at, answered_at, result, quality, latency_ms, direction)
             VALUES (?1, ?2, ?2, ?3, 4, 900, ?4)",
            params![item_id, answered_at, result as i32, direction],
        )
        .expect("review");
    }

    #[test]
    fn review_history_paginates_newest_first() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        let item = insert_order_item(&conn, "u1", "L01", "01 Vocabulario");
        for offset in 0..5 {
            insert_review(&conn, item, 1_000 + offset, offset % 2 == 0, "jp_to_es");
        }

        let first = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 2,
                ..Default::default()
            },
        )
        .expect("first page");
        assert_eq!(first.total, 5);
        assert_eq!(first.entries.len(), 2);
        assert_eq!(
            first
                .entries
                .iter()
                .map(|entry| entry.answered_at)
                .collect::<Vec<_>>(),
            vec![1_004, 1_003]
        );
        assert_eq!(first.entries[0].answered_at_local.len(), 19);
        assert!(first.has_more);

        let last = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 2,
                per_page: 2,
                ..Default::default()
            },
        )
        .expect("last page");
        assert_eq!(last.entries.len(), 1);
        assert_eq!(last.entries[0].answered_at, 1_000);
        assert!(!last.has_more);

        let past_the_end = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 9,
                per_page: 2,
                ..Default::default()
            },
        )
        .expect("past the end");
        assert!(past_the_end.entries.is_empty());
        assert_eq!(past_the_end.total, 5);
        assert!(!past_the_end.has_more);

        let clamped = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 0,
                ..Default::default()
            },
        )
        .expect("clamped");
        assert_eq!(clamped.entries.len(), 1);
        assert_eq!(clamped.per_page, 1);
    }

    #[test]
    fn review_history_filters_direction_result_and_dates() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        let item = insert_order_item(&conn, "u1", "L01", "01 Vocabulario");
        insert_review(&conn, item, 100, true, "jp_to_es");
        insert_review(&conn, item, 200, true, "es_to_jp");
        insert_review(&conn, item, 300, false, "es_to_jp");
        insert_review(&conn, item, 400, false, "jp_to_es");

        let by_direction = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 10,
                direction: Some("es_to_jp".to_string()),
                ..Default::default()
            },
        )
        .expect("direction");
        assert_eq!(by_direction.total, 2);
        assert!(by_direction
            .entries
            .iter()
            .all(|entry| entry.direction == "es_to_jp"));

        let by_result = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 10,
                result: Some(true),
                ..Default::default()
            },
        )
        .expect("result");
        assert_eq!(by_result.total, 2);
        assert!(by_result.entries.iter().all(|entry| entry.result));

        let by_date = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 10,
                from_ts: Some(200),
                to_ts: Some(400),
                ..Default::default()
            },
        )
        .expect("dates");
        assert_eq!(by_date.total, 2);
        assert_eq!(
            by_date
                .entries
                .iter()
                .map(|entry| entry.answered_at)
                .collect::<Vec<_>>(),
            vec![300, 200]
        );

        let combined = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 10,
                direction: Some("jp_to_es".to_string()),
                result: Some(false),
                ..Default::default()
            },
        )
        .expect("combined");
        assert_eq!(combined.total, 1);
        assert_eq!(combined.entries[0].answered_at, 400);

        // An unknown direction filters nothing.
        let unknown = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 10,
                direction: Some("sideways".to_string()),
                ..Default::default()
            },
        )
        .expect("unknown");
        assert_eq!(unknown.total, 4);
    }

    #[test]
    fn review_history_is_empty_without_reviews() {
        let mut conn = Connection::open_in_memory().expect("db");
        migrate(&mut conn).expect("migrate");
        insert_order_item(&conn, "u1", "L01", "01 Vocabulario");

        let page = review_history(
            &conn,
            &ReviewHistoryQuery {
                page: 0,
                per_page: 25,
                ..Default::default()
            },
        )
        .expect("empty");

        assert!(page.entries.is_empty());
        assert_eq!(page.total, 0);
        assert!(!page.has_more);
    }
}
