//! Play the bundled YM2151 song with a 3D piano roll.
//!
//! `cargo run -p chipstream-bevy --example piano_roll`

use std::{
    cell::RefCell,
    error::Error,
    num::NonZeroUsize,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

use bevy::{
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
    ChipSong, Chipstream, ChipstreamPlugin, NativeOutputConfig, PlaybackClock, PlaybackEvent,
    SongChannel, VgmSequencerOptions,
};
use soundlog::{
    chip::{Ym2151Spec, event::StateEvent},
    vgm::{VgmCallbackStream, VgmHeader, stream::StreamResult},
};

const SONG: &[u8] = include_bytes!("../assets/vgm/a-little-prelude.vgm");
const SAMPLE_RATE: f32 = 44_100.0;
const WINDOW: f32 = 8.0;
const SPEED: f32 = 1.8;
const KEY_WIDTH: f32 = 0.48;
const REPEAT_GAP_SECONDS: u32 = 20;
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

#[derive(Clone, Copy, Debug)]
struct Note {
    pitch: u8,
    channel: u8,
    start: usize,
    end: usize,
}

#[derive(Default)]
struct Notes {
    notes: Vec<Note>,
    active: [Option<usize>; 8],
}

impl Notes {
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

fn analyze_song() -> Result<Vec<Note>, Box<dyn Error>> {
    let header = VgmHeader::from_bytes(SONG)?;
    let mut stream = VgmCallbackStream::from_vgm(SONG)?;
    stream.track_chips(&header.chip_instances());
    let notes = Rc::new(RefCell::new(Notes::default()));
    let callback_notes = Rc::clone(&notes);
    stream.on_write(move |_, _: Ym2151Spec, sample, events| {
        if let Some(events) = events {
            for event in events {
                callback_notes.borrow_mut().event(sample, event);
            }
        }
    });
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

#[derive(Resource, Clone, Default)]
struct SongOrigin {
    frame: Arc<AtomicU32>,
    ready: Arc<AtomicBool>,
}

#[derive(Resource, Default)]
struct RepeatPlayback {
    period: Option<u32>,
    current: Option<SongChannel>,
    next: Option<(SongChannel, u32)>,
    failed: bool,
}

fn repeat_period(duration: u32, rate: u32) -> Option<u32> {
    rate.checked_mul(REPEAT_GAP_SECONDS)
        .and_then(|gap| duration.checked_add(gap))
        .filter(|&period| period <= i32::MAX as u32)
}

#[derive(Resource, Default)]
struct InitialRender {
    ready_frames: u8,
    capture_requested: bool,
    captured: bool,
    song_queued: bool,
}

impl InitialRender {
    fn observe(&mut self, ready: bool) {
        self.ready_frames = if ready {
            self.ready_frames.saturating_add(1)
        } else {
            0
        };
    }
}

fn observe_render(mut main_world: ResMut<MainWorld>, pipelines: Res<PipelineCache>) {
    let ready = pipelines.pipelines().next().is_some()
        && pipelines.waiting_pipelines().count() == 0
        && pipelines
            .pipelines()
            .all(|pipeline| matches!(pipeline.state, CachedPipelineState::Ok(_)));
    main_world.resource_mut::<InitialRender>().observe(ready);
}

#[derive(Component)]
struct RollNote(Note);

#[derive(Component)]
struct RollCamera;

#[derive(Resource)]
struct NoteMaterials {
    normal: Vec<Handle<StandardMaterial>>,
    active: Vec<Handle<StandardMaterial>>,
}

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
}

fn start_playback(
    mut commands: Commands,
    mut audio: ResMut<Chipstream>,
    origin: Res<SongOrigin>,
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
    let origin = origin.clone();
    match audio.play_configured(&ChipSong::vgm(SONG), 0.5, move |sequencer| {
        origin
            .frame
            .store(sequencer.output_frame(), Ordering::Relaxed);
        origin.ready.store(true, Ordering::Release);
        Ok(())
    }) {
        Ok(channel) => {
            repeat.period = Some(period);
            repeat.current = Some(channel);
        }
        Err(error) => error!("could not start song: {error}"),
    }
}

fn repeat_playback(
    mut audio: ResMut<Chipstream>,
    origin: Res<SongOrigin>,
    clock: Res<PlaybackClock>,
    mut repeat: ResMut<RepeatPlayback>,
) {
    loop {
        match audio.try_event() {
            Ok(Some(PlaybackEvent::Error { channel, message })) => {
                error!("playback failed: {message}");
                if channel.is_none()
                    || channel == repeat.current
                    || repeat.next.is_some_and(|(next, _)| Some(next) == channel)
                {
                    repeat.failed = true;
                    repeat.next = None;
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) => {
                error!("audio worker unavailable: {error}");
                repeat.failed = true;
                repeat.next = None;
                break;
            }
        }
    }
    if repeat.failed || !origin.ready.load(Ordering::Acquire) {
        return;
    }
    let Some(period) = repeat.period else {
        return;
    };
    if let Some((channel, frame)) = repeat.next
        && clock.output_frames().wrapping_sub(frame) as i32 >= 0
    {
        origin.frame.store(frame, Ordering::Relaxed);
        repeat.current = Some(channel);
        repeat.next = None;
    }
    if repeat.next.is_none() {
        let frame = origin.frame.load(Ordering::Relaxed).wrapping_add(period);
        match audio.schedule_configured_with_factories(
            &ChipSong::vgm(SONG),
            0.5,
            frame,
            |_| {},
            |_| Ok(()),
        ) {
            Ok(channel) => repeat.next = Some((channel, frame)),
            Err(error) => {
                error!("could not schedule song repeat: {error}");
                repeat.failed = true;
            }
        }
    }
}

#[derive(Resource)]
struct SongNotes(Vec<Note>);

fn note_is_active(note: &Note, now: f32, started: bool) -> bool {
    started && note.start as f32 / SAMPLE_RATE <= now && now < note.end as f32 / SAMPLE_RATE
}

fn note_offsets(note: &Note, now: f32) -> Option<(f32, f32)> {
    let start = note.start as f32 / SAMPLE_RATE - now;
    let end = note.end as f32 / SAMPLE_RATE - now;
    (end > 0.0 && start < WINDOW && end > start).then_some((start.max(0.0), end.min(WINDOW)))
}

fn relative_seconds(frame: u32, origin: u32, rate: u32) -> f32 {
    frame.wrapping_sub(origin) as i32 as f32 / rate as f32
}

fn visible_note(note: &Note, now: f32, next: Option<f32>) -> Option<((f32, f32), f32)> {
    note_offsets(note, now)
        .map(|offsets| (offsets, now))
        .or_else(|| next.and_then(|next| note_offsets(note, next).map(|offsets| (offsets, next))))
}

fn pitch_x(pitch: u8) -> f32 {
    const BEFORE: [i32; 12] = [0, 1, 1, 2, 2, 3, 4, 4, 5, 5, 6, 6];
    let white_before = |pitch: u8| i32::from(pitch / 12) * 7 + BEFORE[usize::from(pitch % 12)];
    let black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
    (white_before(pitch) as f32 - white_before(21) as f32 - if black { 0.5 } else { 0.0 } - 25.5)
        * KEY_WIDTH
}

fn animate(
    clock: Res<PlaybackClock>,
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
    let origin_ready = origin.ready.load(Ordering::Acquire);
    let frames = if origin_ready {
        clock
            .output_frames()
            .wrapping_sub(origin.frame.load(Ordering::Relaxed)) as i32
    } else {
        0
    };
    let now = frames.max(0) as f32 / clock.sample_rate() as f32;
    let next_now = repeat
        .next
        .map(|(_, frame)| relative_seconds(clock.output_frames(), frame, clock.sample_rate()));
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

fn main() -> Result<(), Box<dyn Error>> {
    let notes = analyze_song()?;
    let mut app = App::new();
    app.insert_resource(ClearColor(Color::srgb(0.008, 0.016, 0.037)))
        .insert_resource(SongNotes(notes))
        .init_resource::<SongOrigin>()
        .init_resource::<RepeatPlayback>()
        .init_resource::<InitialRender>()
        .add_plugins(DefaultPlugins)
        // A larger queue reduces underruns, at the cost of control latency.
        .insert_resource(NativeOutputConfig {
            buffer_blocks: NonZeroUsize::new(16).expect("16 is nonzero"),
        })
        .add_plugins(ChipstreamPlugin)
        .add_systems(Startup, setup)
        .add_systems(Update, (start_playback, repeat_playback, animate).chain());
    app.sub_app_mut(RenderApp)
        .add_systems(ExtractSchedule, observe_render);
    app.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundlog::chip::event::ToneInfo;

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

    #[test]
    fn repeat_preview_connects_to_the_scheduled_timeline() {
        let note = Note {
            pitch: 60,
            channel: 0,
            start: 44_100,
            end: 88_200,
        };
        let rate = 48_000;
        let origin = u32::MAX - rate;
        let duration = 10 * rate;
        let period = repeat_period(duration, rate).unwrap();
        assert_eq!(period - duration, 20 * rate);
        assert_eq!(repeat_period(u32::MAX, rate), None);
        let next = origin.wrapping_add(period);
        let now = origin.wrapping_add(24 * rate);
        let current_time = relative_seconds(now, origin, rate);
        let next_time = relative_seconds(now, next, rate);
        assert_eq!(
            visible_note(&note, current_time, Some(next_time)),
            Some(((7.0, 8.0), -6.0))
        );
        assert_eq!(visible_note(&note, current_time, Some(-9.0)), None);
        let after_start = next.wrapping_add(rate);
        let position = relative_seconds(after_start, next, rate);
        assert_eq!(visible_note(&note, position, None), Some(((0.0, 1.0), 1.0)));
        assert!(note_is_active(&note, position, true));
    }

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

    #[test]
    fn bundled_song_produces_complete_notes() {
        let notes = analyze_song().expect("bundled song should parse");
        assert!(notes.len() > 100);
        assert!(notes.iter().all(|note| note.end >= note.start));
        assert!(notes.iter().any(|note| note.end > note.start));
    }
}
