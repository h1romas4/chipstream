//! Offline crossfade PoC.
//!
//! Run with `cargo run -p chipstream-bevy --example vgm_offline_crossfade -- first.vgm second.vgm`.
//! Add `--render-only` to check the rendered output without an audio device.
//!
//! Both sequencers are rendered before playback. This does not demonstrate
//! low-latency playback or synchronization with game time.

use std::sync::Arc;
use std::time::Duration;
use std::{error::Error, fs};

use bevy::audio::{AddAudioSource, AudioPlugin, ChannelCount, SampleRate, Source};
use bevy::prelude::*;
use bevy::reflect::TypePath;
use chipstream::audio::{StereoBlock, TimelineMixer};
use chipstream::chip::SampleRate as ChipSampleRate;
use chipstream::sequencer::VgmSequencer;

const RATE: u32 = 48_000;
const CHUNK: usize = 256;

#[derive(Asset, TypePath)]
struct MixedAudio(Arc<[f32]>);

#[derive(Resource)]
struct PreparedAudio(Arc<[f32]>);

struct MixedDecoder {
    samples: Arc<[f32]>,
    position: usize,
}

impl Iterator for MixedDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        let value = self.samples.get(self.position).copied()?;
        self.position += 1;
        Some(value)
    }
}

impl Source for MixedDecoder {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }

    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(RATE).unwrap()
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_secs_f32(
            self.samples.len() as f32 / (RATE as f32 * 2.0),
        ))
    }
}

impl Decodable for MixedAudio {
    type Decoder = MixedDecoder;

    fn decoder(&self) -> Self::Decoder {
        MixedDecoder {
            samples: Arc::clone(&self.0),
            position: 0,
        }
    }
}

fn render(data: &[u8]) -> Result<Vec<[f32; 2]>, Box<dyn Error>> {
    let mut sequencer = VgmSequencer::from_vgm(data, RATE, CHUNK, Default::default())?;
    let mut frames = Vec::new();
    while let Some(block) = sequencer.render()? {
        frames.extend_from_slice(block.frames());
    }
    Ok(frames)
}

fn crossfade(first: &[u8], second: &[u8]) -> Result<Vec<f32>, Box<dyn Error>> {
    let mut first = render(first)?;
    let mut second = render(second)?;
    let length = first.len().max(second.len());
    if length == 0 {
        return Err("both sources produced no audio".into());
    }
    first.resize(length, [0.0; 2]);
    second.resize(length, [0.0; 2]);

    let rate = ChipSampleRate::from_hz(RATE);
    let fade_start = u32::try_from(length / 4)?;
    let fade_duration = u32::try_from(length / 2)?;
    let mut mixer = TimelineMixer::new(rate)?;
    let outgoing = mixer.add_channel(0.25)?;
    let incoming = mixer.add_channel(0.0)?;
    mixer.schedule_gain(outgoing, fade_start, fade_duration, 0.0)?;
    mixer.schedule_gain(incoming, fade_start, fade_duration, 0.25)?;
    let mut samples = Vec::with_capacity(length * 2);
    for start in (0..length).step_by(CHUNK) {
        let end = (start + CHUNK).min(length);
        let a = StereoBlock::new(rate, first[start..end].to_vec())?;
        let b = StereoBlock::new(rate, second[start..end].to_vec())?;
        let output = mixer.render(end - start, &[(outgoing, &a), (incoming, &b)])?;
        samples.extend(output.frames().iter().flatten().copied());
    }
    Ok(samples)
}

fn setup(
    mut commands: Commands,
    mut assets: ResMut<Assets<MixedAudio>>,
    audio: Res<PreparedAudio>,
) {
    commands.spawn((
        AudioPlayer(assets.add(MixedAudio(Arc::clone(&audio.0)))),
        PlaybackSettings::DESPAWN,
    ));
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let first = args.next().ok_or("expected first VGM path")?;
    let second = args.next().ok_or("expected second VGM path")?;
    let render_only = match args.next().as_deref() {
        None => false,
        Some("--render-only") => true,
        Some(_) => return Err("expected --render-only or no third argument".into()),
    };
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    let samples = crossfade(&fs::read(first)?, &fs::read(second)?)?;
    if render_only {
        let peak = samples
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        println!(
            "Rendered {} stereo frames, peak {peak:.4}",
            samples.len() / 2
        );
        return Ok(());
    }
    App::new()
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        .add_audio_source::<MixedAudio>()
        .insert_resource(PreparedAudio(samples.into()))
        .add_systems(Startup, setup)
        .run();
    Ok(())
}
