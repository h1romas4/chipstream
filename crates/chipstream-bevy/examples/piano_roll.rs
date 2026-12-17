//! Play the bundled YM2151 song with a 3D piano roll.
//!
//! `cargo run --release -p chipstream-bevy --example piano_roll`
//! Left-click the window to pause or resume playback.
//! Press any key to play a tap sound.

use std::{cell::RefCell, collections::VecDeque, error::Error, num::NonZeroUsize, rc::Rc};

use bevy::{
    diagnostic::{DiagnosticsStore, FrameTimeDiagnosticsPlugin},
    light::{CascadeShadowConfigBuilder, NotShadowCaster},
    post_process::bloom::{Bloom, BloomPrefilter},
    prelude::*,
    render::{
        ExtractSchedule, MainWorld, RenderApp,
        render_resource::{CachedPipelineState, PipelineCache},
        view::screenshot::{Screenshot, ScreenshotCaptured},
    },
};
use chipstream::sequencer::measure_vgm_duration_frames;
use chipstream_bevy::{
    Chip, ChipRegisterWrite, ChipSong, Chipstream, ChipstreamPlugin, EffectChannel,
    EffectOperation, NativeOutputConfig, PlaybackClock, PlaybackEvent, SongChannel, SongOperation,
    VgmSequencerOptions, frame_difference,
};
use soundlog::{
    chip::{Ym2151Spec, event::StateEvent},
    vgm::{VgmCallbackStream, VgmHeader, stream::StreamResult},
};

/// Analyze the bundled song, configure the scene, and start the Bevy app.
fn main() -> Result<(), Box<dyn Error>> {
    let notes = analyze_song()?;
    let mut app = App::new();
    // Install Bevy's asset and audio plugins before the chipstream plugin.
    app.insert_resource(ClearColor(Color::srgb(0.008, 0.016, 0.037)))
        .insert_resource(SongNotes(notes))
        .init_resource::<SongOrigin>()
        .init_resource::<RepeatPlayback>()
        .init_resource::<TapSound>()
        .init_resource::<RollClock>()
        .init_resource::<InitialRender>()
        .add_plugins(DefaultPlugins)
        .add_plugins(FrameTimeDiagnosticsPlugin::default())
        // A larger queue reduces underruns, at the cost of control latency.
        .insert_resource(NativeOutputConfig {
            buffer_blocks: NonZeroUsize::new(16).expect("16 is nonzero"),
        })
        .add_plugins(ChipstreamPlugin)
        .add_systems(Startup, (setup, setup_tap_sound))
        .add_systems(
            Update,
            (
                start_playback,
                toggle_playback,
                repeat_playback,
                play_tap_sound,
                animate,
                update_diagnostics,
            )
                .chain(),
        );
    // Wait for the render pipelines before starting the audio timeline.
    app.sub_app_mut(RenderApp)
        .add_systems(ExtractSchedule, observe_render);
    app.run();
    Ok(())
}

/// Bundled VGM analyzed and played by this example.
const SONG: &[u8] = include_bytes!("../assets/vgm/a-little-prelude.vgm");
/// VGM source timeline rate, independent of the output sample rate.
const SAMPLE_RATE: f32 = 44_100.0;
/// Duration of the visible look-ahead window in seconds.
const WINDOW: f32 = 8.0;
/// Distance traveled by a note per second of song time.
const SPEED: f32 = 1.8;
/// Width and spacing of a white piano key in world units.
const KEY_WIDTH: f32 = 0.48;
/// Silent gap between song iterations.
const REPEAT_GAP_SECONDS: u32 = 20;
/// Colors assigned to the eight YM2151 channels.
const COLORS: [[f32; 3]; 8] = [
    [0.22, 0.95, 0.85],
    [0.26, 0.61, 1.0],
    [0.68, 0.45, 1.0],
    [1.0, 0.48, 0.69],
    [1.0, 0.73, 0.35],
    [0.53, 0.93, 0.48],
    [0.40, 0.80, 1.0],
    [0.90, 0.57, 0.95],
];

/// A note interval in the VGM's source sample timeline.
#[derive(Clone, Copy, Debug)]
struct Note {
    /// MIDI note number from A0 through C8.
    pitch: u8,
    /// YM2151 channel used to select the note color and height.
    channel: u8,
    /// Start position in 44.1 kHz VGM samples.
    start: usize,
    /// End position in 44.1 kHz VGM samples.
    end: usize,
}

/// Notes extracted from the bundled VGM before the app starts.
#[derive(Resource)]
struct SongNotes(Vec<Note>);

/// Collects YM2151 state changes into note intervals for the piano roll.
#[derive(Default)]
struct Notes {
    /// Completed and currently active note intervals.
    notes: Vec<Note>,
    /// Index of the active note on each YM2151 channel.
    active: [Option<usize>; 8],
}

