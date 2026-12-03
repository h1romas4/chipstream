use std::ops::Range;

use gpui_kit::component::input::{InlineToken, InlineTokenSpan, InputContent};

use crate::library;

pub(super) fn search_terms(text: &str, tokens: &[InlineTokenSpan]) -> (String, Vec<String>) {
    if tokens.is_empty() {
        return (text.to_owned(), Vec::new());
    }
    let mut plain = String::new();
    let mut chips = Vec::new();
    let mut start = 0;
    for token in tokens {
        let range = token.range();
        plain.push_str(&text[start..range.start]);
        plain.push(' ');
        chips.push(token.token().id().to_string());
        start = range.end;
    }
    plain.push_str(&text[start..]);
    (
        plain.split_whitespace().collect::<Vec<_>>().join(" "),
        chips,
    )
}

pub(super) fn snapshot_music_search(content: &InputContent) -> serde_json::Value {
    let tokens: Vec<_> = content
        .tokens()
        .iter()
        .map(|span| {
            let range = span.range();
            serde_json::json!({
                "start": range.start,
                "end": range.end,
                "id": span.token().id().as_ref(),
            })
        })
        .collect();
    serde_json::json!({ "text": content.text().as_ref(), "tokens": tokens })
}

pub(super) fn restore_music_search(value: &serde_json::Value) -> Result<InputContent, String> {
    #[derive(serde::Deserialize)]
    struct SavedSearch {
        text: String,
        tokens: Vec<SavedToken>,
    }
    #[derive(serde::Deserialize)]
    struct SavedToken {
        start: usize,
        end: usize,
        id: String,
    }
    let saved: SavedSearch =
        serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
    if saved
        .text
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err("search text contains control characters".into());
    }
    let text = saved.text;
    let mut content = InputContent::new(text.clone());
    for token in saved.tokens {
        let token_text = text
            .get(token.start..token.end)
            .ok_or_else(|| "invalid search token range".to_owned())?;
        let label = search_suggestion_label(&token.id);
        if token_text != label && token_text != token.id {
            return Err("search token text does not match its tag".into());
        }
        content = content
            .with_token(
                token.start..token.end,
                InlineToken::new(token.id.clone(), token_text.to_owned()).with_label(label),
            )
            .map_err(|error| format!("invalid search token: {error:?}"))?;
    }
    Ok(content)
}

pub(super) fn chip_suggestions(
    text: &str,
    cursor: usize,
    tokens: &[InlineTokenSpan],
    chips: &[&'static str],
    systems: &[String],
    nanodrive_connected: bool,
) -> Option<(Range<usize>, Vec<String>)> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let mut start = 0;
    for token in tokens {
        let range = token.range();
        if range.start < cursor && cursor < range.end {
            return None;
        }
        if range.end <= cursor {
            start = range.end;
        }
    }
    let segment = &text[start..cursor];
    let starts = std::iter::once(0).chain(
        segment
            .char_indices()
            .filter_map(|(index, ch)| ch.is_whitespace().then_some(index + ch.len_utf8())),
    );
    for offset in starts {
        let fragment = &segment[offset..];
        if fragment.is_empty() || fragment.chars().last().is_some_and(char::is_whitespace) {
            continue;
        }
        let fragment = fragment.to_lowercase();
        let matches: Vec<_> = ["MDX", "VGM", "XGM", "S98"]
            .into_iter()
            .chain(nanodrive_connected.then_some("NanoDrive"))
            .chain(chips.iter().copied())
            .map(str::to_owned)
            .chain(
                systems
                    .iter()
                    .map(|system| format!("{}{system}", library::SYSTEM_SEARCH_TAG_PREFIX)),
            )
            .filter(|tag| {
                (search_suggestion_label(tag)
                    .to_lowercase()
                    .starts_with(&fragment)
                    || tag.to_lowercase().starts_with(&fragment))
                    && !tokens
                        .iter()
                        .any(|token| token.token().id().as_ref() == tag)
            })
            .take(8)
            .collect();
        if !matches.is_empty() {
            let end = text[cursor..]
                .char_indices()
                .find_map(|(index, ch)| ch.is_whitespace().then_some(cursor + index))
                .unwrap_or(text.len());
            let end = tokens
                .iter()
                .map(InlineTokenSpan::range)
                .filter(|range| range.start >= cursor)
                .map(|range| range.start)
                .fold(end, usize::min);
            return Some((start + offset..end, matches));
        }
    }
    None
}

