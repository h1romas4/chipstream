//! Controlled multi-song streaming PoC.
//!
//! `cargo run -p chipstream-bevy --example live_crossfade -- first.vgm second.vgm [--sync]`
//!
//! A Bevy system starts the second song and crossfades after 100 ms, then
//! stops it after five seconds. It also triggers two independent YM2151 sound
//! effects. The outgoing song stops when its fade completes on the output
//! timeline. Already rendered PCM cannot be changed: commands
//! take effect at the next unrendered block, after any queued audio. The
//! standard channels and decoder are not real-time safe. Game-clock and
//! decoder progress are logged. `--sync` enables experimental speed
//! correction of decoder progress; it also changes pitch. Decoder progress is
//! not a device playback timestamp, so this cannot guarantee screen sync.
//! In a device-free 48 kHz stereo test, Rodio's `Player::connect_new` initially
//! treated stereo samples as mono for 512 output frames. Bevy uses that player
//! construction path; this PoC does not correct the startup issue.
//! The effects use a 3.072 MHz YM2151 clock to match the 48 kHz output rate;
//! arbitrary chip clocks and resampling are not implemented here.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use bevy::audio::{AddAudioSource, AudioPlugin};
use bevy::prelude::*;
use bevy::reflect::TypePath;
use chipstream::audio::{MixerChannelId, StereoBlock, TimelineMixer};
use chipstream::chip::SampleRate;
use chipstream::sequencer::VgmSequencer;
use soundlog::chip::Ym2151Spec;

#[path = "support/beep.rs"]
mod beep;
#[path = "support/clock.rs"]
mod clock;
#[path = "support/decoder.rs"]
mod decoder;
#[path = "support/effect.rs"]
mod effect;
use clock::{ClockObserver, DriftCorrection};
use decoder::{RATE, RenderResult, StreamMetrics, StreamingDecoder};
use effect::EffectVoice;

const CHUNK: usize = 256;
const QUEUE_BLOCKS: usize = 4;
const FADE_FRAMES: u32 = RATE / 10;

type ResultAny<T> = Result<T, Box<dyn Error>>;

struct Track {
    channel: MixerChannelId,
    sequencer: VgmSequencer<'static>,
    stop_after: Option<u32>,
}

struct Playback {
    mixer: TimelineMixer,
    tracks: BTreeMap<u8, Track>,
    effects: BTreeMap<u8, (MixerChannelId, EffectVoice)>,
}

impl Playback {
    fn new() -> ResultAny<Self> {
        let mut mixer = TimelineMixer::new(SampleRate::from_hz(RATE))?;
        let mut effects = BTreeMap::new();
        for id in 0..2 {
            effects.insert(id, (mixer.add_channel(0.25)?, EffectVoice::new()?));
        }
        Ok(Self {
            mixer,
            tracks: BTreeMap::new(),
            effects,
        })
    }

    fn write_effect(&mut self, id: u8, writes: Vec<(u32, Ym2151Spec)>) -> ResultAny<()> {
        let (_, voice) = self.effects.get_mut(&id).ok_or("unknown effect channel")?;
        voice.schedule(writes, false);
        Ok(())
    }

    fn start(&mut self, id: u8, data: Arc<[u8]>, gain: f32) -> ResultAny<()> {
        if self.tracks.contains_key(&id) {
            return Err(format!("track {id} already exists").into());
        }
        let sequencer =
            VgmSequencer::from_vgm(data.as_ref().to_vec(), RATE, CHUNK, Default::default())?;
        let channel = self.mixer.add_channel(gain)?;
        self.tracks.insert(
            id,
            Track {
                channel,
                sequencer,
                stop_after: None,
            },
        );
        Ok(())
    }

    fn gain(&mut self, id: u8, gain: f32, duration: u32) -> ResultAny<()> {
        if self.mixer.position_frames().checked_add(duration).is_none() {
            self.mixer.rebase();
        }
        let track = self.tracks.get(&id).ok_or("unknown track")?;
        self.mixer.cancel_pending_gains(track.channel)?;
        self.mixer
            .schedule_gain(track.channel, self.mixer.position_frames(), duration, gain)?;
        Ok(())
    }

