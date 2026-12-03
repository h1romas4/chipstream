mod adapter;
mod artwork;
mod audio;
mod channel_mute;
mod device;
mod devices_view;
mod hardware;
mod library;
mod library_view;
mod mame;
mod notification;
mod patchbay;
mod piano_view;
mod playback;
mod recording;
mod routing;
mod search;
mod selection;
mod settings_view;
mod update;
mod visualizer;
mod window;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chipstream::metadata::TrackMetadata;
use chipstream::sequencer::{Chip, PlaybackDuration};
use gpui_kit::component::Colorize;
use gpui_kit::component::ElementExt;
use gpui_kit::component::Icon;
use gpui_kit::component::bubble::{Bubble, BubbleContent};
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::input::{
    InlineToken, Input, InputContent, InputEvent, InputState, InputToken,
};
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_kit::component::scroll::{ScrollableElement, Scrollbar, ScrollbarHandle, ScrollbarMode};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::setting::{
    NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme, Disableable, IndexPath, Sizable, Theme, ThemeMode, TitleBar, WindowExt,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use library::{
    ChipTag, Config, DirectoryEntry, MetadataLanguage, ScanProgress, Track, WindowSettings,
};
use notification::{
    error_details_notification, error_notification, notification_copy_row, notification_copy_text,
};
use playback::{Event, GainPart, GainSource, IdlePreview, Playback, VolumeMode};
use search::{
    chip_suggestions, restore_music_search, search_suggestion_kind, search_suggestion_label,
    search_terms, snapshot_music_search,
};
use selection::{
    ListKey, adjacent_track, global_music_album_shortcut, inclusive_range, is_play_shortcut,
    is_search_shortcut, is_stop_shortcut, list_cursor_index, list_key, list_selection_target,
    remove_playlist_entries, select_for_context, select_item, select_range, single_queue_selection,
    update_selection_order,
};
#[cfg(target_os = "macos")]
use window::configure_app_menu;
use window::{restored_window_bounds, update_window_settings, window_observation_ready};

const ACCENT_COLOR: u32 = 0x2fb3aa;
const ARTWORK_BACKGROUND_COLOR: u32 = 0x181818;
const APP_TITLE: &str = "NDDRV";
const SYSTEM_DEFAULT_AUDIO_DEVICE: &str = "system-default";
const DEVICE_DEFAULT_SAMPLE_RATE: &str = "device-default";
const LIBRARY_SCAN_NOTIFICATION_DURATION: Duration = Duration::from_millis(2_500);

const ALBUM_ANIMATION_DURATION: Duration = Duration::from_millis(180);

fn main() {
    application().with_assets(assets::AllAssets).run(|cx| {
        init(cx);
        #[cfg(target_os = "macos")]
        configure_app_menu(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        Theme::global_mut(cx).notification.placement = Anchor::BottomRight;
        let (config_path, config, config_error) = load_app_config();
        let visible = cx.primary_display().map(|display| display.visible_bounds());
        let bounds = restored_window_bounds(visible, config.window);
        let initial_size = bounds.get_bounds().size;
        let window_settings = config.window.unwrap_or(WindowSettings {
            width: initial_size.width.as_f32(),
            height: initial_size.height.as_f32(),
            maximized: false,
        });
        let options = WindowOptions {
            window_bounds: Some(bounds),
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some("nddrv".into()),
            ..TitleBar::window_options()
        };
        open_window(options, cx, |window, cx| {
            window.set_window_title(APP_TITLE);
            cx.new(|cx| {
                let mut app = AppView::new(
                    window,
                    cx,
                    config_path,
                    config,
                    config_error,
                    window_settings,
                );
                app.focus.focus(window, cx);
                cx.observe_window_bounds(window, |view, _, _| {
                    view.window.observation_pending = Some(Instant::now());
                })
                .detach();
                let view = cx.weak_entity();
                window.on_window_should_close(cx, move |window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.player.stop_and_wait();
                        view.recording_session = None;
                        view.capture_window_settings(window);
                        view.save_window_settings();
                        view.save_music_search(cx);
                    });
                    true
                });
                let handle = window.window_handle();
                cx.on_app_quit(move |view, cx| {
                    view.player.stop_and_wait();
                    if let Ok(Some(bounds)) = handle.update(cx, |_, window, _| {
                        window.is_visible().then(|| window.window_bounds())
                    }) {
                        view.record_window_bounds(bounds);
                    }
                    view.save_window_settings();
                    view.save_music_search(cx);
                    async {}
                })
                .detach();
                cx.on_release(|view, cx| {
                    view.player.stop_and_wait();
                    view.save_window_settings();
                    view.save_music_search(cx);
                })
                .detach();
                app.check_for_updates(cx);
                if !app.config.directories.is_empty() {
                    app.scan(ScanOrigin::Startup, cx);
                } else {
                    app.load_playlist_metadata(ScanOrigin::Background, cx);
                }
                app
            })
        })
        .expect("failed to open nddrv window");
    });
}

// Application state.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Library,
    Piano,
    Devices,
}

#[derive(Clone, Copy)]
enum DetailsSelection {
    Music,
    Playlist,
}

