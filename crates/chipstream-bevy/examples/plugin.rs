//! Play a VGM and two independent effects using the plugin.
//!
//! `cargo run -p chipstream-bevy --example plugin -- song.vgm`
//! Press Ctrl-C to exit.

use std::{error::Error, fs};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin};

#[path = "support/beep.rs"]
mod beep;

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
    for (key, delay) in [(0x4a, 0), (0x51, 2_400)] {
        match audio.create_ym2151(0.25) {
            Ok(channel) => {
                let writes = beep::beep(key)
                    .into_iter()
                    .map(|(offset, write)| (offset + delay, write))
                    .collect();
                if let Err(error) = audio.write_ym2151(channel, writes) {
                    eprintln!("could not queue effect writes: {error}");
                }
            }
            Err(error) => eprintln!("could not queue effect chip: {error}"),
        }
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