    fn stop(&mut self, id: u8) -> ResultAny<()> {
        let track = self.tracks.remove(&id).ok_or("unknown track")?;
        self.mixer.remove_channel(track.channel)?;
        Ok(())
    }

    fn render(&mut self) -> ResultAny<StereoBlock> {
        if self.mixer.position_frames() > u32::MAX - CHUNK as u32 {
            self.mixer.rebase();
        }
        let mut blocks = Vec::new();
        let mut finished = Vec::new();
        for (&id, track) in &mut self.tracks {
            match track.sequencer.render()? {
                Some(block) if block.frames().len() == CHUNK => {
                    blocks.push((track.channel, block));
                }
                Some(block) => {
                    let mut frames = block.frames().to_vec();
                    frames.resize(CHUNK, [0.0; 2]);
                    blocks.push((
                        track.channel,
                        StereoBlock::new(SampleRate::from_hz(RATE), frames)?,
                    ));
                }
                None => finished.push(id),
            }
            if let Some(remaining) = &mut track.stop_after {
                *remaining = remaining.saturating_sub(CHUNK as u32);
                if *remaining == 0 && !finished.contains(&id) {
                    finished.push(id);
                }
            }
        }
        for (channel, voice) in self.effects.values_mut() {
            blocks.push((*channel, voice.render(CHUNK)?));
        }
        let inputs: Vec<_> = blocks.iter().map(|(id, block)| (*id, block)).collect();
        let output = self.mixer.render(CHUNK, &inputs)?;
        for id in finished {
            self.stop(id)?;
        }
        Ok(output)
    }
}

enum Control {
    Crossfade {
        outgoing: u8,
        incoming: u8,
        data: Arc<[u8]>,
        gain: f32,
        duration: u32,
    },
    Stop(u8),
    EffectWrites {
        id: u8,
        writes: Vec<(u32, Ym2151Spec)>,
    },
}

fn run_worker(
    first: Arc<[u8]>,
    controls: Receiver<Control>,
    output: SyncSender<RenderResult>,
    metrics: Arc<StreamMetrics>,
) -> ResultAny<()> {
    let mut playback = Playback::new()?;
    playback.start(0, first, 0.25)?;
    loop {
        for control in controls.try_iter() {
            match control {
                Control::Crossfade {
                    outgoing,
                    incoming,
                    data,
                    gain,
                    duration,
                } => {
                    if !playback.tracks.contains_key(&outgoing) {
                        return Err("outgoing track has ended or does not exist".into());
                    }
                    playback.start(incoming, data, 0.0)?;
                    playback.gain(outgoing, 0.0, duration)?;
                    playback.gain(incoming, gain, duration)?;
                    playback
                        .tracks
                        .get_mut(&outgoing)
                        .expect("outgoing track was checked")
                        .stop_after = Some(duration);
                }
                Control::Stop(id) => {
                    if playback.tracks.contains_key(&id) {
                        playback.stop(id)?;
                    } else {
                        eprintln!("track {id} has already ended");
                    }
                }
                Control::EffectWrites { id, writes } => playback.write_effect(id, writes)?,
            }
        }
        let block = playback.render()?;
        metrics.generated(u32::try_from(block.frames().len())?);
        if output.send(Ok(block)).is_err() {
            return Ok(());
        }
    }
}

#[derive(Asset, TypePath)]
struct LiveAudio {
    receiver: Mutex<Option<Receiver<RenderResult>>>,
    metrics: Arc<StreamMetrics>,
}

impl Decodable for LiveAudio {
    type Decoder = StreamingDecoder;

    fn decoder(&self) -> Self::Decoder {
        let receiver = self
            .receiver
            .lock()
            .expect("audio receiver mutex poisoned")
            .take()
            .expect("this PoC supports one decoder");
        StreamingDecoder::new(receiver, Some(Arc::clone(&self.metrics)))
    }
}

