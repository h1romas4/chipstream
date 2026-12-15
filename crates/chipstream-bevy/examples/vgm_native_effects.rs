//! Control native output and stereo group effects on a YM2151 VGM.
//!
//! `cargo run -p chipstream-bevy --example vgm_native_effects -- song.vgm`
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
    SongChannel, StereoBalance,
};

#[derive(Resource)]
struct Demo {
    song: ChipSong,
    channel: Option<SongChannel>,
    sender: Option<mpsc::Sender<EffectId<StereoBalance>>>,
    receiver: Mutex<mpsc::Receiver<EffectId<StereoBalance>>>,
    receiver_failed: bool,
    balance: Option<EffectId<StereoBalance>>,
    step: u8,
}

fn start(mut demo: ResMut<Demo>, mut audio: ResMut<Chipstream>) {
    let sender = demo.sender.take().expect("startup system runs once");
    match audio.play_configured(&demo.song, 0.25, move |sequencer| {
        let chip = Chip::Ym2151;
        let instance = Instance::Primary;
        sequencer.set_output_gains(chip.clone(), instance, &[1.0, 1.0])?;
        sequencer.add_output_effect(chip.clone(), instance, 0, Gain::new(0.5)?)?;
        let group = sequencer.create_output_group(chip, instance, &[0, 1])?;
        let balance = sequencer.add_group_effect(&group, StereoBalance::new(0.0)?)?;
        sender.send(balance)?;
        Ok(())
    }) {
        Ok(channel) => demo.channel = Some(channel),
        Err(error) => eprintln!("could not queue song: {error}"),
    }
}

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
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected VGM path")?;
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    let (sender, receiver) = mpsc::channel();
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
