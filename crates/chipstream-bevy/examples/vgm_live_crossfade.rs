//! Play two VGM songs and two effects through the plugin.
//!
//! `cargo run --release -p chipstream-bevy --example vgm_live_crossfade -- first.vgm second.vgm [--sync]`
//!
//! `--sync` enables experimental decoder-clock speed correction, which changes
//! pitch and does not guarantee synchronization with the audio device.

use std::{error::Error, fs, num::NonZeroUsize, time::Duration};

use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{
    Chip, ChipRegisterWrite, ChipSong, Chipstream, ChipstreamPlugin, EffectChannel,
    NativeOutputConfig, PlaybackClock, PlaybackEvent, SongChannel, Ym2151Spec,
};

/// Start two songs, crossfade between them, and report playback timing.
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let first = args.next().ok_or("expected first VGM path")?;
    let second = args.next().ok_or("expected second VGM path")?;
    let sync = match args.next().as_deref() {
        None => false,
        Some("--sync") => true,
        Some(_) => return Err("expected --sync or no third argument".into()),
    };
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    let mut app = App::new();
    // Install Bevy's asset and audio plugins before the chipstream plugin.
    app.add_plugins((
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
        first: ChipSong::vgm(fs::read(first)?),
        second: ChipSong::vgm(fs::read(second)?),
        outgoing: None,
        incoming: None,
        effects: [None; 2],
        faded: false,
        stopped: false,
        effects_sent: [false; 2],
        last_report: Duration::ZERO,
    })
    .add_systems(Startup, setup)
    .add_systems(Update, (control_demo, report));
    // Speed correction is optional, experimental, and changes pitch.
    app.world_mut()
        .resource_mut::<PlaybackClock>()
        .set_sync_enabled(sync);
    app.run();
    Ok(())
}

/// Crossfade duration in output frames (100 ms at 48 kHz).
const FADE_FRAMES: u32 = 4_800;

/// Tracks song and effect channels and the demo's timed actions.
#[derive(Resource)]
struct Demo {
    /// First song, initially audible.
    first: ChipSong,
    /// Second song, introduced by the crossfade.
    second: ChipSong,
    /// First song instance.
    outgoing: Option<SongChannel>,
    /// Second song instance after a successful crossfade command.
    incoming: Option<SongChannel>,
    /// Independent YM2151 effect channels.
    effects: [Option<EffectChannel>; 2],
    /// Whether the crossfade has been attempted.
    faded: bool,
    /// Whether stopping the incoming song has been attempted.
    stopped: bool,
    /// Whether each effect has been triggered.
    effects_sent: [bool; 2],
    /// Time of the last clock report.
    last_report: Duration,
}

/// Queue the first song and create two effect channels.
fn setup(mut audio: ResMut<Chipstream>, mut demo: ResMut<Demo>) {
    // These calls enqueue work; PlaybackEvent reports worker-side results.
    match audio.play(&demo.first, 0.25) {
        Ok(channel) => demo.outgoing = Some(channel),
        Err(error) => eprintln!("could not start first song: {error}"),
    }
    for effect in &mut demo.effects {
        match audio.create_effect(Chip::Ym2151, 3_072_000, 0.25) {
            Ok(channel) => *effect = Some(channel),
            Err(error) => eprintln!("could not create effect chip: {error}"),
        }
    }
}

/// Queue the crossfade, eventual stop, and timed effect writes.
fn control_demo(time: Res<Time<Virtual>>, mut audio: ResMut<Chipstream>, mut demo: ResMut<Demo>) {
    if !demo.faded && time.elapsed() >= Duration::from_millis(100) {
        if let Some(outgoing) = demo.outgoing {
            // Start the incoming song silently before crossfading both gains.
            match audio.play(&demo.second, 0.0) {
                Ok(incoming) => {
                    // Stop the outgoing instance after the fade completes.
                    if let Err(error) =
                        audio.crossfade_and_stop(outgoing, incoming, 0.25, FADE_FRAMES)
                    {
                        eprintln!("could not queue crossfade: {error}");
                        if let Err(error) = audio.stop(incoming) {
                            eprintln!("could not stop incoming song: {error}");
                        }
                    } else {
                        demo.incoming = Some(incoming);
                    }
                }
                Err(error) => eprintln!("could not start second song: {error}"),
            }
        }
        demo.faded = true;
    }
    if demo.faded && !demo.stopped && time.elapsed() >= Duration::from_secs(5) {
        if let Some(incoming) = demo.incoming
            && let Err(error) = audio.stop(incoming)
        {
            eprintln!("could not stop second song: {error}");
        }
        demo.stopped = true;
    }
    // Queue typed YM2151 register writes on each independent effect channel.
    for (index, at_ms, key_code) in [(0, 220, 0x4a), (1, 270, 0x51)] {
        if !demo.effects_sent[index] && time.elapsed() >= Duration::from_millis(at_ms) {
            if let Some(channel) = demo.effects[index]
                && let Err(error) = audio.write_effect(channel, beep(key_code))
            {
                eprintln!("could not queue sound effect: {error}");
            }
            demo.effects_sent[index] = true;
        }
    }
}

/// Print worker events and periodically report observed decoder-clock drift.
fn report(
    time: Res<Time<Virtual>>,
    clock: Res<PlaybackClock>,
    mut events: MessageReader<PlaybackEvent>,
    mut demo: ResMut<Demo>,
) {
    for event in events.read() {
        println!("{event:?}");
    }
    if time.elapsed().saturating_sub(demo.last_report) < Duration::from_secs(1) {
        return;
    }
    // Observations compare game and decoder timelines, not hardware timestamps.
    if let Some(observation) = clock.observation() {
        println!(
            "game={} source={} drift={:+} frames, rendered-ahead={} frames, underrun={} frames, speed={:.4}",
            observation.game_frames,
            observation.source_frames,
            observation.drift_frames,
            observation.rendered_ahead,
            observation.underrun_frames,
            clock.speed()
        );
        demo.last_report = time.elapsed();
    }
}

/// Build timed YM2151 register writes for a short note.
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
