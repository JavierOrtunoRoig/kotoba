use anyhow::Result;
use rusqlite::Connection;

// Original vocabulary and translations authored for kotoba; see docs/sample-deck.md.
const WORDS: &[(&str, &str, &str)] = &[
    ("猫", "ねこ", "cat"), ("犬", "いぬ", "dog"), ("水", "みず", "water"),
    ("山", "やま", "mountain"), ("本", "ほん", "book"), ("人", "ひと", "person"),
    ("日", "ひ", "sun"), ("月", "つき", "moon"), ("木", "き", "tree"),
    ("花", "はな", "flower"),
];

pub fn activate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    for (kanji, reading, meaning) in WORDS {
        let uid = format!("kotoba-sample-v1:{reading}");
        let key = format!("{}|{}", crate::text::normalize_key(reading), crate::text::normalize_key(meaning));
        crate::db::insert_item(&tx, &crate::db::NewItem {
            source_uid: &uid, kanji: Some(kanji), reading, meaning, meaning_plain: meaning,
            kanji_gloss: None, audio_file: None, lesson: "Sample", category: "Vocabulary",
            tags: "", is_pattern: false, irregular: false, dedup_key: &key,
        })?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_activation_rolls_back_and_can_be_retried() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&mut conn).unwrap();
        conn.execute_batch("CREATE TRIGGER fail_sample BEFORE INSERT ON items WHEN NEW.reading = '\u{3044}\u{306c}' BEGIN SELECT RAISE(ABORT, 'failure'); END;").unwrap();
        assert!(super::activate(&mut conn).is_err());
        assert_eq!(crate::db::count_items(&conn).unwrap(), 0);
        conn.execute_batch("DROP TRIGGER fail_sample;").unwrap();
        super::activate(&mut conn).unwrap();
        assert_eq!(crate::db::count_items(&conn).unwrap(), 10);
    }

    #[test]
    fn sample_can_be_retried_without_duplicate_words_or_losing_reviews() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&mut conn).unwrap();
        super::activate(&mut conn).unwrap();
        let count = crate::db::count_items(&conn).unwrap();
        assert!(count > 0);
        let id: i64 = conn.query_row("SELECT id FROM items LIMIT 1", [], |r| r.get(0)).unwrap();
        crate::db::record_review(&mut conn, id, 5, "jp_to_es", 1000).unwrap();
        super::activate(&mut conn).unwrap();
        assert_eq!(crate::db::count_items(&conn).unwrap(), count);
        assert_eq!(crate::db::reviews_since(&conn, 0).unwrap(), 1);
    }
}
