use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::progress::Progress;
use gpui_kit::*;

use super::{
    ACCENT_COLOR, AppView, LIBRARY_SCAN_NOTIFICATION_DURATION, LibraryScanNotification, ScanOrigin,
    ScanProgress, ScanProgressView, error_notification, library, notification_copy_row,
    notification_copy_text,
};

use super::notification::error_details_notification;

impl Render for ScanProgressView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let message = scan_progress_text(self.origin, self.progress);
        let copy_text = notification_copy_text("Scanning library", &message, None).into();
        div()
            .flex()
            .flex_col()
            .child(div().text_sm().child(message))
            .child(
                div().mt_2().child(
                    Progress::new("library-scan-progress")
                        .loading(true)
                        .color(rgb(ACCENT_COLOR))
                        .accessibility_label("Library scan in progress"),
                ),
            )
            .child(notification_copy_row(copy_text))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ScanProgressAction {
    Show,
    Update,
    None,
}

impl AppView {
    pub(super) fn load_playlist_metadata(&mut self, origin: ScanOrigin, cx: &mut Context<Self>) {
        self.playlist_tracks.clear();
        let paths: HashSet<_> = self
            .config
            .playlist
            .iter()
            .filter(|path| !self.track_by_path.contains_key(*path))
            .cloned()
            .collect();
        if paths.is_empty() {
            return;
        }
        let scan_id = self.library_scan.generation;
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let metadata = library::read_track_info(&path);
                            (path, metadata)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.library_scan.generation != scan_id {
                    return;
                }
                let remaining: HashSet<_> = view.config.playlist.iter().collect();
                let mut errors = Vec::new();
                for (path, result) in results {
                    if !remaining.contains(&path) || view.track_by_path.contains_key(&path) {
                        continue;
                    }
                    match result {
                        Ok(track) => {
                            view.playlist_tracks.insert(path, track);
                        }
                        Err(error) => errors.push(format!("{}: {error:#}", path.display())),
                    }
                }
                let errors = reported_scan_errors(origin, errors);
                if !errors.is_empty() {
                    view.pending_errors.push(error_details_notification(
                        "Playlist metadata errors",
                        format!("{} errors", errors.len()),
                        errors,
                    ));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn scan(&mut self, origin: ScanOrigin, cx: &mut Context<Self>) {
        self.library_scan.generation = self.library_scan.generation.wrapping_add(1);
        let scan_id = self.library_scan.generation;
        *self
            .library_scan
            .cache_generation
            .lock()
            .expect("cache generation mutex poisoned") = scan_id;
        let cache_generation = self.library_scan.cache_generation.clone();
        let cache_path = self
            .config_path
            .as_ref()
            .map(|path| path.with_file_name("library-cache.json.gz"));
        let dirs = self.config.directories.clone();
        let progress = Arc::new(Mutex::new(ScanProgress::default()));
        self.library_scan.progress = Some((progress.clone(), origin));
        self.library_scan.displayed_progress = None;
        self.library_scan.progress_updated_at = None;
        self.library_scan.completed_notification = None;
        self.library_scan.notification_expires_at = None;
        self.library_scan.active = true;
        self.status = "Scanning directories...".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (result, track_by_path, cache_errors) = cx
                .background_spawn(async move {
                    let (result, cache_errors) = load_or_scan_library(
                        origin,
                        &dirs,
                        cache_path.as_deref(),
                        &cache_generation,
                        scan_id,
                        |value| {
                            *progress.lock().expect("scan progress mutex poisoned") = value;
                        },
                    );
                    let track_by_path = result
                        .tracks
                        .iter()
                        .enumerate()
                        .map(|(index, track)| (track.path.clone(), index))
                        .collect();
                    (result, track_by_path, cache_errors)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.library_scan.generation != scan_id {
                    return;
                }
                for error in cache_errors {
                    view.pending_errors
                        .push(error_notification("Library cache error", error));
                }
                view.library_scan.active = false;
                view.clear_album_artwork(cx);
                view.tracks = result.tracks;
                view.track_by_path = track_by_path;
                view.available_chips = view
                    .tracks
                    .iter()
                    .flat_map(|track| track.chips.iter().flat_map(|chip| chip.search_names()))
                    .collect();
                view.available_chips.sort_unstable();
                view.available_chips.dedup();
                view.available_systems = view
                    .tracks
                    .iter()
                    .filter_map(|track| track.metadata.system_name.as_deref())
                    .map(str::trim)
                    .filter(|system| !system.is_empty())
                    .map(str::to_owned)
                    .collect();
                view.available_systems
                    .sort_unstable_by_key(|system| system.to_lowercase());
                view.available_systems
                    .dedup_by(|left, right| left.eq_ignore_ascii_case(right));
                view.directories = result.directories;
                for directory in &view.directories {
                    if directory.depth == 0 {
                        view.expanded_directories
                            .entry(directory.root.clone())
                            .or_insert_with(|| HashSet::from([directory.path.clone()]));
                    }
                }
                let selected = view
                    .pending_library_selection
                    .take()
                    .or_else(|| view.selected_directory.clone())
                    .filter(|selected| {
                        view.directories.iter().any(|entry| &entry.path == selected)
                    });
                if view.selected_directory != selected
                    || view.config.selected_library_directory != selected
                {
                    view.selected_directory = selected.clone();
                    view.config.selected_library_directory = selected;
                    view.save();
                }
                if let Some(collapsed) = view.pending_music_all_albums_collapsed {
                    view.collapsed_albums.clear();
                    if collapsed {
                        view.collapsed_albums.extend(
                            view.tracks
                                .iter()
                                .filter_map(|track| track.path.parent().map(Path::to_path_buf)),
                        );
                    }
                }
                view.update_directory_tree();
                view.update_filter(cx);
                view.status = format!("{} tracks found", view.tracks.len());
                view.library_scan.progress = None;
                view.library_scan.completed_notification = Some((
                    view.tracks.len(),
                    reported_scan_errors(origin, result.errors),
                ));
                view.load_playlist_metadata(origin, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn poll_scan_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .library_scan
            .notification_expires_at
            .is_some_and(|expires_at| Instant::now() >= expires_at)
        {
            window.remove_notification::<LibraryScanNotification>(cx);
            self.library_scan.notification_expires_at = None;
        }
        if let Some((count, errors)) = self.library_scan.completed_notification.take() {
            self.library_scan.notification_shown = false;
            let successful = errors.is_empty();
            let notification = if successful {
                let message = format!("{count} tracks found");
                let copy_text: SharedString =
                    notification_copy_text("Library scan complete", &message, None).into();
                Notification::success(message)
                    .title("Library scan complete")
                    .content(move |_, _, _| {
                        notification_copy_row(copy_text.clone()).into_any_element()
                    })
            } else {
                let summary = format!("{count} tracks found; {} errors", errors.len());
                error_details_notification("Library scan completed with errors", summary, errors)
            };
            window.push_notification(notification.id::<LibraryScanNotification>(), cx);
            if successful {
                self.library_scan.notification_expires_at =
                    Some(Instant::now() + LIBRARY_SCAN_NOTIFICATION_DURATION);
            }
        } else if let Some((progress, origin)) = &self.library_scan.progress {
            let progress = *progress.lock().expect("scan progress mutex poisoned");
            let action = scan_progress_action(
                self.library_scan.notification_shown,
                self.library_scan.displayed_progress,
                progress,
                self.library_scan
                    .progress_updated_at
                    .map(|updated| updated.elapsed()),
            );
            if action != ScanProgressAction::None {
                self.library_scan.displayed_progress = Some(progress);
                self.library_scan.progress_updated_at = Some(Instant::now());
                self.library_scan.progress_view.update(cx, |view, cx| {
                    view.progress = progress;
                    view.origin = *origin;
                    cx.notify();
                });
            }
            if action == ScanProgressAction::Show {
                self.library_scan.notification_shown = true;
                let progress_view = self.library_scan.progress_view.clone();
                window.push_notification(
                    Notification::new()
                        .with_type(NotificationType::Info)
                        .title("Scanning library")
                        .id::<LibraryScanNotification>()
                        .autohide(false)
                        .content(move |_, _, _| progress_view.clone().into_any_element()),
                    cx,
                );
            }
        }
    }
}

fn reported_scan_errors(origin: ScanOrigin, errors: Vec<String>) -> Vec<String> {
    if origin.reports_errors() {
        errors
    } else {
        Vec::new()
    }
}

fn scan_progress_text(origin: ScanOrigin, progress: ScanProgress) -> String {
    if origin.reports_errors() {
        format!(
            "{} files scanned; {} errors",
            progress.files, progress.errors
        )
    } else {
        format!("{} files scanned", progress.files)
    }
}

fn load_or_scan_library(
    origin: ScanOrigin,
    dirs: &[PathBuf],
    cache_path: Option<&Path>,
    cache_generation: &Mutex<u64>,
    scan_id: u64,
    report: impl FnMut(ScanProgress),
) -> (library::ScanResult, Vec<String>) {
    let mut cache_errors = Vec::new();
    let cached = if matches!(origin, ScanOrigin::Startup) {
        cache_path.and_then(|path| match library::load_library_cache(path, dirs) {
            Ok(result) => result,
            Err(error) => {
                cache_errors.push(format!("Failed to load library cache: {error:#}"));
                None
            }
        })
    } else {
        None
    };
    let result = cached.unwrap_or_else(|| {
        let result = library::scan_with_progress(dirs, report);
        if let Some(path) = cache_path {
            if result.cacheable {
                let saved = library::prepare_library_cache(path, dirs, &result).and_then(|temporary| {
                    let generation = cache_generation.lock().expect("cache generation mutex poisoned");
                    if *generation == scan_id {
                        library::publish_library_cache(temporary, path)?;
                    }
                    Ok(())
                });
                if let Err(error) = saved {
                    cache_errors.push(format!("Failed to save library cache: {error:#}"));
                }
            } else {
                cache_errors.push(
                    "Library cache was not saved because the scan could not access some files or folders. Use Rescan for details.".into(),
                );
            }
        }
        result
    });
    (result, cache_errors)
}

fn scan_progress_action(
    shown: bool,
    previous: Option<ScanProgress>,
    current: ScanProgress,
    elapsed: Option<Duration>,
) -> ScanProgressAction {
    if !shown {
        ScanProgressAction::Show
    } else if previous != Some(current)
        && elapsed.is_none_or(|elapsed| elapsed >= Duration::from_secs(1))
    {
        ScanProgressAction::Update
    } else {
        ScanProgressAction::None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn library_cache_keeps_valid_tracks_when_music_files_are_invalid() {
        use super::{ScanOrigin, load_or_scan_library};
        use std::sync::Mutex;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("music");
        std::fs::create_dir(&root).unwrap();
        let valid = root.join("valid.vgm");
        let invalid = root.join("invalid.vgm");
        let bytes = Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap();
        std::fs::write(&valid, &bytes).unwrap();
        std::fs::write(&invalid, b"invalid").unwrap();
        let cache = dir.path().join("library-cache.json.gz");
        let roots = vec![root];
        let generation = Mutex::new(1);
        let run =
            |origin| load_or_scan_library(origin, &roots, Some(&cache), &generation, 1, |_| {});

        let (scanned, errors) = run(ScanOrigin::Startup);
        assert_eq!(scanned.tracks.len(), 1);
        assert_eq!(scanned.errors.len(), 1);
        assert!(errors.is_empty());
        assert!(cache.exists());

        std::fs::write(&invalid, &bytes).unwrap();
        let (cached, errors) = run(ScanOrigin::Startup);
        assert_eq!(cached.tracks.len(), 1);
        assert!(errors.is_empty());
        let (rescanned, errors) = run(ScanOrigin::Rescan);
        assert_eq!(rescanned.tracks.len(), 2);
        assert!(rescanned.errors.is_empty());
        assert!(errors.is_empty());
        assert_eq!(run(ScanOrigin::Startup).0.tracks.len(), 2);
    }

    #[test]
    fn library_cache_is_used_only_on_startup_and_not_replaced_by_failed_or_obsolete_scans() {
        use super::{ScanOrigin, load_or_scan_library};
        use std::sync::Mutex;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("music");
        std::fs::create_dir(&root).unwrap();
        let song = root.join("song.vgm");
        std::fs::write(
            &song,
            Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap(),
        )
        .unwrap();
        let cache = dir.path().join("library-cache.json.gz");
        let roots = vec![root];
        let generation = Mutex::new(1);
        let run = |origin, id| {
            load_or_scan_library(origin, &roots, Some(&cache), &generation, id, |_| {})
        };
        let (first, errors) = run(ScanOrigin::Startup, 1);
        assert!(errors.is_empty());
        assert_eq!(first.tracks.len(), 1);
        assert!(cache.exists());

        std::fs::remove_file(&song).unwrap();
        let (cached, errors) = run(ScanOrigin::Startup, 1);
        assert!(errors.is_empty());
        assert_eq!(cached.tracks.len(), 1);
        let (obsolete, errors) = run(ScanOrigin::Add, 0);
        assert!(errors.is_empty());
        assert!(obsolete.tracks.is_empty());
        assert_eq!(run(ScanOrigin::Startup, 1).0.tracks.len(), 1);

        std::fs::write(&song, b"invalid").unwrap();
        let (partial, errors) = run(ScanOrigin::Rescan, 1);
        assert_eq!(partial.errors.len(), 1);
        assert!(errors.is_empty());
        assert!(run(ScanOrigin::Startup, 1).0.tracks.is_empty());

        let moved_root = dir.path().join("unavailable");
        std::fs::rename(&roots[0], &moved_root).unwrap();
        let (failed, errors) = run(ScanOrigin::Rescan, 1);
        assert!(!failed.errors.is_empty());
        assert!(!errors.is_empty());
        assert!(run(ScanOrigin::Startup, 1).0.tracks.is_empty());
        std::fs::rename(&moved_root, &roots[0]).unwrap();

        std::fs::remove_file(&song).unwrap();
        let (refreshed, errors) = run(ScanOrigin::Rescan, 1);
        assert!(errors.is_empty());
        assert!(refreshed.tracks.is_empty());
        assert!(run(ScanOrigin::Startup, 1).0.tracks.is_empty());

        let mut truncated = std::fs::read(&cache).unwrap();
        truncated.truncate(truncated.len() - 4);
        std::fs::write(&cache, truncated).unwrap();
        let (recovered, errors) = run(ScanOrigin::Startup, 1);
        assert!(recovered.tracks.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(run(ScanOrigin::Startup, 1).1.is_empty());
    }
    #[test]
    fn scan_errors_are_not_notified_for_background_scans() {
        use super::{ScanOrigin, reported_scan_errors, scan_progress_text};

        let progress = super::ScanProgress {
            files: 12,
            errors: 2,
        };
        let errors = vec!["bad track".to_owned(), "missing directory".to_owned()];
        assert_eq!(
            scan_progress_text(ScanOrigin::Background, progress),
            "12 files scanned"
        );
        assert!(reported_scan_errors(ScanOrigin::Background, errors.clone()).is_empty());
        for origin in [ScanOrigin::Add, ScanOrigin::Rescan] {
            assert_eq!(
                scan_progress_text(origin, progress),
                "12 files scanned; 2 errors"
            );
            assert_eq!(reported_scan_errors(origin, errors.clone()), errors);
        }
    }

    #[test]
    fn scan_progress_is_shown_once_and_then_updated_in_place() {
        use super::{ScanProgress, ScanProgressAction, scan_progress_action};
        use std::time::Duration;

        let initial = ScanProgress::default();
        let next = ScanProgress {
            files: 1,
            errors: 0,
        };
        assert_eq!(
            scan_progress_action(false, None, initial, None),
            ScanProgressAction::Show
        );
        assert_eq!(
            scan_progress_action(true, Some(initial), next, Some(Duration::from_millis(500))),
            ScanProgressAction::None
        );
        assert_eq!(
            scan_progress_action(true, Some(initial), next, Some(Duration::from_secs(1))),
            ScanProgressAction::Update
        );
        assert_eq!(
            scan_progress_action(true, Some(next), next, Some(Duration::from_secs(2))),
            ScanProgressAction::None
        );
        assert_eq!(
            scan_progress_action(true, None, initial, None),
            ScanProgressAction::Update
        );
        assert_eq!(
            scan_progress_action(false, None, initial, None),
            ScanProgressAction::Show
        );
    }
}