impl Notes {
    /// Start, update, or finish a note when a chip state changes.
    fn event(&mut self, sample: usize, event: StateEvent) {
        let (channel, frequency, retrigger) = match event {
            StateEvent::KeyOn { channel, tone } => (channel, tone.freq_hz, true),
            StateEvent::ToneChange { channel, tone } => (channel, tone.freq_hz, false),
            StateEvent::KeyOff { channel } => (channel, None, true),
        };
        let pitch = frequency.and_then(|frequency| {
            let pitch = 69.0 + 12.0 * (frequency / 440.0).log2();
            (frequency.is_finite() && frequency > 0.0 && (21.0..=108.0).contains(&pitch))
                .then(|| pitch.round() as u8)
        });
        let active = &mut self.active[usize::from(channel)];
        if !retrigger && active.map(|index| self.notes[index].pitch) == pitch {
            return;
        }
        if let Some(index) = active.take() {
            self.notes[index].end = sample;
        }
        if let Some(pitch) = pitch {
            *active = Some(self.notes.len());
            self.notes.push(Note {
                pitch,
                channel,
                start: sample,
                end: sample,
            });
        }
    }
}

/// Scan the VGM once and extract the notes displayed during playback.
fn analyze_song() -> Result<Vec<Note>, Box<dyn Error>> {
    // Track the chips declared in the VGM so writes produce state events.
    let header = VgmHeader::from_bytes(SONG)?;
    let mut stream = VgmCallbackStream::from_vgm(SONG)?;
    stream.track_chips(&header.chip_instances());
    let notes = Rc::new(RefCell::new(Notes::default()));
    let callback_notes = Rc::clone(&notes);
    // Collect YM2151 key and tone changes at their source sample positions.
    stream.on_write(move |_, _: Ym2151Spec, sample, events| {
        if let Some(events) = events {
            for event in events {
                callback_notes.borrow_mut().event(sample, event);
            }
        }
    });
    // Consume the stream without playing audio to finish the analysis.
    while let Some(result) = stream.next() {
        if result? == StreamResult::NeedsMoreData {
            return Err("VGM ended before analysis was complete".into());
        }
    }
    let end = stream.stream().current_sample();
    let mut notes = notes.borrow_mut();
    for index in notes.active.iter().flatten().copied().collect::<Vec<_>>() {
        notes.notes[index].end = end;
    }
    Ok(std::mem::take(&mut notes.notes))
}

/// Mixer frame at which the repeating song first started.
#[derive(Resource, Default)]
struct SongOrigin {
    /// Start frame once the worker reports playback has begun.
    frame: Option<u32>,
}

/// State used to coordinate repeat playback and asynchronous pause controls.
#[derive(Resource, Default)]
struct RepeatPlayback {
    /// Song duration plus the repeat gap, in output frames.
    period: Option<u32>,
    /// Song instance controlled by this example.
    channel: Option<SongChannel>,
    /// Whether a pause or resume command is awaiting a worker result.
    pending_control: bool,
    /// Last pause state acknowledged by the worker.
    worker_paused: bool,
    /// Whether a fatal playback error has occurred.
    failed: bool,
    /// Pause state requested by the user.
    paused: bool,
}

/// Independent YM2151 channel used for the keyboard tap sound.
#[derive(Resource, Default)]
struct TapSound {
    /// Effect channel returned when creation was queued.
    channel: Option<EffectChannel>,
}

/// Maps output frames to a song timeline that stops while playback is paused.
#[derive(Resource, Default, Clone)]
struct RollClock {
    /// Last observed output frame on the wrapping mixer timeline.
    physical: u32,
    /// Elapsed song frames, excluding paused intervals.
    logical: i64,
    /// Whether logical time is currently advancing.
    running: bool,
    /// Pause and resume changes waiting to reach the output frame.
    transitions: VecDeque<(u32, bool)>,
}

impl RollClock {
    /// Anchor the display clock to the song's reported start frame.
    fn new(frame: u32, origin: u32) -> Self {
        Self {
            physical: frame,
            logical: i64::from(frame_difference(frame, origin)),
            running: true,
            transitions: VecDeque::new(),
        }
    }

    /// Queue a worker-reported pause or resume at its mixer frame.
    fn set_running(&mut self, frame: u32, running: bool) {
        let last = self
            .transitions
            .back()
            .map_or(self.physical, |event| event.0);
        let frame = if frame_difference(frame, last) < 0 {
            last
        } else {
            frame
        };
        self.transitions.push_back((frame, running));
    }

