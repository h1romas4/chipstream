//! Controlled multi-song streaming PoC.
//!
//! `cargo run -p chipstream-bevy --example live_crossfade -- first.vgm second.vgm`
//!
//! A Bevy system starts the second song and crossfades after 100 ms, then
//! stops it after five seconds. The outgoing song stops when its fade completes
//! on the output timeline. Already rendered PCM cannot be changed: commands
//! take effect at the next unrendered block, after any queued audio. The
//! standard channels and decoder are not real-time safe. Game-clock and
//! decoder progress are logged, but automatic correction is not implemented;
//! decoder progress is not a device playback timestamp.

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

#[path = "support/clock.rs"]
mod clock;
#[path = "support/decoder.rs"]
mod decoder;
use clock::ClockObserver;
use decoder::{RATE, RenderResult, StreamMetrics, StreamingDecoder};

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
}

impl Playback {
    fn new() -> ResultAny<Self> {
        Ok(Self {
            mixer: TimelineMixer::new(SampleRate::from_hz(RATE))?,
            tracks: BTreeMap::new(),
        })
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
}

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
    ));
}

#[derive(Resource)]
struct SourceData(Mutex<Option<Receiver<RenderResult>>>);

#[derive(Resource)]
struct Telemetry {
    metrics: Arc<StreamMetrics>,
    observer: ClockObserver,
    last_report: Duration,
}

fn observe_clock(time: Res<Time>, mut telemetry: ResMut<Telemetry>) {
    let elapsed = time.elapsed();
    let snapshot = telemetry.metrics.snapshot();
    match telemetry.observer.observe(elapsed, snapshot) {
        Ok(Some(observation))
            if elapsed.saturating_sub(telemetry.last_report) >= Duration::from_secs(1) =>
        {
            println!(
                "game={} source={} drift={:+} frames, rendered-ahead={} frames, underrun={} frames",
                observation.game_frames,
                observation.source_frames,
                observation.drift_frames,
                observation.rendered_ahead,
                observation.underrun_frames
            );
            telemetry.last_report = elapsed;
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!("clock observation failed: {error}");
            telemetry.observer = ClockObserver::default();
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
}

fn main() -> ResultAny<()> {
    let mut args = std::env::args().skip(1);
    let first = args.next().ok_or("expected first VGM path")?;
    let second = args.next().ok_or("expected second VGM path")?;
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
        })
        .insert_resource(Demo {
            sender: control_tx,
            second,
            faded: false,
            stopped: false,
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
