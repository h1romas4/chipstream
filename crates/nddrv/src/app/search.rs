use std::ops::Range;
use std::path::PathBuf;

use gpui_kit::component::input::{InlineToken, InlineTokenSpan, InputContent};

use crate::{advanced_search::AdvancedSearch, library};

pub(super) const ADVANCED_TAG: &str = "Advanced";

pub(super) fn scan_advanced(
    candidates: &[(usize, PathBuf)],
    conditions: &AdvancedSearch,
    is_cancelled: impl Fn() -> bool,
    mut on_progress: impl FnMut(usize),
) -> Option<(Vec<usize>, Vec<String>)> {
    let mut matches = Vec::new();
    let mut errors = Vec::new();
    for (count, (index, path)) in candidates.iter().enumerate() {
        if is_cancelled() {
            return None;
        }
        match conditions.matches_path(path) {
            Ok(true) => matches.push(*index),
            Ok(false) => {}
            Err(error) => errors.push(format!("{}: {error:#}", path.display())),
        }
        on_progress(count + 1);
    }
    Some((matches, errors))
}

pub(super) fn advanced_token_range(tokens: &[InlineTokenSpan]) -> Option<Range<usize>> {
    tokens
        .iter()
        .find(|token| token.token().id().as_ref() == ADVANCED_TAG)
        .map(InlineTokenSpan::range)
}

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
    let mut text = String::new();
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut removed_advanced = false;
    for span in content.tokens() {
        let range = span.range();
        text.push_str(&content.text()[start..range.start]);
        if span.token().id().as_ref() == ADVANCED_TAG {
            text.push(' ');
            removed_advanced = true;
        } else {
            let token_start = text.len();
            text.push_str(&content.text()[range.clone()]);
            tokens.push(serde_json::json!({
                "start": token_start,
                "end": text.len(),
                "id": span.token().id().as_ref(),
            }));
        }
        start = range.end;
    }
    text.push_str(&content.text()[start..]);
    if removed_advanced && tokens.is_empty() {
        text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    serde_json::json!({ "text": text, "tokens": tokens })
}

pub(super) fn restore_music_search(value: &serde_json::Value) -> Result<InputContent, String> {
    let content = parse_music_search(value)?;
    if advanced_token_range(content.tokens()).is_some() {
        parse_music_search(&snapshot_music_search(&content))
    } else {
        Ok(content)
    }
}

fn parse_music_search(value: &serde_json::Value) -> Result<InputContent, String> {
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
    chips: &[String],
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
            .chain(chips.iter().map(String::as_str))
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
    fn advanced_scan_reports_each_candidate_and_stops_when_cancelled() {
        let directory = tempfile::tempdir().unwrap();
        let valid = directory.path().join("valid.vgm");
        let invalid = directory.path().join("invalid.vgm");
        std::fs::write(
            &valid,
            Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap(),
        )
        .unwrap();
        std::fs::write(&invalid, b"invalid").unwrap();
        let candidates = vec![
            (7, valid),
            (8, invalid),
            (9, directory.path().join("track.mdx")),
        ];
        let conditions = AdvancedSearch {
            extra_clocks: Some(false),
            ..Default::default()
        };
        let mut updates = Vec::new();
        let (matches, errors) = scan_advanced(
            &candidates,
            &conditions,
            || false,
            |count| updates.push(count),
        )
        .unwrap();
        assert_eq!(matches, [7]);
        assert_eq!(errors.len(), 1);
        assert_eq!(updates, [1, 2, 3]);

        let completed = std::cell::Cell::new(0);
        assert!(
            scan_advanced(
                &candidates,
                &conditions,
                || completed.get() == 1,
                |count| completed.set(count),
            )
            .is_none()
        );
        assert_eq!(completed.get(), 1);
    }

    #[test]
    fn chip_suggestions_match_at_the_cursor_and_skip_existing_tokens() {
        let chips = ["Sega PCM", "YM2151", "YM2612"].map(str::to_owned);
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
    fn chip_count_suggestions_and_search_tokens_round_trip() {
        let chips = ["YM2203", "YM2203x2"].map(str::to_owned);
        assert_eq!(
            chip_suggestions("ym2203x", 7, &[], &chips, &[], false),
            Some((0..7, vec!["YM2203x2".into()]))
        );
        let content = InputContent::new("YM2203x2")
            .with_token(0..8, InlineToken::new("YM2203x2", "YM2203x2"))
            .unwrap();
        let restored = restore_music_search(&snapshot_music_search(&content)).unwrap();
        assert_eq!(restored, content);
        assert_eq!(
            search_terms(restored.text(), restored.tokens()),
            (String::new(), vec!["YM2203x2".into()])
        );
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
    fn advanced_token_is_not_restored_but_other_search_terms_are() {
        let content = InputContent::new("game Advanced")
            .with_token(
                5..13,
                InlineToken::new(super::ADVANCED_TAG, super::ADVANCED_TAG),
            )
            .unwrap();
        let restored =
            super::restore_music_search(&super::snapshot_music_search(&content)).unwrap();
        assert_eq!(
            search_terms(restored.text(), restored.tokens()),
            ("game".into(), vec![])
        );
        assert_eq!(super::advanced_token_range(content.tokens()), Some(5..13));
        assert_eq!(super::advanced_token_range(&[]), None);

        let content = InputContent::new("曲 YM2151 Advanced VGM")
            .with_token(4..10, InlineToken::new("YM2151", "YM2151"))
            .unwrap()
            .with_token(
                11..19,
                InlineToken::new(super::ADVANCED_TAG, super::ADVANCED_TAG),
            )
            .unwrap()
            .with_token(20..23, InlineToken::new("VGM", "VGM"))
            .unwrap();
        assert_eq!(super::advanced_token_range(content.tokens()), Some(11..19));
        let restored =
            super::restore_music_search(&super::snapshot_music_search(&content)).unwrap();
        assert_eq!(
            search_terms(restored.text(), restored.tokens()),
            ("曲".into(), vec!["YM2151".into(), "VGM".into()])
        );

        let legacy = serde_json::json!({
            "text": "曲 YM2151 Advanced VGM",
            "tokens": [
                {"start": 4, "end": 10, "id": "YM2151"},
                {"start": 11, "end": 19, "id": "Advanced"},
                {"start": 20, "end": 23, "id": "VGM"}
            ]
        });
        assert_eq!(super::restore_music_search(&legacy).unwrap(), restored);

        let adjacent = InputContent::new("beforeAdvancedafter")
            .with_token(
                6..14,
                InlineToken::new(super::ADVANCED_TAG, super::ADVANCED_TAG),
            )
            .unwrap();
        let restored =
            super::restore_music_search(&super::snapshot_music_search(&adjacent)).unwrap();
        assert_eq!(restored.text().as_ref(), "before after");

        let spaced = InputContent::new("game   music Advanced")
            .with_token(
                13..21,
                InlineToken::new(super::ADVANCED_TAG, super::ADVANCED_TAG),
            )
            .unwrap();
        let restored = super::restore_music_search(&super::snapshot_music_search(&spaced)).unwrap();
        assert_eq!(
            search_terms(restored.text(), restored.tokens()).0,
            "game music"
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