    /// Advance logical time through all transitions reached by the output.
    fn advance(&mut self, frame: u32) {
        while let Some(&(transition, running)) = self.transitions.front() {
            if frame_difference(frame, transition) < 0 {
                break;
            }
            if self.running {
                self.logical += i64::from(transition.wrapping_sub(self.physical));
            }
            self.physical = transition;
            self.running = running;
            self.transitions.pop_front();
        }
        if self.running {
            self.logical += i64::from(frame.wrapping_sub(self.physical));
        }
        self.physical = frame;
    }
}

/// Calculate a repeat period that fits the wrapping frame timeline.
fn repeat_period(duration: u32, rate: u32) -> Option<u32> {
    rate.checked_mul(REPEAT_GAP_SECONDS)
        .and_then(|gap| duration.checked_add(gap))
        .filter(|&period| period <= i32::MAX as u32)
}

/// Tracks render readiness before the first audio playback is queued.
#[derive(Resource, Default)]
struct InitialRender {
    /// Consecutive frames with all render pipelines ready.
    ready_frames: u8,
    /// Whether a screenshot has been requested as a render completion signal.
    capture_requested: bool,
    /// Whether the initial screenshot has been captured.
    captured: bool,
    /// Whether the one-time song start has been attempted.
    song_queued: bool,
}

impl InitialRender {
    /// Count consecutive ready frames, resetting when pipelines are pending.
    fn observe(&mut self, ready: bool) {
        self.ready_frames = if ready {
            self.ready_frames.saturating_add(1)
        } else {
            0
        };
    }
}

/// Update render readiness from the render world's extraction schedule.
fn observe_render(mut main_world: ResMut<MainWorld>, pipelines: Res<PipelineCache>) {
    let ready = pipelines.pipelines().next().is_some()
        && pipelines.waiting_pipelines().count() == 0
        && pipelines
            .pipelines()
            .all(|pipeline| matches!(pipeline.state, CachedPipelineState::Ok(_)));
    main_world.resource_mut::<InitialRender>().observe(ready);
}

/// Links a visible note entity to its analyzed note interval.
#[derive(Component)]
struct RollNote(Note);

/// Identifies the camera animated around the piano roll.
#[derive(Component)]
struct RollCamera;

/// Normal and glowing materials indexed by YM2151 channel.
#[derive(Resource)]
struct NoteMaterials {
    /// Materials for notes that are not currently sounding.
    normal: Vec<Handle<StandardMaterial>>,
    /// Materials for notes that are currently sounding.
    active: Vec<Handle<StandardMaterial>>,
}

/// Identifies the on-screen frame and audio diagnostics.
#[derive(Component)]
struct DiagnosticsText;

/// Refresh smoothed frame metrics and decoder statistics four times per second.
fn update_diagnostics(
    diagnostics: Res<DiagnosticsStore>,
    clock: Res<PlaybackClock>,
    time: Res<Time<Real>>,
    mut last_update: Local<f64>,
    mut text: Single<&mut Text, With<DiagnosticsText>>,
) {
    if time.elapsed_secs_f64() - *last_update < 0.25 {
        return;
    }
    *last_update = time.elapsed_secs_f64();
    let fps = diagnostics
        .get(&FrameTimeDiagnosticsPlugin::FPS)
        .and_then(|value| value.smoothed())
        .map_or_else(|| "--".to_owned(), |value| format!("{value:.1}"));
    let frame_time = diagnostics
        .get(&FrameTimeDiagnosticsPlugin::FRAME_TIME)
        .and_then(|value| value.smoothed())
        .map_or_else(|| "--".to_owned(), |value| format!("{value:.1}"));
    let audio = clock.observation().map_or_else(
        || "Buffer  -- ms\nUnderrun  -- frames".to_owned(),
        |observation| {
            let buffer_ms =
                f64::from(observation.rendered_ahead) * 1000.0 / f64::from(clock.sample_rate());
            format!(
                "Buffer  {buffer_ms:.1} ms\nUnderrun  {} frames",
                observation.underrun_frames
            )
        },
    );
    **text = Text::new(format!("FPS  {fps}\nFrame  {frame_time} ms\n{audio}"));
}

