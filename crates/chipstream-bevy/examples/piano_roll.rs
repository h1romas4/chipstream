//! Play the bundled YM2151 song with a 3D piano roll.
//!
//! `cargo run -p chipstream-bevy --example piano_roll`
//! Left-click the window to pause or resume playback.

use std::{cell::RefCell, collections::VecDeque, error::Error, num::NonZeroUsize, rc::Rc};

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
    SongChannel, SongOperation, VgmSequencerOptions, frame_difference,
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

#[derive(Resource, Default)]
struct SongOrigin {
    frame: Option<u32>,
}

#[derive(Resource, Default)]
struct RepeatPlayback {
    period: Option<u32>,
    current: Option<SongChannel>,
    next: Option<(SongChannel, u32)>,
    active: Option<SongChannel>,
    cancelled: Vec<SongChannel>,
    pending_control: Option<SongChannel>,
    worker_paused: bool,
    failed: bool,
    paused: bool,
}

#[derive(Resource, Default, Clone)]
struct RollClock {
    physical: u32,
    logical: u32,
    running: bool,
    transitions: VecDeque<(u32, bool)>,
}

impl RollClock {
    fn new(frame: u32) -> Self {
        Self {
            physical: frame,
            logical: frame,
            running: true,
            transitions: VecDeque::new(),
        }
    }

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

    fn advance(&mut self, frame: u32) {
        while let Some(&(transition, running)) = self.transitions.front() {
            if frame_difference(frame, transition) < 0 {
                break;
            }
            if self.running {
                self.logical = self
                    .logical
                    .wrapping_add(transition.wrapping_sub(self.physical));
            }
            self.physical = transition;
            self.running = running;
            self.transitions.pop_front();
        }
        if self.running {
            self.logical = self.logical.wrapping_add(frame.wrapping_sub(self.physical));
        }
        self.physical = frame;
    }

    fn target_frame(&self, target: u32) -> Option<u32> {
        let mut physical = self.physical;
        let mut logical = self.logical;
        let mut running = self.running;
        for &(transition, next_running) in &self.transitions {
            let remaining = frame_difference(target, logical);
            let duration = transition.wrapping_sub(physical);
            if running && remaining >= 0 && (remaining as u32) <= duration {
                return Some(physical.wrapping_add(remaining as u32));
            }
            if running {
                logical = logical.wrapping_add(duration);
            }
            physical = transition;
            running = next_running;
        }
        let remaining = frame_difference(target, logical);
        (running && remaining >= 0).then(|| physical.wrapping_add(remaining as u32))
    }

    fn running_after_transitions(&self) -> bool {
        self.transitions
            .back()
            .map_or(self.running, |event| event.1)
    }

    fn logical_at(&self, frame: u32) -> u32 {
        let mut clock = self.clone();
        clock.advance(frame);
        clock.logical
    }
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
    match audio.play(&ChipSong::vgm(SONG), 0.5) {
        Ok(channel) => {
            repeat.period = Some(period);
            repeat.current = Some(channel);
        }
        Err(error) => error!("could not start song: {error}"),
    }
}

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

