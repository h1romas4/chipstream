//! Play a VGM using the plugin and a registered Bevy asset.
//!
//! `cargo run -p chipstream-bevy --example plugin -- song.vgm`
//! Press Ctrl-C to exit.

use std::{error::Error, fs};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin};

#[derive(Resource)]
struct SongBytes(Vec<u8>);

fn start(
    mut bytes: ResMut<SongBytes>,
    mut assets: ResMut<Assets<ChipSong>>,
    mut audio: ResMut<Chipstream>,
) {
    let handle = assets.add(ChipSong::vgm(std::mem::take(&mut bytes.0)));
    let song = assets.get(&handle).expect("song was just inserted");
    match audio.play(song, 0.25) {
        Ok(channel) => println!("queued song {channel:?}"),
        Err(error) => eprintln!("could not queue song: {error}"),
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

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args().nth(1).ok_or("expected VGM path")?;
    let data = fs::read(path)?;
    App::new()
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        .add_plugins(ChipstreamPlugin)
        .insert_resource(SongBytes(data))
        .add_systems(Startup, start)
        .add_systems(Update, events)
        .run();
    Ok(())
}
