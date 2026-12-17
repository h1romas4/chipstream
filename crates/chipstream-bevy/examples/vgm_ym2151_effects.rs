//! Play a VGM and two independent effects using the plugin.
//!
//! `cargo run --release -p chipstream-bevy --example vgm_ym2151_effects -- song.vgm`
//! Press Ctrl-C to exit.

use std::{error::Error, fs, num::NonZeroUsize};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{
    Chip, ChipRegisterWrite, ChipSong, Chipstream, ChipstreamPlugin, NativeOutputConfig,
    PlaybackEvent, Ym2151Spec,
};

/// Play a song alongside two independent YM2151 effects.
fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args().nth(1).ok_or("expected VGM path")?;
    let data = fs::read(path)?;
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
        .insert_resource(SongBytes(data))
        .add_systems(Startup, start)
        .add_systems(Update, events)
        .run();
    Ok(())
}

/// VGM bytes waiting to be inserted into Bevy's asset collection.
#[derive(Resource)]
struct SongBytes(Vec<u8>);

/// Queue the song and two independently timed effect chips.
fn start(
    mut bytes: ResMut<SongBytes>,
    mut assets: ResMut<Assets<ChipSong>>,
    mut audio: ResMut<Chipstream>,
) {
    // Insert the song as a Bevy asset, then queue one playback instance.
    let handle = assets.add(ChipSong::vgm(std::mem::take(&mut bytes.0)));
    let song = assets.get(&handle).expect("song was just inserted");
    match audio.play(song, 0.25) {
        Ok(channel) => println!("queued song {channel:?}"),
        Err(error) => eprintln!("could not queue song: {error}"),
    }
    // Create separate chips and schedule typed writes on each effect channel.
    for (key, delay) in [(0x4a, 0), (0x51, 2_400)] {
        match audio.create_effect(Chip::Ym2151, 3_072_000, 0.25) {
            Ok(channel) => {
                let writes = beep(key)
                    .into_iter()
                    .map(|(offset, write)| (offset + delay, write))
                    .collect();
                if let Err(error) = audio.write_effect(channel, writes) {
                    eprintln!("could not queue effect writes: {error}");
                }
            }
            Err(error) => eprintln!("could not queue effect chip: {error}"),
        }
    }
}

/// Print asynchronous playback results and errors.
fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        println!("{event:?}");
    }
}

/// Build timed YM2151 writes for a short note at the given key code.
fn beep(key_code: u8) -> Vec<(u32, ChipRegisterWrite)> {
    let mut writes = Vec::new();
    // Offsets are measured in output frames from command processing.
    let mut write = |offset, register, value| {
        writes.push((
            offset,
            ChipRegisterWrite::Ym2151(Ym2151Spec { register, value }),
        ));
    };
    write(0, 0x08, 0x00);
    write(0, 0x20, 0xc7);
    write(0, 0x28, key_code);
    write(0, 0x30, 0x00);
    for operator in [0x00, 0x08, 0x10, 0x18] {
        write(0, 0x40 + operator, 0x01);
        write(0, 0x60 + operator, 0x18);
        write(0, 0x80 + operator, 0x1f);
        write(0, 0xa0 + operator, 0x00);
        write(0, 0xc0 + operator, 0x00);
        write(0, 0xe0 + operator, 0x0f);
    }
    write(0, 0x08, 0x78);
    write(4_800, 0x08, 0x00);
    writes
}