fn repeat_playback(
    mut audio: ResMut<Chipstream>,
    mut origin: ResMut<SongOrigin>,
    clock: Res<PlaybackClock>,
    mut roll_clock: ResMut<RollClock>,
    mut repeat: ResMut<RepeatPlayback>,
    mut events: MessageReader<PlaybackEvent>,
) {
    for event in events.read() {
        match event {
            PlaybackEvent::Started { channel, frame } if !repeat.cancelled.contains(channel) => {
                if repeat.current == Some(*channel) && origin.frame.is_none() {
                    *roll_clock = RollClock::new(clock.output_frames());
                    origin.frame = Some(*frame);
                }
                repeat.active = Some(*channel);
                repeat.worker_paused = false;
            }
            PlaybackEvent::Finished(channel) if repeat.active == Some(*channel) => {
                repeat.active = None;
                repeat.worker_paused = false;
            }
            PlaybackEvent::Paused { channel, frame, .. }
                if repeat.pending_control == Some(*channel) =>
            {
                repeat.pending_control = None;
                repeat.worker_paused = true;
                roll_clock.set_running(*frame, false);
            }
            PlaybackEvent::Resumed { channel, frame, .. }
                if repeat.pending_control == Some(*channel) =>
            {
                repeat.pending_control = None;
                repeat.worker_paused = false;
                roll_clock.set_running(*frame, true);
            }
            PlaybackEvent::Stopped(channel) if repeat.cancelled.contains(channel) => {
                repeat.cancelled.retain(|cancelled| cancelled != channel);
            }
            PlaybackEvent::Error {
                channel,
                operation,
                message,
            } => {
                if channel.is_some_and(|channel| repeat.cancelled.contains(&channel))
                    && matches!(
                        operation,
                        Some(SongOperation::Schedule | SongOperation::Stop)
                    )
                {
                    if *operation == Some(SongOperation::Stop) {
                        repeat
                            .cancelled
                            .retain(|cancelled| Some(*cancelled) != *channel);
                    }
                    continue;
                }
                if channel.is_some()
                    && *channel == repeat.pending_control
                    && matches!(
                        operation,
                        Some(SongOperation::Pause | SongOperation::Resume)
                    )
                {
                    warn!("could not change playback state: {message}");
                    repeat.pending_control = None;
                    if repeat.active == *channel {
                        repeat.active = None;
                    }
                    continue;
                }
                error!("playback failed: {message}");
                if channel.is_none()
                    || *channel == repeat.current
                    || repeat.next.is_some_and(|(next, _)| Some(next) == *channel)
                {
                    repeat.failed = true;
                    repeat.next = None;
                }
            }
            _ => {}
        }
    }
    if repeat.failed {
        return;
    }
    if origin.frame.is_none() {
        return;
    }
    let output_frame = clock.output_frames();
    roll_clock.advance(output_frame);

    if repeat.paused
        && let Some((channel, logical_frame)) = repeat.next
        && repeat.active != Some(channel)
        && roll_clock.target_frame(logical_frame).is_some_and(|frame| {
            frame_difference(frame, output_frame) > (clock.sample_rate() / 4) as i32
        })
    {
        match audio.stop(channel) {
            Ok(()) => {
                repeat.next = None;
                repeat.cancelled.push(channel);
            }
            Err(error) => warn!("could not cancel scheduled repeat: {error}"),
        }
    }

    if repeat.pending_control.is_none() {
        if let Some(channel) = repeat.active {
            if repeat.paused != repeat.worker_paused {
                let result = if repeat.paused {
                    audio.pause(channel)
                } else {
                    audio.resume(channel)
                };
                match result {
                    Ok(()) => repeat.pending_control = Some(channel),
                    Err(error) => warn!("could not change playback state: {error}"),
                }
            }
        } else if !(repeat.paused && repeat.next.is_some())
            && roll_clock.running_after_transitions() == repeat.paused
        {
            roll_clock.set_running(output_frame, !repeat.paused);
            roll_clock.advance(output_frame);
        }
    }
    let Some(mut origin_frame) = origin.frame else {
        return;
    };
    let Some(period) = repeat.period else {
        return;
    };
    if let Some((channel, frame)) = repeat.next
        && frame_difference(roll_clock.logical, frame) >= 0
    {
        origin.frame = Some(frame);
        origin_frame = frame;
        repeat.current = Some(channel);
        repeat.next = None;
    }
    if repeat.next.is_none()
        && !repeat.paused
        && !repeat.worker_paused
        && repeat.pending_control.is_none()
    {
        let mut logical_frame = origin_frame.wrapping_add(period);
        let earliest = output_frame.wrapping_add(clock.sample_rate() / 2);
        let frame = match roll_clock.target_frame(logical_frame) {
            Some(frame) if frame_difference(frame, earliest) >= 0 => frame,
            _ => {
                logical_frame = roll_clock.logical_at(earliest);
                earliest
            }
        };
        match audio.schedule(&ChipSong::vgm(SONG), 0.5, frame) {
            Ok(channel) => repeat.next = Some((channel, logical_frame)),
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
    frame_difference(frame, origin) as f32 / rate as f32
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
    let frames = origin
        .frame
        .map_or(0, |frame| frame_difference(roll_clock.logical, frame));
    let now = frames.max(0) as f32 / clock.sample_rate() as f32;
    let next_now = repeat
        .next
        .map(|(_, frame)| relative_seconds(roll_clock.logical, frame, clock.sample_rate()));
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
        .init_resource::<RollClock>()
        .init_resource::<InitialRender>()
        .add_plugins(DefaultPlugins)
        // A larger queue reduces underruns, at the cost of control latency.
        .insert_resource(NativeOutputConfig {
            buffer_blocks: NonZeroUsize::new(16).expect("16 is nonzero"),
        })
        .add_plugins(ChipstreamPlugin)
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (start_playback, toggle_playback, repeat_playback, animate).chain(),
        );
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
    fn roll_clock_follows_queued_pause_and_resume_across_wrap() {
        let origin = u32::MAX - 100;
        let mut clock = RollClock::new(origin);
        clock.set_running(origin.wrapping_add(50), false);
        clock.set_running(origin.wrapping_add(150), true);
        assert_eq!(
            clock.target_frame(origin.wrapping_add(200)),
            Some(origin.wrapping_add(300))
        );
        clock.advance(origin.wrapping_add(25));
        assert_eq!(clock.logical, origin.wrapping_add(25));
        clock.advance(origin.wrapping_add(100));
        assert_eq!(clock.logical, origin.wrapping_add(50));
        clock.advance(origin.wrapping_add(200));
        assert_eq!(clock.logical, origin.wrapping_add(100));
    }

    #[test]
    fn roll_clock_freezes_a_repeat_gap_until_resume() {
        let mut clock = RollClock::new(1_000);
        clock.advance(1_300);
        clock.set_running(1_300, false);
        clock.advance(5_000);
        assert_eq!(clock.logical, 1_300);
        assert_eq!(clock.target_frame(2_000), None);
        clock.set_running(5_000, true);
        assert_eq!(clock.target_frame(2_000), Some(5_700));
        assert_eq!(clock.logical_at(5_700), 2_000);
    }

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
