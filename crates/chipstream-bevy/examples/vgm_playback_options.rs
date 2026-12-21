//! Play a VGM with a loop count and fade duration.
//!
//! `cargo run --release -p chipstream-bevy --example vgm_playback_options -- song.vgm`
//! Use a VGM with a loop point to hear the configured loop and fade.

use std::{error::Error, fs, num::NonZeroUsize, time::Duration};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{
    ChipSong, Chipstream, ChipstreamPlugin, NativeOutputConfig, PlaybackEvent, PlaybackOptions,
    VgmSequencerOptions,
};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected VGM path")?;
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }

    let options = VgmSequencerOptions {
        playback: PlaybackOptions {
            loop_count: Some(2),
            fadeout: Some(Duration::from_secs(2)),
            ..Default::default()
        },
        ..Default::default()
    };
    let song = ChipSong::vgm_with_options(fs::read(path)?, options);

    App::new()
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        .insert_resource(NativeOutputConfig {
            buffer_blocks: NonZeroUsize::new(16).expect("16 is nonzero"),
        })
        .add_plugins(ChipstreamPlugin)
        .insert_resource(Song(song))
        .add_systems(Startup, start)
        .add_systems(Update, events)
        .run();
    Ok(())
}

#[derive(Resource)]
struct Song(ChipSong);

fn start(song: Res<Song>, mut audio: ResMut<Chipstream>) {
    match audio.play(&song.0, 0.25) {
        Ok(channel) => println!("queued song {channel:?}"),
        Err(error) => eprintln!("could not queue song: {error}"),
    }
}

fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        println!("{event:?}");
    }
}
