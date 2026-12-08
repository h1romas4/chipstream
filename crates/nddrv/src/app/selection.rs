use std::collections::HashSet;
use std::hash::Hash;
use std::path::PathBuf;

use gpui_kit::Keystroke;

use super::{DetailsSelection, Page};

pub(super) fn update_selection_order<T: Clone + Eq + Hash>(
    order: &mut Vec<T>,
    selected: &HashSet<T>,
    visible: impl IntoIterator<Item = T>,
    touched: Option<&T>,
) {
    order.retain(|path| selected.contains(path));
    let mut seen: HashSet<_> = order.iter().cloned().collect();
    if seen.len() != selected.len() {
        if selected.len() == seen.len() + 1
            && let Some(path) = touched.filter(|path| selected.contains(*path))
            && seen.insert(path.clone())
        {
            order.push(path.clone());
        } else {
            for path in visible {
                if selected.contains(&path) && seen.insert(path.clone()) {
                    order.push(path);
                }
            }
        }
    }
    if let Some(path) = touched.filter(|path| selected.contains(*path)) {
        order.retain(|entry| entry != path);
        order.push(path.clone());
    }
}

pub(super) fn select_item<T: Eq + Hash>(selection: &mut HashSet<T>, item: T, toggle: bool) {
    if toggle {
        if !selection.remove(&item) {
            selection.insert(item);
        }
    } else {
        selection.clear();
        selection.insert(item);
    }
}

pub(super) fn select_for_context<T: Eq + Hash>(
    selection: &mut HashSet<T>,
    item: T,
) -> (bool, bool) {
    let changed = if !selection.contains(&item) {
        select_item(selection, item, false);
        true
    } else {
        false
    };
    (changed, selection.len() == 1)
}

pub(super) fn inclusive_range(a: usize, b: usize) -> std::ops::RangeInclusive<usize> {
    a.min(b)..=a.max(b)
}

pub(super) fn is_select_all(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    keystroke.key == "a"
        && (modifiers.control || modifiers.platform)
        && !modifiers.alt
        && !modifiers.shift
        && !modifiers.function
}

pub(super) fn is_search_shortcut(keystroke: &Keystroke, page: Page) -> bool {
    let modifiers = keystroke.modifiers;
    page == Page::Library
        && keystroke.key == "f"
        && (modifiers.control || modifiers.platform)
        && !modifiers.alt
        && !modifiers.shift
        && !modifiers.function
}

pub(super) fn is_play_shortcut(keystroke: &Keystroke, page: Page, has_tracks: bool) -> bool {
    let modifiers = keystroke.modifiers;
    has_tracks
        && matches!(page, Page::Library | Page::Piano)
        && keystroke.key == "f5"
        && !modifiers.control
        && !modifiers.platform
        && !modifiers.alt
        && !modifiers.shift
        && !modifiers.function
}

pub(super) fn is_stop_shortcut(keystroke: &Keystroke, page: Page, active: bool) -> bool {
    let modifiers = keystroke.modifiers;
    active
        && matches!(page, Page::Library | Page::Piano)
        && keystroke.key == "f5"
        && modifiers.shift
        && !modifiers.control
        && !modifiers.platform
        && !modifiers.alt
        && !modifiers.function
}

