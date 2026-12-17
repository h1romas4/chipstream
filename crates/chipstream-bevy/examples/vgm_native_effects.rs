//! Control native output and stereo group effects on a YM2151 VGM.
//!
//! `cargo run --release -p chipstream-bevy --example vgm_native_effects -- song.vgm`
//! Use a song longer than four seconds to hear both balance changes.

use std::{
    error::Error,
    fs,
    num::NonZeroUsize,
    sync::{Mutex, mpsc},
    time::Duration,
};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{
    Chip, ChipSong, Chipstream, ChipstreamPlugin, EffectId, Gain, Instance, NativeOutputConfig,
    PlaybackEvent, SongChannel, StereoBalance,
};

/// Play a VGM and change the balance of a grouped YM2151 output.
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected VGM path")?;
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    let (sender, receiver) = mpsc::channel();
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
            sender: Some(sender),
            receiver: Mutex::new(receiver),
            receiver_failed: false,
            balance: None,
            step: 0,
        })
        .add_systems(Startup, start)
        .add_systems(Update, (update, events))
        .run();
    Ok(())
}

/// Holds the song and effect handle exchanged with the render worker.
#[derive(Resource)]
struct Demo {
    /// Song to play.
    song: ChipSong,
    /// Song instance returned by the queued play command.
    channel: Option<SongChannel>,
    /// Sender moved into the one-time sequencer setup closure.
    sender: Option<mpsc::Sender<EffectId<StereoBalance>>>,
    /// Receiver used to obtain the effect handle on the Bevy thread.
    receiver: Mutex<mpsc::Receiver<EffectId<StereoBalance>>>,
    /// Whether receiving the handle failed permanently.
    receiver_failed: bool,
    /// Balance effect once the worker has created it.
    balance: Option<EffectId<StereoBalance>>,
    /// Index of the next timed balance change.
    step: u8,
}

/// Configure output gain and a stereo group effect before starting the song.
fn start(mut demo: ResMut<Demo>, mut audio: ResMut<Chipstream>) {
    let sender = demo.sender.take().expect("startup system runs once");
    // Configure the sequencer on the worker before its first render block.
    match audio.play_configured(&demo.song, 0.25, move |sequencer| {
        let chip = Chip::Ym2151;
        let instance = Instance::Primary;
        // Apply gain to one native output, then group both outputs for balance.
        sequencer.set_output_gains(chip.clone(), instance, &[1.0, 1.0])?;
        sequencer.add_output_effect(chip.clone(), instance, 0, Gain::new(0.5)?)?;
        let group = sequencer.create_output_group(chip, instance, &[0, 1])?;
        let balance = sequencer.add_group_effect(&group, StereoBalance::new(0.0)?)?;
        // Send the effect ID back so later operations can address it.
        sender.send(balance)?;
        Ok(())
    }) {
        Ok(channel) => demo.channel = Some(channel),
        Err(error) => eprintln!("could not queue song: {error}"),
    }
}

/// Receive the effect ID and queue timed balance changes.
fn update(time: Res<Time<Virtual>>, mut demo: ResMut<Demo>, mut audio: ResMut<Chipstream>) {
    if demo.receiver_failed {
        return;
    }
    if demo.balance.is_none() {
        match demo.receiver.get_mut() {
            Ok(receiver) => match receiver.try_recv() {
                Ok(balance) => demo.balance = Some(balance),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    eprintln!("effect setup ended without a handle; check playback events");
                    demo.receiver_failed = true;
                    return;
                }
            },
            Err(error) => {
                eprintln!("effect handle receiver unavailable: {error}");
                demo.receiver_failed = true;
                return;
            }
        }
    }
    let (Some(channel), Some(balance)) = (demo.channel, demo.balance.clone()) else {
        return;
    };
    let target = match demo.step {
        0 if time.elapsed() >= Duration::from_secs(2) => 1.0,
        1 if time.elapsed() >= Duration::from_secs(4) => 0.0,
        _ => return,
    };
    // Mutate the effect on the worker; completion arrives as a playback event.
    match audio.with_sequencer(channel, move |sequencer| {
        sequencer.effect_mut(&balance)?.set_balance(target)?;
        Ok(())
    }) {
        Ok(operation) => {
            println!("queued balance={target}: {operation:?}");
            demo.step += 1;
        }
        Err(error) => eprintln!("could not queue effect change: {error}"),
    }
}

/// Print asynchronous playback results and errors.
fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        println!("{event:?}");
    }
}