enum DeviceStatus {
    Connecting,
    Connected(Vec<ndsif::CapabilityEntry>),
    Disconnecting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MusicListRow {
    Album {
        directory: PathBuf,
        artwork_track: PathBuf,
        visible_track_count: usize,
        total_track_count: usize,
    },
    Track {
        filtered_index: usize,
    },
}

struct AlbumAnimation {
    directory: PathBuf,
    started: Instant,
    from: f32,
    to: f32,
}

impl AlbumAnimation {
    fn progress(&self, elapsed: Duration) -> f32 {
        let t = (elapsed.as_secs_f32() / ALBUM_ANIMATION_DURATION.as_secs_f32()).clamp(0., 1.);
        self.from + (self.to - self.from) * t
    }
}

#[derive(Clone, Copy)]
enum ScanOrigin {
    Startup,
    Background,
    Add,
    Rescan,
}

impl ScanOrigin {
    fn reports_errors(self) -> bool {
        matches!(self, Self::Add | Self::Rescan)
    }
}

struct DevicePort {
    select: Entity<SelectState<SearchableVec<String>>>,
    _subscription: Subscription,
}

struct LibraryScanNotification;

struct ScanProgressView {
    origin: ScanOrigin,
    progress: ScanProgress,
}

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

struct GainControl {
    slider: Entity<SliderState>,
    _subscription: Subscription,
}

struct WindowState {
    settings: WindowSettings,
    save_pending: Option<Instant>,
    observation_pending: Option<Instant>,
}

struct LibraryScanState {
    active: bool,
    generation: u64,
    cache_generation: Arc<Mutex<u64>>,
    progress: Option<(Arc<Mutex<ScanProgress>>, ScanOrigin)>,
    progress_view: Entity<ScanProgressView>,
    notification_shown: bool,
    displayed_progress: Option<ScanProgress>,
    progress_updated_at: Option<Instant>,
    completed_notification: Option<(usize, Vec<String>)>,
    notification_expires_at: Option<Instant>,
}

#[derive(Clone, PartialEq, Eq)]
struct IdlePreviewTarget {
    path: PathBuf,
    plan: Option<routing::PlaybackPlan>,
    looped: bool,
    settings: library::PlaybackSettings,
    vgm_settings: library::VgmSettings,
}

#[derive(Clone, PartialEq, Eq)]
struct DurationTarget {
    path: PathBuf,
    looped: bool,
    settings: library::PlaybackSettings,
}

#[derive(Default)]
struct DurationEstimate {
    target: Option<DurationTarget>,
    generation: u64,
    total: Option<PlaybackDuration>,
}

impl DurationEstimate {
    fn set_target(&mut self, target: Option<DurationTarget>) -> Option<(u64, DurationTarget)> {
        if self.target == target {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.total = None;
        self.target = target.clone();
        target.map(|target| (self.generation, target))
    }

    fn complete(&mut self, generation: u64, duration: PlaybackDuration) -> bool {
        if self.generation != generation || self.target.is_none() {
            return false;
        }
        self.total = Some(duration);
        true
    }
}

struct AppView {
    config_path: Option<PathBuf>,
    config: Config,
    window: WindowState,
    page: Page,
    roll_mode: visualizer::RollMode,
    roll_hidden_channels: HashSet<(u8, u8)>,
    device_service: device::DeviceService,
    device_status: HashMap<u64, DeviceStatus>,
    device_models: HashMap<u64, String>,
    device_ports: HashMap<u64, DevicePort>,
    available_ports: Vec<String>,
    scanning_ports: bool,
    routing: routing::SessionRouting,
    selected_source: Option<(routing::HardwareChip, routing::ChipInstance)>,
    mame_mode: bool,
    mame_device: Option<u64>,
    mame_server: Option<mame::Server>,
    mame_status: &'static str,
    mame_address: Entity<InputState>,
    mame_nd6_command: Entity<InputState>,
    mame_nd7_command: Entity<InputState>,
    mame_nd8_command: Entity<InputState>,
    tracks: Vec<Track>,
    track_by_path: HashMap<PathBuf, usize>,
    filtered_tracks: Vec<usize>,
    music_rows: Vec<MusicListRow>,
    collapsed_albums: HashSet<PathBuf>,
    album_animation: Option<AlbumAnimation>,
    selected_tracks: HashSet<PathBuf>,
    selected_queue: HashSet<usize>,
    track_anchor: Option<PathBuf>,
    track_selection_order: Vec<PathBuf>,
    queue_anchor: Option<usize>,
    queue_selection_order: Vec<usize>,
    details_selection: DetailsSelection,
    focus: FocusHandle,
    track_focus: FocusHandle,
    queue_focus: FocusHandle,
    _list_focus_subscriptions: Vec<Subscription>,
    playlist_tracks: HashMap<PathBuf, Track>,
    details_path: Option<PathBuf>,
    details_artwork: Option<Arc<RenderImage>>,
    details_artwork_loading: bool,
    details_artwork_error: bool,
    details_artwork_size: u32,
    details_request: u64,
    album_artwork: HashMap<(PathBuf, u32), Arc<RenderImage>>,
    album_artwork_loading: HashSet<(PathBuf, u32)>,
    album_artwork_loaded: HashSet<(PathBuf, u32)>,
    album_artwork_generation: u64,
    directories: Vec<DirectoryEntry>,
    visible_directories: Vec<usize>,
    expanded_directories: HashMap<PathBuf, HashSet<PathBuf>>,
    selected_directory: Option<PathBuf>,
    pending_library_selection: Option<PathBuf>,
    pending_music_all_albums_collapsed: Option<bool>,
    library_scroll: ListState,
    queue_scroll: UniformListScrollHandle,
    directory_scroll: UniformListScrollHandle,
    panel_state: Entity<ResizableState>,
    keep_side_widths: Option<bool>,
    query: Entity<InputState>,
    available_chips: Vec<&'static str>,
    available_systems: Vec<String>,
    suggestion_index: usize,
    suggestions_hidden: bool,
    _subscription: Subscription,
    volume: Entity<SliderState>,
    _volume_subscription: Subscription,
    gain_controls: HashMap<(Chip, GainPart), GainControl>,
    gain_sources: Option<Vec<GainSource>>,
    gain_sources_failed: bool,
    player: Playback,
    recording_session: Option<library::RecordingSettings>,
    idle_target: Option<IdlePreviewTarget>,
    idle_preview: Option<IdlePreview>,
    idle_preview_error: Option<String>,
    transition_preview: Option<IdlePreview>,
    piano_transition_pending: bool,
    piano_title_pending: bool,
    playing: Option<usize>,
    playing_hardware: bool,
    waiting_for_start: bool,
    displayed_volume_mode: VolumeMode,
    paused: bool,
    looped: bool,
    elapsed: u64,
    duration_estimate: DurationEstimate,
    playing_title: String,
    title_viewport_width: Pixels,
    measured_title: Option<(String, Pixels)>,
    status: String,
    update_available: Option<semver::Version>,
    persistence_error: Option<String>,
    pending_errors: Vec<Notification>,
    library_scan: LibraryScanState,
    _poll: Task<()>,
}

impl AppView {
    // Initialization and persistence.
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        config_path: Option<PathBuf>,
        mut config: Config,
        config_error: Option<String>,
        window_settings: WindowSettings,
    ) -> Self {
        let pending_library_selection = config.selected_library_directory.clone();
        let pending_music_all_albums_collapsed = Some(config.music_all_albums_collapsed);
        let (search_content, search_error) = match config.music_search.as_ref() {
            Some(saved) => match restore_music_search(saved) {
                Ok(content) => (content, None),
                Err(error) => {
                    config.music_search = None;
                    let message = format!("Saved Music search was cleared: {error}");
                    eprintln!("Configuration error: {message}");
                    (InputContent::new(""), Some(message))
                }
            },
            None => (InputContent::new(""), None),
        };
        let query = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .placeholder("Filter text, system, chip, format or NanoDrive");
            input.set_value(search_content, window, cx);
            input
        });
        let mame_address = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(mame::ADDRESS, window, cx);
            input
        });
        let mame_nd6_command = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(mame::Plugin::NanoDrive6.launch_example(), window, cx);
            input
        });
        let mame_nd7_command = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(mame::Plugin::NanoDrive7.launch_example(), window, cx);
            input
        });
        let mame_nd8_command = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(mame::Plugin::NanoDrive8.launch_example(), window, cx);
            input
        });
        let subscription =
            cx.subscribe_in(&query, window, |view: &mut Self, _, event, window, cx| {
                match event {
                    InputEvent::Change => {
                        view.suggestion_index = 0;
                        view.suggestions_hidden = false;
                        view.update_filter(cx);
                    }
                    InputEvent::Focus => {
                        view.suggestions_hidden = false;
                    }
                    InputEvent::Blur => {}
                    InputEvent::PressEnter { .. } => {
                        if let Some((_, chips)) = view.chip_suggestions(window, cx)
                            && let Some(chip) = chips.get(view.suggestion_index).cloned()
                        {
                            view.accept_chip(chip, window, cx);
                        }
                    }
                }
                cx.notify();
            });
        let volume = cx.new(|_| SliderState::new().default_value(100.));
        let scan_progress_view = cx.new(|_| ScanProgressView {
            origin: ScanOrigin::Background,
            progress: ScanProgress::default(),
        });
        let volume_subscription = cx.subscribe(&volume, |view: &mut Self, _, event, cx| {
            if let SliderEvent::Change(SliderValue::Single(value)) = event {
                if let Err(error) = view.player.set_volume(*value / 100.) {
                    view.pending_errors
                        .push(error_notification("Volume error", error.to_string()));
                }
                cx.notify();
            }
        });
        if config.routing.devices.is_empty() {
            config.routing.devices.push(routing::Device {
                id: 1,
                name: String::new(),
                port: String::new(),
                baud_rate: device::BAUD_RATE,
            });
        }
        let device_ports = config
            .routing
            .devices
            .iter()
            .map(|device| {
                (
                    device.id,
                    device_port(device.id, &device.port, &[], window, cx),
                )
            })
            .collect();
        let poll = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this
                    .update_in(cx, |view, window, cx| view.poll(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let pending_errors = config_error
            .as_ref()
            .map(|error| error_notification("Configuration error", error.clone()))
            .into_iter()
            .chain(search_error.map(|error| error_notification("Music search", error)))
            .collect();
        let persistence_error = config_error;
        let expanded_directories = HashMap::new();
        let track_focus = cx.focus_handle().tab_stop(true);
        let queue_focus = cx.focus_handle().tab_stop(true);
        let mut list_focus_subscriptions = Vec::new();
        for focus in [&track_focus, &queue_focus] {
            list_focus_subscriptions.push(cx.on_focus(focus, window, |_, _, cx| cx.notify()));
            list_focus_subscriptions.push(cx.on_blur(focus, window, |_, _, cx| cx.notify()));
        }
        Self {
            config_path,
            config,
            window: WindowState {
                settings: window_settings,
                save_pending: Some(Instant::now()),
                observation_pending: None,
            },
            page: Page::Library,
            roll_mode: visualizer::RollMode::default(),
            roll_hidden_channels: HashSet::new(),
            device_service: device::DeviceService::new(),
            device_status: HashMap::new(),
            device_models: HashMap::new(),
            device_ports,
            available_ports: Vec::new(),
            scanning_ports: false,
            routing: routing::SessionRouting::default(),
            selected_source: None,
            mame_mode: false,
            mame_device: None,
            mame_server: None,
            mame_status: "Stopped",
            mame_address,
            mame_nd6_command,
            mame_nd7_command,
            mame_nd8_command,
            tracks: Vec::new(),
            track_by_path: HashMap::new(),
            filtered_tracks: Vec::new(),
            music_rows: Vec::new(),
            collapsed_albums: HashSet::new(),
            album_animation: None,
            selected_tracks: HashSet::new(),
            selected_queue: HashSet::new(),
            track_anchor: None,
            track_selection_order: Vec::new(),
            queue_anchor: None,
            queue_selection_order: Vec::new(),
            details_selection: DetailsSelection::Music,
            focus: cx.focus_handle(),
            track_focus,
            queue_focus,
            _list_focus_subscriptions: list_focus_subscriptions,
            playlist_tracks: HashMap::new(),
            details_path: None,
            details_artwork: None,
            details_artwork_loading: false,
            details_artwork_error: false,
            details_artwork_size: 0,
            details_request: 0,
            album_artwork: HashMap::new(),
            album_artwork_loading: HashSet::new(),
            album_artwork_loaded: HashSet::new(),
            album_artwork_generation: 0,
            directories: Vec::new(),
            visible_directories: Vec::new(),
            expanded_directories,
            selected_directory: None,
            pending_library_selection,
            pending_music_all_albums_collapsed,
            library_scroll: ListState::new(0, ListAlignment::Top, px(100.)),
            queue_scroll: UniformListScrollHandle::default(),
            directory_scroll: UniformListScrollHandle::default(),
            panel_state: cx.new(|_| ResizableState::default()),
            keep_side_widths: None,
            query,
            available_chips: Vec::new(),
            available_systems: Vec::new(),
            suggestion_index: 0,
            suggestions_hidden: false,
            _subscription: subscription,
            volume,
            _volume_subscription: volume_subscription,
            gain_controls: HashMap::new(),
            gain_sources: None,
            gain_sources_failed: false,
            player: Playback::new(),
            recording_session: None,
            idle_target: None,
            idle_preview: None,
            idle_preview_error: None,
            transition_preview: None,
            piano_transition_pending: false,
            piano_title_pending: false,
            playing: None,
            playing_hardware: false,
            waiting_for_start: false,
            displayed_volume_mode: VolumeMode::Master,
            paused: false,
            looped: false,
            elapsed: 0,
            duration_estimate: DurationEstimate::default(),
            playing_title: String::new(),
            title_viewport_width: px(0.),
            measured_title: None,
            status: "Ready".into(),
            update_available: None,
            persistence_error,
            pending_errors,
            library_scan: LibraryScanState {
                active: false,
                generation: 0,
                cache_generation: Arc::new(Mutex::new(0)),
                progress: None,
                progress_view: scan_progress_view,
                notification_shown: false,
                displayed_progress: None,
                progress_updated_at: None,
                completed_notification: None,
                notification_expires_at: None,
            },
            _poll: poll,
        }
    }

    fn check_for_updates(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async { update::check() }).await;
            if let Ok(Some(version)) = result {
                let _ = this.update(cx, |view, cx| {
                    view.update_available = Some(version);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save(&mut self) {
        let error = match self.config_path.as_deref() {
            Some(path) => library::save_config(path, &self.config)
                .err()
                .map(|error| format!("Could not save library: {error:#}")),
            None => Some("Configuration unavailable; changes cannot be saved".into()),
        };
        if error != self.persistence_error
            && let Some(message) = &error
        {
            eprintln!("Configuration error: {message}");
            self.pending_errors
                .push(error_notification("Configuration error", message.clone()));
        }
        self.persistence_error = error;
    }

    fn record_window_bounds(&mut self, bounds: WindowBounds) {
        if update_window_settings(&mut self.window.settings, bounds) {
            self.window.save_pending = Some(Instant::now());
        }
    }

    fn save_window_settings(&mut self) {
        if self.window.save_pending.take().is_some() {
            self.config.window = Some(self.window.settings);
            self.save();
            if self.persistence_error.is_some() {
                self.window.save_pending = Some(Instant::now());
            }
        }
    }

    fn capture_window_settings(&mut self, window: &Window) {
        if window.is_visible() {
            self.record_window_bounds(window.window_bounds());
            self.window.observation_pending = None;
        }
    }

    fn save_music_search(&mut self, cx: &App) {
        self.config.music_search = Some(snapshot_music_search(&self.query.read(cx).content()));
        self.save();
    }

    fn choose_recording_folder(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let selection = cx
                .background_spawn(async { rfd::FileDialog::new().pick_folder() })
                .await;
            if let Some(path) = selection {
                let _ = this.update(cx, |view, cx| {
                    view.config.recording.output_directory = Some(path);
                    view.save();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn choose_ym2608_rhythm_rom(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let selection = cx
                .background_spawn(async { rfd::FileDialog::new().pick_file() })
                .await;
            if let Some(path) = selection {
                let _ = this.update(cx, |view, cx| match path.canonicalize() {
                    Ok(path) => {
                        view.config.general.ym2608_rhythm_rom = Some(path);
                        view.save();
                        cx.notify();
                    }
                    Err(error) => {
                        view.pending_errors.push(error_notification(
                            "Cannot open YM2608 rhythm ROM",
                            format!("{}: {error}", path.display()),
                        ));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    // Library and playlist.
    fn update_filter(&mut self, cx: &mut Context<Self>) {
        self.album_animation = None;
        let input = self.query.read(cx);
        let (query, chips) = search_terms(&input.value(), input.tokens());
        self.filtered_tracks = library::filter_indices_for_music(
            &self.tracks,
            &query,
            self.selected_directory.as_deref(),
            &chips,
            &nanodrive_chips(&self.device_status),
        );
        self.rebuild_music_rows();
        if !self.selected_tracks.is_empty() || self.track_anchor.is_some() {
            let visible: HashSet<_> = self
                .filtered_tracks
                .iter()
                .map(|&index| &self.tracks[index].path)
                .collect();
            self.selected_tracks.retain(|path| visible.contains(path));
            self.track_selection_order
                .retain(|path| self.selected_tracks.contains(path));
            if self
                .track_anchor
                .as_ref()
                .is_some_and(|path| !visible.contains(path))
            {
                self.track_anchor = None;
            }
        }
        if !self.music_rows.is_empty() {
            self.library_scroll.scroll_to_reveal_item(0);
        }
    }

    fn rebuild_music_rows(&mut self) {
        let mut collapsed = self.collapsed_albums.clone();
        if let Some(animation) = &self.album_animation {
            collapsed.remove(&animation.directory);
        }
        self.music_rows = build_music_list_rows(
            self.tracks.iter().map(|track| track.path.as_path()),
            &self.filtered_tracks,
            &collapsed,
        );
        self.library_scroll
            .reset_with_uniform_height(self.music_rows.len(), px(68.));
    }

    fn toggle_album_collapsed(&mut self, directory: PathBuf, cx: &mut Context<Self>) {
        self.pending_music_all_albums_collapsed = None;
        let scroll_position = self.library_scroll.logical_scroll_top();
        let previous = self
            .album_animation
            .as_ref()
            .filter(|animation| animation.directory == directory)
            .map(|animation| animation.progress(animation.started.elapsed()));
        if !self.collapsed_albums.remove(&directory) {
            self.collapsed_albums.insert(directory.clone());
        }
        let collapsed = self.collapsed_albums.contains(&directory);
        self.album_animation = if cx.reduce_motion() {
            None
        } else {
            Some(AlbumAnimation {
                directory,
                started: Instant::now(),
                from: previous.unwrap_or(if collapsed { 1. } else { 0. }),
                to: if collapsed { 0. } else { 1. },
            })
        };
        self.config.music_all_albums_collapsed = self.all_albums_collapsed();
        self.save();
        self.rebuild_music_rows();
        self.library_scroll.scroll_to(scroll_position);
    }

    fn set_all_albums_collapsed(&mut self, collapsed: bool) {
        self.album_animation = None;
        self.pending_music_all_albums_collapsed = None;
        self.collapsed_albums.clear();
        if collapsed {
            self.collapsed_albums.extend(
                self.tracks
                    .iter()
                    .filter_map(|track| track.path.parent().map(Path::to_path_buf)),
            );
        }
        self.config.music_all_albums_collapsed = collapsed;
        self.save();
        self.rebuild_music_rows();
        if !self.music_rows.is_empty() {
            self.library_scroll.scroll_to_reveal_item(0);
        }
    }

    fn select_library_directory(&mut self, directory: Option<PathBuf>, cx: &mut Context<Self>) {
        self.pending_library_selection = None;
        self.selected_directory = directory.clone();
        self.config.selected_library_directory = directory;
        self.save();
        self.update_filter(cx);
    }

    fn all_albums_collapsed(&self) -> bool {
        let mut found_album = false;
        for track in &self.tracks {
            if let Some(directory) = track.path.parent() {
                found_album = true;
                if !self.collapsed_albums.contains(directory) {
                    return false;
                }
            }
        }
        found_album
    }

    fn chip_suggestions(&self, window: &Window, cx: &App) -> Option<(Range<usize>, Vec<String>)> {
        let input = self.query.read(cx);
        if !input.focus_handle(cx).is_focused(window) || self.suggestions_hidden {
            return None;
        }
        chip_suggestions(
            &input.value(),
            input.cursor(),
            input.tokens(),
            &self.available_chips,
            &self.available_systems,
            has_connected_nanodrive(&self.device_status),
        )
    }

    fn accept_chip(&mut self, chip: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some((range, suggestions)) = self.chip_suggestions(window, cx) else {
            return;
        };
        if !suggestions.contains(&chip) {
            return;
        }
        let result = self.query.update(cx, |input, cx| {
            let label = search_suggestion_label(&chip).to_owned();
            let result = input.replace_range_with_token(
                range,
                InlineToken::new(chip.clone(), label),
                window,
                cx,
            );
            input.focus(window, cx);
            result
        });
        if let Err(error) = result {
            self.pending_errors.push(error_notification(
                "Could not add filter",
                format!("{error:?}"),
            ));
        } else {
            self.suggestions_hidden = true;
            self.update_filter(cx);
        }
        cx.notify();
    }

    fn add_selected_tracks(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<_> = self
            .filtered_tracks
            .iter()
            .map(|&index| &self.tracks[index].path)
            .filter(|path| self.selected_tracks.contains(*path))
            .cloned()
            .collect();
        let count = paths.len();
        self.config.playlist.extend(paths);
        self.status = format!("Added {count} tracks to playlist");
        self.save();
        self.sync_idle_duration(cx);
        cx.notify();
    }

    fn remove_queue_selection(&mut self, clear_all: bool, cx: &mut Context<Self>) {
        let removed = if clear_all {
            (0..self.config.playlist.len()).collect()
        } else {
            std::mem::take(&mut self.selected_queue)
        };
        let count = removed.len();
        let (playing, stopped) =
            remove_playlist_entries(&mut self.config.playlist, &removed, self.playing);
        self.selected_queue.clear();
        self.queue_selection_order.clear();
        self.queue_anchor = None;
        let remaining: HashSet<_> = self.config.playlist.iter().collect();
        self.playlist_tracks
            .retain(|path, _| remaining.contains(path));
        self.playing = playing;
        if stopped {
            self.player.stop();
            self.recording_session = None;
            self.paused = false;
            self.elapsed = 0;
        }
        if self.playing.is_none() && removed.contains(&0) {
            self.idle_preview = None;
            self.idle_target = None;
            self.idle_preview_error = None;
            self.gain_sources = None;
        }
        self.status = format!("Removed {count} tracks from playlist");
        self.save();
        self.sync_idle_duration(cx);
        cx.notify();
    }

    fn select_all_tracks(&mut self) {
        let visible = self.visible_music_track_indices();
        select_range(
            &mut self.selected_tracks,
            visible
                .iter()
                .map(|&index| self.tracks[self.filtered_tracks[index]].path.clone()),
            false,
        );
        if self.track_anchor.is_none() {
            self.track_anchor = visible
                .first()
                .map(|&index| self.tracks[self.filtered_tracks[index]].path.clone());
        }
        self.update_track_selection_order(None);
    }

    fn move_track_selection(&mut self, down: bool, extend: bool) {
        let visible = self.visible_music_track_indices();
        let current = self.track_selection_order.last().and_then(|path| {
            self.filtered_tracks
                .iter()
                .position(|&index| &self.tracks[index].path == path)
                .and_then(|index| {
                    visible
                        .iter()
                        .position(|&visible_index| visible_index == index)
                })
        });
        let anchor = self
            .track_anchor
            .as_ref()
            .filter(|_| current.is_some())
            .and_then(|path| {
                self.filtered_tracks
                    .iter()
                    .position(|&index| &self.tracks[index].path == path)
                    .and_then(|index| {
                        visible
                            .iter()
                            .position(|&visible_index| visible_index == index)
                    })
            });
        let current = list_cursor_index(current, visible.len());
        let Some((index, anchor)) =
            list_selection_target(current, anchor, visible.len(), down, extend)
        else {
            return;
        };
        let filtered_index = visible[index];
        let anchor_filtered_index = visible[anchor];
        let path = self.tracks[self.filtered_tracks[filtered_index]]
            .path
            .clone();
        select_range(
            &mut self.selected_tracks,
            inclusive_range(anchor, index)
                .map(|row| self.tracks[self.filtered_tracks[visible[row]]].path.clone()),
            false,
        );
        self.track_anchor = Some(
            self.tracks[self.filtered_tracks[anchor_filtered_index]]
                .path
                .clone(),
        );
        self.update_track_selection_order(Some(&path));
        if let Some(row) = self.music_rows.iter().position(
            |row| matches!(row, MusicListRow::Track { filtered_index: row_index } if *row_index == filtered_index),
        ) {
            self.library_scroll.scroll_to_reveal_item(row);
        }
    }

    fn visible_music_track_indices(&self) -> Vec<usize> {
        visible_music_track_indices(&self.music_rows)
            .into_iter()
            .filter(|&index| {
                self.tracks[self.filtered_tracks[index]]
                    .path
                    .parent()
                    .is_none_or(|directory| !self.collapsed_albums.contains(directory))
            })
            .collect()
    }

    fn update_track_selection_order(&mut self, touched: Option<&PathBuf>) {
        update_selection_order(
            &mut self.track_selection_order,
            &self.selected_tracks,
            self.filtered_tracks
                .iter()
                .map(|&index| self.tracks[index].path.clone()),
            touched,
        );
        self.details_selection = DetailsSelection::Music;
    }

    fn select_all_queue(&mut self) {
        select_range(
            &mut self.selected_queue,
            0..self.config.playlist.len(),
            false,
        );
        if self.queue_anchor.is_none() && !self.config.playlist.is_empty() {
            self.queue_anchor = Some(0);
        }
        self.update_queue_selection_order(None);
    }

    fn move_queue_selection(&mut self, down: bool, extend: bool) {
        let current = self.queue_selection_order.last().copied();
        let anchor = self.queue_anchor.filter(|_| current.is_some());
        let current = list_cursor_index(current, self.config.playlist.len());
        let Some((index, anchor)) =
            list_selection_target(current, anchor, self.config.playlist.len(), down, extend)
        else {
            return;
        };
        select_range(
            &mut self.selected_queue,
            inclusive_range(anchor, index),
            false,
        );
        self.queue_anchor = Some(anchor);
        self.update_queue_selection_order(Some(index));
        self.queue_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn select_queue_row(&mut self, index: usize) {
        select_item(&mut self.selected_queue, index, false);
        self.queue_anchor = Some(index);
        self.update_queue_selection_order(Some(index));
        self.queue_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn delete_queue_selection(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.selected_queue.iter().min().copied() else {
            return;
        };
        self.remove_queue_selection(false, cx);
        if !self.config.playlist.is_empty() {
            self.select_queue_row(index.min(self.config.playlist.len() - 1));
        }
    }

    fn update_queue_selection_order(&mut self, touched: Option<usize>) {
        update_selection_order(
            &mut self.queue_selection_order,
            &self.selected_queue,
            0..self.config.playlist.len(),
            touched.as_ref(),
        );
        self.details_selection = DetailsSelection::Playlist;
    }
    fn update_directory_tree(&mut self) {
        self.visible_directories =
            library::visible_directories(&self.directories, &self.expanded_directories);
    }

    fn load_playlist_metadata(&mut self, origin: ScanOrigin, cx: &mut Context<Self>) {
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

    fn scan(&mut self, origin: ScanOrigin, cx: &mut Context<Self>) {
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
                    .flat_map(|track| track.chips.iter().map(|chip| chip.name))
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

    fn add_directory(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let selection = cx
                .background_spawn(async { rfd::FileDialog::new().pick_folder() })
                .await;
            let Some(path) = selection else {
                return;
            };
            let _ = this.update(cx, |view, cx| match path.canonicalize() {
                Ok(path) if !view.config.directories.contains(&path) => {
                    view.config.directories.push(path);
                    view.save();
                    view.scan(ScanOrigin::Add, cx);
                }
                Ok(_) => {
                    view.status = "Directory is already registered".into();
                    cx.notify();
                }
                Err(error) => {
                    view.pending_errors.push(error_notification(
                        "Cannot open directory",
                        error.to_string(),
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn remove_directory(&mut self, root: &PathBuf, cx: &mut Context<Self>) {
        self.config
            .directories
            .retain(|directory| directory != root);
        self.expanded_directories.remove(root);
        self.directories.retain(|directory| &directory.root != root);
        if self
            .selected_directory
            .as_ref()
            .is_some_and(|selected| !self.directories.iter().any(|entry| &entry.path == selected))
        {
            self.selected_directory = None;
            self.config.selected_library_directory = None;
            self.pending_library_selection = None;
        }
        self.update_directory_tree();
        self.update_filter(cx);
        self.save();
        self.scan(ScanOrigin::Background, cx);
    }

    fn clear_album_artwork(&mut self, cx: &mut Context<Self>) {
        self.album_artwork_generation = self.album_artwork_generation.wrapping_add(1);
        self.album_artwork_loading.clear();
        self.album_artwork_loaded.clear();
        for (_, image) in self.album_artwork.drain() {
            cx.drop_image(image, None);
        }
    }

    fn ensure_album_artwork(
        &mut self,
        directory: PathBuf,
        track_path: PathBuf,
        size: u32,
        cx: &mut Context<Self>,
    ) {
        let key = (directory.clone(), size);
        if self.album_artwork_loaded.contains(&key)
            || !self.album_artwork_loading.insert(key.clone())
        {
            return;
        }
        let generation = self.album_artwork_generation;
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { library::find_artwork(&track_path) })
                .await;
            let result = match found {
                Ok(None) => Ok(None),
                Ok(Some(path)) => {
                    let load = this.update(cx, |view, cx| {
                        if view.album_artwork_generation != generation {
                            return None;
                        }
                        let future: std::pin::Pin<
                            Box<dyn std::future::Future<Output = _> + Send + 'static>,
                        > = Box::pin(ImgResourceLoader::load(path.into(), cx));
                        Some(future)
                    });
                    match load {
                        Ok(Some(load)) => match cx.background_spawn(load).await {
                            Ok(image) => cx
                                .background_spawn(async move { artwork::resize(image, size) })
                                .await
                                .map(Some)
                                .map_err(|error| error.to_string()),
                            Err(error) => Err(error.to_string()),
                        },
                        _ => return,
                    }
                }
                Err(error) => Err(format!("{error:#}")),
            };
            let _ = this.update(cx, |view, cx| {
                if view.album_artwork_generation != generation {
                    return;
                }
                view.album_artwork_loading.remove(&key);
                view.album_artwork_loaded.insert(key.clone());
                match result {
                    Ok(Some(image)) => {
                        view.album_artwork.insert(key, image);
                    }
                    Ok(None) => {}
                    Err(error) => view.pending_errors.push(error_notification(
                        "Artwork error",
                        format!("{}: {error}", directory.display()),
                    )),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = details_target(
            self.playing,
            &self.config.playlist,
            &self.track_selection_order,
            &self.queue_selection_order,
            self.details_selection,
        )
        .cloned();
        let artwork_size = artwork::target_size(window.scale_factor());
        if target == self.details_path && artwork_size == self.details_artwork_size {
            return;
        }
        self.details_request = self.details_request.wrapping_add(1);
        let request = self.details_request;
        if target != self.details_path {
            if let Some(image) = self.details_artwork.take() {
                cx.drop_image(image, Some(window));
            }
            self.details_path = target.clone();
        }
        self.details_artwork_size = artwork_size;
        self.details_artwork_error = false;
        self.details_artwork_loading = target.is_some();
        cx.notify();
        let Some(path) = target else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let search_path = path.clone();
            let search = cx
                .background_spawn(async move { library::find_artwork(&search_path) })
                .await;
            let result = match search {
                Ok(Some(artwork_path)) => {
                    let load = this.update(cx, |view, cx| {
                        if view.details_request != request {
                            return None;
                        }
                        let future: std::pin::Pin<
                            Box<dyn std::future::Future<Output = _> + Send + 'static>,
                        > = Box::pin(ImgResourceLoader::load(artwork_path.into(), cx));
                        Some(future)
                    });
                    match load {
                        Ok(Some(load)) => {
                            let decoded = cx.background_spawn(load).await;
                            match decoded {
                                Ok(image) => cx
                                    .background_spawn(async move {
                                        artwork::resize(image, artwork_size)
                                    })
                                    .await
                                    .map(Some)
                                    .map_err(|error| (false, error.to_string())),
                                Err(error) => Err((false, error.to_string())),
                            }
                        }
                        _ => return,
                    }
                }
                Ok(None) => Ok(None),
                Err(error) => Err((true, format!("{error:#}"))),
            };
            let _ = this.update(cx, |view, cx| {
                if view.details_request != request || view.details_path.as_ref() != Some(&path) {
                    return;
                }
                view.details_artwork_loading = false;
                match result {
                    Ok(artwork) => {
                        if let Some(old) = std::mem::replace(&mut view.details_artwork, artwork) {
                            cx.drop_image(old, None);
                        }
                    }
                    Err((directory_error, error)) => {
                        view.details_artwork_error = true;
                        if directory_error || view.details_artwork.is_some() {
                            view.pending_errors.push(error_notification(
                                "Artwork error",
                                format!("{}: {error}", path.display()),
                            ));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // Playback and preview.
    fn stop_playback(&mut self, cx: &mut Context<Self>) {
        self.player.stop();
        self.recording_session = None;
        self.playing = None;
        self.paused = false;
        self.elapsed = 0;
        self.sync_idle_duration(cx);
        self.status = "Stopped".into();
        cx.notify();
    }

    fn play(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.mame_server.is_some() {
            self.recording_session = None;
            self.pending_errors.push(error_notification(
                "MAME server is running",
                "Stop the MAME server before playback.",
            ));
            cx.notify();
            return;
        }
        if self.device_status.values().any(|status| {
            matches!(
                status,
                DeviceStatus::Connecting | DeviceStatus::Disconnecting
            )
        }) {
            self.pending_errors.push(error_notification(
                "NanoDrive connection in progress",
                "Wait for the connection operation to finish before playback.",
            ));
            cx.notify();
            return;
        }
        let plan = self
            .routing
            .playback_plan(&self.config.routing.devices, self.config.vgm);
        if let Some(path) = self.config.playlist.get(index).cloned() {
            self.player.set_settings(self.config.playback);
            self.player.set_vgm_settings(self.config.vgm);
            self.player
                .set_ym2608_rhythm_rom(self.config.general.ym2608_rhythm_rom.clone());
            self.player
                .set_audio_output_device(self.config.audio_output_device.clone());
            self.player
                .set_audio_sample_rate(self.config.audio_sample_rate);
            let use_transition =
                self.playing.is_none() && index == 0 && self.current_idle_preview().is_some();
            self.piano_transition_pending = self.playing.is_some();
            let preview_mute = if self.playing.is_none()
                && index == 0
                && self
                    .idle_target
                    .as_ref()
                    .is_some_and(|target| target.path == path)
            {
                self.idle_preview.as_ref().map(IdlePreview::channel_mute)
            } else {
                None
            };
            self.status = "Playing".into();
            self.playing = Some(index);
            self.waiting_for_start = self.config.playback.start_delay_millis > 0;
            if !use_transition {
                self.gain_sources = None;
            }
            self.gain_sources_failed = false;
            self.playing_hardware = plan.is_some();
            self.paused = false;
            self.elapsed = 0;
            let indexed = self.track_by_path.get(&path).copied();
            self.piano_title_pending =
                indexed.is_none() && !self.playlist_tracks.contains_key(&path);
            self.playing_title = indexed
                .map(|index| {
                    self.tracks[index].display_title_for(self.config.general.vgm_metadata_language)
                })
                .or_else(|| {
                    self.playlist_tracks.get(&path).map(|track| {
                        track.display_title_for(self.config.general.vgm_metadata_language)
                    })
                })
                .unwrap_or_else(|| Track::format_display_title(&path, &Default::default()));
            self.player.set_recording(self.recording_session.clone());
            if let Some(plan) = plan {
                self.player.play_hardware(
                    path.clone(),
                    self.looped,
                    self.device_service.playback_handle(),
                    plan,
                    preview_mute,
                );
            } else {
                self.player.play(path.clone(), self.looped, preview_mute);
            }
            self.set_duration_target(
                Some(DurationTarget {
                    path: path.clone(),
                    looped: self.looped,
                    settings: self.config.playback,
                }),
                cx,
            );
            self.transition_preview = if use_transition {
                self.idle_preview.take()
            } else {
                self.idle_preview = None;
                None
            };
            self.idle_target = None;
            self.idle_preview_error = None;
            self.displayed_volume_mode = self.player.volume_mode();
            if indexed.is_none() {
                let generation = self.player.generation();
                cx.spawn(async move |this, cx| {
                    let load_path = path.clone();
                    let result = cx
                        .background_spawn(async move { library::read_track_info(&load_path) })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        if view.playing.is_some() && view.player.is_current(generation) {
                            view.piano_title_pending = false;
                            match result {
                                Ok(track) => {
                                    view.playing_title = track.display_title_for(
                                        view.config.general.vgm_metadata_language,
                                    );
                                    view.playlist_tracks.insert(path.clone(), track);
                                }
                                Err(error) => view.pending_errors.push(error_notification(
                                    "Metadata error",
                                    format!("{error:#}"),
                                )),
                            }
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            self.queue_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn set_duration_target(&mut self, target: Option<DurationTarget>, cx: &mut Context<Self>) {
        if self.duration_estimate.target == target {
            return;
        }
        let request = self.duration_estimate.set_target(target);
        cx.notify();
        let Some((generation, target)) = request else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    playback::measure_duration(&target.path, target.looped, target.settings)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.playing.is_none()
                    && view.duration_estimate.target != view.idle_duration_target()
                {
                    view.sync_idle_duration(cx);
                    return;
                }
                let duration = result
                    .as_ref()
                    .copied()
                    .unwrap_or(PlaybackDuration::Unknown);
                if view.duration_estimate.complete(generation, duration) {
                    if let Err(error) = result {
                        view.pending_errors.push(error_notification(
                            "Duration estimation error",
                            format!("{error:#}"),
                        ));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn idle_duration_target(&self) -> Option<DurationTarget> {
        self.config.playlist.first().map(|path| DurationTarget {
            path: path.clone(),
            looped: self.looped,
            settings: self.config.playback,
        })
    }

    fn sync_idle_duration(&mut self, cx: &mut Context<Self>) {
        if self.playing.is_none() {
            self.set_duration_target(self.idle_duration_target(), cx);
        }
    }

    fn idle_preview_target(&self) -> Option<IdlePreviewTarget> {
        self.config.playlist.first().map(|path| IdlePreviewTarget {
            path: path.clone(),
            plan: self
                .routing
                .playback_plan(&self.config.routing.devices, self.config.vgm),
            looped: self.looped,
            settings: self.config.playback,
            vgm_settings: self.config.vgm,
        })
    }

    fn current_idle_preview(&self) -> Option<&IdlePreview> {
        (self.playing.is_none()
            && self.idle_target.is_some()
            && self.idle_target == self.idle_preview_target())
        .then_some(self.idle_preview.as_ref())
        .flatten()
    }

    fn piano_channel_mute(&self) -> &channel_mute::ChannelMute {
        self.current_idle_preview()
            .map_or_else(|| self.player.channel_mute(), IdlePreview::channel_mute)
    }

    fn piano_sources(&self) -> Option<&Vec<GainSource>> {
        if self.playing.is_some() || self.current_idle_preview().is_some() {
            self.gain_sources.as_ref()
        } else {
            None
        }
    }

    fn sync_idle_preview(&mut self, cx: &mut Context<Self>) {
        if self.playing.is_some() || self.page != Page::Piano {
            return;
        }
        let target = self.idle_preview_target();
        if self.idle_target == target && (target.is_some() || self.gain_sources.is_none()) {
            return;
        }
        let previous = self.idle_preview.take();
        let same_track = self
            .idle_target
            .as_ref()
            .zip(target.as_ref())
            .is_some_and(|(old, new)| old.path == new.path);
        self.idle_target = target;
        self.idle_preview_error = None;
        self.gain_sources = None;
        self.gain_sources_failed = false;
        if let Some(target) = &self.idle_target {
            let result = IdlePreview::start_with_settings(
                target.path.clone(),
                target.looped,
                target.plan.as_ref(),
                target.settings,
                target.vgm_settings,
            );
            match result {
                Ok(preview) => {
                    if same_track && let Some(previous) = &previous {
                        preview
                            .channel_mute()
                            .copy_selections_from(previous.channel_mute());
                    }
                    self.idle_preview = Some(preview);
                }
                Err(error) => self.idle_preview_error = Some(format!("{error:#}")),
            }
        }
        cx.notify();
    }

    fn now_playing_title(&self) -> String {
        if let Some(index) = self.playing {
            self.config
                .playlist
                .get(index)
                .and_then(|path| {
                    self.track_by_path
                        .get(path)
                        .map(|&index| &self.tracks[index])
                        .or_else(|| self.playlist_tracks.get(path))
                })
                .map(|track| track.display_title_for(self.config.general.vgm_metadata_language))
                .unwrap_or_else(|| self.playing_title.clone())
        } else {
            "No track playing".into()
        }
    }

    fn piano_title(&self) -> String {
        if self.playing.is_some() {
            return self.now_playing_title();
        }
        let Some(path) = self.config.playlist.first() else {
            return "No track playing".into();
        };
        self.track_by_path
            .get(path)
            .map(|&index| {
                self.tracks[index].display_title_for(self.config.general.vgm_metadata_language)
            })
            .or_else(|| {
                self.playlist_tracks
                    .get(path)
                    .map(|track| track.display_title_for(self.config.general.vgm_metadata_language))
            })
            .unwrap_or_else(|| Track::format_display_title(path, &Default::default()))
    }

    fn piano_artist(&self) -> Option<String> {
        let path = if let Some(index) = self.playing {
            self.config.playlist.get(index)
        } else {
            self.config.playlist.first()
        }?;
        let track = self
            .track_by_path
            .get(path)
            .map(|&index| &self.tracks[index])
            .or_else(|| self.playlist_tracks.get(path))?;
        track
            .metadata_for(self.config.general.vgm_metadata_language)
            .artist
            .as_deref()
            .map(str::trim)
            .filter(|artist| !artist.is_empty())
            .map(str::to_owned)
    }

    fn playback_buttons(&self, cx: &mut Context<Self>) -> Div {
        let active = self.playing.is_some();
        let play_label = if active && self.playing_hardware {
            "Pause unavailable during NanoDrive playback"
        } else if !active {
            "Play (F5)"
        } else if self.paused {
            "Resume (F5)"
        } else {
            "Pause"
        };
        let play_icon = if active && !self.paused {
            assets::IconName::Pause
        } else {
            assets::IconName::Play
        };
        let accent = ButtonCustomVariant::new(cx)
            .color(rgb(ACCENT_COLOR).into())
            .foreground(rgb(0xffffff).into())
            .hover(rgb(0x269c94).into())
            .active(rgb(0x208b84).into());
        let previous = adjacent_track(self.playing, self.config.playlist.len(), false);
        let next = adjacent_track(self.playing, self.config.playlist.len(), true);
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("transport-previous")
                    .icon(assets::IconName::SkipBack)
                    .tooltip("Previous track")
                    .accessibility_label("Previous track")
                    .disabled(previous.is_none() || self.mame_server.is_some())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(index) = previous {
                            view.play(index, cx);
                        }
                    })),
            )
            .child(
                Button::new("transport-play")
                    .icon(play_icon)
                    .tooltip(play_label)
                    .accessibility_label(play_label)
                    .custom(accent)
                    .disabled(
                        self.mame_server.is_some()
                            || (!active && self.config.playlist.is_empty())
                            || (active && self.playing_hardware),
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        if view.playing.is_some() && !view.playing_hardware {
                            view.paused = !view.paused;
                            view.player.set_paused(view.paused);
                            view.status = if view.paused {
                                "Paused".into()
                            } else {
                                "Playing".into()
                            };
                            cx.notify();
                        } else if view.playing.is_none() && !view.config.playlist.is_empty() {
                            view.play(0, cx);
                        }
                    })),
            )
            .when(
                self.config.recording.enabled || self.recording_session.is_some(),
                |panel| {
                    panel.child(
                        Button::new("transport-record")
                            .icon(assets::IconName::Mic)
                            .custom(accent)
                            .tooltip(if self.recording_session.is_some() {
                                "Recording"
                            } else {
                                "Record and play"
                            })
                            .accessibility_label("Record and play")
                            .toggled(self.recording_session.is_some())
                            .disabled(
                                self.config.playlist.is_empty()
                                    || self.recording_session.is_some()
                                    || self.mame_server.is_some(),
                            )
                            .when(self.recording_session.is_some(), |button| {
                                button.bg(rgb(0x9c3d46)).text_color(rgb(0xffe7e7))
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                if view.device_status.values().any(|status| {
                                    matches!(
                                        status,
                                        DeviceStatus::Connecting | DeviceStatus::Disconnecting
                                    )
                                }) {
                                    view.play(view.playing.unwrap_or(0), cx);
                                    return;
                                }
                                view.recording_session = Some(view.config.recording.clone());
                                view.play(view.playing.unwrap_or(0), cx);
                            })),
                    )
                },
            )
            .child(
                Button::new("transport-next")
                    .icon(assets::IconName::SkipForward)
                    .tooltip("Next track")
                    .accessibility_label("Next track")
                    .disabled(next.is_none() || self.mame_server.is_some())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(index) = next {
                            view.play(index, cx);
                        }
                    })),
            )
            .child(
                Button::new("transport-stop")
                    .icon(assets::IconName::Square)
                    .tooltip("Stop (Shift+F5)")
                    .accessibility_label("Stop")
                    .custom(accent)
                    .disabled(!active)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.stop_playback(cx);
                    })),
            )
            .child(
                Button::new("transport-loop")
                    .icon(assets::IconName::Repeat2)
                    .tooltip(if self.looped {
                        "Loop indefinitely".to_string()
                    } else {
                        format!(
                            "Play {} times, then fade out for {} ms",
                            self.config.playback.loop_count, self.config.playback.fadeout_millis
                        )
                    })
                    .accessibility_label("Follow song loop points")
                    .toggled(self.looped)
                    .when(self.looped, |button| button.custom(accent))
                    .disabled(active)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.looped = !view.looped;
                        view.sync_idle_duration(cx);
                        cx.notify();
                    })),
            )
    }

    // Devices and routing.
    fn choose_mame_home(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let selection = cx
                .background_spawn(async { rfd::FileDialog::new().pick_folder() })
                .await;
            if let Some(path) = selection {
                let _ = this.update(cx, |view, cx| match path.canonicalize() {
                    Ok(path) => {
                        if view.mame_server.is_some() {
                            view.pending_errors.push(error_notification(
                                "Cannot change MAME HOME",
                                "Stop the MAME server before changing MAME HOME.",
                            ));
                            cx.notify();
                            return;
                        }
                        view.config.general.mame_home = Some(path);
                        view.save();
                        cx.notify();
                    }
                    Err(error) => {
                        view.pending_errors.push(error_notification(
                            "Cannot open MAME HOME",
                            format!("{}: {error}", path.display()),
                        ));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn refresh_ports(&mut self, cx: &mut Context<Self>) {
        if self.scanning_ports {
            return;
        }
        match self.device_service.scan_ports() {
            Ok(()) => self.scanning_ports = true,
            Err(error) => self.pending_errors.push(error_notification(
                "Serial port scan error",
                format!("{error:#}"),
            )),
        }
        cx.notify();
    }

    fn available_devices(&self) -> HashMap<u64, Vec<ndsif::CapabilityEntry>> {
        self.device_status
            .iter()
            .filter_map(|(&id, status)| match status {
                DeviceStatus::Connected(entries) => Some((id, entries.clone())),
                _ => None,
            })
            .collect()
    }

    fn refresh_routing(&mut self, reset: bool) {
        let available = self.available_devices();
        if reset {
            self.routing.reset(&self.config.routing.devices, &available);
        } else {
            self.routing
                .refresh(&self.config.routing.devices, &available);
        }
        self.selected_source = None;
    }

    fn add_empty_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self
            .config
            .routing
            .devices
            .iter()
            .map(|device| device.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
        else {
            self.pending_errors.push(error_notification(
                "Could not add NanoDrive",
                "No more device IDs are available",
            ));
            return;
        };
        self.config.routing.devices.push(routing::Device {
            id,
            name: String::new(),
            port: String::new(),
            baud_rate: device::BAUD_RATE,
        });
        self.device_ports
            .insert(id, device_port(id, "", &self.available_ports, window, cx));
        self.save();
    }

    fn connect_device(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.playing.is_some() || self.mame_server.is_some() {
            self.pending_errors.push(error_notification(
                "NanoDrive error",
                "Stop playback or the MAME server before changing devices.",
            ));
            cx.notify();
            return;
        }
        let Some(device) = self
            .config
            .routing
            .devices
            .iter()
            .find(|device| device.id == id)
            .cloned()
        else {
            self.pending_errors.push(error_notification(
                "NanoDrive error",
                "Device no longer exists",
            ));
            cx.notify();
            return;
        };
        let result = if matches!(
            self.device_status.get(&id),
            Some(DeviceStatus::Connected(_))
        ) {
            self.device_service
                .disconnect(id)
                .map(|_| DeviceStatus::Disconnecting)
        } else {
            let Some(port) = self
                .device_ports
                .get(&id)
                .and_then(|state| state.select.read(cx).selected_value().cloned())
            else {
                self.pending_errors.push(error_notification(
                    "NanoDrive connection error",
                    "Select a serial port.",
                ));
                cx.notify();
                return;
            };
            if self
                .config
                .routing
                .devices
                .iter()
                .any(|other| other.id != id && other.port == port)
            {
                self.pending_errors.push(error_notification(
                    "NanoDrive connection error",
                    "That serial port is already assigned to another box.",
                ));
                cx.notify();
                return;
            }
            let mut device = device;
            device.port = port;
            if let Some(saved) = self
                .config
                .routing
                .devices
                .iter_mut()
                .find(|saved| saved.id == id)
            {
                *saved = device.clone();
            }
            self.save();
            self.device_service
                .connect(device)
                .map(|_| DeviceStatus::Connecting)
        };
        match result {
            Ok(status) => {
                self.device_status.insert(id, status);
                self.suggestion_index = 0;
                self.update_filter(cx);
            }
            Err(error) => self.pending_errors.push(error_notification(
                "NanoDrive connection error",
                format!("{error:#}"),
            )),
        }
        cx.notify();
    }

    fn remove_device(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.device_status.contains_key(&id) {
            self.pending_errors.push(error_notification(
                "Cannot remove NanoDrive",
                "Disconnect the device first.",
            ));
        } else if !can_remove_device(id, &self.config.routing.devices, &self.device_status) {
            self.pending_errors.push(error_notification(
                "Cannot remove NanoDrive",
                "The last NanoDrive box must be kept for new connections.",
            ));
        } else {
            self.config.routing.devices.retain(|device| device.id != id);
            self.device_ports.remove(&id);
            self.save();
        }
        cx.notify();
    }

    fn assign_source(
        &mut self,
        target: Option<(u64, routing::ChipInstance)>,
        cx: &mut Context<Self>,
    ) {
        let Some((chip, source)) = self.selected_source else {
            self.pending_errors.push(error_notification(
                "Routing error",
                "Select a source first.",
            ));
            cx.notify();
            return;
        };
        if let Some((id, instance)) = target {
            let supported = matches!(self.device_status.get(&id),
                Some(DeviceStatus::Connected(entries)) if chip.advertised(instance, entries));
            if !supported {
                self.pending_errors.push(error_notification(
                    "Routing error",
                    "The device is disconnected or does not advertise this chip instance.",
                ));
                cx.notify();
                return;
            }
        }
        let available = self.available_devices();
        match self.routing.set_route(
            chip,
            source,
            target,
            &self.config.routing.devices,
            &available,
        ) {
            Ok(()) => self.selected_source = None,
            Err(error) => self
                .pending_errors
                .push(error_notification("Routing error", format!("{error:#}"))),
        }
        cx.notify();
    }

    fn select_preferred_mame_device(&mut self) {
        if self.mame_server.is_none() {
            self.mame_device = preferred_mame_device(
                &self.config.routing.devices,
                &self.device_status,
                &self.device_models,
            );
        }
    }

    fn mame_route(&self) -> Option<Result<mame::Plugin, &'static str>> {
        let id = self.mame_device?;
        if !self
            .config
            .routing
            .devices
            .iter()
            .any(|device| device.id == id)
        {
            return None;
        }
        let Some(DeviceStatus::Connected(capabilities)) = self.device_status.get(&id) else {
            return None;
        };
        Some(match self.device_models.get(&id) {
            Some(model) => mame::Plugin::for_device(model, capabilities),
            None => Err("NanoDrive model information is unavailable."),
        })
    }

    // Event polling.
    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.poll_window(window, cx);
        self.poll_mame(cx);
        self.poll_devices(window, cx);
        self.poll_scan_notifications(window, cx);
        self.sync_idle_duration(cx);
        self.sync_idle_preview(cx);
        self.poll_gain_sources(cx);
        self.poll_playback_status(cx);
        self.poll_playback_events(window, cx);
        self.sync_idle_duration(cx);
        self.poll_transition_preview(cx);
        self.refresh_details(window, cx);
        for error in std::mem::take(&mut self.pending_errors) {
            window.push_notification(error, cx);
        }
    }

    fn poll_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window_observation_ready(
            window.is_visible(),
            self.window
                .observation_pending
                .map(|updated| updated.elapsed()),
            window.is_maximized() != self.window.settings.maximized,
        ) {
            self.capture_window_settings(window);
        }
        if self
            .window
            .save_pending
            .is_some_and(|updated| updated.elapsed() >= Duration::from_millis(500))
        {
            self.save_window_settings();
            cx.notify();
        }
    }

    fn poll_mame(&mut self, cx: &mut Context<Self>) {
        let mut mame_events = Vec::new();
        if let Some(server) = self.mame_server.as_ref() {
            loop {
                match server.events.try_recv() {
                    Ok(event @ mame::ServerEvent::Finished(_)) => {
                        mame_events.push(event);
                        break;
                    }
                    Ok(event) => mame_events.push(event),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        mame_events.push(mame::ServerEvent::Finished(Err(
                            "MAME server worker stopped unexpectedly".into(),
                        )));
                        break;
                    }
                }
            }
        }
        for event in mame_events {
            match event {
                mame::ServerEvent::Waiting if self.mame_status != "Stopping..." => {
                    self.mame_status = "Waiting for MAME"
                }
                mame::ServerEvent::Connected if self.mame_status != "Stopping..." => {
                    self.mame_status = "Connected"
                }
                mame::ServerEvent::Warning(message) => self
                    .pending_errors
                    .push(error_notification("MAME bridge", message)),
                mame::ServerEvent::Finished(result) => {
                    self.mame_server = None;
                    self.mame_status = "Stopped";
                    if self.mame_route().is_none() {
                        self.select_preferred_mame_device();
                    }
                    if let Err(message) = result {
                        self.pending_errors
                            .push(error_notification("MAME server error", message));
                    }
                }
                _ => {}
            }
            cx.notify();
        }
    }

    fn poll_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Ok(event) = self.device_service.events.try_recv() {
            match event {
                device::DeviceEvent::Connected(id, model, capabilities) => {
                    if let Some(device) = self
                        .config
                        .routing
                        .devices
                        .iter_mut()
                        .find(|device| device.id == id)
                    {
                        device.baud_rate = device::BAUD_RATE;
                    }
                    self.device_models.insert(id, model);
                    renumber_connected_devices(
                        &mut self.config.routing.devices,
                        &self.device_models,
                    );
                    self.save();
                    self.device_status
                        .insert(id, DeviceStatus::Connected(capabilities));
                    self.select_preferred_mame_device();
                    self.refresh_routing(false);
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                    if self
                        .config
                        .routing
                        .devices
                        .last()
                        .is_some_and(|device| device.id == id)
                    {
                        self.add_empty_device(window, cx);
                    }
                }
                device::DeviceEvent::Disconnected(id) => {
                    self.device_status.remove(&id);
                    self.device_models.remove(&id);
                    self.select_preferred_mame_device();
                    if renumber_connected_devices(
                        &mut self.config.routing.devices,
                        &self.device_models,
                    ) {
                        self.save();
                    }
                    self.refresh_routing(true);
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                }
                device::DeviceEvent::Error(id, error) => {
                    let was_connected = matches!(
                        self.device_status.get(&id),
                        Some(DeviceStatus::Connected(_) | DeviceStatus::Disconnecting)
                    );
                    self.device_status.remove(&id);
                    self.device_models.remove(&id);
                    self.select_preferred_mame_device();
                    if renumber_connected_devices(
                        &mut self.config.routing.devices,
                        &self.device_models,
                    ) {
                        self.save();
                    }
                    self.refresh_routing(was_connected);
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                    let name = self
                        .config
                        .routing
                        .devices
                        .iter()
                        .find(|device| device.id == id)
                        .map_or_else(
                            || format!("Device {id}"),
                            |device| {
                                if device.name.is_empty() {
                                    device.port.clone()
                                } else {
                                    device.name.clone()
                                }
                            },
                        );
                    self.pending_errors.push(error_notification(
                        "NanoDrive connection error",
                        format!("{name}: {error}"),
                    ));
                }
                device::DeviceEvent::Busy(id, error, capabilities) => {
                    self.device_status
                        .insert(id, DeviceStatus::Connected(capabilities));
                    self.select_preferred_mame_device();
                    self.suggestion_index = 0;
                    self.update_filter(cx);
                    self.pending_errors
                        .push(error_notification("NanoDrive connection error", error));
                }
                device::DeviceEvent::Ports(result) => {
                    self.scanning_ports = false;
                    match result {
                        Ok(ports) => {
                            self.available_ports = ports;
                            for port in self.device_ports.values() {
                                port.select.update(cx, |state, cx| {
                                    let selected = state.selected_value().cloned();
                                    let mut items = self.available_ports.clone();
                                    if let Some(selected) = &selected
                                        && !items.contains(selected)
                                    {
                                        items.push(selected.clone());
                                    }
                                    state.set_items(SearchableVec::new(items), window, cx);
                                    if let Some(selected) = selected {
                                        state.set_selected_value(&selected, window, cx);
                                    }
                                });
                            }
                        }
                        Err(error) => self
                            .pending_errors
                            .push(error_notification("Serial port scan error", error)),
                    }
                }
            }
            cx.notify();
        }
    }

    fn poll_scan_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn poll_gain_sources(&mut self, cx: &mut Context<Self>) {
        let sources = if self.playing.is_some() {
            Some(self.player.gain_sources())
        } else {
            self.current_idle_preview().map(IdlePreview::gain_sources)
        };
        if let Some(sources) = sources {
            match sources {
                Ok(sources)
                    if keep_preview_sources(
                        self.playing.is_some(),
                        self.transition_preview.is_some(),
                        self.gain_sources.as_deref(),
                        sources.as_deref(),
                    ) => {}
                Ok(sources) if self.gain_sources != sources => {
                    self.gain_sources_failed = false;
                    if let Some(sources) = &sources {
                        for source in sources
                            .iter()
                            .filter(|source| !source.hardware && !source.visual_only)
                        {
                            for &(part, _) in GainPart::controls(&source.chip) {
                                let key = (source.chip.clone(), part);
                                if self.gain_controls.contains_key(&key) {
                                    continue;
                                }
                                let slider =
                                    cx.new(|_| SliderState::new().max(100.).default_value(100.));
                                let chip = source.chip.clone();
                                let subscription =
                                    cx.subscribe(&slider, move |view: &mut Self, _, event, cx| {
                                        if let SliderEvent::Change(SliderValue::Single(value)) =
                                            event
                                        {
                                            if let Err(error) = view.player.set_chip_gain(
                                                chip.clone(),
                                                part,
                                                *value / 100.,
                                            ) {
                                                view.pending_errors.push(error_notification(
                                                    "Chip gain error",
                                                    error.to_string(),
                                                ));
                                            }
                                            cx.notify();
                                        }
                                    });
                                self.gain_controls.insert(
                                    key,
                                    GainControl {
                                        slider,
                                        _subscription: subscription,
                                    },
                                );
                            }
                        }
                    }
                    self.gain_sources = sources;
                    cx.notify();
                }
                Ok(_) => self.gain_sources_failed = false,
                Err(error) if !self.gain_sources_failed => {
                    self.gain_sources_failed = true;
                    self.pending_errors
                        .push(error_notification("Chip gain error", error.to_string()));
                }
                Err(_) => {}
            }
        }
    }

    fn poll_playback_status(&mut self, cx: &mut Context<Self>) {
        if self.playing.is_some() {
            let waiting = self.player.waiting_for_start();
            if waiting != self.waiting_for_start {
                self.waiting_for_start = waiting;
                cx.notify();
            }
            let mode = self.player.volume_mode();
            if mode != self.displayed_volume_mode {
                self.displayed_volume_mode = mode;
                cx.notify();
            }
            let elapsed = self.player.elapsed_seconds();
            if elapsed != self.elapsed {
                self.elapsed = elapsed;
                cx.notify();
            }
        }
    }

    fn poll_playback_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Ok(event) = self.player.events.try_recv() {
            match event {
                Event::Finished(generation) if self.player.is_current(generation) => {
                    if let Some(next) = self
                        .playing
                        .map(|index| index + 1)
                        .filter(|index| *index < self.config.playlist.len())
                    {
                        self.play(next, cx);
                    } else {
                        self.playing = None;
                        self.recording_session = None;
                        self.paused = false;
                        self.elapsed = 0;
                        self.status = "Playback finished".into();
                    }
                    cx.notify();
                }
                Event::Error(generation, error) if self.player.is_current(generation) => {
                    self.playing = None;
                    self.recording_session = None;
                    self.paused = false;
                    self.elapsed = 0;
                    self.status = "Stopped".into();
                    self.pending_errors
                        .push(error_notification("Playback error", error));
                    cx.notify();
                }
                Event::RecordingSaved(saved) => {
                    let path = saved.path.display();
                    let notification = if saved.xruns == 0 {
                        Notification::success(path.to_string()).title("Recording saved")
                    } else {
                        let title = "Recording saved with interruptions";
                        let message = format!(
                            "{path}\nAudio may contain gaps or timing shifts ({} input interruptions).",
                            saved.xruns
                        );
                        let copy_text: SharedString =
                            notification_copy_text(title, &message, None).into();
                        Notification::warning(message)
                            .title(title)
                            .autohide(false)
                            .content(move |_, _, _| {
                                notification_copy_row(copy_text.clone()).into_any_element()
                            })
                    };
                    window.push_notification(notification, cx);
                }
                Event::RecordingError(error) => {
                    self.pending_errors
                        .push(error_notification("Recording error", error));
                }
                _ => {}
            }
        }
    }

    fn poll_transition_preview(&mut self, cx: &mut Context<Self>) {
        if self.transition_preview.is_some() {
            let finished = if self.playing.is_none() {
                true
            } else {
                match self.player.visual_snapshot(visualizer::RollMode::Incoming) {
                    Ok(snapshot) => {
                        snapshot.rate != 0
                            && !snapshot.preparing
                            && self
                                .player
                                .gain_sources()
                                .is_ok_and(|sources| sources.is_some())
                    }
                    Err(_) => true,
                }
            };
            if finished {
                self.transition_preview = None;
                cx.notify();
            }
        }
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(animation) = &self.album_animation {
            if animation.started.elapsed() >= ALBUM_ANIMATION_DURATION || cx.reduce_motion() {
                let scroll_position = self.library_scroll.logical_scroll_top();
                self.album_animation = None;
                self.rebuild_music_rows();
                self.library_scroll.scroll_to(scroll_position);
            } else {
                window.request_animation_frame();
            }
        }
        if self.page == Page::Piano && self.playing.is_some() && !self.paused {
            window.request_animation_frame();
        }
        let show_title_bar = !cfg!(target_os = "linux")
            || matches!(window.window_decorations(), Decorations::Client { .. });
        let playlist_width = self.config.playlist_width.unwrap_or_else(|| {
            ((window.viewport_size().width.as_f32() - 52. - self.config.library_width) / 2.)
                .clamp(library::MIN_PANEL_WIDTH, library::MAX_PANEL_WIDTH)
        });
        let keep_side_widths = window.viewport_size().width.as_f32()
            >= 52. + 220. + self.config.library_width + playlist_width;
        if self
            .keep_side_widths
            .is_some_and(|previous| previous != keep_side_widths)
        {
            // Reapply saved sizes when switching between constrained and fixed layouts.
            self.panel_state.update(cx, |state, _| state.clear());
        }
        self.keep_side_widths = Some(keep_side_widths);
        div()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if let Some(action) = global_music_album_shortcut(&event.keystroke, view.page) {
                    let collapsed = match action {
                        ListKey::CollapseAllAlbums => true,
                        ListKey::ExpandAllAlbums => false,
                        _ => return,
                    };
                    view.set_all_albums_collapsed(collapsed);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if is_search_shortcut(&event.keystroke, view.page) {
                    view.query.update(cx, |input, cx| input.focus(window, cx));
                    cx.stop_propagation();
                    return;
                }
                if is_stop_shortcut(&event.keystroke, view.page, view.playing.is_some()) {
                    view.stop_playback(cx);
                    cx.stop_propagation();
                    return;
                }
                if !is_play_shortcut(
                    &event.keystroke,
                    view.page,
                    !view.config.playlist.is_empty(),
                ) {
                    return;
                }
                if view.page != Page::Piano {
                    view.focus.focus(window, cx);
                }
                view.page = Page::Piano;
                if view.playing.is_none() {
                    view.play(0, cx);
                } else if view.paused && !view.playing_hardware {
                    view.paused = false;
                    view.player.set_paused(false);
                    view.status = "Playing".into();
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .bg(rgb(0x111820))
            .text_color(rgb(0xe4edf2))
            .when(show_title_bar, |view| {
                view.child(
                    TitleBar::new()
                        .bg(rgb(0x1b2530))
                        .border_color(rgb(0x243441))
                        .text_color(rgb(0xe4edf2))
                        .on_close_window(cx.listener(|view, _, window, cx| {
                            view.capture_window_settings(window);
                            view.save_window_settings();
                            view.save_music_search(cx);
                            window.remove_window();
                        }))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(APP_TITLE),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .w(px(52.))
                            .h_full()
                            .bg(rgb(0x1b2530))
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                Button::new("library-icon")
                                    .icon(assets::IconName::FolderOpen)
                                    .tooltip("Library")
                                    .accessibility_label("Library")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.focus.focus(window, cx);
                                        view.page = Page::Library;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .relative()
                                    .child(
                                        Button::new("piano-icon")
                                            .icon(assets::IconName::Piano)
                                            .tooltip("Piano roll")
                                            .accessibility_label("Piano roll")
                                            .toggled(self.page == Page::Piano)
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.focus.focus(window, cx);
                                                view.page = Page::Piano;
                                                cx.notify();
                                            })),
                                    )
                                    .when(self.playing.is_some(), |node| {
                                        node.child(
                                            div()
                                                .absolute()
                                                .top_0()
                                                .right_0()
                                                .size(px(8.))
                                                .rounded_full()
                                                .bg(rgb(ACCENT_COLOR)),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .relative()
                                    .child(
                                        Button::new("devices-icon")
                                            .icon(assets::IconName::Cable)
                                            .tooltip(
                                                if self.mame_server.is_some()
                                                    && self.mame_status != "Starting..."
                                                {
                                                    "Devices · MAME server running"
                                                } else {
                                                    "Devices"
                                                },
                                            )
                                            .accessibility_label(
                                                if self.mame_server.is_some()
                                                    && self.mame_status != "Starting..."
                                                {
                                                    "Devices, MAME server running"
                                                } else {
                                                    "Devices"
                                                },
                                            )
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.page = Page::Devices;
                                                view.refresh_ports(cx);
                                            })),
                                    )
                                    .when(
                                        self.mame_server.is_some()
                                            && self.mame_status != "Starting...",
                                        |node| {
                                            node.child(
                                                div()
                                                    .absolute()
                                                    .top_0()
                                                    .right_0()
                                                    .size(px(8.))
                                                    .rounded_full()
                                                    .bg(rgb(ACCENT_COLOR)),
                                            )
                                        },
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .when(self.page == Page::Piano, |container| {
                                self.piano_page(container, window, cx)
                            })
                            .when(self.page == Page::Library, |container| {
                                self.library_page(
                                    container,
                                    window,
                                    cx,
                                    playlist_width,
                                    keep_side_widths,
                                )
                            })
                            .when(self.page == Page::Devices, |container| {
                                container.child(self.devices_view(cx))
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(rgb(0x243441))
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(self.status.clone()),
                    )
                    .when_some(
                        selection_status(
                            self.details_selection,
                            self.selected_tracks.len(),
                            self.selected_queue.len(),
                        ),
                        |bar, status| {
                            bar.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(rgb(0xa6b6c3))
                                    .child(status),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(0xa6b6c3))
                            .child(concat!("v", env!("CARGO_PKG_VERSION"))),
                    )
                    .when_some(self.update_available.clone(), |bar, version| {
                        let url = format!(
                            "https://github.com/h1romas4/chipstream/releases/tag/nddrv-v{version}"
                        );
                        let previous_idle: Hsla = rgb(0x0078d4).into();
                        let blue = ButtonCustomVariant::new(cx)
                            .color(previous_idle)
                            .foreground(rgb(0xffffff).into())
                            .hover(previous_idle.mix_oklab(cx.theme().transparent, 0.2))
                            .active(rgb(0x005a9e).into());
                        bar.child(
                            Button::new("update-available")
                                .label(format!("Update available: v{version}"))
                                .custom(blue)
                                // Custom variants tint their normal color, so override the background.
                                .bg(rgb(0x006cbe))
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    })
                    .child(
                        Button::new("keyboard-shortcuts")
                            .label("?")
                            .ghost()
                            .xsmall()
                            .tooltip("Keyboard shortcuts")
                            .accessibility_label("Keyboard shortcuts")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_shortcuts_dialog(window, cx)
                            })),
                    )
                    .child(
                        Button::new("settings")
                            .icon(assets::IconName::Settings)
                            .ghost()
                            .xsmall()
                            .tooltip("Settings")
                            .accessibility_label("Settings")
                            .on_click(
                                cx.listener(|view, _, window, cx| view.open_settings(window, cx)),
                            ),
                    ),
            )
    }
}

// Configuration and shared presentation helpers.
fn load_app_config() -> (Option<PathBuf>, Config, Option<String>) {
    match library::config_path() {
        Ok(path) => match library::load_config(&path) {
            Ok(config) => (Some(path), config, None),
            Err(error) => (None, Config::default(), Some(format!("{error:#}"))),
        },
        Err(error) => (None, Config::default(), Some(format!("{error:#}"))),
    }
}

fn audio_device_options(
    devices: &[(String, String)],
    selected: Option<&str>,
    filter_linux: bool,
    input: bool,
) -> Vec<(SharedString, SharedString)> {
    let pipewire_available = devices.iter().any(|(id, _)| id.starts_with("pipewire:"));
    let visible: Vec<_> = devices
        .iter()
        .filter(|(id, _)| {
            if !filter_linux || selected == Some(id.as_str()) {
                return true;
            }
            if pipewire_available {
                return id.starts_with("pipewire:")
                    && !matches!(
                        id.as_str(),
                        "pipewire:input_default" | "pipewire:output_default"
                    )
                    && (input || id != "pipewire:sink_default");
            }
            let Some(pcm) = id.strip_prefix("alsa:") else {
                return true;
            };
            if matches!(pcm, "pipewire" | "pulse" | "jack") || pcm.starts_with("plughw:") {
                return true;
            }
            if let Some(device) = pcm.strip_prefix("hw:") {
                return !devices
                    .iter()
                    .any(|(id, _)| id == &format!("alsa:plughw:{device}"));
            }
            false
        })
        .collect();
    let mut name_counts = HashMap::new();
    for (_, name) in &visible {
        *name_counts.entry(name.as_str()).or_insert(0usize) += 1;
    }
    let mut options: Vec<(SharedString, SharedString)> =
        vec![(SYSTEM_DEFAULT_AUDIO_DEVICE.into(), "System default".into())];
    for (id, name) in visible {
        let label = if id == "pipewire:sink_default" {
            "System output (monitor)".to_owned()
        } else if name_counts.get(name.as_str()).copied().unwrap_or(0) > 1 {
            format!("{name} ({id})")
        } else {
            name.clone()
        };
        options.push((id.clone().into(), label.into()));
    }
    if let Some(selected) = selected
        && !options.iter().any(|(value, _)| value.as_ref() == selected)
    {
        options.push((
            selected.to_owned().into(),
            format!("Unavailable ({selected})").into(),
        ));
    }
    options
}

fn show_all_audio_devices_field(show_all: Rc<Cell<bool>>) -> SettingField<bool> {
    let get = show_all.clone();
    SettingField::checkbox(
        move |_| get.get(),
        move |value, cx| {
            show_all.set(value);
            cx.refresh_windows();
        },
    )
}

fn setting_path_display(
    id: &'static str,
    path: Option<&Path>,
    placeholder: &'static str,
    placeholder_tooltip: &'static str,
    cx: &App,
) -> Stateful<Div> {
    let text = path.map_or_else(|| placeholder.to_owned(), |path| path.display().to_string());
    let tooltip = if path.is_some() {
        text.clone()
    } else {
        placeholder_tooltip.to_owned()
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .flex_1()
        .min_w_0()
        .h(px(32.))
        .px_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().input)
        .bg(cx.theme().input_background())
        .text_sm()
        .when(path.is_none(), |this| {
            this.text_color(cx.theme().muted_foreground)
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis_start()
                .whitespace_nowrap()
                .child(text),
        )
}

fn audio_sample_rate_options(
    rates: &[u32],
    selected: Option<u32>,
) -> Vec<(SharedString, SharedString)> {
    let mut options = vec![(DEVICE_DEFAULT_SAMPLE_RATE.into(), "Device default".into())];
    options.extend(
        rates
            .iter()
            .map(|rate| (rate.to_string().into(), format!("{rate} Hz").into())),
    );
    if let Some(rate) = selected
        && !rates.contains(&rate)
    {
        options.push((
            rate.to_string().into(),
            format!("Unavailable ({rate} Hz)").into(),
        ));
    }
    options
}

fn chip_colors(ymfm: bool) -> (u32, u32) {
    if ymfm {
        (ACCENT_COLOR, 0x102e2d)
    } else {
        (0x71418e, 0xffedff)
    }
}

fn chip_tag(chip: &ChipTag, dimmed: bool) -> Div {
    let (background, foreground) = if dimmed {
        if chip.ymfm {
            (0x244744, 0x9abdb8)
        } else {
            (0x403047, 0xc1adca)
        }
    } else {
        chip_colors(chip.ymfm)
    };
    div()
        .flex_shrink_0()
        .px_2()
        .rounded_md()
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .text_xs()
        .whitespace_nowrap()
        .child(chip.label())
}

fn system_tag(system: String) -> Div {
    div()
        .flex_shrink_0()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(rgb(0x3e2f24))
        .text_xs()
        .text_color(rgb(0xe0c3a0))
        .whitespace_nowrap()
        .child(system)
}

fn scrollbar(id: &'static str, handle: &(impl ScrollbarHandle + Clone)) -> impl IntoElement {
    div()
        .id(id)
        .relative()
        .w(Scrollbar::width())
        .h_full()
        .flex_shrink_0()
        .child(
            Scrollbar::vertical(handle)
                .id(id)
                .mode(ScrollbarMode::Always)
                .viewport_from_layout(),
        )
}

// Library and playlist helpers.
fn clipboard_track_path(path: &Path) -> Result<&str, &'static str> {
    if !path.is_absolute() {
        return Err("The track path is not absolute.");
    }
    path.to_str()
        .ok_or("The track path cannot be represented as text.")
}

fn copy_path_menu_item(path: PathBuf, view: WeakEntity<AppView>) -> PopupMenuItem {
    PopupMenuItem::new("Copy full path").on_click(move |_, window, cx| {
        match clipboard_track_path(&path) {
            Ok(path) => {
                cx.write_to_clipboard(ClipboardItem::new_string(path.to_owned()));
                let _ = view.update(cx, |view, cx| {
                    view.status = "Copied full path".into();
                    cx.notify();
                });
            }
            Err(error) => {
                window.push_notification(error_notification("Cannot copy path", error), cx);
            }
        }
    })
}

fn music_format(path: &Path) -> &'static str {
    library::track_format(path)
}

fn build_music_list_rows<'a>(
    track_paths: impl IntoIterator<Item = &'a Path>,
    filtered_tracks: &[usize],
    collapsed_albums: &HashSet<PathBuf>,
) -> Vec<MusicListRow> {
    let track_paths = track_paths.into_iter().collect::<Vec<_>>();
    let mut total_counts = HashMap::<PathBuf, usize>::new();
    for path in &track_paths {
        if let Some(directory) = path.parent() {
            *total_counts.entry(directory.to_path_buf()).or_default() += 1;
        }
    }
    let mut visible_counts = HashMap::<PathBuf, usize>::new();
    for &track_index in filtered_tracks {
        if let Some(directory) = track_paths[track_index].parent() {
            *visible_counts.entry(directory.to_path_buf()).or_default() += 1;
        }
    }

    let mut rows = Vec::with_capacity(filtered_tracks.len());
    let mut previous_directory: Option<PathBuf> = None;
    for (filtered_index, &track_index) in filtered_tracks.iter().enumerate() {
        let path = track_paths[track_index];
        let mut collapsed = false;
        if let Some(directory) = path.parent() {
            if previous_directory.as_deref() != Some(directory) {
                rows.push(MusicListRow::Album {
                    directory: directory.to_path_buf(),
                    artwork_track: path.to_path_buf(),
                    visible_track_count: visible_counts[directory],
                    total_track_count: total_counts[directory],
                });
                previous_directory = Some(directory.to_path_buf());
            }
            collapsed = collapsed_albums.contains(directory);
        }
        if !collapsed {
            rows.push(MusicListRow::Track { filtered_index });
        }
    }
    rows
}

fn visible_music_track_indices(rows: &[MusicListRow]) -> Vec<usize> {
    rows.iter()
        .filter_map(|row| match row {
            MusicListRow::Track { filtered_index } => Some(*filtered_index),
            MusicListRow::Album { .. } => None,
        })
        .collect()
}

fn selection_status(selection: DetailsSelection, music: usize, playlist: usize) -> Option<String> {
    let (label, count) = match selection {
        DetailsSelection::Music => ("Music", music),
        DetailsSelection::Playlist => ("Playlist", playlist),
    };
    (count > 1).then(|| format!("{label}: {count} selected"))
}

fn details_target<'a>(
    playing: Option<usize>,
    playlist: &'a [PathBuf],
    selected_music: &'a [PathBuf],
    selected_queue: &[usize],
    selection: DetailsSelection,
) -> Option<&'a PathBuf> {
    let music = || selected_music.last();
    let queue = || selected_queue.last().and_then(|index| playlist.get(*index));
    playing
        .and_then(|index| playlist.get(index))
        .or_else(|| match selection {
            DetailsSelection::Music => music().or_else(queue),
            DetailsSelection::Playlist => queue().or_else(music),
        })
}

fn track_title(
    id: SharedString,
    path: &Path,
    metadata: &TrackMetadata,
    dimmed: bool,
    tooltip: String,
    show_game: bool,
) -> Stateful<Div> {
    let (game, title) = Track::display_title_parts(path, metadata);
    div()
        .id(id)
        .flex()
        .items_center()
        .min_w_0()
        .overflow_hidden()
        .font_weight(FontWeight::SEMIBOLD)
        .when(dimmed, |label| label.text_color(rgb(0x82919b)))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .when(show_game, |row| {
            row.when_some(game, |row, game| {
                row.child(
                    div()
                        .min_w_0()
                        .max_w(relative(1.0))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(game.to_owned()),
                )
                .child(div().flex_shrink_0().child(" / "))
            })
        })
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(title),
        )
}

fn playback_level_meter(list: &'static str, index: usize, animated: bool) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("{list}-level-meter-{index}")))
        .flex()
        .flex_shrink_0()
        .items_end()
        .gap(px(2.))
        .w(px(14.))
        .h(px(14.))
        .children((0..4).map(move |bar_index| {
            let phase = bar_index as f32 * 1.5;
            let bar = div()
                .id(SharedString::from(format!(
                    "{list}-level-meter-{index}-bar-{bar_index}"
                )))
                .w(px(2.))
                .h(px([4., 8., 5., 10.][bar_index]))
                .rounded_sm()
                .bg(rgb(ACCENT_COLOR));
            if animated {
                bar.with_animation(
                    SharedString::from(format!("{list}-level-meter-{index}-{bar_index}")),
                    Animation::new(Duration::from_millis(900)).repeat(),
                    move |bar, progress| {
                        let level = (progress * std::f32::consts::TAU + phase).sin().abs();
                        bar.h(px(3. + level * 8.))
                    },
                )
                .into_any_element()
            } else {
                bar.into_any_element()
            }
        }))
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

// Device and routing helpers.
fn device_port(
    id: u64,
    port: &str,
    ports: &[String],
    window: &mut Window,
    cx: &mut Context<AppView>,
) -> DevicePort {
    let mut items = ports.to_vec();
    if !port.is_empty() && !items.iter().any(|item| item == port) {
        items.push(port.to_owned());
    }
    let selected = items.iter().position(|item| item == port);
    let select = cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(items),
            selected.map(IndexPath::new),
            window,
            cx,
        )
        .searchable(true)
    });
    let subscription = cx.subscribe_in(
        &select,
        window,
        move |view: &mut AppView, select, event, window, cx| {
            if let SelectEvent::Confirm(Some(port)) = event {
                let previous = view
                    .config
                    .routing
                    .devices
                    .iter()
                    .find(|device| device.id == id)
                    .map(|device| device.port.clone());
                if view
                    .config
                    .routing
                    .devices
                    .iter()
                    .any(|device| device.id != id && device.port == *port)
                {
                    view.pending_errors.push(error_notification(
                        "NanoDrive port error",
                        "That serial port is already assigned to another box.",
                    ));
                    select.update(cx, |state, cx| match previous {
                        Some(previous) if !previous.is_empty() => {
                            state.set_selected_value(&previous, window, cx)
                        }
                        _ => state.set_selected_index(None, window, cx),
                    });
                } else if let Some(device) = view
                    .config
                    .routing
                    .devices
                    .iter_mut()
                    .find(|device| device.id == id)
                    && device.port != *port
                {
                    device.port = port.clone();
                    view.save();
                }
            }
            cx.notify();
        },
    );
    DevicePort {
        select,
        _subscription: subscription,
    }
}

fn renumber_connected_devices(
    devices: &mut [routing::Device],
    models: &HashMap<u64, String>,
) -> bool {
    let mut counts = HashMap::<&str, usize>::new();
    let mut used = HashSet::new();
    let mut changed = false;
    for device in devices {
        if let Some(model) = models.get(&device.id) {
            let count = counts.entry(model).or_default();
            let name = loop {
                *count += 1;
                let candidate = if *count == 1 {
                    model.clone()
                } else {
                    format!("{model} #{}", *count)
                };
                if !used.contains(&candidate)
                    && (candidate == *model || !models.values().any(|other| other == &candidate))
                {
                    break candidate;
                }
            };
            used.insert(name.clone());
            if device.name != name {
                device.name = name;
                changed = true;
            }
        }
    }
    changed
}

fn connection_action(status: Option<&DeviceStatus>) -> (assets::IconName, &'static str) {
    match status {
        Some(DeviceStatus::Connecting) => (assets::IconName::Plug, "Connecting..."),
        Some(DeviceStatus::Connected(_)) => (assets::IconName::Unplug, "Disconnect"),
        Some(DeviceStatus::Disconnecting) => (assets::IconName::Unplug, "Disconnecting..."),
        None => (assets::IconName::Plug, "Connect"),
    }
}

fn preferred_mame_device(
    devices: &[routing::Device],
    statuses: &HashMap<u64, DeviceStatus>,
    models: &HashMap<u64, String>,
) -> Option<u64> {
    let connected = devices
        .iter()
        .filter_map(|device| match statuses.get(&device.id) {
            Some(DeviceStatus::Connected(capabilities)) => Some((device.id, capabilities)),
            _ => None,
        });
    connected
        .clone()
        .find(|(id, capabilities)| {
            models
                .get(id)
                .is_some_and(|model| mame::Plugin::for_device(model, capabilities).is_ok())
        })
        .or_else(|| connected.into_iter().next())
        .map(|(id, _)| id)
}

fn can_remove_device(
    id: u64,
    devices: &[routing::Device],
    statuses: &HashMap<u64, DeviceStatus>,
) -> bool {
    devices.len() > 1
        && devices.last().is_some_and(|device| device.id != id)
        && devices.iter().any(|device| device.id == id)
        && !statuses.contains_key(&id)
}

fn mame_system_row(system: &str) -> Div {
    div()
        .w_full()
        .h(px(patchbay::ROW))
        .flex()
        .items_center()
        .child(
            div()
                .ml_4()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(rgb(0xe4edf2))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(system.to_owned()),
        )
}

fn has_connected_nanodrive(statuses: &HashMap<u64, DeviceStatus>) -> bool {
    statuses
        .values()
        .any(|status| matches!(status, DeviceStatus::Connected(_)))
}

fn nanodrive_chips(statuses: &HashMap<u64, DeviceStatus>) -> HashSet<&'static str> {
    routing::HardwareChip::ALL
        .into_iter()
        .filter(|chip| {
            statuses.values().any(|status| {
                if let DeviceStatus::Connected(entries) = status {
                    routing::ChipInstance::ALL
                        .into_iter()
                        .any(|instance| chip.advertised(instance, entries))
                } else {
                    false
                }
            })
        })
        .map(routing::HardwareChip::name)
        .collect()
}

fn capability_labels(entries: &[ndsif::CapabilityEntry]) -> Vec<String> {
    let mut labels: Vec<_> = entries
        .iter()
        .map(|entry| {
            let name = match entry.write_id {
                0x30 | 0x50 => "SN76489",
                0x51 => "YM2413",
                0x52 | 0x53 => "YM2612",
                0x54 => "YM2151",
                0x55 | 0xa5 => "YM2203",
                0x56 => "YM2608",
                0x58 => "YM2610/B",
                0x5a => "YM3812",
                0x5b => "YM3526",
                0x5c => "Y8950",
                0x5e | 0x5f => "YMF262",
                0xa0 => "AY8910",
                0xd0 => "YMF278B",
                0xb7 => "OKIM6258",
                other => {
                    return format!(
                        "Unknown target 0x{other:02x} #{}",
                        u16::from(entry.instance) + 1
                    );
                }
            };
            format!("{name} #{}", u16::from(entry.instance) + 1)
        })
        .collect();
    labels.sort();
    labels.dedup();
    labels
}

#[cfg(test)]
fn unsupported_chips(
    chips: &[ChipTag],
    connections: &[routing::Connection],
    statuses: &HashMap<u64, DeviceStatus>,
    ay_emulation: bool,
) -> Vec<String> {
    let plan = routing::RoutingPlan::new(
        connections,
        library::VgmSettings {
            ay8910_ym2149: ay_emulation,
        },
    );
    unsupported_chips_with_plan(chips, &plan, statuses)
}

fn unsupported_chips_with_plan(
    chips: &[ChipTag],
    plan: &routing::RoutingPlan,
    statuses: &HashMap<u64, DeviceStatus>,
) -> Vec<String> {
    chips
        .iter()
        .filter(|tag| {
            if tag.software_supported() {
                return false;
            }
            let Some(chip) = routing::HardwareChip::ALL
                .into_iter()
                .find(|chip| chip.name() == tag.name)
            else {
                return true;
            };
            let Some(instances) = routing::ChipInstance::ALL.get(..tag.instances) else {
                return true;
            };
            if instances.is_empty() {
                return true;
            }
            !instances.iter().all(|source| {
                let assignment = plan.assignment(&routing::Source {
                    chip: chip.sequencer_chip(),
                    instance: *source,
                });
                match &assignment.target {
                    routing::Target::Hardware {
                        device_id,
                        chip: target_chip,
                        instance,
                    } => matches!(
                        statuses.get(device_id),
                        Some(DeviceStatus::Connected(entries))
                            if target_chip.advertised(*instance, entries)
                    ),
                    routing::Target::Software {
                        chip: routing::SoftwareTarget::Ym2149,
                        ..
                    } => tag.ym2149_compatible[source.number() as usize],
                    routing::Target::Software {
                        chip: routing::SoftwareTarget::Native(Chip::Ay8910),
                        ..
                    } => tag.native_ay8910_compatible[source.number() as usize],
                    routing::Target::Software {
                        chip: routing::SoftwareTarget::Native(_),
                        ..
                    } => tag.software_supported(),
                    routing::Target::Silent => false,
                }
            })
        })
        .map(ChipTag::label)
        .collect()
}

#[derive(Default)]
struct RoutingLabels {
    emulation: bool,
    devices: Vec<(u64, String)>,
}

impl RoutingLabels {
    fn add_device(&mut self, id: u64, name: String) {
        if !self.devices.iter().any(|(existing, _)| *existing == id) {
            self.devices.push((id, name));
        }
    }

    fn finish(self) -> Option<Vec<String>> {
        let mut labels = Vec::new();
        if self.emulation {
            labels.push("Emulation".to_owned());
        }
        labels.extend(self.devices.into_iter().map(|(_, name)| name));
        (!labels.is_empty()).then_some(labels)
    }
}

fn planned_routing_labels(
    chips: &[ChipTag],
    plan: &routing::RoutingPlan,
    devices: &[routing::Device],
    statuses: &HashMap<u64, DeviceStatus>,
) -> Option<Vec<String>> {
    if !unsupported_chips_with_plan(chips, plan, statuses).is_empty() {
        return None;
    }
    let mut labels = RoutingLabels::default();
    for tag in chips {
        let instances = routing::ChipInstance::ALL.get(..tag.instances)?;
        if instances.is_empty() {
            return None;
        }
        for instance in instances {
            let assignment = plan.assignments().iter().find(|assignment| {
                Track::chip_name(&assignment.source.chip) == tag.name
                    && assignment.source.instance == *instance
            })?;
            match &assignment.target {
                routing::Target::Hardware { device_id, .. } => {
                    if !matches!(statuses.get(device_id), Some(DeviceStatus::Connected(_))) {
                        return None;
                    }
                    let device = devices.iter().find(|device| device.id == *device_id)?;
                    labels.add_device(*device_id, device.name.clone());
                }
                routing::Target::Software { .. } => labels.emulation = true,
                routing::Target::Silent => return None,
            }
        }
    }
    labels.finish()
}

fn playback_routing_labels(sources: &[GainSource]) -> Option<Vec<String>> {
    let mut labels = RoutingLabels::default();
    for source in sources.iter().filter(|source| !source.visual_only) {
        match &source.target {
            Some(routing::Target::Hardware { device_id, .. }) if source.hardware => {
                labels.add_device(
                    *device_id,
                    source
                        .target_device_name
                        .clone()
                        .unwrap_or_else(|| format!("NanoDrive (device {device_id})")),
                );
            }
            Some(routing::Target::Software { .. }) if !source.hardware => labels.emulation = true,
            _ => return None,
        }
    }
    labels.finish()
}

// Playback and piano roll helpers.
fn keep_preview_sources(
    playing: bool,
    transitioning: bool,
    current: Option<&[GainSource]>,
    playback: Option<&[GainSource]>,
) -> bool {
    playing && transitioning && current.is_some() && playback.is_none()
}

fn piano_transition_ready(
    snapshot: Result<&visualizer::Snapshot, ()>,
    mode: visualizer::RollMode,
    sources_ready: bool,
    title_pending: bool,
) -> bool {
    match snapshot {
        Err(()) => true,
        Ok(snapshot) => {
            !title_pending
                && sources_ready
                && snapshot.rate != 0
                && (mode == visualizer::RollMode::Trail
                    || !snapshot.scanning
                    || (!snapshot.preparing
                        && snapshot.scanned.saturating_sub(snapshot.leading_silence)
                            >= u64::from(snapshot.rate) * visualizer::WINDOW_SECONDS))
        }
    }
}

fn piano_route_label(source: &GainSource) -> Option<(String, String)> {
    match &source.target {
        Some(routing::Target::Hardware {
            device_id,
            chip,
            instance,
        }) if source.hardware => {
            let name = source
                .target_device_name
                .clone()
                .unwrap_or_else(|| format!("NanoDrive (device {device_id})"));
            Some((
                format!("ND #{}", instance.number() + 1),
                format!("Route: {name} / {} #{}", chip.name(), instance.number() + 1),
            ))
        }
        Some(routing::Target::Software {
            chip: routing::SoftwareTarget::Ym2149,
            instance,
        }) if !source.hardware && !source.visual_only => Some((
            format!("YM2149 #{}", instance.number() + 1),
            format!("Output: YM2149 #{} (software)", instance.number() + 1),
        )),
        Some(routing::Target::Software {
            chip: routing::SoftwareTarget::Native(Chip::Ay8910),
            instance,
        }) if !source.hardware && !source.visual_only => Some((
            format!("AY8910 #{}", instance.number() + 1),
            format!("Output: AY8910 #{} (software)", instance.number() + 1),
        )),
        _ if source.hardware => {
            Some(("ND".into(), "Route: NanoDrive (details unavailable)".into()))
        }
        _ => None,
    }
}

fn piano_gain_panel_height(chip_rows: usize, slider_rows: usize) -> f32 {
    // Two borders, vertical padding, a 20px heading, and an 8px gap per row.
    let rows = if chip_rows == 0 && slider_rows == 0 {
        28.
    } else {
        chip_rows as f32 * 28. + slider_rows as f32 * 32.
    };
    (46. + rows).min(400.)
}

fn piano_channel_panel_height(chip_rows: usize, channel_rows: usize) -> f32 {
    let rows = if chip_rows == 0 && channel_rows == 0 {
        24.
    } else {
        chip_rows as f32 * 24. + channel_rows as f32 * 29.
    };
    46. + rows
}

fn piano_gain_route_label(chip: &Chip, sources: &[GainSource]) -> Option<(String, String)> {
    let sources: Vec<_> = sources
        .iter()
        .filter(|source| source.chip == *chip && !source.visual_only)
        .collect();
    if sources.len() == 1 {
        let source = sources[0];
        return piano_route_label(source).map(|(label, tooltip)| {
            if source.hardware {
                (
                    format!("{label} fixed"),
                    format!("{tooltip}\nNanoDrive gain is fixed."),
                )
            } else {
                (label, tooltip)
            }
        });
    }

    let hardware = sources.iter().filter(|source| source.hardware).count();
    let software = sources.len() - hardware;
    let has_assignment = sources
        .iter()
        .any(|source| piano_route_label(source).is_some());
    if !has_assignment {
        return None;
    }
    let label = if hardware > 0 && software > 0 {
        "ND fixed + SW".to_owned()
    } else if hardware > 0 {
        format!("ND x{hardware} fixed")
    } else if sources.iter().all(|source| {
        matches!(
            source.target,
            Some(routing::Target::Software {
                chip: routing::SoftwareTarget::Ym2149,
                ..
            })
        )
    }) {
        format!("YM2149 x{software}")
    } else if sources.iter().all(|source| {
        matches!(
            source.target,
            Some(routing::Target::Software {
                chip: routing::SoftwareTarget::Native(Chip::Ay8910),
                ..
            })
        )
    }) {
        format!("AY8910 x{software}")
    } else {
        "SW mixed".to_owned()
    };
    let mut details: Vec<_> = sources
        .iter()
        .map(|source| {
            let detail = piano_route_label(source)
                .map_or_else(|| "Output: software".to_owned(), |(_, tooltip)| tooltip);
            format!("#{}: {detail}", source.instance as u8 + 1)
        })
        .collect();
    if hardware > 0 {
        details.push(if software > 0 {
            "Chip gain applies only to software; NanoDrive gain is fixed.".to_owned()
        } else {
            "NanoDrive gain is fixed.".to_owned()
        });
    }
    Some((label, details.join("\n")))
}

fn playback_time_parts(elapsed: u64, total: Option<PlaybackDuration>) -> (String, String) {
    let format_time = |seconds: u64| format!("{}:{:02}", seconds / 60, seconds % 60);
    let total = match total {
        Some(PlaybackDuration::Finite(frames)) => {
            format_time(u64::from(frames) / u64::from(soundlog::vgm::VGM_SAMPLE_RATE))
        }
        Some(PlaybackDuration::Unbounded) => "∞".into(),
        Some(PlaybackDuration::Unknown) => "--:--".into(),
        None => String::new(),
    };
    (format_time(elapsed), total)
}

fn playback_time_label(elapsed: u64, total: Option<PlaybackDuration>) -> String {
    let (elapsed, total) = playback_time_parts(elapsed, total);
    if total.is_empty() {
        elapsed
    } else {
        format!("{elapsed} / {total}")
    }
}

fn playback_progress(elapsed: u64, total: Option<PlaybackDuration>) -> Option<f32> {
    match total {
        Some(PlaybackDuration::Finite(frames)) if frames > 0 => Some(
            ((elapsed as f64 * f64::from(soundlog::vgm::VGM_SAMPLE_RATE)) / f64::from(frames))
                .clamp(0.0, 1.0) as f32,
        ),
        _ => None,
    }
}

fn playback_state_label(active: bool, paused: bool, waiting: bool) -> &'static str {
    if !active {
        "Stopped"
    } else if paused {
        "Paused"
    } else if waiting {
        "Waiting to play"
    } else {
        "Playing"
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    #[test]
    fn album_animation_reverses_without_jumping_and_reaches_its_target() {
        use super::{ALBUM_ANIMATION_DURATION, AlbumAnimation};
        use std::time::{Duration, Instant};

        let closing = AlbumAnimation {
            directory: "/music/album".into(),
            started: Instant::now(),
            from: 1.,
            to: 0.,
        };
        assert_eq!(closing.progress(Duration::ZERO), 1.);
        assert_eq!(closing.progress(ALBUM_ANIMATION_DURATION), 0.);
        let intermediate = closing.progress(ALBUM_ANIMATION_DURATION / 2);
        assert_eq!(intermediate, 0.5);
        let opening = AlbumAnimation {
            from: intermediate,
            to: 1.,
            ..closing
        };
        assert_eq!(opening.progress(Duration::ZERO), intermediate);
        assert_eq!(opening.progress(ALBUM_ANIMATION_DURATION / 2), 0.75);
        assert_eq!(opening.progress(ALBUM_ANIMATION_DURATION), 1.);
        let fully_opening = AlbumAnimation {
            from: 0.,
            ..opening
        };
        assert_eq!(fully_opening.progress(ALBUM_ANIMATION_DURATION / 2), 0.5);
    }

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
    use std::path::PathBuf;

    use super::{
        ACCENT_COLOR, DetailsSelection, DeviceStatus, DurationEstimate, DurationTarget,
        MusicListRow, ScanOrigin, build_music_list_rows, can_remove_device, capability_labels,
        chip_colors, clipboard_track_path, connection_action, details_target, keep_preview_sources,
        music_format, piano_channel_panel_height, piano_gain_panel_height, piano_transition_ready,
        playback_progress, playback_state_label, playback_time_label, playback_time_parts,
        preferred_mame_device, renumber_connected_devices, reported_scan_errors,
        scan_progress_text, select_item, select_range, selection_status, unsupported_chips,
        update_selection_order, visible_music_track_indices,
    };

    #[test]
    fn playback_time_displays_elapsed_and_estimated_duration() {
        use chipstream::sequencer::PlaybackDuration;
        assert_eq!(playback_time_label(65, None), "1:05");
        assert_eq!(
            playback_time_parts(65, None),
            ("1:05".into(), String::new())
        );
        assert_eq!(
            playback_time_label(65, Some(PlaybackDuration::Finite(125 * 44_100))),
            "1:05 / 2:05"
        );
        assert_eq!(
            playback_time_label(0, Some(PlaybackDuration::Unbounded)),
            "0:00 / ∞"
        );
        assert_eq!(
            playback_time_label(0, Some(PlaybackDuration::Unknown)),
            "0:00 / --:--"
        );
    }

    #[test]
    fn duration_estimate_reuses_matching_target_and_discards_stale_results() {
        use chipstream::sequencer::PlaybackDuration;
        let target = DurationTarget {
            path: PathBuf::from("first.vgm"),
            looped: false,
            settings: crate::library::PlaybackSettings::default(),
        };
        let mut estimate = DurationEstimate::default();
        let (first, _) = estimate.set_target(Some(target.clone())).unwrap();
        assert_eq!(estimate.total, None);
        assert!(estimate.set_target(Some(target.clone())).is_none());
        assert!(estimate.complete(first, PlaybackDuration::Finite(100)));
        assert!(estimate.set_target(Some(target.clone())).is_none());
        assert_eq!(estimate.total, Some(PlaybackDuration::Finite(100)));

        let mut changed = target.clone();
        changed.looped = true;
        let (second, _) = estimate.set_target(Some(changed)).unwrap();
        assert_eq!(estimate.total, None);
        assert!(!estimate.complete(first, PlaybackDuration::Finite(100)));
        assert!(estimate.complete(second, PlaybackDuration::Unknown));

        let mut next_track = target.clone();
        next_track.path = PathBuf::from("second.vgm");
        let (third, _) = estimate.set_target(Some(next_track)).unwrap();
        assert!(!estimate.complete(second, PlaybackDuration::Unknown));
        let mut new_settings = target;
        new_settings.settings.loop_count += 1;
        let (fourth, _) = estimate.set_target(Some(new_settings)).unwrap();
        assert!(!estimate.complete(third, PlaybackDuration::Finite(200)));
        assert!(estimate.set_target(None).is_none());
        assert!(!estimate.complete(fourth, PlaybackDuration::Finite(200)));
        assert_eq!(estimate.total, None);
    }

    #[test]
    fn playback_progress_handles_unknown_zero_and_finished_tracks() {
        use chipstream::sequencer::PlaybackDuration;
        let total = Some(PlaybackDuration::Finite(10 * 44_100));
        assert_eq!(playback_progress(0, total), Some(0.0));
        assert_eq!(playback_progress(5, total), Some(0.5));
        assert_eq!(playback_progress(20, total), Some(1.0));
        assert_eq!(
            playback_progress(0, Some(PlaybackDuration::Finite(0))),
            None
        );
        assert_eq!(
            playback_progress(5, Some(PlaybackDuration::Unbounded)),
            None
        );
        assert_eq!(playback_progress(5, None), None);
    }

    #[test]
    fn planned_routing_uses_only_track_sources_and_connected_assignments() {
        use super::{ChipTag, DeviceStatus, planned_routing_labels, routing};
        use routing::{ChipInstance, Connection, Device, HardwareChip, RoutingPlan};

        let tag = |name| ChipTag {
            name,
            instances: 1,
            ymfm: matches!(name, "YM2151" | "YM2612"),
            ym2149_compatible: [false; 2],
            native_ay8910_compatible: [false; 2],
        };
        let devices = vec![
            Device {
                id: 1,
                name: "NanoDrive 7".into(),
                port: String::new(),
                baud_rate: 0,
            },
            Device {
                id: 2,
                name: "NanoDrive 8".into(),
                port: String::new(),
                baud_rate: 0,
            },
        ];
        let statuses = HashMap::from([
            (1, DeviceStatus::Connected(vec![])),
            (2, DeviceStatus::Connected(vec![])),
        ]);
        let connections = vec![
            Connection {
                chip: HardwareChip::Ym2151,
                source: ChipInstance::Primary,
                device_id: 1,
                target: ChipInstance::Primary,
            },
            Connection {
                chip: HardwareChip::Ym2612,
                source: ChipInstance::Primary,
                device_id: 2,
                target: ChipInstance::Primary,
            },
        ];
        let plan = RoutingPlan::new(&connections, Default::default());
        let labels = |chips: &[ChipTag]| planned_routing_labels(chips, &plan, &devices, &statuses);
        assert_eq!(labels(&[]), None);
        assert_eq!(labels(&[tag("OKIM6258")]), Some(vec!["Emulation".into()]));
        assert_eq!(labels(&[tag("YM2151")]), Some(vec!["NanoDrive 7".into()]));
        assert_eq!(
            labels(&[tag("YM2151"), tag("OKIM6258")]),
            Some(vec!["Emulation".into(), "NanoDrive 7".into()])
        );
        assert_eq!(
            labels(&[tag("YM2151"), tag("YM2612")]),
            Some(vec!["NanoDrive 7".into(), "NanoDrive 8".into()])
        );
        assert_eq!(
            labels(&[ChipTag {
                instances: 2,
                ..tag("YM2151")
            }]),
            Some(vec!["Emulation".into(), "NanoDrive 7".into()])
        );
        assert_eq!(labels(&[tag("AY8910")]), None);
        assert_eq!(
            planned_routing_labels(&[tag("YM2151")], &plan, &devices, &HashMap::new()),
            None
        );
    }

    #[test]
    fn playback_routing_uses_actual_sources_and_ignores_visual_only_sources() {
        use super::playback_routing_labels;
        use crate::playback::GainSource;
        use crate::routing::{ChipInstance, HardwareChip, SoftwareTarget, Target};
        use chipstream::sequencer::{Chip, Instance};

        let hardware = GainSource {
            chip: Chip::Ym2151,
            instance: Instance::Primary,
            hardware: true,
            visual_only: false,
            target: Some(Target::Hardware {
                device_id: 1,
                chip: HardwareChip::Ym2151,
                instance: ChipInstance::Primary,
            }),
            target_device_name: Some("NanoDrive 7".into()),
        };
        let software = GainSource {
            chip: Chip::Okim6258,
            instance: Instance::Primary,
            hardware: false,
            visual_only: false,
            target: Some(Target::Software {
                chip: SoftwareTarget::Native(Chip::Okim6258),
                instance: ChipInstance::Primary,
            }),
            target_device_name: None,
        };
        let visual = GainSource {
            visual_only: true,
            target: Some(Target::Silent),
            ..software.clone()
        };
        assert_eq!(playback_routing_labels(&[]), None);
        assert_eq!(
            playback_routing_labels(&[hardware.clone(), hardware.clone(), visual]),
            Some(vec!["NanoDrive 7".into()])
        );
        assert_eq!(
            playback_routing_labels(&[hardware, software.clone()]),
            Some(vec!["Emulation".into(), "NanoDrive 7".into()])
        );
        assert_eq!(
            playback_routing_labels(&[GainSource {
                target: None,
                ..software
            }]),
            None
        );
    }

    #[test]
    fn mame_automatic_selection_prefers_first_compatible_connected_device() {
        let devices: Vec<_> = (1..=3)
            .map(|id| crate::routing::Device {
                id,
                name: format!("NanoDrive {id}"),
                port: format!("port{id}"),
                baud_rate: 115_200,
            })
            .collect();
        let ym2151 = ndsif::CapabilityEntry {
            write_id: 0x54,
            instance: 0,
            page: 0,
            features: 1,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let models = HashMap::from([
            (1, "Other".to_owned()),
            (2, "NanoDrive 8".to_owned()),
            (3, "NanoDrive 8".to_owned()),
        ]);
        let mut statuses = HashMap::new();
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), None);
        statuses.insert(3, DeviceStatus::Connected(vec![ym2151]));
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(3));
        statuses.insert(1, DeviceStatus::Connected(vec![]));
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(3));
        statuses.insert(2, DeviceStatus::Connected(vec![ym2151]));
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(2));
        statuses.remove(&2);
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(3));
        statuses.remove(&3);
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), Some(1));
        statuses.insert(1, DeviceStatus::Disconnecting);
        assert_eq!(preferred_mame_device(&devices, &statuses, &models), None);
    }

    #[test]
    fn chip_gain_panel_fits_rows_and_caps_height() {
        assert_eq!(piano_gain_panel_height(0, 0), 74.);
        assert_eq!(piano_gain_panel_height(1, 0), 74.);
        assert_eq!(piano_gain_panel_height(1, 1), 106.);
        assert_eq!(piano_gain_panel_height(2, 2), 166.);
        assert_eq!(piano_gain_panel_height(1, 3), 170.);
        assert_eq!(piano_gain_panel_height(20, 20), 400.);
    }

    #[test]
    fn channel_panel_fits_header_and_channel_rows() {
        assert_eq!(piano_channel_panel_height(0, 0), 70.);
        assert_eq!(piano_channel_panel_height(1, 0), 70.);
        assert_eq!(piano_channel_panel_height(1, 4), 186.);
        assert_eq!(piano_channel_panel_height(2, 8), 326.);
    }

    #[test]
    fn linux_audio_device_options_preserve_access_and_saved_selections() {
        let devices: Vec<(String, String)> = [
            ("alsa:pipewire", "PipeWire"),
            ("alsa:pulse", "PulseAudio"),
            ("alsa:jack", "JACK"),
            ("alsa:null", "Discard"),
            ("alsa:default", "ALSA default"),
            ("alsa:hw:CARD=A,DEV=0", "USB"),
            ("alsa:plughw:CARD=A,DEV=0", "USB"),
            ("alsa:hw:CARD=B,DEV=0", "USB"),
            ("alsa:front:CARD=A,DEV=0", "USB"),
        ]
        .into_iter()
        .map(|(id, name)| (id.into(), name.into()))
        .collect();
        let options = super::audio_device_options(&devices, None, true, false);
        let ids: Vec<_> = options.iter().map(|(id, _)| id.as_ref()).collect();
        assert_eq!(
            ids,
            [
                "system-default",
                "alsa:pipewire",
                "alsa:pulse",
                "alsa:jack",
                "alsa:plughw:CARD=A,DEV=0",
                "alsa:hw:CARD=B,DEV=0",
            ]
        );
        assert!(options[4].1.contains("alsa:plughw:CARD=A,DEV=0"));
        assert!(options[5].1.contains("alsa:hw:CARD=B,DEV=0"));

        let selected = super::audio_device_options(&devices, Some("alsa:null"), true, false);
        assert!(
            selected
                .iter()
                .any(|(id, label)| id == "alsa:null" && label == "Discard")
        );
        let unavailable = super::audio_device_options(&devices, Some("alsa:missing"), true, false);
        assert!(
            unavailable.iter().any(|(id, label)| {
                id == "alsa:missing" && label == "Unavailable (alsa:missing)"
            })
        );
        let all = super::audio_device_options(&devices, None, false, false);
        assert_eq!(all.len(), devices.len() + 1);
        assert!(all.iter().any(|(id, _)| id == "alsa:front:CARD=A,DEV=0"));
    }

    #[test]
    fn linux_audio_device_options_prefer_pipewire_and_keep_alsa_selections() {
        let devices: Vec<(String, String)> = [
            ("pipewire:output_default", "default_output"),
            ("pipewire:input_default", "default_input"),
            ("pipewire:sink_default", "default_sink"),
            ("pipewire:node", "USB"),
            ("alsa:plughw:CARD=A,DEV=0", "USB"),
        ]
        .into_iter()
        .map(|(id, name)| (id.into(), name.into()))
        .collect();
        let output = super::audio_device_options(&devices, None, true, false);
        assert_eq!(
            output.iter().map(|(id, _)| id.as_ref()).collect::<Vec<_>>(),
            ["system-default", "pipewire:node"]
        );
        let input = super::audio_device_options(&devices, None, true, true);
        assert!(input.iter().any(|(id, name)| {
            id == "pipewire:sink_default" && name == "System output (monitor)"
        }));
        let saved =
            super::audio_device_options(&devices, Some("alsa:plughw:CARD=A,DEV=0"), true, false);
        assert!(
            saved
                .iter()
                .any(|(id, name)| id == "alsa:plughw:CARD=A,DEV=0" && name.contains("USB"))
        );
        let all = super::audio_device_options(&devices, None, false, false);
        assert_eq!(all.len(), devices.len() + 1);
    }

    #[test]
    fn audio_sample_rate_options_reflect_selected_device_and_preserve_unavailable_rate() {
        let options = super::audio_sample_rate_options(&[44_100, 48_000], Some(96_000));
        assert_eq!(
            options
                .iter()
                .map(|(id, _)| id.as_ref())
                .collect::<Vec<_>>(),
            ["device-default", "44100", "48000", "96000"]
        );
        assert_eq!(options[3].1, "Unavailable (96000 Hz)");
        let changed_device = super::audio_sample_rate_options(&[96_000], None);
        assert_eq!(
            changed_device
                .iter()
                .map(|(id, _)| id.as_ref())
                .collect::<Vec<_>>(),
            ["device-default", "96000"]
        );
    }

    #[test]
    fn piano_route_labels_distinguish_destinations() {
        use crate::playback::GainSource;
        use crate::routing::{ChipInstance, HardwareChip, SoftwareTarget, Target};
        use chipstream::sequencer::{Chip, Instance};

        let mut source = GainSource {
            chip: Chip::Ay8910,
            instance: Instance::Primary,
            hardware: true,
            visual_only: false,
            target: Some(Target::Hardware {
                device_id: 42,
                chip: HardwareChip::Ay8910,
                instance: ChipInstance::Secondary,
            }),
            target_device_name: Some("NanoDrive 7 #2".into()),
        };
        assert_eq!(
            super::piano_route_label(&source),
            Some(("ND #2".into(), "Route: NanoDrive 7 #2 / AY8910 #2".into()))
        );
        source.target_device_name = None;
        assert_eq!(
            super::piano_route_label(&source),
            Some((
                "ND #2".into(),
                "Route: NanoDrive (device 42) / AY8910 #2".into()
            ))
        );
        source.target = None;
        assert_eq!(
            super::piano_route_label(&source),
            Some(("ND".into(), "Route: NanoDrive (details unavailable)".into()))
        );
        source.hardware = false;
        source.instance = Instance::Secondary;
        source.target = Some(Target::Software {
            chip: SoftwareTarget::Ym2149,
            instance: ChipInstance::Secondary,
        });
        assert_eq!(
            super::piano_route_label(&source),
            Some(("YM2149 #2".into(), "Output: YM2149 #2 (software)".into()))
        );
        source.visual_only = true;
        source.target = Some(Target::Silent);
        assert_eq!(super::piano_route_label(&source), None);
        source.visual_only = false;
        source.target = Some(Target::Software {
            chip: SoftwareTarget::Native(Chip::Ym2151),
            instance: ChipInstance::Primary,
        });
        assert_eq!(super::piano_route_label(&source), None);
    }

    #[test]
    fn piano_gain_route_labels_cover_mixed_and_multiple_instances() {
        use crate::playback::GainSource;
        use crate::routing::{ChipInstance, HardwareChip, SoftwareTarget, Target};
        use chipstream::sequencer::{Chip, Instance};

        let hardware = GainSource {
            chip: Chip::Ay8910,
            instance: Instance::Primary,
            hardware: true,
            visual_only: false,
            target: Some(Target::Hardware {
                device_id: 1,
                chip: HardwareChip::Ay8910,
                instance: ChipInstance::Secondary,
            }),
            target_device_name: Some("NanoDrive 7".into()),
        };
        let software = GainSource {
            chip: Chip::Ay8910,
            instance: Instance::Secondary,
            hardware: false,
            visual_only: false,
            target: Some(Target::Software {
                chip: SoftwareTarget::Ym2149,
                instance: ChipInstance::Secondary,
            }),
            target_device_name: None,
        };
        let (label, tooltip) =
            super::piano_gain_route_label(&Chip::Ay8910, std::slice::from_ref(&hardware)).unwrap();
        assert_eq!(label, "ND #2 fixed");
        assert!(tooltip.contains("NanoDrive gain is fixed."));
        let (label, tooltip) =
            super::piano_gain_route_label(&Chip::Ay8910, &[hardware.clone(), software.clone()])
                .unwrap();
        assert_eq!(label, "ND fixed + SW");
        assert!(tooltip.contains("#1: Route: NanoDrive 7 / AY8910 #2"));
        assert!(tooltip.contains("#2: Output: YM2149 #2 (software)"));
        assert!(tooltip.contains("Chip gain applies only to software"));

        let mut second_hardware = hardware.clone();
        second_hardware.instance = Instance::Secondary;
        second_hardware.target_device_name = Some("NanoDrive 6".into());
        let (label, tooltip) =
            super::piano_gain_route_label(&Chip::Ay8910, &[hardware.clone(), second_hardware])
                .unwrap();
        assert_eq!(label, "ND x2 fixed");
        assert!(tooltip.contains("NanoDrive 7"));
        assert!(tooltip.contains("NanoDrive 6"));
        let mut first_software = software.clone();
        first_software.instance = Instance::Primary;
        first_software.target = Some(Target::Software {
            chip: SoftwareTarget::Ym2149,
            instance: ChipInstance::Primary,
        });
        assert_eq!(
            super::piano_gain_route_label(&Chip::Ay8910, &[first_software, software.clone()])
                .unwrap()
                .0,
            "YM2149 x2"
        );
        let mut silent = software;
        silent.visual_only = true;
        silent.target = Some(Target::Silent);
        assert_eq!(
            super::piano_gain_route_label(&Chip::Ay8910, &[hardware, silent])
                .unwrap()
                .0,
            "ND #2 fixed"
        );
        assert_eq!(super::piano_gain_route_label(&Chip::Ym2151, &[]), None);
    }

    #[test]
    fn playback_state_displays_waiting_and_paused() {
        assert_eq!(playback_state_label(false, false, true), "Stopped");
        assert_eq!(playback_state_label(true, true, true), "Paused");
        assert_eq!(playback_state_label(true, false, true), "Waiting to play");
        assert_eq!(playback_state_label(true, false, false), "Playing");
    }

    #[test]
    fn piano_transition_waits_for_complete_track_information() {
        use super::visualizer::{RollMode, Snapshot};

        let mut snapshot = Snapshot {
            rate: 48_000,
            scanning: true,
            ..Default::default()
        };
        assert!(!piano_transition_ready(
            Ok(&snapshot),
            RollMode::Incoming,
            true,
            false
        ));
        assert!(piano_transition_ready(
            Ok(&snapshot),
            RollMode::Trail,
            true,
            false
        ));
        snapshot.leading_silence = u64::from(snapshot.rate) * 600;
        snapshot.scanned = snapshot.leading_silence;
        assert!(!piano_transition_ready(
            Ok(&snapshot),
            RollMode::Incoming,
            true,
            false
        ));
        snapshot.scanned += u64::from(snapshot.rate) * super::visualizer::WINDOW_SECONDS;
        assert!(piano_transition_ready(
            Ok(&snapshot),
            RollMode::Incoming,
            true,
            false
        ));
        snapshot.preparing = true;
        assert!(!piano_transition_ready(
            Ok(&snapshot),
            RollMode::Incoming,
            true,
            false
        ));
        snapshot.preparing = false;
        snapshot.scanned = 0;
        snapshot.scanning = false;
        assert!(!piano_transition_ready(
            Ok(&snapshot),
            RollMode::Incoming,
            false,
            false
        ));
        assert!(!piano_transition_ready(
            Ok(&snapshot),
            RollMode::Incoming,
            true,
            true
        ));
        assert!(piano_transition_ready(
            Ok(&snapshot),
            RollMode::Incoming,
            true,
            false
        ));
        snapshot.rate = 0;
        assert!(!piano_transition_ready(
            Ok(&snapshot),
            RollMode::Trail,
            true,
            false
        ));
        assert!(piano_transition_ready(
            Err(()),
            RollMode::Incoming,
            false,
            true
        ));
    }

    #[test]
    fn clipboard_track_path_preserves_absolute_unicode_paths() {
        let path = std::env::temp_dir().join("Music").join("曲.vgz");
        assert_eq!(clipboard_track_path(&path), Ok(path.to_str().unwrap()));
        assert!(clipboard_track_path(std::path::Path::new("Music/track.vgm")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_track_path_rejects_non_utf8_paths() {
        use std::os::unix::ffi::OsStrExt;
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/music/\xff.vgm"));
        assert!(clipboard_track_path(path).is_err());
    }

    #[test]
    fn connection_action_reflects_device_state() {
        use gpui_kit::assets::IconName;

        assert!(matches!(
            connection_action(None),
            (IconName::Plug, "Connect")
        ));
        assert!(matches!(
            connection_action(Some(&DeviceStatus::Connecting)),
            (IconName::Plug, "Connecting...")
        ));
        assert!(matches!(
            connection_action(Some(&DeviceStatus::Connected(vec![]))),
            (IconName::Unplug, "Disconnect")
        ));
        assert!(matches!(
            connection_action(Some(&DeviceStatus::Disconnecting)),
            (IconName::Unplug, "Disconnecting...")
        ));
    }

    #[test]
    fn scan_errors_are_not_notified_for_background_scans() {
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

    #[test]
    fn unsupported_chips_follow_connected_routes_and_required_instances() {
        use super::{ChipTag, DeviceStatus, routing};
        use routing::{ChipInstance, Connection, HardwareChip};

        let ay = ChipTag {
            name: "AY8910",
            instances: 1,
            ymfm: false,
            ym2149_compatible: [true; 2],
            native_ay8910_compatible: [true; 2],
        };
        let dual_ay = ChipTag {
            instances: 2,
            ..ay.clone()
        };
        let scsp = ChipTag {
            name: "SCSP",
            instances: 1,
            ymfm: false,
            ym2149_compatible: [false; 2],
            native_ay8910_compatible: [false; 2],
        };
        let ym = ChipTag {
            name: "YM2151",
            instances: 1,
            ymfm: true,
            ym2149_compatible: [false; 2],
            native_ay8910_compatible: [false; 2],
        };
        let capability = ndsif::CapabilityEntry {
            write_id: 0xa0,
            instance: 1,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let first = Connection {
            chip: HardwareChip::Ay8910,
            source: ChipInstance::Primary,
            device_id: 1,
            target: ChipInstance::Secondary,
        };
        let mut statuses = HashMap::from([(1, DeviceStatus::Connected(vec![capability]))]);
        assert_eq!(
            unsupported_chips(
                &[ay.clone(), scsp.clone(), ym.clone()],
                &[],
                &statuses,
                false
            ),
            [] as [&str; 0]
        );
        assert_eq!(
            unsupported_chips(
                &[ay.clone(), scsp.clone()],
                std::slice::from_ref(&first),
                &statuses,
                false
            ),
            [] as [&str; 0]
        );
        assert!(
            unsupported_chips(
                std::slice::from_ref(&dual_ay),
                std::slice::from_ref(&first),
                &statuses,
                false
            )
            .is_empty()
        );

        let second = Connection {
            source: ChipInstance::Secondary,
            device_id: 2,
            target: ChipInstance::Primary,
            ..first.clone()
        };
        statuses.insert(
            2,
            DeviceStatus::Connected(vec![ndsif::CapabilityEntry {
                instance: 0,
                ..capability
            }]),
        );
        assert!(
            unsupported_chips(
                std::slice::from_ref(&dual_ay),
                &[first.clone(), second.clone()],
                &statuses,
                false
            )
            .is_empty()
        );
        statuses.insert(2, DeviceStatus::Disconnecting);
        assert_eq!(
            unsupported_chips(
                std::slice::from_ref(&dual_ay),
                &[first.clone(), second],
                &statuses,
                false
            ),
            ["AY8910x2"]
        );
        statuses.insert(1, DeviceStatus::Connected(vec![]));
        assert_eq!(
            unsupported_chips(std::slice::from_ref(&ay), &[first], &statuses, false),
            ["AY8910"]
        );
        assert_eq!(
            unsupported_chips(std::slice::from_ref(&scsp), &[], &statuses, false),
            [] as [&str; 0]
        );
        assert_eq!(
            unsupported_chips(&[ay.clone(), scsp, ym], &[], &statuses, true),
            [] as [&str; 0]
        );
        assert!(unsupported_chips(std::slice::from_ref(&dual_ay), &[], &statuses, true).is_empty());
        let valid_route = Connection {
            chip: HardwareChip::Ay8910,
            source: ChipInstance::Primary,
            device_id: 2,
            target: ChipInstance::Primary,
        };
        statuses.insert(
            2,
            DeviceStatus::Connected(vec![ndsif::CapabilityEntry {
                instance: 0,
                ..capability
            }]),
        );
        assert!(
            unsupported_chips(
                std::slice::from_ref(&dual_ay),
                std::slice::from_ref(&valid_route),
                &statuses,
                true
            )
            .is_empty()
        );
        let incompatible = ChipTag {
            ym2149_compatible: [true, false],
            native_ay8910_compatible: [true, false],
            ..dual_ay
        };
        assert_eq!(
            unsupported_chips(
                &[incompatible],
                std::slice::from_ref(&valid_route),
                &statuses,
                true
            ),
            ["AY8910x2"]
        );
        statuses.insert(2, DeviceStatus::Disconnecting);
        assert_eq!(
            unsupported_chips(&[ay], &[valid_route], &statuses, true),
            ["AY8910"]
        );
    }

    #[test]
    fn music_and_playlist_support_uses_loaded_vgm_compatibility() {
        use flate2::{Compression, write::GzEncoder};
        use soundlog::chip::Chip;
        use soundlog::vgm::command::Instance;
        use soundlog::vgm::header::Ay8910ChipType;
        use std::io::Write;

        let directory = tempfile::tempdir().unwrap();
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ay8910, Instance::Primary, 1_792_000);
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        let mut document = builder.finalize();
        for (chip_type, expected) in [
            (Ay8910ChipType::Ym2149, Vec::<String>::new()),
            (Ay8910ChipType::Ay8930, vec!["AY8910".to_owned()]),
        ] {
            document.header.ay_chip_type = chip_type;
            let bytes = Vec::<u8>::try_from(&document).unwrap();
            for extension in ["vgm", "vgz"] {
                let path = directory.path().join(format!("track.{extension}"));
                let data = if extension == "vgz" {
                    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                    encoder.write_all(&bytes).unwrap();
                    encoder.finish().unwrap()
                } else {
                    bytes.clone()
                };
                std::fs::write(&path, data).unwrap();
                let track = super::library::read_track_info(&path).unwrap();
                let statuses = HashMap::new();
                assert_eq!(
                    unsupported_chips(&track.chips, &[], &statuses, false),
                    ["AY8910"]
                );
                assert_eq!(
                    unsupported_chips(&track.chips, &[], &statuses, true),
                    expected
                );
            }
        }
    }

    #[test]
    fn preview_sources_remain_visible_only_until_playback_sources_arrive() {
        let current: &[super::GainSource] = &[];
        assert!(keep_preview_sources(true, true, Some(current), None));
        assert!(!keep_preview_sources(true, true, Some(current), Some(&[])));
        assert!(!keep_preview_sources(true, true, None, None));
        assert!(!keep_preview_sources(true, false, Some(current), None));
        assert!(!keep_preview_sources(false, true, Some(current), None));
    }

    #[test]
    fn music_list_rows_group_only_tracks_remaining_after_filtering() {
        let paths = [
            PathBuf::from("/music/game/a.vgm"),
            PathBuf::from("/music/game/b.vgm"),
            PathBuf::from("/music/other/c.vgm"),
        ];
        let rows =
            build_music_list_rows(paths.iter().map(PathBuf::as_path), &[1, 2], &HashSet::new());
        assert_eq!(
            rows,
            vec![
                MusicListRow::Album {
                    directory: PathBuf::from("/music/game"),
                    artwork_track: paths[1].clone(),
                    visible_track_count: 1,
                    total_track_count: 2,
                },
                MusicListRow::Track { filtered_index: 0 },
                MusicListRow::Album {
                    directory: PathBuf::from("/music/other"),
                    artwork_track: paths[2].clone(),
                    visible_track_count: 1,
                    total_track_count: 1,
                },
                MusicListRow::Track { filtered_index: 1 },
            ]
        );

        let collapsed_rows = build_music_list_rows(
            paths.iter().map(PathBuf::as_path),
            &[1, 2],
            &HashSet::from([PathBuf::from("/music/game")]),
        );
        assert_eq!(
            collapsed_rows,
            vec![
                MusicListRow::Album {
                    directory: PathBuf::from("/music/game"),
                    artwork_track: paths[1].clone(),
                    visible_track_count: 1,
                    total_track_count: 2,
                },
                MusicListRow::Album {
                    directory: PathBuf::from("/music/other"),
                    artwork_track: paths[2].clone(),
                    visible_track_count: 1,
                    total_track_count: 1,
                },
                MusicListRow::Track { filtered_index: 1 },
            ]
        );
        assert_eq!(visible_music_track_indices(&collapsed_rows), [1]);
    }

    #[test]
    fn music_format_labels_supported_formats() {
        for (file, expected) in [
            ("song.vgm", "VGM"),
            ("song.VGZ", "VGM"),
            ("song.mdx", "MDX"),
            ("song.MDX", "MDX"),
            ("song.xgm", "XGM"),
            ("song.XGZ", "XGM"),
        ] {
            assert_eq!(music_format(&PathBuf::from(file)), expected);
        }
    }

    #[test]
    fn track_details_follow_playback_then_last_selected_music_track() {
        let playlist = [PathBuf::from("first.vgm"), PathBuf::from("second.vgm")];
        let visible = [
            PathBuf::from("a.vgm"),
            PathBuf::from("b.vgm"),
            PathBuf::from("c.vgm"),
        ];
        let mut selected = HashSet::from([visible[0].clone(), visible[1].clone()]);
        let mut order = Vec::new();
        update_selection_order(
            &mut order,
            &selected,
            visible.iter().cloned(),
            Some(&visible[0]),
        );
        let target = |playing, order: &[PathBuf]| {
            details_target(playing, &playlist, order, &[], DetailsSelection::Music).cloned()
        };
        assert_eq!(target(None, &order), Some(visible[0].clone()));
        assert_eq!(target(Some(1), &order), Some(playlist[1].clone()));
        selected.remove(&visible[0]);
        update_selection_order(
            &mut order,
            &selected,
            visible.iter().cloned(),
            Some(&visible[0]),
        );
        assert_eq!(target(None, &order), Some(visible[1].clone()));
        selected.insert(visible[2].clone());
        update_selection_order(
            &mut order,
            &selected,
            visible.iter().cloned(),
            Some(&visible[2]),
        );
        assert_eq!(target(None, &order), Some(visible[2].clone()));
        selected.clear();
        update_selection_order(&mut order, &selected, visible.iter().cloned(), None);
        assert_eq!(target(None, &order), None);
        assert_eq!(target(Some(0), &order), Some(playlist[0].clone()));
    }

    #[test]
    fn track_details_follow_latest_selection_in_either_list() {
        let playlist = [
            PathBuf::from("first.vgm"),
            PathBuf::from("second.vgm"),
            PathBuf::from("first.vgm"),
        ];
        let music = [PathBuf::from("music.vgm")];
        let mut selected_queue = HashSet::new();
        let mut queue_order = Vec::new();
        let update_queue = |order: &mut Vec<usize>, selected: &HashSet<usize>, touched| {
            update_selection_order(order, selected, 0..playlist.len(), touched);
        };

        select_item(&mut selected_queue, 2, false);
        update_queue(&mut queue_order, &selected_queue, Some(&2));
        assert_eq!(
            details_target(
                None,
                &playlist,
                &music,
                &queue_order,
                DetailsSelection::Playlist
            ),
            Some(&playlist[2])
        );
        assert_eq!(
            details_target(
                None,
                &playlist,
                &music,
                &queue_order,
                DetailsSelection::Music
            ),
            Some(&music[0])
        );
        assert_eq!(
            details_target(None, &playlist, &[], &queue_order, DetailsSelection::Music),
            Some(&playlist[2])
        );
        assert_eq!(
            details_target(
                Some(1),
                &playlist,
                &music,
                &queue_order,
                DetailsSelection::Music
            ),
            Some(&playlist[1])
        );

        select_range(&mut selected_queue, 0..=2, false);
        update_queue(&mut queue_order, &selected_queue, Some(&0));
        assert_eq!(queue_order.last(), Some(&0));
        select_item(&mut selected_queue, 0, true);
        update_queue(&mut queue_order, &selected_queue, Some(&0));
        assert_eq!(queue_order.last(), Some(&1));
        assert_eq!(
            details_target(
                None,
                &playlist,
                &music,
                &queue_order,
                DetailsSelection::Playlist
            ),
            Some(&playlist[1])
        );
        selected_queue.clear();
        update_queue(&mut queue_order, &selected_queue, None);
        assert_eq!(
            details_target(
                None,
                &playlist,
                &music,
                &queue_order,
                DetailsSelection::Playlist
            ),
            Some(&music[0])
        );
        assert_eq!(
            details_target(
                None,
                &playlist,
                &[],
                &queue_order,
                DetailsSelection::Playlist
            ),
            None
        );
    }

    #[test]
    fn selection_status_follows_latest_list_and_requires_multiple_tracks() {
        assert_eq!(
            selection_status(DetailsSelection::Music, 3, 5).as_deref(),
            Some("Music: 3 selected")
        );
        assert_eq!(
            selection_status(DetailsSelection::Playlist, 3, 5).as_deref(),
            Some("Playlist: 5 selected")
        );
        assert_eq!(selection_status(DetailsSelection::Music, 1, 5), None);
        assert_eq!(selection_status(DetailsSelection::Playlist, 3, 0), None);
    }

    #[test]
    fn device_names_number_only_connected_models_in_box_order() {
        let device = |id, name: &str| crate::routing::Device {
            id,
            name: name.into(),
            port: format!("port{id}"),
            baud_rate: 115_200,
        };
        let mut devices = vec![
            device(1, "NanoDrive8"),
            device(2, "NanoDrive8 #2"),
            device(3, ""),
            device(4, "NanoDrive6"),
        ];
        let mut models = HashMap::from([(3, "NanoDrive8".to_string())]);
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[2].name, "NanoDrive8");
        assert!(!renumber_connected_devices(&mut devices, &models));
        models.insert(2, "NanoDrive8".into());
        models.insert(4, "NanoDrive6".into());
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[1].name, "NanoDrive8");
        assert_eq!(devices[2].name, "NanoDrive8 #2");
        assert_eq!(devices[3].name, "NanoDrive6");
        models.remove(&2);
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[2].name, "NanoDrive8");
        models.insert(1, "NanoDrive8".into());
        assert!(renumber_connected_devices(&mut devices, &models));
        assert_eq!(devices[0].name, "NanoDrive8");
        assert_eq!(devices[2].name, "NanoDrive8 #2");
    }

    #[test]
    fn only_nonterminal_disconnected_boxes_can_be_removed() {
        let device = |id| crate::routing::Device {
            id,
            name: String::new(),
            port: String::new(),
            baud_rate: 115_200,
        };
        let devices = vec![device(1), device(2), device(3)];
        let mut statuses = HashMap::from([(1, DeviceStatus::Connected(vec![]))]);
        assert!(!can_remove_device(1, &devices, &statuses));
        assert!(can_remove_device(2, &devices, &statuses));
        assert!(!can_remove_device(3, &devices, &statuses));
        assert!(!can_remove_device(4, &devices, &statuses));
        statuses.insert(2, DeviceStatus::Connecting);
        assert!(!can_remove_device(2, &devices, &statuses));
        assert!(!can_remove_device(1, &devices[..1], &HashMap::new()));
        statuses.remove(&1);
        assert!(can_remove_device(1, &devices, &statuses));
        let remaining = vec![device(3)];
        assert!(!can_remove_device(3, &remaining, &HashMap::new()));
    }

    #[test]
    fn capability_labels_deduplicate_pages_and_keep_unknown_targets() {
        let entry = ndsif::CapabilityEntry {
            write_id: 0x54,
            instance: 0,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Unknown,
            fixed_clock_hz: 0,
        };
        let entries = [
            entry,
            ndsif::CapabilityEntry { page: 1, ..entry },
            ndsif::CapabilityEntry {
                instance: 1,
                ..entry
            },
            ndsif::CapabilityEntry {
                write_id: 0xff,
                instance: 255,
                ..entry
            },
        ];
        assert_eq!(
            capability_labels(&entries),
            ["Unknown target 0xff #256", "YM2151 #1", "YM2151 #2"]
        );
    }

    #[test]
    fn chip_tag_colors_match_list_and_search() {
        assert_eq!(chip_colors(true), (ACCENT_COLOR, 0x102e2d));
        assert_eq!(chip_colors(false), (0x71418e, 0xffedff));
    }

    #[test]
    fn nanodrive_filter_uses_connected_advertised_chip_types() {
        use super::{has_connected_nanodrive, nanodrive_chips};

        let capability = ndsif::CapabilityEntry {
            write_id: 0xa0,
            instance: 1,
            page: 0,
            features: 0,
            clock_mode: ndsif::ClockMode::Variable,
            fixed_clock_hz: 0,
        };
        let mut statuses = HashMap::from([
            (1, DeviceStatus::Connected(vec![capability])),
            (
                2,
                DeviceStatus::Connected(vec![ndsif::CapabilityEntry {
                    write_id: 0x54,
                    instance: 0,
                    ..capability
                }]),
            ),
            (3, DeviceStatus::Connecting),
        ]);
        assert!(has_connected_nanodrive(&statuses));
        assert_eq!(
            nanodrive_chips(&statuses),
            HashSet::from(["AY8910", "YM2151"])
        );
        statuses.insert(1, DeviceStatus::Disconnecting);
        assert_eq!(nanodrive_chips(&statuses), HashSet::from(["YM2151"]));
        statuses.remove(&2);
        assert!(!has_connected_nanodrive(&statuses));
        assert!(nanodrive_chips(&statuses).is_empty());
        statuses.insert(1, DeviceStatus::Connected(vec![]));
        assert!(has_connected_nanodrive(&statuses));
        assert!(nanodrive_chips(&statuses).is_empty());
    }
}
