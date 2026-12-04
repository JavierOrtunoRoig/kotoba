#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::FieldMapping;

    #[test]
    fn projects_cloze_html_fallback_metadata_and_duplicate_identity() {
        let fields = [
            "",
            "<b>{{c1::猫::hint}}</b>",
            "<i>Cat</i>",
            "Cat",
            "animal new",
            "L03",
            "Nouns",
        ]
        .map(str::to_string);
        let mapping = FieldMapping {
            reading: Some(0),
            kanji: Some(1),
            meaning: Some(2),
            gloss: Some(3),
            tags: Some(4),
            lesson: Some(5),
            category: Some(6),
            ..Default::default()
        };
        let word = project(
            &fields,
            &mapping,
            &["animal".into(), "existing".into()],
            "Deck::Subdeck",
        );
        assert_eq!(word.reading, "猫");
        assert_eq!(word.kanji, "猫");
        assert_eq!(word.meaning, "Cat");
        assert_eq!(word.gloss, "Cat");
        assert_eq!(word.tags, "animal existing new");
        assert_eq!(word.lesson, "L03");
        assert_eq!(word.category, "Nouns");
        assert_eq!(word.dedup_key, "猫|cat");
    }

    #[test]
    fn equivalent_notes_share_identity_and_use_deck_metadata_by_default() {
        let mapping = FieldMapping {
            reading: Some(0),
            meaning: Some(1),
            ..Default::default()
        };
        let first = project(
            &["<b>NEKO</b>".into(), "{{c1::Cat}}".into()],
            &mapping,
            &[],
            "Japanese::Lesson 1",
        );
        let second = project(
            &["neko".into(), "cat".into()],
            &mapping,
            &[],
            "Japanese::Lesson 1",
        );
        assert_eq!(first.dedup_key, second.dedup_key);
        assert_eq!(first.dedup_key, "neko|cat");
        assert_eq!(first.lesson, "Lesson 1");
    }
}
use crate::{import, models::FieldMapping, text};

pub(crate) struct ProjectedWord {
    pub kanji: String,
    pub reading: String,
    pub meaning: String,
    pub meaning_plain: String,
    pub gloss: String,
    pub lesson: String,
    pub category: String,
    pub tags: String,
    pub is_pattern: bool,
    pub irregular: bool,
    pub dedup_key: String,
}

pub(crate) fn project(
    fields: &[String],
    mapping: &FieldMapping,
    note_tags: &[String],
    deck: &str,
) -> ProjectedWord {
    let clean = |index: Option<usize>| {
        index
            .and_then(|i| fields.get(i))
            .map(|value| text::clean_display(&import::reveal_cloze(value)))
            .unwrap_or_default()
    };
    let kanji = clean(mapping.kanji);
    let reading = match clean(mapping.reading) {
        value if value.is_empty() => kanji.clone(),
        value => value,
    };
    let meaning = clean(mapping.meaning);
    let meaning_plain = text::normalize_key(&meaning);
    let dedup_key = format!("{}|{}", text::normalize_key(&reading), meaning_plain);
    let (is_pattern, irregular) = import::classify_word(&reading, &meaning);
    let (mut lesson, mut category) = import::parse_deck(&deck.replace("::", "\u{1f}"));
    let mapped_lesson = clean(mapping.lesson);
    if !mapped_lesson.is_empty() {
        lesson = mapped_lesson;
    }
    let mapped_category = clean(mapping.category);
    if !mapped_category.is_empty() {
        category = mapped_category;
    }
    let mut tags = note_tags.to_vec();
    for tag in clean(mapping.tags).split_whitespace() {
        if !tags.iter().any(|existing| existing == tag) {
            tags.push(tag.into());
        }
    }
    ProjectedWord {
        kanji,
        reading,
        meaning,
        meaning_plain,
        gloss: clean(mapping.gloss),
        lesson,
        category,
        tags: tags.join(" "),
        is_pattern,
        irregular,
        dedup_key,
    }
}
