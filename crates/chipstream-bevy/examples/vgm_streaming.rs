//! Stream one VGM through the plugin.
//!
//! `cargo run -p chipstream-bevy --example vgm_streaming -- song.vgm [--render-only]`
//!
//! `--render-only` renders directly without an audio device.

use std::{error::Error, fs, num::NonZeroUsize};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream::sequencer::VgmSequencer;
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin, NativeOutputConfig};

const RATE: u32 = 48_000;
const CHUNK: usize = 256;

#[derive(Resource)]
struct Song(ChipSong);

fn setup(song: Res<Song>, mut audio: ResMut<Chipstream>) {
    if let Err(error) = audio.play(&song.0, 1.0) {
        eprintln!("could not queue song: {error}");
    }
}

fn events(audio: Res<Chipstream>) {
    loop {
        match audio.try_event() {
            Ok(Some(event)) => println!("{event:?}"),
            Ok(None) => break,
            Err(error) => {
                eprintln!("audio worker unavailable: {error}");
                break;
            }
        }
    }
}

fn render_only(data: &[u8]) -> Result<(), Box<dyn Error>> {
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
