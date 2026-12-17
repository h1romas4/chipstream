//! Toggle a YM2151 channel's key-on filter through the sequencer API.
//!
//! `cargo run --release -p chipstream-bevy --example vgm_channel_mute -- song.vgm`
//! Channel 1 is muted after two seconds and unmuted after four seconds.
//! Changes affect the next key-on, not notes already playing or queued PCM.

use std::{error::Error, fs, num::NonZeroUsize, time::Duration};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{
    Chip, ChipSong, Chipstream, ChipstreamPlugin, Instance, NativeOutputConfig, PlaybackEvent,
    SequencerAccess, SongChannel, Ym2151Spec,
};

/// Play a VGM and toggle a YM2151 write filter after timed delays.
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected VGM path")?;
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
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
        .insert_resource(Demo {
            song: ChipSong::vgm(fs::read(path)?),
            channel: None,
            step: 0,
        })
        .add_systems(Startup, start)
        .add_systems(Update, (update, events))
        .run();
    Ok(())
}

/// Holds the song instance and tracks the timed filter changes.
#[derive(Resource)]
struct Demo {
    /// Song to play.
    song: ChipSong,
    /// Song instance returned by the queued play command.
    channel: Option<SongChannel>,
    /// Index of the next mute or unmute operation.
    step: u8,
}

/// Replace the YM2151 filter, optionally suppressing channel 1 key-ons.
fn set_filter(sequencer: &mut SequencerAccess<'_>, muted: bool) {
    // Typed filters run on the render worker before the write reaches the chip.
    sequencer.filter_write(move |instance, mut write: Ym2151Spec, _| {
        if muted && instance == Instance::Primary && write.register == 0x08 && write.value & 7 == 0
        {
            write.value &= 7;
        }
        write
    });
}

/// Queue the song and install its initial filter before rendering starts.
fn start(mut demo: ResMut<Demo>, mut audio: ResMut<Chipstream>) {
    // Configure the sequencer on the worker before its first render block.
    match audio.play_configured(&demo.song, 0.25, |sequencer| {
        if !sequencer
            .chip_instances()
            .contains(&(Chip::Ym2151, Instance::Primary))
        {
            return Err("song has no primary YM2151".into());
        }
        set_filter(sequencer, false);
        Ok(())
    }) {
        Ok(channel) => demo.channel = Some(channel),
        Err(error) => eprintln!("could not queue song: {error}"),
    }
}

/// Queue mute and unmute operations at the example's elapsed times.
fn update(time: Res<Time<Virtual>>, mut demo: ResMut<Demo>, mut audio: ResMut<Chipstream>) {
    let Some(channel) = demo.channel else {
        return;
    };
    let muted = match demo.step {
        0 if time.elapsed() >= Duration::from_secs(2) => true,
        1 if time.elapsed() >= Duration::from_secs(4) => false,
        _ => return,
    };
    // The operation ID identifies the later worker completion event.
    match audio.with_sequencer(channel, move |sequencer| {
        set_filter(sequencer, muted);
        Ok(())
    }) {
        Ok(operation) => {
            println!("queued mute={muted}: {operation:?}");
            demo.step += 1;
        }
        Err(error) => eprintln!("could not queue mute change: {error}"),
    }
}

/// Print asynchronous playback results and errors.
fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        println!("{event:?}");
    }
}