/// Spawn the camera, lighting, keyboard, grid, notes, and diagnostics.
fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    notes: Res<SongNotes>,
) {
    let cube = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let white = materials.add(Color::srgb(0.34, 0.58, 0.66));
    let black = materials.add(Color::srgb(0.04, 0.12, 0.19));
    let floor = materials.add(StandardMaterial {
        base_color: Color::srgb(0.02, 0.04, 0.07),
        perceptual_roughness: 0.9,
        reflectance: 0.0,
        ..default()
    });
    let grid = materials.add(StandardMaterial {
        base_color: Color::srgb(0.04, 0.24, 0.33),
        unlit: true,
        ..default()
    });
    let mut note_materials = |intensity| {
        COLORS
            .iter()
            .map(|&[r, g, b]| {
                let color = Color::srgb(r, g, b);
                let glow = color.to_linear();
                materials.add(StandardMaterial {
                    base_color: color,
                    emissive: LinearRgba::new(
                        glow.red * intensity,
                        glow.green * intensity,
                        glow.blue * intensity,
                        1.0,
                    ),
                    perceptual_roughness: 0.55,
                    ..default()
                })
            })
            .collect::<Vec<_>>()
    };
    let normal = note_materials(0.15);
    let active = note_materials(8.0);

    commands.spawn((
        Camera3d::default(),
        Bloom {
            intensity: 0.18,
            prefilter: BloomPrefilter {
                threshold: 4.0,
                threshold_softness: 0.3,
            },
            ..Bloom::OLD_SCHOOL
        },
        Transform::from_xyz(10.0, 15.0, 16.0).looking_at(Vec3::new(0.0, 0.0, -5.0), Vec3::Y),
        RollCamera,
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 12_000.0,
            shadow_maps_enabled: true,
            ..default()
        },
        Transform::from_xyz(-10.0, 20.0, 8.0).looking_at(Vec3::ZERO, Vec3::Y),
        CascadeShadowConfigBuilder {
            num_cascades: 1,
            maximum_distance: 80.0,
            ..default()
        }
        .build(),
    ));
    commands.spawn((
        Mesh3d(cube.clone()),
        MeshMaterial3d(floor),
        Transform::from_xyz(0.0, -0.25, -WINDOW * SPEED / 2.0).with_scale(Vec3::new(
            26.0,
            0.3,
            WINDOW * SPEED + 2.0,
        )),
    ));

    for column in 0..=13 {
        commands.spawn((
            Mesh3d(cube.clone()),
            MeshMaterial3d(grid.clone()),
            Transform::from_xyz(
                (column as f32 - 6.5) * 4.0 * KEY_WIDTH,
                -0.08,
                -WINDOW * SPEED / 2.0,
            )
            .with_scale(Vec3::new(0.02, 0.01, WINDOW * SPEED)),
            NotShadowCaster,
        ));
    }
    for second in 0..=WINDOW as u32 {
        commands.spawn((
            Mesh3d(cube.clone()),
            MeshMaterial3d(grid.clone()),
            Transform::from_xyz(0.0, -0.08, -(second as f32) * SPEED).with_scale(Vec3::new(
                52.0 * KEY_WIDTH,
                0.01,
                0.02,
            )),
            NotShadowCaster,
        ));
    }

    for pitch in 21..=108 {
        let is_black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
        commands.spawn((
            Mesh3d(cube.clone()),
            MeshMaterial3d(if is_black {
                black.clone()
            } else {
                white.clone()
            }),
            Transform::from_xyz(
                pitch_x(pitch),
                if is_black { 0.30 } else { 0.12 },
                if is_black { 0.5 } else { 0.85 },
            )
            .with_scale(Vec3::new(
                KEY_WIDTH * if is_black { 0.58 } else { 0.96 },
                0.24,
                if is_black { 1.0 } else { 1.7 },
            )),
        ));
    }
    for &note in &notes.0 {
        commands.spawn((
            Mesh3d(cube.clone()),
            MeshMaterial3d(normal[usize::from(note.channel)].clone()),
            Transform::default(),
            Visibility::Hidden,
            RollNote(note),
        ));
    }
    commands.insert_resource(NoteMaterials { normal, active });
    commands.spawn((
        Text::new("FPS  --\nFrame  -- ms\nBuffer  -- ms\nUnderrun  -- frames"),
        TextFont {
            font_size: FontSize::Px(14.0),
            ..default()
        },
        TextColor(Color::srgba(0.7, 0.85, 0.9, 0.85)),
        TextLayout::justify(Justify::Right),
        Node {
            position_type: PositionType::Absolute,
            top: px(12),
            right: px(16),
            ..default()
        },
        DiagnosticsText,
    ));
}

/// Create a YM2151 effect channel independent of the song.
fn setup_tap_sound(mut audio: ResMut<Chipstream>, mut tap: ResMut<TapSound>) {
    // Queue creation; the channel identifies later results and register writes.
    match audio.create_effect(Chip::Ym2151, 3_072_000, 0.18) {
        Ok(channel) => tap.channel = Some(channel),
        Err(error) => warn!("could not create tap sound: {error}"),
    }
}