#[derive(Resource)]
struct Demo {
    sender: SyncSender<Control>,
    second: Arc<[u8]>,
    faded: bool,
    stopped: bool,
    effects_sent: [bool; 2],
}

#[derive(Component)]
struct LiveStream;

fn setup(
    mut commands: Commands,
    mut assets: ResMut<Assets<LiveAudio>>,
    source: ResMut<SourceData>,
    telemetry: Res<Telemetry>,
) {
    let receiver = source
        .0
        .lock()
        .expect("audio receiver mutex poisoned")
        .take()
        .expect("audio source already used");
    commands.spawn((
        AudioPlayer(assets.add(LiveAudio {
            receiver: Mutex::new(Some(receiver)),
            metrics: Arc::clone(&telemetry.metrics),
        })),
        PlaybackSettings::DESPAWN,
        LiveStream,
    ));
}

#[derive(Resource)]
struct SourceData(Mutex<Option<Receiver<RenderResult>>>);

#[derive(Resource)]
struct Telemetry {
    metrics: Arc<StreamMetrics>,
    observer: ClockObserver,
    last_report: Duration,
    sync: bool,
    correction: DriftCorrection,
    paused_by_sync: bool,
}

fn observe_clock(
    time: Res<Time<Virtual>>,
    sinks: Query<&AudioSink, With<LiveStream>>,
    mut telemetry: ResMut<Telemetry>,
) {
    let elapsed = time.elapsed();
    let snapshot = telemetry.metrics.snapshot();
    let sink = sinks.iter().next();
    if telemetry.sync
        && let Some(sink) = sink
    {
        if time.is_paused() {
            if !sink.is_paused() {
                sink.pause();
                telemetry.paused_by_sync = true;
            }
            telemetry.correction.reset();
            sink.set_speed(1.0);
        } else if telemetry.paused_by_sync {
            sink.play();
            telemetry.paused_by_sync = false;
        }
    }
    match telemetry.observer.observe(elapsed, snapshot) {
        Ok(Some(observation)) => {
            if telemetry.sync
                && !time.is_paused()
                && let Some(sink) = sink
            {
                let speed = telemetry
                    .correction
                    .step(observation.drift_frames, time.delta_secs());
                sink.set_speed(speed);
            }
            if elapsed.saturating_sub(telemetry.last_report) < Duration::from_secs(1) {
                return;
            }
            println!(
                "game={} source={} drift={:+} frames, rendered-ahead={} frames, underrun={} frames, speed={:.4}",
                observation.game_frames,
                observation.source_frames,
                observation.drift_frames,
                observation.rendered_ahead,
                observation.underrun_frames,
                sink.map_or(1.0, AudioSinkPlayback::speed)
            );
            telemetry.last_report = elapsed;
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!("clock observation failed: {error}");
            telemetry.observer = ClockObserver::default();
            telemetry.correction.reset();
            if telemetry.sync
                && let Some(sink) = sink
            {
                sink.set_speed(1.0);
            }
            telemetry.last_report = elapsed;
        }
    }
}

fn control_demo(time: Res<Time>, mut demo: ResMut<Demo>) {
    if !demo.faded && time.elapsed() >= Duration::from_millis(100) {
        let control = Control::Crossfade {
            outgoing: 0,
            incoming: 1,
            data: Arc::clone(&demo.second),
            gain: 0.25,
            duration: FADE_FRAMES,
        };
        match demo.sender.try_send(control) {
            Ok(()) => demo.faded = true,
            Err(error) => {
                eprintln!("could not send crossfade: {error}");
                demo.faded = true;
                demo.stopped = true;
            }
        }
    }
    if demo.faded && !demo.stopped && time.elapsed() >= Duration::from_secs(5) {
        if let Err(error) = demo.sender.try_send(Control::Stop(1)) {
            eprintln!("could not send stop: {error}");
        }
        demo.stopped = true;
    }
    for (index, at_ms, key_code) in [(0, 220, 0x4a), (1, 270, 0x51)] {
        if !demo.effects_sent[index] && time.elapsed() >= Duration::from_millis(at_ms) {
            let control = Control::EffectWrites {
                id: index as u8,
                writes: effect::beep(key_code),
            };
            if let Err(error) = demo.sender.try_send(control) {
                eprintln!("could not send sound effect: {error}");
            }
            demo.effects_sent[index] = true;
        }
    }
}