pub(super) fn search_suggestion_label(tag: &str) -> &str {
    tag.strip_prefix(library::SYSTEM_SEARCH_TAG_PREFIX)
        .unwrap_or(tag)
}

pub(super) fn search_suggestion_kind(tag: &str) -> &'static str {
    if tag.starts_with(library::SYSTEM_SEARCH_TAG_PREFIX) {
        "System"
    } else if matches!(tag, "MDX" | "VGM" | "XGM" | "S98") {
        "Format"
    } else if tag == "NanoDrive" {
        "Device"
    } else {
        "Chip"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chip_suggestions_match_at_the_cursor_and_skip_existing_tokens() {
        let chips = ["Sega PCM", "YM2151", "YM2612"];
        let systems = vec!["Mega Drive".to_owned(), "Sharp X68000".to_owned()];
        assert_eq!(
            chip_suggestions("game ym", 7, &[], &chips, &systems, false),
            Some((5..7, vec!["YM2151".into(), "YM2612".into()]))
        );
        assert_eq!(
            chip_suggestions("game Sega P", 11, &[], &chips, &systems, false),
            Some((5..11, vec!["Sega PCM".into()]))
        );
        assert_eq!(
            chip_suggestions("ym2612", 2, &[], &chips, &systems, false),
            Some((0..6, vec!["YM2151".into(), "YM2612".into()]))
        );
        assert_eq!(
            chip_suggestions("system:sha", 10, &[], &chips, &systems, false),
            Some((0..10, vec!["system:Sharp X68000".into()]))
        );
        assert_eq!(
            chip_suggestions("sharp", 5, &[], &chips, &systems, false),
            Some((0..5, vec!["system:Sharp X68000".into()]))
        );
        let content = InputContent::new("YM2151ym")
            .with_token(0..6, InlineToken::new("YM2151", "YM2151"))
            .unwrap();
        assert_eq!(
            chip_suggestions(content.text(), 8, content.tokens(), &chips, &systems, false),
            Some((6..8, vec!["YM2612".into()]))
        );
        assert_eq!(
            chip_suggestions(content.text(), 3, content.tokens(), &chips, &systems, false),
            None
        );
        assert_eq!(
            chip_suggestions("音", 1, &[], &chips, &systems, false),
            None
        );
        assert_eq!(
            chip_suggestions("vg", 2, &[], &chips, &systems, false),
            Some((0..2, vec!["VGM".into()]))
        );
        assert_eq!(
            chip_suggestions("md", 2, &[], &chips, &systems, false),
            Some((0..2, vec!["MDX".into()]))
        );
        assert_eq!(
            chip_suggestions("xg", 2, &[], &chips, &systems, false),
            Some((0..2, vec!["XGM".into()]))
        );
        let content = InputContent::new("VGMvg")
            .with_token(0..3, InlineToken::new("VGM", "VGM"))
            .unwrap();
        assert_eq!(
            chip_suggestions(content.text(), 5, content.tokens(), &chips, &systems, false),
            None
        );
        assert_eq!(
            chip_suggestions("nano", 4, &[], &chips, &systems, false),
            None
        );
        assert_eq!(
            chip_suggestions("nano", 4, &[], &chips, &systems, true),
            Some((0..4, vec!["NanoDrive".into()]))
        );
        let content = InputContent::new("NanoDrivenano")
            .with_token(0..9, InlineToken::new("NanoDrive", "NanoDrive"))
            .unwrap();
        assert_eq!(
            chip_suggestions(content.text(), 13, content.tokens(), &chips, &systems, true),
            None
        );
    }

    #[test]
    fn system_suggestions_show_names_without_the_internal_prefix() {
        assert_eq!(
            super::search_suggestion_label("system:Sharp X68000"),
            "Sharp X68000"
        );
        assert_eq!(
            super::search_suggestion_kind("system:Sharp X68000"),
            "System"
        );
        assert_eq!(super::search_suggestion_kind("YM2151"), "Chip");
        assert_eq!(super::search_suggestion_kind("VGM"), "Format");
    }

    #[test]
    fn system_search_tokens_restore_with_the_bare_system_label() {
        let content = InputContent::new("Sharp X68000")
            .with_token(
                0..12,
                InlineToken::new("system:Sharp X68000", "Sharp X68000"),
            )
            .unwrap();
        let restored =
            super::restore_music_search(&super::snapshot_music_search(&content)).unwrap();
        assert_eq!(restored, content);
        assert_eq!(
            search_terms(restored.text(), restored.tokens()),
            (String::new(), vec!["system:Sharp X68000".into()])
        );

        let legacy = serde_json::json!({
            "text": "system:Sharp X68000",
            "tokens": [{"start": 0, "end": 19, "id": "system:Sharp X68000"}]
        });
        let restored = super::restore_music_search(&legacy).unwrap();
        assert_eq!(
            restored.tokens()[0].token().label().as_ref(),
            "Sharp X68000"
        );
    }

    #[test]
    fn search_terms_separate_tokens_from_plain_text() {
        let content = InputContent::new("game YM2151YM2612 song")
            .with_token(5..11, InlineToken::new("YM2151", "YM2151"))
            .unwrap()
            .with_token(11..17, InlineToken::new("YM2612", "YM2612"))
            .unwrap();
        assert_eq!(
            search_terms(content.text(), content.tokens()),
            ("game song".into(), vec!["YM2151".into(), "YM2612".into()])
        );
        assert_eq!(
            search_terms("two  spaces", &[]),
            ("two  spaces".into(), vec![])
        );
    }

    #[test]
    fn music_search_restores_text_tags_and_rejects_invalid_data() {
        let content = InputContent::new("ゲーム YM2151VGM NanoDrive 曲")
            .with_token(10..16, InlineToken::new("YM2151", "YM2151"))
            .unwrap()
            .with_token(16..19, InlineToken::new("VGM", "VGM"))
            .unwrap()
            .with_token(20..29, InlineToken::new("NanoDrive", "NanoDrive"))
            .unwrap();
        let snapshot = super::snapshot_music_search(&content);
        let restored = super::restore_music_search(&snapshot).unwrap();
        assert_eq!(restored, content);
        assert_eq!(
            search_terms(restored.text(), restored.tokens()),
            (
                "ゲーム 曲".into(),
                vec!["YM2151".into(), "VGM".into(), "NanoDrive".into()]
            )
        );
        for invalid in [
            serde_json::json!({"text": "éVGM", "tokens": [{"start": 1, "end": 5, "id": "VGM"}]}),
            serde_json::json!({"text": "VGM", "tokens": [{"start": 0, "end": 3, "id": "MDX"}]}),
            serde_json::json!({"text": "VGM", "tokens": [{"start": 0, "end": 3, "id": "VGM"}, {"start": 0, "end": 3, "id": "VGM"}]}),
            serde_json::json!({"text": "bad\ntext", "tokens": []}),
            serde_json::json!({"text": 1}),
        ] {
            assert!(super::restore_music_search(&invalid).is_err());
        }
        let empty = InputContent::new("");
        assert_eq!(
            super::restore_music_search(&super::snapshot_music_search(&empty)).unwrap(),
            empty
        );
    }

    #[test]
    fn music_search_restores_from_saved_configuration() {
        let content = InputContent::new("song AY8910")
            .with_token(5..11, InlineToken::new("AY8910", "AY8910"))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let config = crate::library::Config {
            music_search: Some(super::snapshot_music_search(&content)),
            ..crate::library::Config::default()
        };
        crate::library::save_config(&path, &config).unwrap();
        let loaded = crate::library::load_config(&path).unwrap();
        let restored = super::restore_music_search(loaded.music_search.as_ref().unwrap()).unwrap();
        assert_eq!(restored, content);
        assert_eq!(
            search_terms(restored.text(), restored.tokens()),
            ("song".into(), vec!["AY8910".into()])
        );
    }
}