/// Start repeating the song once the initial scene has been rendered.
fn start_playback(
    mut commands: Commands,
    mut audio: ResMut<Chipstream>,
    mut initial: ResMut<InitialRender>,
    mut repeat: ResMut<RepeatPlayback>,
    clock: Res<PlaybackClock>,
    time: Res<Time<Real>>,
    mut warned: Local<bool>,
) {
    if initial.song_queued {
        return;
    }
    if !initial.captured {
        if initial.ready_frames >= 5 && !initial.capture_requested {
            initial.capture_requested = true;
            // Wait for a captured frame before starting sound and animation.
            commands.spawn(Screenshot::primary_window()).observe(
                |_: On<ScreenshotCaptured>, mut initial: ResMut<InitialRender>| {
                    initial.captured = true;
                },
            );
        }
        if time.elapsed_secs() >= 30.0 && !*warned {
            warn!("Still waiting for the initial piano roll to render before starting playback");
            *warned = true;
        }
        return;
    }
    initial.song_queued = true;
    // Measure the finite song at the output rate to align repeat previews.
    let period = match measure_vgm_duration_frames(
        SONG,
        clock.sample_rate(),
        VgmSequencerOptions::default(),
    ) {
        Ok(duration) => duration
            .finite_frames()
            .and_then(|frames| repeat_period(frames, clock.sample_rate())),
        Err(error) => {
            error!("could not measure song duration: {error}");
            return;
        }
    };
    let Some(period) = period else {
        error!("song duration or repeat interval is outside the supported timeline");
        return;
    };
    // Queue repeated playback with a silent gap; Started supplies its origin.
    match audio.play_repeating(
        &ChipSong::vgm(SONG),
        0.5,
        clock.sample_rate() * REPEAT_GAP_SECONDS,
    ) {
        Ok(channel) => {
            repeat.period = Some(period);
            repeat.channel = Some(channel);
        }
        Err(error) => error!("could not start song: {error}"),
    }
}

/// Toggle the desired pause state on a left click after playback starts.
fn toggle_playback(
    mouse: Res<ButtonInput<MouseButton>>,
    origin: Res<SongOrigin>,
    mut repeat: ResMut<RepeatPlayback>,
) {
    if !mouse.just_pressed(MouseButton::Left) || repeat.failed || origin.frame.is_none() {
        return;
    }
    repeat.paused = !repeat.paused;
}

/// Reconcile user controls with worker events and advance the display clock.
fn repeat_playback(
    audio: Res<Chipstream>,
    mut origin: ResMut<SongOrigin>,
    clock: Res<PlaybackClock>,
    mut roll_clock: ResMut<RollClock>,
    mut repeat: ResMut<RepeatPlayback>,
    mut events: MessageReader<PlaybackEvent>,
) {
    // Use worker-reported mixer frames rather than command submission time.
    for event in events.read() {
        match event {
            PlaybackEvent::Started { channel, frame }
                if repeat.channel == Some(*channel) && origin.frame.is_none() =>
            {
                *roll_clock = RollClock::new(clock.output_frames(), *frame);
                origin.frame = Some(*frame);
            }
            PlaybackEvent::Paused { channel, frame, .. }
                if repeat.channel == Some(*channel) && repeat.pending_control =>
            {
                repeat.pending_control = false;
                repeat.worker_paused = true;
                roll_clock.set_running(*frame, false);
            }
            PlaybackEvent::Resumed { channel, frame, .. }
                if repeat.channel == Some(*channel) && repeat.pending_control =>
            {
                repeat.pending_control = false;
                repeat.worker_paused = false;
                roll_clock.set_running(*frame, true);
            }
            PlaybackEvent::Error {
                channel,
                operation,
                message,
            } => {
                if channel.is_some()
                    && *channel == repeat.channel
                    && repeat.pending_control
                    && matches!(
                        operation,
                        Some(SongOperation::Pause | SongOperation::Resume)
                    )
                {
                    warn!("could not change playback state: {message}");
                    repeat.pending_control = false;
                    repeat.paused = repeat.worker_paused;
                    continue;
                }
                error!("playback failed: {message}");
                if channel.is_none() || *channel == repeat.channel {
                    repeat.failed = true;
                }
            }
            _ => {}
        }
    }
    if repeat.failed || origin.frame.is_none() {
        return;
    }
    // Advance against consumed output frames, applying pause and resume changes.
    roll_clock.advance(clock.output_frames());
    if !repeat.pending_control
        && repeat.paused != repeat.worker_paused
        && let Some(channel) = repeat.channel
    {
        // Only one pause or resume is in flight until the worker acknowledges it.
        let result = if repeat.paused {
            audio.pause(channel)
        } else {
            audio.resume(channel)
        };
        match result {
            Ok(()) => repeat.pending_control = true,
            Err(error) => warn!("could not change playback state: {error}"),
        }
    }
}