pub(super) fn piano_seek_shortcut(keystroke: &Keystroke, page: Page) -> Option<i32> {
    let modifiers = keystroke.modifiers;
    if page != Page::Piano
        || modifiers.control
        || modifiers.platform
        || modifiers.alt
        || modifiers.shift
        || modifiers.function
    {
        return None;
    }
    match keystroke.key.as_str() {
        "left" => Some(-5),
        "right" => Some(5),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ListKey {
    SelectAll,
    CollapseAllAlbums,
    ExpandAllAlbums,
    Up,
    Down,
    ExtendUp,
    ExtendDown,
    Add,
    Play,
    Delete,
}

pub(super) fn list_key(keystroke: &Keystroke, list: DetailsSelection) -> Option<ListKey> {
    if is_select_all(keystroke) {
        return Some(ListKey::SelectAll);
    }
    let modifiers = keystroke.modifiers;
    if matches!(list, DetailsSelection::Music)
        && (modifiers.control || modifiers.platform)
        && modifiers.shift
        && !modifiers.alt
        && !modifiers.function
    {
        return match keystroke.key.as_str() {
            "left" => Some(ListKey::CollapseAllAlbums),
            "right" => Some(ListKey::ExpandAllAlbums),
            _ => None,
        };
    }
    if modifiers.control || modifiers.platform || modifiers.alt || modifiers.function {
        return None;
    }
    match (keystroke.key.as_str(), list) {
        ("up", _) if modifiers.shift => Some(ListKey::ExtendUp),
        ("down", _) if modifiers.shift => Some(ListKey::ExtendDown),
        ("up", _) => Some(ListKey::Up),
        ("down", _) => Some(ListKey::Down),
        ("enter", DetailsSelection::Music) if !modifiers.shift => Some(ListKey::Add),
        ("enter", DetailsSelection::Playlist) if !modifiers.shift => Some(ListKey::Play),
        ("delete", DetailsSelection::Playlist) if !modifiers.shift => Some(ListKey::Delete),
        _ => None,
    }
}

pub(super) fn global_music_album_shortcut(keystroke: &Keystroke, page: Page) -> Option<ListKey> {
    if page != Page::Library {
        return None;
    }
    match list_key(keystroke, DetailsSelection::Music) {
        Some(ListKey::CollapseAllAlbums) => Some(ListKey::CollapseAllAlbums),
        Some(ListKey::ExpandAllAlbums) => Some(ListKey::ExpandAllAlbums),
        _ => None,
    }
}

pub(super) fn single_queue_selection(selection: &HashSet<usize>, len: usize) -> Option<usize> {
    if selection.len() != 1 {
        return None;
    }
    selection
        .iter()
        .copied()
        .next()
        .filter(|&index| index < len)
}

pub(super) fn list_cursor_index(current: Option<usize>, len: usize) -> Option<usize> {
    current
        .filter(|&index| index < len)
        .or((len > 0).then_some(0))
}

pub(super) fn list_selection_step(current: Option<usize>, len: usize, down: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match current.filter(|&index| index < len) {
        Some(index) if down => Some(index.saturating_add(1).min(len - 1)),
        Some(index) => Some(index.saturating_sub(1)),
        None if down => Some(0),
        None => Some(len - 1),
    }
}

pub(super) fn list_selection_target(
    current: Option<usize>,
    anchor: Option<usize>,
    len: usize,
    down: bool,
    extend: bool,
) -> Option<(usize, usize)> {
    let current = current.filter(|&index| index < len);
    let index = list_selection_step(current, len, down)?;
    let anchor = if extend {
        current
            .map(|current| anchor.filter(|&anchor| anchor < len).unwrap_or(current))
            .unwrap_or(index)
    } else {
        index
    };
    Some((index, anchor))
}

pub(super) fn select_range<T: Eq + Hash>(
    selection: &mut HashSet<T>,
    items: impl IntoIterator<Item = T>,
    additive: bool,
) {
    if !additive {
        selection.clear();
    }
    selection.extend(items);
}

pub(super) fn remove_playlist_entries(
    playlist: &mut Vec<PathBuf>,
    removed: &HashSet<usize>,
    playing: Option<usize>,
) -> (Option<usize>, bool) {
    let stopped = playing.is_some_and(|index| removed.contains(&index));
    let playing = playing
        .filter(|_| !stopped)
        .map(|index| index - removed.iter().filter(|&&removed| removed < index).count());
    let mut index = 0;
    playlist.retain(|_| {
        let keep = !removed.contains(&index);
        index += 1;
        keep
    });
    (playing, stopped)
}

pub(super) fn adjacent_track(current: Option<usize>, len: usize, forward: bool) -> Option<usize> {
    let current = current.filter(|&index| index < len)?;
    if forward {
        current.checked_add(1).filter(|&index| index < len)
    } else {
        current.checked_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piano_seek_shortcuts_require_unmodified_arrows_on_piano_page() {
        for (key, seconds) in [("left", -5), ("right", 5)] {
            let key = Keystroke::parse(key).unwrap();
            assert_eq!(piano_seek_shortcut(&key, Page::Piano), Some(seconds));
            assert_eq!(piano_seek_shortcut(&key, Page::Library), None);
            assert_eq!(piano_seek_shortcut(&key, Page::Devices), None);
        }
        for key in ["shift-left", "ctrl-right", "alt-left", "cmd-right", "up"] {
            assert_eq!(
                piano_seek_shortcut(&Keystroke::parse(key).unwrap(), Page::Piano),
                None
            );
        }
    }

    #[test]
    fn search_shortcut_accepts_control_and_platform_modifiers_only_in_library() {
        for key in ["ctrl-f", "cmd-f"] {
            let shortcut = Keystroke::parse(key).unwrap();
            assert!(is_search_shortcut(&shortcut, Page::Library));
            assert!(!is_search_shortcut(&shortcut, Page::Piano));
            assert!(!is_search_shortcut(&shortcut, Page::Devices));
        }
        for key in [
            "f",
            "ctrl-shift-f",
            "ctrl-alt-f",
            "cmd-shift-f",
            "cmd-alt-f",
            "ctrl-g",
            "cmd-g",
        ] {
            assert!(!is_search_shortcut(
                &Keystroke::parse(key).unwrap(),
                Page::Library
            ));
        }
    }

    #[test]
    fn play_shortcut_is_limited_to_library_and_piano() {
        let f5 = Keystroke::parse("f5").unwrap();
        assert!(is_play_shortcut(&f5, Page::Library, true));
        assert!(is_play_shortcut(&f5, Page::Piano, true));
        assert!(!is_play_shortcut(&f5, Page::Devices, true));
        assert!(!is_play_shortcut(&f5, Page::Library, false));
        assert!(!is_play_shortcut(&f5, Page::Piano, false));
        assert!(!is_play_shortcut(
            &Keystroke::parse("shift-f5").unwrap(),
            Page::Library,
            true
        ));
        assert!(!is_play_shortcut(
            &Keystroke::parse("f6").unwrap(),
            Page::Piano,
            true
        ));
    }

    #[test]
    fn stop_shortcut_requires_active_playback_and_shift_f5() {
        let shift_f5 = Keystroke::parse("shift-f5").unwrap();
        assert!(is_stop_shortcut(&shift_f5, Page::Library, true));
        assert!(is_stop_shortcut(&shift_f5, Page::Piano, true));
        assert!(!is_stop_shortcut(&shift_f5, Page::Devices, true));
        assert!(!is_stop_shortcut(&shift_f5, Page::Library, false));
        assert!(!is_stop_shortcut(
            &Keystroke::parse("f5").unwrap(),
            Page::Piano,
            true
        ));
        assert!(!is_stop_shortcut(
            &Keystroke::parse("ctrl-shift-f5").unwrap(),
            Page::Piano,
            true
        ));
    }

    #[test]
    fn list_shortcuts_are_scoped_to_the_focused_list_and_ignore_modifiers() {
        let key = |value: &'static str, list| list_key(&Keystroke::parse(value).unwrap(), list);
        for key_name in ["ctrl-shift-left", "cmd-shift-left"] {
            assert_eq!(
                key(key_name, DetailsSelection::Music),
                Some(ListKey::CollapseAllAlbums)
            );
            assert_eq!(key(key_name, DetailsSelection::Playlist), None);
        }
        for key_name in ["ctrl-shift-right", "cmd-shift-right"] {
            assert_eq!(
                key(key_name, DetailsSelection::Music),
                Some(ListKey::ExpandAllAlbums)
            );
            assert_eq!(key(key_name, DetailsSelection::Playlist), None);
        }
        for list in [DetailsSelection::Music, DetailsSelection::Playlist] {
            assert_eq!(key("up", list), Some(ListKey::Up));
            assert_eq!(key("down", list), Some(ListKey::Down));
            assert_eq!(key("shift-up", list), Some(ListKey::ExtendUp));
            assert_eq!(key("shift-down", list), Some(ListKey::ExtendDown));
            assert_eq!(key("ctrl-a", list), Some(ListKey::SelectAll));
            for modified in [
                "ctrl-down",
                "ctrl-shift-up",
                "shift-enter",
                "shift-delete",
                "alt-enter",
                "cmd-delete",
            ] {
                assert_eq!(key(modified, list), None);
            }
        }
        assert_eq!(key("enter", DetailsSelection::Music), Some(ListKey::Add));
        assert_eq!(key("delete", DetailsSelection::Music), None);
        assert_eq!(
            key("enter", DetailsSelection::Playlist),
            Some(ListKey::Play)
        );
        assert_eq!(
            key("delete", DetailsSelection::Playlist),
            Some(ListKey::Delete)
        );
    }

    #[test]
    fn music_album_shortcuts_work_anywhere_on_library_page() {
        for (key, action) in [
            ("ctrl-shift-left", ListKey::CollapseAllAlbums),
            ("cmd-shift-left", ListKey::CollapseAllAlbums),
            ("ctrl-shift-right", ListKey::ExpandAllAlbums),
            ("cmd-shift-right", ListKey::ExpandAllAlbums),
        ] {
            let keystroke = Keystroke::parse(key).unwrap();
            assert_eq!(
                global_music_album_shortcut(&keystroke, Page::Library),
                Some(action)
            );
            assert_eq!(global_music_album_shortcut(&keystroke, Page::Piano), None);
            assert_eq!(global_music_album_shortcut(&keystroke, Page::Devices), None);
        }
    }

    #[test]
    fn playlist_enter_requires_one_valid_selected_row() {
        assert_eq!(single_queue_selection(&HashSet::new(), 3), None);
        assert_eq!(single_queue_selection(&HashSet::from([1]), 3), Some(1));
        assert_eq!(single_queue_selection(&HashSet::from([0, 1]), 3), None);
        assert_eq!(single_queue_selection(&HashSet::from([3]), 3), None);
    }

    #[test]
    fn list_selection_navigation_handles_empty_and_boundaries() {
        assert_eq!(list_cursor_index(None, 0), None);
        assert_eq!(list_cursor_index(None, 3), Some(0));
        assert_eq!(list_cursor_index(Some(2), 3), Some(2));
        assert_eq!(list_cursor_index(Some(3), 3), Some(0));
        assert_eq!(
            list_selection_target(list_cursor_index(None, 3), None, 3, true, true),
            Some((1, 0))
        );
        assert_eq!(list_selection_step(None, 0, true), None);
        assert_eq!(list_selection_step(None, 3, true), Some(0));
        assert_eq!(list_selection_step(None, 3, false), Some(2));
        assert_eq!(list_selection_step(Some(1), 3, true), Some(2));
        assert_eq!(list_selection_step(Some(1), 3, false), Some(0));
        assert_eq!(list_selection_step(Some(2), 3, true), Some(2));
        assert_eq!(list_selection_step(Some(0), 3, false), Some(0));
        assert_eq!(list_selection_step(Some(3), 3, true), Some(0));
    }

    #[test]
    fn extended_list_selection_keeps_anchor_and_moves_endpoint() {
        assert_eq!(list_selection_target(None, None, 0, true, true), None);
        assert_eq!(
            list_selection_target(None, Some(2), 5, true, true),
            Some((0, 0))
        );
        assert_eq!(
            list_selection_target(Some(2), None, 5, true, true),
            Some((3, 2))
        );
        assert_eq!(
            list_selection_target(Some(3), Some(2), 5, true, true),
            Some((4, 2))
        );
        assert_eq!(
            list_selection_target(Some(4), Some(2), 5, false, true),
            Some((3, 2))
        );
        assert_eq!(
            list_selection_target(Some(2), Some(2), 5, false, true),
            Some((1, 2))
        );
        assert_eq!(
            list_selection_target(Some(4), Some(2), 5, false, false),
            Some((3, 3))
        );
        assert_eq!(
            list_selection_target(Some(2), Some(9), 5, true, true),
            Some((3, 2))
        );
    }

    #[test]
    fn extended_list_selection_expands_and_shrinks_across_anchor() {
        let mut selected = HashSet::from([2]);
        let mut order = vec![2];
        let anchor = Some(2);
        for (down, expected) in [
            (true, vec![2, 3]),
            (true, vec![2, 3, 4]),
            (false, vec![2, 3]),
            (false, vec![2]),
            (false, vec![1, 2]),
        ] {
            let (index, anchor) =
                list_selection_target(order.last().copied(), anchor, 5, down, true).unwrap();
            select_range(&mut selected, inclusive_range(anchor, index), false);
            update_selection_order(&mut order, &selected, 0..5, Some(&index));
            assert_eq!(selected, expected.into_iter().collect());
            assert_eq!(order.last(), Some(&index));
        }
    }

    #[test]
    fn selection_toggles_and_context_menu_preserves_selected_items() {
        let mut selected = HashSet::new();
        select_item(&mut selected, 1, false);
        select_item(&mut selected, 2, true);
        assert_eq!(select_for_context(&mut selected, 1), (false, false));
        assert_eq!(selected, HashSet::from([1, 2]));
        select_item(&mut selected, 1, true);
        assert_eq!(selected, HashSet::from([2]));
        assert_eq!(select_for_context(&mut selected, 3), (true, true));
        assert_eq!(selected, HashSet::from([3]));
        assert_eq!(select_for_context(&mut selected, 3), (false, true));
        select_item(&mut selected, 4, false);
        assert_eq!(selected, HashSet::from([4]));
    }

    #[test]
    fn context_copy_requires_one_selected_playlist_row_even_for_duplicate_paths() {
        let playlist = ["/music/a.vgm", "/music/a.vgm", "/music/b.vgm"];
        let mut selected = HashSet::from([0, 1]);
        assert_eq!(playlist[0], playlist[1]);
        assert_eq!(select_for_context(&mut selected, 1), (false, false));
        assert_eq!(select_for_context(&mut selected, 2), (true, true));
        assert_eq!(selected, HashSet::from([2]));
        assert_eq!(select_for_context(&mut selected, 2), (false, true));
    }

    #[test]
    fn select_all_shortcut_accepts_control_and_command_without_other_modifiers() {
        for key in ["ctrl-a", "cmd-a"] {
            assert!(is_select_all(&Keystroke::parse(key).unwrap()));
        }
        for key in ["a", "ctrl-shift-a", "ctrl-alt-a", "ctrl-b"] {
            assert!(!is_select_all(&Keystroke::parse(key).unwrap()));
        }
    }

    #[test]
    fn select_all_replaces_selection_with_visible_tracks_or_all_playlist_indices() {
        let tracks = ["a", "hidden", "b", "c"];
        let visible = [3, 0, 2];
        let mut selected = HashSet::from(["hidden"]);
        select_range(&mut selected, visible.iter().map(|&row| tracks[row]), false);
        assert_eq!(selected, HashSet::from(["a", "b", "c"]));
        select_range(&mut selected, std::iter::empty(), false);
        assert!(selected.is_empty());

        let playlist = ["a", "b", "a"];
        let mut queue = HashSet::new();
        select_range(&mut queue, 0..playlist.len(), false);
        assert_eq!(queue, HashSet::from([0, 1, 2]));
    }

    #[test]
    fn range_selection_is_inclusive_reversible_and_optionally_additive() {
        let mut selected = HashSet::from([9]);
        select_range(&mut selected, inclusive_range(3, 1), false);
        assert_eq!(selected, HashSet::from([1, 2, 3]));
        select_range(&mut selected, inclusive_range(3, 4), false);
        assert_eq!(selected, HashSet::from([3, 4]));
        select_range(&mut selected, inclusive_range(0, 1), true);
        assert_eq!(selected, HashSet::from([0, 1, 3, 4]));
        select_range(&mut selected, inclusive_range(2, 2), false);
        assert_eq!(selected, HashSet::from([2]));
    }

    #[test]
    fn range_selection_uses_visible_order_and_duplicate_queue_indices() {
        let tracks = ["a", "hidden", "b", "c"];
        let visible = [3, 0, 2];
        let mut selected = HashSet::new();
        select_range(
            &mut selected,
            inclusive_range(0, 1).map(|row| tracks[visible[row]]),
            false,
        );
        assert_eq!(selected, HashSet::from(["c", "a"]));

        let playlist = ["a", "b", "a"];
        let mut rows = HashSet::new();
        select_range(&mut rows, inclusive_range(1, 2), false);
        assert_eq!(rows, HashSet::from([1, 2]));
        assert_eq!(rows.iter().filter(|&&row| playlist[row] == "a").count(), 1);
    }

    #[test]
    fn removal_distinguishes_duplicates_and_updates_playing_index() {
        let mut playlist: Vec<PathBuf> = ["a", "b", "a", "c", "d"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let (playing, stopped) =
            remove_playlist_entries(&mut playlist, &HashSet::from([0, 3]), Some(2));
        assert_eq!(playlist, ["b", "a", "d"].map(PathBuf::from));
        assert_eq!(playing, Some(1));
        assert!(!stopped);

        let (playing, stopped) =
            remove_playlist_entries(&mut playlist, &HashSet::from([0, 1]), playing);
        assert_eq!(playlist, [PathBuf::from("d")]);
        assert_eq!(playing, None);
        assert!(stopped);

        let (playing, stopped) = remove_playlist_entries(&mut playlist, &HashSet::from([0]), None);
        assert!(playlist.is_empty());
        assert_eq!(playing, None);
        assert!(!stopped);
    }

    #[test]
    fn adjacent_track_does_not_wrap_or_navigate_when_stopped() {
        assert_eq!(adjacent_track(None, 3, true), None);
        assert_eq!(adjacent_track(Some(0), 3, false), None);
        assert_eq!(adjacent_track(Some(0), 3, true), Some(1));
        assert_eq!(adjacent_track(Some(1), 3, false), Some(0));
        assert_eq!(adjacent_track(Some(1), 3, true), Some(2));
        assert_eq!(adjacent_track(Some(2), 3, true), None);
        assert_eq!(adjacent_track(Some(3), 3, false), None);
        assert_eq!(adjacent_track(Some(0), 0, true), None);
    }
}
