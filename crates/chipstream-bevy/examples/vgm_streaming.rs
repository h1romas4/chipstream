//! Stream one VGM through the plugin.
//!
//! `cargo run --release -p chipstream-bevy --example vgm_streaming -- song.vgm [--render-only]`
//!
//! `--render-only` renders directly without an audio device.

use std::{error::Error, fs, num::NonZeroUsize};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream::sequencer::VgmSequencer;
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin, NativeOutputConfig, PlaybackEvent};

/// Load a VGM and either stream it through Bevy or render it without a device.
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected VGM path")?;
    let render_only_mode = match args.next().as_deref() {
        None => false,
        Some("--render-only") => true,
        Some(_) => return Err("expected --render-only or no second argument".into()),
    };
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    let data = fs::read(path)?;
    if render_only_mode {
        return render_only(&data);
    }
    // Install Bevy's asset and audio plugins before the chipstream plugin.
    App::new()
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        // A larger queue reduces underruns, at the cost of control latency.
        .insert_resource(NativeOutputConfig {
            buffer_blocks: NonZeroUsize::new(16).expect("16 is nonzero"),
        })
        .add_plugins(ChipstreamPlugin)
        .insert_resource(Song(ChipSong::vgm(data)))
        .add_systems(Startup, setup)
        .add_systems(Update, events)
        .run();
    Ok(())
}

/// Sample rate used by the device-free renderer.
const RATE: u32 = 48_000;
/// Maximum frames rendered per block in device-free mode.
const CHUNK: usize = 256;

/// VGM song to start when the app is ready.
#[derive(Resource)]
struct Song(ChipSong);

/// Queue one song instance on the audio worker.
fn setup(song: Res<Song>, mut audio: ResMut<Chipstream>) {
    // A successful call means the play command was queued, not completed.
    if let Err(error) = audio.play(&song.0, 1.0) {
        eprintln!("could not queue song: {error}");
    }
}

/// Print asynchronous playback results and errors.
fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        println!("{event:?}");
    }
}

/// Render the VGM directly and report its frame count and peak amplitude.
fn render_only(data: &[u8]) -> Result<(), Box<dyn Error>> {
    // The underlying sequencer works without Bevy or an audio device.
    let mut sequencer = VgmSequencer::from_vgm(data, RATE, CHUNK, Default::default())?;
    let mut frames = 0_usize;
    let mut peak = 0.0_f32;
    while let Some(block) = sequencer.render()? {
        frames += block.frames().len();
        for sample in block.frames().iter().flatten() {
            peak = peak.max(sample.abs());
        }
    }
    println!("Rendered {frames} stereo frames, peak {peak:.4}");
    Ok(())
}