/// Trigger the independent effect on key presses and report worker errors.
fn play_tap_sound(
    keys: Res<ButtonInput<KeyCode>>,
    audio: Res<Chipstream>,
    clock: Res<PlaybackClock>,
    mut tap: ResMut<TapSound>,
    mut events: MessageReader<PlaybackEvent>,
) {
    // Effect creation and write errors arrive asynchronously from the worker.
    for event in events.read() {
        if let PlaybackEvent::EffectError {
            channel,
            operation,
            message,
        } = event
            && tap.channel == Some(*channel)
        {
            warn!("tap sound failed: {message}");
            if *operation == Some(EffectOperation::Create) || operation.is_none() {
                tap.channel = None;
            }
        }
    }
    // Replace pending writes so a new tap retriggers without a stale key-off.
    if keys.get_just_pressed().next().is_some()
        && let Some(channel) = tap.channel
        && let Err(error) = audio.replace_effect_writes(channel, tap_writes(clock.sample_rate()))
    {
        warn!("could not queue tap sound: {error}");
    }
}

/// Build timed YM2151 register writes for a short percussive note.
fn tap_writes(sample_rate: u32) -> Vec<(u32, ChipRegisterWrite)> {
    let mut writes = Vec::with_capacity(30);
    // Each typed write carries an output-frame offset relative to the command.
    let mut write = |offset, register, value| {
        writes.push((
            offset,
            ChipRegisterWrite::Ym2151(Ym2151Spec { register, value }),
        ));
    };
    write(0, 0x08, 0x00);
    write(0, 0x20, 0xc7);
    write(0, 0x28, 0x5a);
    write(0, 0x30, 0x00);
    for operator in [0x00, 0x08, 0x10, 0x18] {
        write(0, 0x40 + operator, 0x01);
        write(0, 0x60 + operator, 0x18);
        write(0, 0x80 + operator, 0x1f);
        write(0, 0xa0 + operator, 0x0c);
        write(0, 0xc0 + operator, 0x00);
        write(0, 0xe0 + operator, 0x2f);
    }
    write(0, 0x08, 0x78);
    write(sample_rate / 25, 0x08, 0x00);
    writes
}

/// Check whether a note should glow at the given song time in seconds.
fn note_is_active(note: &Note, now: f32, started: bool) -> bool {
    started && note.start as f32 / SAMPLE_RATE <= now && now < note.end as f32 / SAMPLE_RATE
}

/// Clip a note's time interval to the visible look-ahead window.
fn note_offsets(note: &Note, now: f32) -> Option<(f32, f32)> {
    let start = note.start as f32 / SAMPLE_RATE - now;
    let end = note.end as f32 / SAMPLE_RATE - now;
    (end > 0.0 && start < WINDOW && end > start).then_some((start.max(0.0), end.min(WINDOW)))
}

/// Return song times for the current iteration and the next repeat preview.
fn repeat_times(elapsed: i64, period: u32, rate: u32) -> (f32, f32) {
    let cycle = elapsed.max(0) % i64::from(period);
    (
        cycle as f32 / rate as f32,
        (cycle - i64::from(period)) as f32 / rate as f32,
    )
}

/// Find the visible part of a note in the current or next iteration.
fn visible_note(note: &Note, now: f32, next: Option<f32>) -> Option<((f32, f32), f32)> {
    note_offsets(note, now)
        .map(|offsets| (offsets, now))
        .or_else(|| next.and_then(|next| note_offsets(note, next).map(|offsets| (offsets, next))))
}

/// Map a MIDI pitch to its horizontal position on the piano keyboard.
fn pitch_x(pitch: u8) -> f32 {
    const BEFORE: [i32; 12] = [0, 1, 1, 2, 2, 3, 4, 4, 5, 5, 6, 6];
    let white_before = |pitch: u8| i32::from(pitch / 12) * 7 + BEFORE[usize::from(pitch % 12)];
    let black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
    (white_before(pitch) as f32 - white_before(21) as f32 - if black { 0.5 } else { 0.0 } - 25.5)
        * KEY_WIDTH
}