fn main() -> ResultAny<()> {
    let mut args = std::env::args().skip(1);
    let first = args.next().ok_or("expected first VGM path")?;
    let second = args.next().ok_or("expected second VGM path")?;
    let sync = match args.next().as_deref() {
        None => false,
        Some("--sync") => true,
        Some(_) => return Err("expected --sync or no third argument".into()),
    };
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    let first: Arc<[u8]> = fs::read(first)?.into();
    let second: Arc<[u8]> = fs::read(second)?.into();
    let (control_tx, control_rx) = mpsc::sync_channel(16);
    let (output_tx, output_rx) = mpsc::sync_channel(QUEUE_BLOCKS);
    let metrics = Arc::new(StreamMetrics::default());
    let worker_metrics = Arc::clone(&metrics);
    thread::Builder::new()
        .name("vgm-mixer".into())
        .spawn(move || {
            if let Err(error) = run_worker(first, control_rx, output_tx.clone(), worker_metrics) {
                let message = error.to_string();
                eprintln!("VGM mixer failed: {message}");
                let _ = output_tx.send(Err(message));
            }
        })?;

    App::new()
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        .add_audio_source::<LiveAudio>()
        .insert_resource(SourceData(Mutex::new(Some(output_rx))))
        .insert_resource(Telemetry {
            metrics,
            observer: ClockObserver::default(),
            last_report: Duration::ZERO,
            sync,
            correction: DriftCorrection::default(),
            paused_by_sync: false,
        })
        .insert_resource(Demo {
            sender: control_tx,
            second,
            faded: false,
            stopped: false,
            effects_sent: [false; 2],
        })
        .add_systems(Startup, setup)
        .add_systems(Update, (control_demo, observe_clock))
        .run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &[u8] = include_bytes!("../../chipstream/assets/vgm/ym2151_a4.vgm");
    const SECOND: &[u8] = include_bytes!("../../chipstream/assets/vgm/ym2612_a4.vgm");

    #[test]
    fn observation_tracks_decoder_underrun_against_game_time() {
        let metrics = Arc::new(StreamMetrics::default());
        let (sender, receiver) = mpsc::sync_channel(1);
        let block = StereoBlock::new(SampleRate::from_hz(RATE), vec![[0.5; 2]; CHUNK]).unwrap();
        metrics.generated(CHUNK as u32);
        sender.send(Ok(block)).unwrap();
        let mut decoder = StreamingDecoder::new(receiver, Some(Arc::clone(&metrics)));
        assert_eq!(decoder.next(), Some(0.5));
        assert_eq!(decoder.next(), Some(0.5));
        let mut clock = ClockObserver::default();
        assert!(
            clock
                .observe(Duration::ZERO, metrics.snapshot())
                .unwrap()
                .is_none()
        );
        for _ in 0..960 {
            assert!(decoder.next().is_some());
        }
        let observed = clock
            .observe(Duration::from_millis(10), metrics.snapshot())
            .unwrap()
            .unwrap();
        assert_eq!(observed.game_frames, 480);
        assert_eq!(observed.source_frames, 255);
        assert_eq!(observed.drift_frames, 225);
        assert_eq!(observed.underrun_frames, 225);
        assert_eq!(observed.rendered_ahead, 0);
    }

    #[test]
    fn rodio_speed_changes_decoder_consumption_without_device() {
        let metrics = Arc::new(StreamMetrics::default());
        let (sender, receiver) = mpsc::sync_channel(1);
        let block = StereoBlock::new(
            SampleRate::from_hz(RATE),
            vec![[0.25, -0.25]; (RATE * 4) as usize],
        )
        .unwrap();
        metrics.generated(RATE * 4);
        sender.send(Ok(block)).unwrap();
        let decoder = StreamingDecoder::new(receiver, Some(Arc::clone(&metrics)));
        let (mixer, mut output) = rodio::mixer::mixer(
            bevy::audio::ChannelCount::new(2).unwrap(),
            bevy::audio::SampleRate::new(RATE).unwrap(),
        );
        let player = rodio::Player::connect_new(&mixer);
        player.append(decoder);
        for _ in 0..RATE * 2 {
            assert!(output.next().is_some());
        }
        let normal = metrics.snapshot().consumed;
        player.set_speed(1.01);
        for _ in 0..RATE * 4 {
            assert!(output.next().is_some());
        }
        let fast = metrics.snapshot().consumed.wrapping_sub(normal);
        assert!(
            (96_600..=97_300).contains(&fast),
            "expected about 96,960 source frames, got {fast}"
        );
    }

    #[test]
    fn correction_reduces_lead_and_lag_through_rodio_mixer() {
        for initial_drift in [-4_800_i32, 4_800] {
            let metrics = Arc::new(StreamMetrics::default());
            let (sender, receiver) = mpsc::sync_channel(1);
            let frames = RATE * 42;
            let block = StereoBlock::new(
                SampleRate::from_hz(RATE),
                vec![[0.25, -0.25]; frames as usize],
            )
            .unwrap();
            metrics.generated(frames);
            sender.send(Ok(block)).unwrap();
            let decoder = StreamingDecoder::new(receiver, Some(Arc::clone(&metrics)));
            let (mixer, mut output) = rodio::mixer::mixer(
                bevy::audio::ChannelCount::new(2).unwrap(),
                bevy::audio::SampleRate::new(RATE).unwrap(),
            );
            let player = rodio::Player::connect_new(&mixer);
            player.append(decoder);
            let mut correction = DriftCorrection::default();
            let mut drift = initial_drift;
            for tick in 1..=2_000 {
                player.set_speed(correction.step(drift, 0.02));
                for _ in 0..1_920 {
                    assert!(output.next().is_some());
                }
                let expected = tick * 960;
                drift = initial_drift + expected - metrics.snapshot().consumed as i32;
            }
            assert!(drift.abs() < 500, "remaining Rodio drift: {drift}");
            assert_eq!(metrics.snapshot().underruns, 0);
        }
    }

    #[test]
    fn speed_correction_keeps_sine_continuous_across_spans() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let frames: Vec<_> = (0..RATE * 2)
            .map(|index| {
                let sample = (std::f32::consts::TAU * 440.0 * index as f32 / RATE as f32).sin();
                [sample, sample]
            })
            .collect();
        sender
            .send(Ok(
                StereoBlock::new(SampleRate::from_hz(RATE), frames).unwrap()
            ))
            .unwrap();
        let decoder = StreamingDecoder::new(receiver, None);
        let (mixer, mut output) = rodio::mixer::mixer(
            bevy::audio::ChannelCount::new(2).unwrap(),
            bevy::audio::SampleRate::new(RATE).unwrap(),
        );
        let player = rodio::Player::connect_new(&mixer);
        player.set_speed(1.01);
        player.append(decoder);
        let mut previous = output.next().unwrap();
        output.next().unwrap();
        let mut largest_jump = 0.0_f32;
        for _ in 1..RATE {
            let left = output.next().unwrap();
            output.next().unwrap();
            largest_jump = largest_jump.max((left - previous).abs());
            previous = left;
        }
        assert!(largest_jump < 0.13, "largest sample jump: {largest_jump}");
    }

    #[test]
    fn sync_mode_pauses_and_resumes_only_its_own_sink_pause() {
        let (mixer, _output) = rodio::mixer::mixer(
            bevy::audio::ChannelCount::new(2).unwrap(),
            bevy::audio::SampleRate::new(RATE).unwrap(),
        );
        let mut app = App::new();
        app.insert_resource(Time::<Virtual>::default());
        app.insert_resource(Telemetry {
            metrics: Arc::new(StreamMetrics::default()),
            observer: ClockObserver::default(),
            last_report: Duration::ZERO,
            sync: true,
            correction: DriftCorrection::default(),
            paused_by_sync: false,
        });
        let entity = app
            .world_mut()
            .spawn((
                LiveStream,
                AudioSink::new(rodio::Player::connect_new(&mixer)),
            ))
            .id();
        app.add_systems(Update, observe_clock);
        app.world_mut().resource_mut::<Time<Virtual>>().pause();
        app.update();
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        app.world_mut().resource_mut::<Time<Virtual>>().unpause();
        app.update();
        assert!(!app.world().get::<AudioSink>(entity).unwrap().is_paused());

        app.world().get::<AudioSink>(entity).unwrap().pause();
        app.world_mut().resource_mut::<Time<Virtual>>().pause();
        app.update();
        app.world_mut().resource_mut::<Time<Virtual>>().unpause();
        app.update();
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
    }

    #[test]
    fn controls_crossfade_and_stop_independent_tracks() {
        let mut playback = Playback::new().unwrap();
        playback.start(0, Arc::from(FIRST), 0.25).unwrap();
        let mut first = VgmSequencer::from_vgm(FIRST, RATE, CHUNK, Default::default()).unwrap();
        let first_block = first.render().unwrap().unwrap();
        let mixed = playback.render().unwrap();
        for (actual, expected) in mixed.frames().iter().zip(first_block.frames()) {
            assert!((actual[0] - expected[0] * 0.25).abs() < 1e-6);
            assert!((actual[1] - expected[1] * 0.25).abs() < 1e-6);
        }

        playback.start(1, Arc::from(SECOND), 0.0).unwrap();
        playback.gain(0, 0.0, CHUNK as u32).unwrap();
        playback.gain(1, 0.25, CHUNK as u32).unwrap();
        let mixed = playback.render().unwrap();
        let a = first.render().unwrap().unwrap();
        let mut second = VgmSequencer::from_vgm(SECOND, RATE, CHUNK, Default::default()).unwrap();
        let b = second.render().unwrap().unwrap();
        for (i, ((actual, a), b)) in mixed
            .frames()
            .iter()
            .zip(a.frames())
            .zip(b.frames())
            .enumerate()
        {
            let t = i as f32 / CHUNK as f32;
            for side in 0..2 {
                let expected = 0.25 * (a[side] * (1.0 - t) + b[side] * t);
                assert!((actual[side] - expected).abs() < 1e-6);
            }
        }
        playback.stop(0).unwrap();
        let mixed = playback.render().unwrap();
        let b = second.render().unwrap().unwrap();
        for (actual, expected) in mixed.frames().iter().zip(b.frames()) {
            assert!((actual[0] - expected[0] * 0.25).abs() < 1e-6);
            assert!((actual[1] - expected[1] * 0.25).abs() < 1e-6);
        }
        playback.stop(1).unwrap();
        assert!(
            playback
                .render()
                .unwrap()
                .frames()
                .iter()
                .all(|f| *f == [0.0; 2])
        );
    }

    #[test]
    fn music_and_two_independent_effects_mix_on_the_same_timeline() {
        let mut all = Playback::new().unwrap();
        let mut music = Playback::new().unwrap();
        let mut first = Playback::new().unwrap();
        let mut second = Playback::new().unwrap();
        all.start(0, Arc::from(FIRST), 0.25).unwrap();
        music.start(0, Arc::from(FIRST), 0.25).unwrap();
        all.write_effect(0, effect::beep(0x4a)).unwrap();
        first.write_effect(0, effect::beep(0x4a)).unwrap();
        let delayed: Vec<_> = effect::beep(0x51)
            .into_iter()
            .map(|(offset, write)| (offset + 64, write))
            .collect();
        all.write_effect(1, delayed.clone()).unwrap();
        second.write_effect(1, delayed).unwrap();
        let mut first_peak = 0.0_f32;
        let mut second_peak = 0.0_f32;
        for block_index in 0..12 {
            let mixed = all.render().unwrap();
            let music_block = music.render().unwrap();
            let first_block = first.render().unwrap();
            let second_block = second.render().unwrap();
            if block_index == 0 {
                assert!(second_block.frames()[..64].iter().all(|f| *f == [0.0; 2]));
            }
            for (((mixed, music), a), b) in mixed
                .frames()
                .iter()
                .zip(music_block.frames())
                .zip(first_block.frames())
                .zip(second_block.frames())
            {
                for side in 0..2 {
                    first_peak = first_peak.max(a[side].abs());
                    second_peak = second_peak.max(b[side].abs());
                    assert!((mixed[side] - music[side] - a[side] - b[side]).abs() < 1e-6);
                }
            }
        }
        assert!(first_peak > 0.001);
        assert!(second_peak > 0.001);
        assert!(all.write_effect(2, Vec::new()).is_err());
    }

    #[test]
    fn effect_command_changes_worker_output_while_music_plays() {
        let (control_tx, control_rx) = mpsc::sync_channel(4);
        let (output_tx, output_rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            run_worker(
                Arc::from(FIRST),
                control_rx,
                output_tx,
                Arc::new(StreamMetrics::default()),
            )
            .unwrap()
        });
        let mut baseline = Playback::new().unwrap();
        baseline.start(0, Arc::from(FIRST), 0.25).unwrap();
        let first = output_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(first, baseline.render().unwrap());
        control_tx
            .send(Control::EffectWrites {
                id: 0,
                writes: effect::beep(0x4a),
            })
            .unwrap();
        let mut difference = 0.0_f32;
        for _ in 0..16 {
            let actual = output_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let expected = baseline.render().unwrap();
            for (a, b) in actual.frames().iter().zip(expected.frames()) {
                for side in 0..2 {
                    difference = difference.max((a[side] - b[side]).abs());
                }
            }
        }
        assert!(
            difference > 0.001,
            "effect was not mixed into worker output"
        );
        drop(output_rx);
        worker.join().unwrap();
    }

    #[test]
    fn worker_handles_control_while_audio_is_queued_and_stops_on_disconnect() {
        let (control_tx, control_rx) = mpsc::sync_channel(4);
        let (output_tx, output_rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            run_worker(
                Arc::from(FIRST),
                control_rx,
                output_tx,
                Arc::new(StreamMetrics::default()),
            )
            .unwrap()
        });
        let first = output_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(first.frames().len(), CHUNK);
        control_tx
            .send(Control::Crossfade {
                outgoing: 0,
                incoming: 1,
                data: Arc::from(SECOND),
                gain: 0.25,
                duration: CHUNK as u32,
            })
            .unwrap();
        let mut second = VgmSequencer::from_vgm(SECOND, RATE, CHUNK, Default::default()).unwrap();
        let expected: Vec<_> = (0..8).map(|_| second.render().unwrap().unwrap()).collect();
        let mut heard_second_alone = false;
        for _ in 0..8 {
            let actual = output_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            heard_second_alone |= expected.iter().any(|block| {
                block.frames().iter().any(|frame| *frame != [0.0; 2])
                    && actual.frames().iter().zip(block.frames()).all(|(a, b)| {
                        (a[0] - b[0] * 0.25).abs() < 1e-6 && (a[1] - b[1] * 0.25).abs() < 1e-6
                    })
            });
        }
        assert!(heard_second_alone);
        control_tx.send(Control::Stop(1)).unwrap();
        drop(output_rx);
        worker.join().unwrap();
    }
}