/// Animate note positions, active-note glow, and the camera.
fn animate(
    clock: Res<PlaybackClock>,
    roll_clock: Res<RollClock>,
    origin: Res<SongOrigin>,
    repeat: Res<RepeatPlayback>,
    materials: Res<NoteMaterials>,
    time: Res<Time<Real>>,
    mut camera_start: Local<Option<f64>>,
    mut notes: Query<
        (
            &RollNote,
            &mut Transform,
            &mut Visibility,
            &mut MeshMaterial3d<StandardMaterial>,
        ),
        Without<RollCamera>,
    >,
    mut camera: Query<&mut Transform, (With<RollCamera>, Without<RollNote>)>,
) {
    let origin_ready = origin.frame.is_some();
    let frames = roll_clock.logical;
    // Convert the output-rate timeline to seconds for source-rate VGM notes.
    let (now, next_now) = repeat.period.map_or((0.0, None), |period| {
        let (now, next) = repeat_times(frames, period, clock.sample_rate());
        (now, Some(next))
    });
    for (RollNote(note), mut transform, mut visibility, mut material) in &mut notes {
        let Some(((start, end), note_now)) = visible_note(note, now, next_now) else {
            *visibility = Visibility::Hidden;
            continue;
        };
        *visibility = Visibility::Visible;
        transform.translation = Vec3::new(
            pitch_x(note.pitch),
            0.5 + f32::from(note.channel) * 0.5,
            -(start + end) * SPEED / 2.0,
        );
        transform.scale = Vec3::new(KEY_WIDTH * 0.78, 0.34, (end - start) * SPEED);
        let is_active = note_is_active(note, note_now, origin_ready && frames >= 0);
        let desired = if is_active {
            &materials.active[usize::from(note.channel)]
        } else {
            &materials.normal[usize::from(note.channel)]
        };
        if material.0 != *desired {
            material.0 = desired.clone();
        }
    }
    if origin_ready && camera_start.is_none() {
        *camera_start = Some(time.elapsed_secs_f64());
    }
    for mut transform in &mut camera {
        let elapsed = camera_start.map_or(0.0, |start| (time.elapsed_secs_f64() - start) as f32);
        let angle = elapsed * 0.12;
        *transform = Transform::from_xyz(
            angle.sin() * 15.0,
            12.0 + (angle * 0.7).sin() * 3.0,
            14.0 + angle.cos() * 5.0,
        )
        .looking_at(Vec3::new(0.0, 0.0, -5.0), Vec3::Y);
    }
}

#[cfg(test)]
mod tests {
    //! Checks for playback coordination, note analysis, and tap synthesis.

    use super::*;
    use soundlog::chip::event::ToneInfo;

    /// The tap produces audio and releases after its scheduled key-off.
    #[test]
    fn tap_sound_generates_short_audible_pcm() {
        use chipstream::chip::{SoundChip, YmfmChip};

        let mut chip = YmfmChip::new(Chip::Ym2151, 3_072_000).unwrap();
        let writes = tap_writes(48_000);
        for (_, write) in writes.iter().filter(|(offset, _)| *offset == 0) {
            chip.apply_register_write(write.clone()).unwrap();
        }
        let mut attack = vec![0; 1_920 * 2];
        chip.generate(&mut attack).unwrap();
        assert!(attack.iter().any(|sample| *sample != 0));
        let (_, key_off) = writes.last().unwrap();
        assert_eq!(writes.last().unwrap().0, 1_920);
        chip.apply_register_write(key_off.clone()).unwrap();
        let mut release = vec![0; 9_600 * 2];
        chip.generate(&mut release).unwrap();
        assert!(
            release[release.len() - 960..]
                .iter()
                .all(|sample| *sample == 0)
        );
    }

    /// Keyboard taps remain available while the song is paused.
    #[test]
    fn key_presses_queue_taps_even_when_song_is_paused() {
        use bevy::asset::AssetPlugin;
        use bevy::audio::AudioPlugin;
        use std::time::{Duration, Instant};

        /// Counts worker acknowledgements and errors for effect writes.
        #[derive(Resource, Default)]
        struct TapEvents {
            writes: usize,
            errors: usize,
        }

        /// Record effect results delivered to the test app.
        fn count_events(mut events: MessageReader<PlaybackEvent>, mut counts: ResMut<TapEvents>) {
            for event in events.read() {
                match event {
                    PlaybackEvent::EffectWritesScheduled(_) => counts.writes += 1,
                    PlaybackEvent::EffectError { .. } => counts.errors += 1,
                    _ => {}
                }
            }
        }

        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        .add_plugins(ChipstreamPlugin)
        .init_resource::<ButtonInput<KeyCode>>()
        .init_resource::<TapSound>()
        .insert_resource(RepeatPlayback {
            paused: true,
            ..Default::default()
        })
        .init_resource::<TapEvents>()
        .add_systems(Startup, setup_tap_sound)
        .add_systems(Update, (play_tap_sound, count_events));
        app.finish();
        app.cleanup();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyA);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.world().resource::<TapEvents>().writes < 1 && Instant::now() < deadline {
            app.update();
            std::thread::yield_now();
        }
        assert_eq!(app.world().resource::<TapEvents>().writes, 1);
        app.update();
        assert_eq!(app.world().resource::<TapEvents>().writes, 1);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Space);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        while app.world().resource::<TapEvents>().writes < 2 && Instant::now() < deadline {
            app.update();
            std::thread::yield_now();
        }
        assert_eq!(app.world().resource::<TapEvents>().writes, 2);
        assert_eq!(app.world().resource::<TapEvents>().errors, 0);
    }

    /// Pipeline readiness must remain stable for consecutive frames.
    #[test]
    fn initial_render_requires_consecutive_ready_frames() {
        let mut initial = InitialRender::default();
        for _ in 0..4 {
            initial.observe(true);
        }
        assert!(initial.ready_frames < 5);
        initial.observe(false);
        assert_eq!(initial.ready_frames, 0);
        for _ in 0..5 {
            initial.observe(true);
        }
        assert_eq!(initial.ready_frames, 5);
    }

    /// Notes glow only within their sounding interval after playback starts.
    #[test]
    fn notes_glow_only_during_playback() {
        let note = Note {
            pitch: 60,
            channel: 0,
            start: 44_100,
            end: 88_200,
        };
        assert!(!note_is_active(&note, 1.0, false));
        assert!(!note_is_active(&note, 0.99, true));
        assert!(note_is_active(&note, 1.0, true));
        assert!(note_is_active(&note, 1.99, true));
        assert!(!note_is_active(&note, 2.0, true));
    }

    /// Pause and resume transitions remain ordered across frame counter wrap.
    #[test]
    fn roll_clock_follows_queued_pause_and_resume_across_wrap() {
        let origin = u32::MAX - 100;
        let mut clock = RollClock::new(origin, origin);
        clock.set_running(origin.wrapping_add(50), false);
        clock.set_running(origin.wrapping_add(150), true);
        clock.advance(origin.wrapping_add(25));
        assert_eq!(clock.logical, 25);
        clock.advance(origin.wrapping_add(100));
        assert_eq!(clock.logical, 50);
        clock.advance(origin.wrapping_add(200));
        assert_eq!(clock.logical, 100);
    }

    /// Pausing freezes logical time even during the gap between repeats.
    #[test]
    fn roll_clock_freezes_a_repeat_gap_until_resume() {
        let mut clock = RollClock::new(1_000, 1_000);
        clock.advance(1_300);
        clock.set_running(1_300, false);
        clock.advance(5_000);
        assert_eq!(clock.logical, 300);
        clock.set_running(5_000, true);
        clock.advance(5_700);
        assert_eq!(clock.logical, 1_000);
    }

    /// Clicks toggle playback only after the song has started.
    #[test]
    fn left_click_toggles_after_song_has_started() {
        let mut app = App::new();
        app.init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<SongOrigin>()
            .init_resource::<RepeatPlayback>()
            .add_systems(Update, toggle_playback);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        app.update();
        assert!(!app.world().resource::<RepeatPlayback>().paused);
        app.world_mut().resource_mut::<SongOrigin>().frame = Some(0);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .release(MouseButton::Left);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        app.update();
        assert!(app.world().resource::<RepeatPlayback>().paused);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .clear();
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .release(MouseButton::Left);
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        app.update();
        assert!(!app.world().resource::<RepeatPlayback>().paused);
    }

    /// The upcoming iteration is previewed at the end of the repeat gap.
    #[test]
    fn repeat_preview_connects_to_the_scheduled_timeline() {
        let note = Note {
            pitch: 60,
            channel: 0,
            start: 44_100,
            end: 88_200,
        };
        let rate = 48_000;
        let duration = 10 * rate;
        let period = repeat_period(duration, rate).unwrap();
        assert_eq!(period - duration, 20 * rate);
        assert_eq!(repeat_period(u32::MAX, rate), None);
        let (current_time, next_time) = repeat_times(i64::from(24 * rate), period, rate);
        assert_eq!(
            visible_note(&note, current_time, Some(next_time)),
            Some(((7.0, 8.0), -6.0))
        );
        assert_eq!(visible_note(&note, current_time, Some(-9.0)), None);
        let (position, _) = repeat_times(i64::from(period + rate), period, rate);
        assert_eq!(visible_note(&note, position, None), Some(((0.0, 1.0), 1.0)));
        assert!(note_is_active(&note, position, true));
    }

    /// Frequency changes within the same semitone do not split a note.
    #[test]
    fn pitch_changes_do_not_split_a_note_in_the_same_semitone() {
        let tone = |hz| ToneInfo::new(0, 0, Some(hz));
        let mut notes = Notes::default();
        notes.event(
            10,
            StateEvent::KeyOn {
                channel: 0,
                tone: tone(440.0),
            },
        );
        notes.event(
            20,
            StateEvent::ToneChange {
                channel: 0,
                tone: tone(442.0),
            },
        );
        notes.event(
            30,
            StateEvent::ToneChange {
                channel: 0,
                tone: tone(494.0),
            },
        );
        notes.event(40, StateEvent::KeyOff { channel: 0 });
        assert_eq!(notes.notes.len(), 2);
        assert_eq!((notes.notes[0].start, notes.notes[0].end), (10, 30));
        assert_eq!((notes.notes[1].start, notes.notes[1].end), (30, 40));
    }

    /// The bundled VGM yields nonempty, complete note intervals.
    #[test]
    fn bundled_song_produces_complete_notes() {
        let notes = analyze_song().expect("bundled song should parse");
        assert!(notes.len() > 100);
        assert!(notes.iter().all(|note| note.end >= note.start));
        assert!(notes.iter().any(|note| note.end > note.start));
    }
}
