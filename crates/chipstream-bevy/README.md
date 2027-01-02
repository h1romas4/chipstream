# chipstream-bevy

`chipstream-bevy` brings retro sound chip playback to [Bevy](https://bevy.org/)
using [chipstream](https://github.com/h1romas4/chipstream).

It loads VGM songs, plus feature-enabled MDX, XGM v1, and S98 songs, and mixes
multiple song instances and independent effect chips into one audio stream.

Sequencing and mixing run on a render worker; native output uses Bevy Audio,
and browser output uses an AudioWorklet.

## Contents

- [Getting Started](#getting-started)
- [Asset Loading](#asset-loading)
- [Playback API](#playback-api)
- [Sequencer API](#sequencer-api)
- [Timing & Limitations](#timing--limitations)
- [API Reference](#api-reference)
- [Cargo Features](#cargo-features)
- [Bevy Compatibility](#bevy-compatibility)
- [License](#license)

## Getting Started

### Native

Use Bevy 0.20.1:

```toml
[dependencies]
bevy = { version = "0.20.1", default-features = false, features = ["std", "bevy_asset", "bevy_audio"] }
chipstream-bevy = "0.6.0"
```

Add [`ChipstreamPlugin`] after Bevy's asset and audio plugins. This example
reads an uncompressed VGM, starts playback, and reports asynchronous events:

```rust,no_run
use std::{error::Error, fs};
use bevy::{audio::AudioPlugin, prelude::*};
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin, PlaybackEvent};

#[derive(Resource)]
struct Song(ChipSong);

fn start(song: Res<Song>, mut audio: ResMut<Chipstream>) {
    match audio.play(&song.0, 0.25) {
        Ok(channel) => println!("queued {channel:?}"),
        Err(error) => eprintln!("could not queue song: {error}"),
    }
}

fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        println!("{event:?}");
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let song = ChipSong::vgm(fs::read("song.vgm")?);
    App::new()
        .add_plugins((MinimalPlugins, AssetPlugin::default(), AudioPlugin::default()))
        .add_plugins(ChipstreamPlugin)
        .insert_resource(Song(song))
        .add_systems(Startup, start)
        .add_systems(Update, events)
        .run();
    Ok(())
}
```

See the complete [`vgm_streaming` example](examples/vgm_streaming.rs). It also
supports `--render-only`, which renders without an audio device.

### Web

See [Web build requirements](#web-build-requirements) for the required
toolchain and sysroot.

On `wasm32-unknown-unknown`, use Bevy without its `audio` or `bevy_audio`
feature. Bevy Audio currently uses a different CPAL version whose Wasm exports
conflict with the AudioWorklet backend.

```toml
[dependencies]
bevy = { version = "0.20.1", default-features = false, features = ["2d"] }
chipstream-bevy = "0.6.0"
```

Insert a [`WebAudio`](https://docs.rs/crate/chipstream-bevy/latest/source/src/web.rs)
non-send resource before the plugin:

```rust,ignore
let audio = WebAudio::new();
let mut app = App::new();
app.add_plugins(DefaultPlugins);
app.insert_non_send(audio.clone());
app.add_plugins(ChipstreamPlugin);
// Retain `audio` in the browser's play-button event handler.
app.run();
```

Call `audio.start()` directly from a browser user-gesture handler, not from a
later Bevy update. `start()` starts or resumes output; `pause()` preserves
queued audio.

`shutdown()` permanently stops the handle and worker without blocking. Restart
with a new application and handle. Dropping [`Chipstream`] also stops the worker.

Initialization is asynchronous: successful `start()` only means initialization
was requested. Poll both
[`WebAudio::try_error()`](https://docs.rs/crate/chipstream-bevy/latest/source/src/web.rs)
and [`PlaybackEvent`] messages.
An initialization error after the worklet has taken the PCM queue requires a new
application and handle. See [Timing & Limitations](#timing--limitations) for
build and deployment requirements.

## Asset Loading

[`ChipstreamPlugin`] registers [`ChipSong`] and its loaders with Bevy's
`AssetServer`. VGM uses the `.vgm` extension. With `mdx`, `.mdx` and `.MDX`
are supported; with `xgm`, `.xgm` and `.XGM`; and with `s98`, `.s98` and
`.S98`. Loading is asynchronous; wait for the asset and handle `LoadState::Failed`.

With the `mdx` feature enabled, the following is the loading and playback portion of
[`mdx_asset_loading`](examples/mdx_asset_loading.rs):

```rust,no_run
use bevy::asset::LoadState;
use bevy::prelude::*;
use chipstream_bevy::{ChipSong, Chipstream};

#[derive(Resource)]
struct PendingSong {
    path: String,
    handle: Option<Handle<ChipSong>>,
    finished: bool,
}

fn load_song(server: Res<AssetServer>, mut pending: ResMut<PendingSong>) {
    pending.handle = Some(server.load(pending.path.clone()));
}

fn play_when_loaded(
    server: Res<AssetServer>,
    songs: Res<Assets<ChipSong>>,
    mut audio: ResMut<Chipstream>,
    mut pending: ResMut<PendingSong>,
) {
    if pending.finished {
        return;
    }
    let Some(handle) = &pending.handle else {
        return;
    };
    if let Some(song) = songs.get(handle) {
        match audio.play(song, 0.25) {
            Ok(channel) => println!("queued song {channel:?}"),
            Err(error) => eprintln!("could not queue song: {error}"),
        }
        pending.finished = true;
    } else if let Some(LoadState::Failed(error)) = server.get_load_state(handle.id()) {
        eprintln!("could not load MDX: {error}");
        pending.finished = true;
    }
}
```

Register `load_song` at startup and `play_when_loaded` and an event-draining
system during updates, as in the complete example:

```sh
cargo run --release -p chipstream-bevy --features mdx --example mdx_asset_loading -- music/song.mdx
```

Paths are relative to the Bevy `assets` directory, unless a named asset source
is used. For a PDX named by an MDX, the loader uses its final path component in
the same directory and asset source. It tries the exact name, then `.pdx` and
`.PDX` if there is no extension. Case matching depends on the asset source.

Missing, unreadable, or invalid PDX data fails the MDX load. PDX is tracked as
a loader dependency and must be included in processed deployments. Already
playing instances retain their original bytes.

For application-supplied bytes, use [`ChipSong::vgm`] or
[`ChipSong::vgm_with_options`]. With `mdx`, use [`ChipSong::mdx`][mdx] or
[`mdx_with_options`][mdx-options]; passing `None` for PDX disables PCM even when
the MDX names a PDX. With the corresponding feature,
[`ChipSong::xgm`][xgm] and [`ChipSong::s98`][s98] are also available, along
with [`xgm_with_options`][xgm-options] and [`s98_with_options`][s98-options].

Options apply separately to each playback instance. Asset-loaded songs use
defaults; construct a song from bytes to select other options. VGM, XGM, and
S98 and MDX data are parsed on the render Worker, with invalid data reported as
[`PlaybackEvent::Error`]. VGZ decompression is the caller's responsibility.

XGM support is for v1; the `xgm` feature also enables the SN76496 backend
needed for XGM PSG playback. S98 support covers v1–v3 and depends on
`chipstream`'s supported backends and device types.

AY-family S98 playback requires an explicitly registered chip factory; enabling
`ay8910` alone does not register one. Configure factories using
[`play_configured_with_factories`](Chipstream::play_configured_with_factories).

YMFM chips are available by default. The `mdx` feature enables the `okim6258`
backend for MDX/PDX PCM playback.
Other backends can be enabled through `chipstream-bevy` features or a direct
`chipstream` dependency, as described in [Cargo Features](#cargo-features).
Disabled or unsupported backends have the limitations described in the
chipstream documentation.

### Song playback options

Construct a VGM song from bytes with [`ChipSong::vgm_with_options`] to set its
loop count and fade duration. See also the runnable
[`vgm_playback_options`](examples/vgm_playback_options.rs) example:

```rust,no_run
use std::time::Duration;
use chipstream_bevy::{ChipSong, PlaybackOptions, VgmSequencerOptions};

fn configured_song(vgm: Vec<u8>) -> ChipSong {
    let options = VgmSequencerOptions {
        playback: PlaybackOptions {
            loop_count: Some(2),
            fadeout: Some(Duration::from_secs(2)),
            ..Default::default()
        },
        ..Default::default()
    };
    ChipSong::vgm_with_options(vgm, options)
}
```

`loop_count` requests the number of song traversals; `Some(0)` is treated as
one, and `None` allows unlimited looping. VGM header loop settings can affect
the effective count. `fadeout` starts after the final loop boundary; `None`
or a zero duration disables it. Songs without loops and unlimited playback
ignore the fade. Defaults request one traversal with no fade.

The feature-enabled [`ChipSong::mdx_with_options`][mdx-options],
[`ChipSong::xgm_with_options`][xgm-options], and
[`ChipSong::s98_with_options`][s98-options] accept their respective sequencer
options, each containing `PlaybackOptions`:

```rust,no_run
use std::time::Duration;
use chipstream_bevy::{ChipSong, PlaybackOptions};

fn playback_options() -> PlaybackOptions {
    PlaybackOptions {
        loop_count: Some(2),
        fadeout: Some(Duration::from_secs(2)),
        ..Default::default()
    }
}

#[cfg(feature = "mdx")]
fn mdx_song(mdx: Vec<u8>, pdx: Option<std::sync::Arc<[u8]>>) -> ChipSong {
    let options = chipstream_bevy::MdxSequencerOptions {
        playback: playback_options(),
        ..Default::default()
    };
    ChipSong::mdx_with_options(mdx, pdx, options)
}

#[cfg(feature = "xgm")]
fn xgm_song(xgm: Vec<u8>) -> ChipSong {
    let options = chipstream_bevy::XgmSequencerOptions {
        playback: playback_options(),
        ..Default::default()
    };
    ChipSong::xgm_with_options(xgm, options)
}

#[cfg(feature = "s98")]
fn s98_song(s98: Vec<u8>) -> ChipSong {
    let options = chipstream_bevy::S98SequencerOptions {
        playback: playback_options(),
        ..Default::default()
    };
    ChipSong::s98_with_options(s98, options)
}
```

With MDX's default `Through` ADPCM mode, embedded fadeout does not attenuate
legacy ADPCM; use `Resample` or `Lpf` to fade it. [`play_repeating`](Chipstream::play_repeating)
restarts a finished song, but is separate from embedded looping and fadeout.

For VGM or S98 songs, supply unbundled YM2608 rhythm ROM or YMF278B PCM ROM
bytes using `external_roms` in the corresponding sequencer options passed to
`ChipSong::vgm_with_options` or `ChipSong::s98_with_options`. Specify the ROM
kind and each target chip instance. Embedded VGM ROM blocks can replace the
initial contents during playback.

```rust
use chipstream_bevy::{ChipSong, ExternalRom, ExternalRomKind, Instance, VgmSequencerOptions};

fn vgm_song_with_rom(vgm: Vec<u8>, rom: Vec<u8>) -> ChipSong {
    let options = VgmSequencerOptions {
        external_roms: vec![ExternalRom::new(
            ExternalRomKind::Ymf278bPcm,
            Instance::Primary,
            rom,
        )],
        ..Default::default()
    };
    ChipSong::vgm_with_options(vgm, options)
}
```

## Playback API

The plugin inserts a [`Chipstream`] resource. [`play`](Chipstream::play)
returns a [`SongChannel`] for one song instance, not a sound-chip channel or
an audio group.
Each operation queues a command; successful queueing does not mean the Worker
has completed it. Results arrive as [`PlaybackEvent`] messages. Mixer frames
represent the render timeline, not the device playback time.

```rust,no_run
use chipstream_bevy::{ChipSong, Chipstream, ControlError, SongChannel};

fn transition(
    audio: &mut Chipstream,
    outgoing: SongChannel,
    next: &ChipSong,
) -> Result<SongChannel, ControlError> {
    let incoming = audio.play(next, 0.0)?;
    if let Err(error) = audio.crossfade_and_stop(outgoing, incoming, 0.25, 4_800) {
        if let Err(stop_error) = audio.stop(incoming) {
            eprintln!("could not stop incoming song: {stop_error}");
        }
        return Err(error);
    }
    Ok(incoming)
}
```

At 48 kHz, 4,800 output frames represent 100 ms.
[`crossfade`](Chipstream::crossfade) does not stop the outgoing song;
[`crossfade_and_stop`](Chipstream::crossfade_and_stop) stops it after the fade,
rounded up to a render-block boundary. A scheduled stop is not cancelled by a
later gain change. See
[`vgm_live_crossfade`](examples/vgm_live_crossfade.rs) for a complete application.

### Pause and position

[`pause`](Chipstream::pause) and [`resume`](Chipstream::resume) control one
song instance. They take effect at the next unrendered block, preserving its
sequencer and pending PCM. Other songs and effect chips keep playing.

Repeating the same command is allowed. A scheduled song cannot be paused or
resumed until it starts; a missing or scheduled song produces
[`PlaybackEvent::Error`].

[`request_position`](Chipstream::request_position) queues a snapshot request.
Read `Position`, `Paused`, and `Resumed` with a Bevy `MessageReader`:

```rust,no_run
use bevy::prelude::*;
use chipstream_bevy::{Chipstream, ControlError, PlaybackEvent, SongChannel};

fn pause_song(audio: &Chipstream, channel: SongChannel) -> Result<(), ControlError> {
    audio.pause(channel)?;
    audio.request_position(channel)
}

fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        match event {
            PlaybackEvent::Position { channel, frame, position, state } => {
                println!("{channel:?}: {position} frames at mixer frame {frame}, {state:?}");
            }
            PlaybackEvent::Paused { channel, frame, position }
            | PlaybackEvent::Resumed { channel, frame, position } => {
                println!("{channel:?}: {position} frames at mixer frame {frame}");
            }
            PlaybackEvent::Error { channel, operation, message } => {
                eprintln!("{channel:?} {operation:?}: {message}");
            }
            _ => {}
        }
    }
}
```

The position counts output-rate song frames actually submitted to the mixer,
including loop repetitions; it excludes scheduled delay, pause time, repeat
gaps and padding after the song ends. It does not reset at loops. It saturates
at `u64::MAX`.

The accompanying frame is on the wrapping mixer timeline. These are render
positions, not device playback timestamps: queued audio can still be audible
after a pause, and a snapshot can be ahead of [`PlaybackClock::output_frames`].

Position requests share the bounded command queue; handle `QueueFull` and avoid
submitting requests faster than the Worker can process them.

Gain automation, crossfades, and a scheduled crossfade stop continue on the
shared mixer timeline while a song is paused. Audio already queued is unchanged.
For screen synchronization, compare the mixer frame and song position in
`Paused` and `Resumed` with the decoder clock, accounting for device latency and
underruns.

### Repeating a song

[`play_repeating`](Chipstream::play_repeating) starts a song on one channel
and restarts it after an exact gap on the mixer timeline:

```rust,no_run
use chipstream_bevy::{ChipSong, Chipstream, ControlError, PlaybackClock, SongChannel};

fn start_loop(
    audio: &mut Chipstream,
    clock: &PlaybackClock,
    song: &ChipSong,
) -> Result<SongChannel, ControlError> {
    audio.play_repeating(song, 0.5, 20 * clock.sample_rate())
}
```

The same channel can be paused, resumed, stopped, or faded across iterations.
Pausing also freezes the gap. Each restart emits [`Repeated`](PlaybackEvent::Repeated)
with its mixer frame and cumulative song position; gaps are excluded from that
position. These are render frames, not device playback timestamps.

The song must end to repeat: an infinite embedded loop never restarts, and a
song with no audio frames produces an error.

When supported, each restart restores a checkpoint of the initial sequencer
state. Otherwise, or after a mutating `with_sequencer` operation, it constructs
a new sequencer with the song's options and default factories. Both paths run
on the shared render Worker and may allocate, delay playback, or cause an
underrun. Checkpoints also use additional memory.

Changes made with `with_sequencer` apply only to the current iteration; custom
factories and per-iteration configuration are not supported. Read-only
operations preserve the checkpoint, even on error. Mutable access invalidates
it, even if the operation fails or `effect_mut` makes no changes.

### Consecutive playback

Prepare the next song before the current song ends and schedule it on the
shared mixer timeline. For a finite current song, its start frame plus its
duration is the next song's start frame for gapless rendering. Add a gap in
48 kHz frames if desired.

The following VGM example uses `chipstream` directly to measure the current
song; add it as a direct dependency from the same source as
`chipstream-bevy`. Run the duration scan before starting playback, not on the
render Worker. The same bytes and options must be used for both measurement
and playback.

```rust,no_run
use std::error::Error;
use chipstream::sequencer::{measure_vgm_duration_frames, PlaybackDuration};
use chipstream_bevy::{ChipSong, Chipstream, ControlError, SongChannel, VgmSequencerOptions};

const RATE: u32 = 48_000;

fn start_first(
    audio: &mut Chipstream,
    vgm: &[u8],
    options: VgmSequencerOptions,
) -> Result<(SongChannel, u32), Box<dyn Error>> {
    let duration = match measure_vgm_duration_frames(vgm, RATE, options.clone())? {
        PlaybackDuration::Finite(frames) => frames,
        PlaybackDuration::Unbounded => return Err("song loops indefinitely".into()),
        PlaybackDuration::Unknown => return Err("song duration could not be determined".into()),
    };
    let song = ChipSong::vgm_with_options(vgm, options);
    let channel = audio.play(&song, 0.25)?;
    Ok((channel, duration))
}

fn schedule_next(
    audio: &mut Chipstream,
    next: &ChipSong,
    first_frame: u32,
    duration: u32,
    gap_frames: u32,
) -> Result<SongChannel, ControlError> {
    let frame = first_frame.wrapping_add(duration).wrapping_add(gap_frames);
    audio.schedule(next, 0.25, frame)
}
```

In a Bevy system, read [`PlaybackEvent`] messages and match
`Started { channel, frame }` for the first song. Call `schedule_next` with that
frame and a preloaded song. Use `gap_frames = 0` for no added silence, or
`48_000` for one second.

A queued command is not confirmation. Handle `Error` messages for asynchronous
initialization and scheduling errors. If the first song fails to initialize, no
start frame is sent.

[`Scheduled`](PlaybackEvent::Scheduled) reports successful preparation,
[`Started`](PlaybackEvent::Started) reports that rendering has reached the
start and includes its first mixer frame, and [`Finished`](PlaybackEvent::Finished)
reports that rendering ended.

The target must still be in the future when the Worker processes the command,
and no more than `i32::MAX` frames ahead on the wrapping timeline; otherwise
[`PlaybackEvent::Error`] reports the missed or invalid deadline. Schedule early
enough for command processing and song initialization. Waiting for `Finished`
before scheduling cannot guarantee gapless playback.

For an unknown or unbounded duration, choose an explicit stop or transition
policy instead of assuming an end frame. `chipstream` also provides duration
scanners for MDX, XGM, and S98; use the corresponding playback options and input.

This schedules rendering, not the instant audio reaches a device. Queued audio,
underruns, and device latency affect audible timing; see
[Render and output timing](#render-and-output-timing).

Gain and crossfade commands on a waiting song take effect on the mixer timeline
when processed, not automatically at its scheduled start.
[`stop`](Chipstream::stop) cancels a waiting song.

### Independent effect chips

The generic effect API creates an independent chip and schedules typed register
writes. Supported chips and their features are listed below. Unsupported or
disabled chips, invalid clocks, and initialization failures are reported
asynchronously as [`PlaybackEvent::EffectError`]. These restrictions are specific
to effects, not song playback.

```rust,no_run
use chipstream_bevy::{
    Chip, ChipRegisterWrite, Chipstream, ControlError, EffectChannel, Ym2151Spec,
};

fn schedule_effect(
    audio: &mut Chipstream,
    writes: Vec<(u32, Ym2151Spec)>,
) -> Result<EffectChannel, ControlError> {
    let channel = audio.create_effect(Chip::Ym2151, 3_072_000, 0.25)?;
    let writes = writes.into_iter()
        .map(|(frame, write)| (frame, ChipRegisterWrite::Ym2151(write)))
        .collect();
    if let Err(error) = audio.write_effect(channel, writes) {
        if let Err(stop_error) = audio.stop_effect(channel) {
            eprintln!("could not stop effect chip: {stop_error}");
        }
        return Err(error);
    }
    Ok(channel)
}
```

A write for a different chip rejects the whole batch via
[`EffectError`](PlaybackEvent::EffectError), leaving pending writes unchanged.

Use [`create_effect_with_config`](Chipstream::create_effect_with_config) to
select a chip model or hardware settings:

```rust,no_run
use chipstream_bevy::{
    Chipstream, ControlError, EffectChannel, Ym2413EffectConfig, Ym2413Variant,
};

fn create_vrc7(audio: &mut Chipstream) -> Result<EffectChannel, ControlError> {
    audio.create_effect_with_config(
        Ym2413EffectConfig {
            clock: 3_579_545,
            variant: Ym2413Variant::Vrc7,
        },
        0.25,
    )
}
```

All write specifications are available
through `chipstream_bevy::chip_specs`, for example `chip_specs::Ay8910Spec`;
construct the corresponding [`ChipRegisterWrite`] variant for the chosen chip.

Each command and each effect channel's pending writes are limited to
[`MAX_PENDING_EFFECT_WRITES`] (4,096). An oversized batch returns
`ControlError::TooManyEffectWrites` immediately. An append exceeding the pending
limit is rejected asynchronously via `EffectError`, without changing existing
writes.

Split large sequences and schedule later batches as earlier writes are consumed.
The pending limit applies per channel, not globally.

For example, with `chipstream-bevy`'s `sn76496` feature enabled:

```rust,no_run
# #[cfg(feature = "sn76496")]
# fn example(audio: &mut chipstream_bevy::Chipstream) -> Result<(), chipstream_bevy::ControlError> {
use chipstream_bevy::{Chip, ChipRegisterWrite, PsgSpec};

let chip = audio.create_effect(Chip::Sn76489, 3_579_545, 0.25)?;
let writes = vec![
    (0, ChipRegisterWrite::Psg(PsgSpec { value: 0x80 })),
    (0, ChipRegisterWrite::Psg(PsgSpec { value: 0x10 })),
    (0, ChipRegisterWrite::Psg(PsgSpec { value: 0x90 })),
    (12_000, ChipRegisterWrite::Psg(PsgSpec { value: 0x9f })),
];
if let Err(error) = audio.write_effect(chip, writes) {
    if let Err(stop_error) = audio.stop_effect(chip) {
        eprintln!("could not stop effect chip: {stop_error}");
    }
    return Err(error);
}
# Ok(())
# }
```

#### Effect chip support

| Chip | `Chip` variant | `chipstream-bevy` feature |
| --- | --- | --- |
| YM2151, YM2413, YM2612, YM2203 | `Ym2151`, `Ym2413`, `Ym2612`, `Ym2203` | None |
| YM2608, YM2610B | `Ym2608`, `Ym2610b` | None |
| YM3526, YM3812, Y8950 | `Ym3526`, `Ym3812`, `Y8950` | None |
| YMF262, YMF278B | `Ymf262`, `Ymf278b` | None |
| AY-3-8910 | `Ay8910` | `ay8910` |
| Game Boy DMG | `GbDmg` | `gb_dmg` |
| HuC6280 | `Huc6280` | `huc6280` |
| Konami SCC | `K051649` | `k051649` |
| Atari Lynx Mikey | `Mikey` | `mikey` |
| NES APU | `NesApu` | `nes_apu` |
| POKEY | `Pokey` | `pokey` |
| SAA1099 | `Saa1099` | `saa1099` |
| SN76489 | `Sn76489` | `sn76496` |
| Virtual Boy VSU | `Vsu` | `vsu` |
| WonderSwan | `WonderSwan` | `wonderswan` |
| YMF271 | `Ymf271` | `ymf271` |

Chip-specific notes:

- YM2612 supports register-driven DAC.
- YM2608, YM2610B, and Y8950 cannot load external-memory ADPCM.
- YMF262 auxiliary outputs are mixed into stereo. YMF278B uses its final stereo
    mix and has no external sample memory.
- AY-3-8910's three outputs are mixed centrally at one-third level each.
- HuC6280 supports internal waveform and direct data writes. Konami SCC,
    Virtual Boy VSU, and WonderSwan support internal waveform writes.
- NES APU supports register-driven DAC; DMC sample RAM is not loaded. FDS
  expansion requires `nes_fds` and a typed effect configuration.
- POKEY requires SKCTL (register 15) initialization, e.g. value 3 for normal
    operation.
- SN76489 uses mono routing by default; a typed configuration can enable
  Game Gear stereo.
- YMF271 supports FM, but external PCM memory is not loaded. Only the first
    stereo output pair is mixed.

The effect API does not support PCM-only chips or bulk ROM/RAM transfers.
Internal wave RAM and register-driven DAC writes remain available as listed
above. Output levels vary by chip; use effect gain to balance them.

High native sample rates can require substantial CPU and temporary memory.
Each effect voice retains scratch buffers sized for its largest rendered span;
the output block and chip backends may still allocate during rendering. A
native sample-rate change reports an [`EffectError`](PlaybackEvent::EffectError).

For low latency, downsampling averages native samples within each output frame,
while upsampling holds the last sample. There is no high-quality anti-aliasing
filter, so aliasing and other artifacts can occur.

Writes apply before their scheduled output frame, without reading ahead. Chips
below the output rate may not produce a native sample until a later frame. A
YM2151 at 3.072 MHz produces one native sample per output frame.

Offsets are relative to the next unrendered frame when the Worker processes the
command, not device time. Equal offsets preserve insertion order, including
across calls handled in the same block.

[`replace_effect_writes`](Chipstream::replace_effect_writes) replaces pending
writes without resetting the chip. [`set_effect_gain`](Chipstream::set_effect_gain)
changes gain, and [`stop_effect`](Chipstream::stop_effect) removes the chip and
its pending writes. See [`vgm_ym2151_effects`](examples/vgm_ym2151_effects.rs)
for two complete effects.

### Events and errors

The plugin dispatches [`PlaybackEvent`] messages in `PreUpdate`. Read them with
Bevy's `MessageReader`, as in [Getting Started](#native). Each reader can see
the same messages independently, but must run within Bevy's message retention
period. The internal worker queue is drained on each update and is unbounded
while the app is not updating.

For a controller running outside Bevy's update loop, obtain a
[`SongController`] with [`Chipstream::song_controller`] and subscribe with
[`SongController::subscribe`]. This receives a separate stream directly from
the render worker, without consuming Bevy messages. Subscribe before sending
commands whose results are needed; earlier events are not replayed. Each
subscription has an unbounded queue, so drain it or drop its receiver.
[`PlaybackClock::counter`] provides a thread-safe decoder frame counter that
also works without Bevy updates. These APIs do not keep the worker alive after
the owning `Chipstream` is dropped on Web. Broadcasting clones events on the
render worker; many subscribers can increase rendering cost.

The controller can start, schedule, stop, and request positions for songs.
It does not load files, manage a playlist, start browser audio, or prevent a
browser from suspending a background page. Those responsibilities remain with
the application. Browser audio still needs a user gesture to start.

[`PlaybackEvent::Started`] confirms an immediate song was initialized or a
scheduled song began rendering; [`Scheduled`](PlaybackEvent::Scheduled)
confirms its preparation. [`Error`](PlaybackEvent::Error) reports song or
Worker failures. Effect operations use `EffectStarted`, `EffectWritesScheduled`,
`EffectGainChanged`, `EffectStopped`, and `EffectError`. Events describe
rendering, not when sound reaches the device.

The command queue is bounded. An immediate [`ControlError::QueueFull`] means the
command was not queued; retry when appropriate. Song creation and subscription
can also return [`ControlError::ControlStateBusy`] when another thread is
accessing shared control state; retry without blocking the UI thread. Other
immediate errors include invalid gains and a disconnected Worker. Worker-side
failures are reported asynchronously through events.

At the start of each render iteration, the Worker processes at most 32 queued
commands; under sustained load, remaining commands may take effect on a later
block. Additional commands can still be processed while output is blocked.

For a failed command, `Error.operation` identifies its [`SongOperation`], and
`EffectError.operation` identifies its [`EffectOperation`]. A crossfade failure
also identifies the incoming channel and whether it was meant to stop the
outgoing song. `operation: None` denotes a render or worker-wide failure, not
a command failure.

Operation kinds are not unique request IDs: this field cannot distinguish
repeated commands of the same kind on the same channel.
[`PlaybackEvent::SequencerOperationFinished`] separately includes the ID from
[`with_sequencer`](Chipstream::with_sequencer).

## Sequencer API

[`play_configured`](Chipstream::play_configured) runs a closure before the
song's first render. [`play_configured_with_factories`](Chipstream::play_configured_with_factories)
also configures chip factories before the sequencer constructs its chips.
Initial configuration failures prevent playback and arrive as
[`PlaybackEvent::Error`].

[`with_sequencer`](Chipstream::with_sequencer) queues a later operation and
returns a [`SequencerOperationId`]; check
[`PlaybackEvent::SequencerOperationFinished`] for its result. An error does not
roll back earlier changes.

### Channel mute and write filters

The closure receives [`SequencerAccess`]. For example, filter YM2151 channel 1
key-on writes:

```rust,no_run
use chipstream_bevy::{ChipSong, Chipstream, ControlError, Instance, SongChannel, Ym2151Spec};

fn play_muted(audio: &mut Chipstream, song: &ChipSong) -> Result<SongChannel, ControlError> {
    audio.play_configured(song, 0.25, |sequencer| {
        sequencer.filter_write(|instance, mut write: Ym2151Spec, _| {
            if instance == Instance::Primary && write.register == 0x08 && write.value & 7 == 0 {
                write.value &= 7;
            }
            write
        });
        Ok(())
    })
}
```

A filter affects subsequent writes, not notes already active or queued PCM.
Installing another filter for the same write type replaces the previous one;
observers and state trackers receive the original writes. The complete
[`vgm_channel_mute`](examples/vgm_channel_mute.rs) example changes the filter
during playback.

Alternatively, install a
[`ChannelMutePolicy`](chipstream::sequencer::channel_mute::ChannelMutePolicy)
with [`set_channel_mute`](SequencerAccess::set_channel_mute). For chips
that require a native output mask, register `MutedChip` backends with
[`play_configured_with_factories`](Chipstream::play_configured_with_factories)
before constructing the sequencer. There is no general per-channel mute/solo
state API yet.

### Native outputs and effects

[`output_layout`](SequencerAccess::output_layout) describes a chip's native
outputs. [`set_output_gains`](SequencerAccess::set_output_gains) and
[`set_output_pan`](SequencerAccess::set_output_pan) adjust their mix. An
output effect runs before gain and stereo routing; a group effect runs after
grouped outputs are routed.

```rust,no_run
use chipstream_bevy::{Chip, ChipSong, Chipstream, ControlError, Gain, Instance, SongChannel, StereoBalance};

fn play_with_effects(audio: &mut Chipstream, song: &ChipSong) -> Result<SongChannel, ControlError> {
    audio.play_configured(song, 0.25, |sequencer| {
        let chip = Chip::Ym2151;
        let instance = Instance::Primary;
        sequencer.set_output_gains(chip.clone(), instance, &[1.0, 1.0])?;
        sequencer.add_output_effect(chip.clone(), instance, 0, Gain::new(0.5)?)?;
        let group = sequencer.create_output_group(chip, instance, &[0, 1])?;
        sequencer.add_group_effect(&group, StereoBalance::new(0.0)?)?;
        Ok(())
    })
}
```

This example expects a primary YM2151 with two native outputs. Use
[`effect_mut`](SequencerAccess::effect_mut),
[`move_effect`](SequencerAccess::move_effect),
[`remove_effect`](SequencerAccess::remove_effect), and
[`remove_output_group`](SequencerAccess::remove_output_group) to manage
installed effects. [`EffectId`] and [`OutputGroupId`] belong to the sequencer
that created them.

The [`vgm_native_effects`](examples/vgm_native_effects.rs) example hands an
effect ID back to the application and changes it later.

Custom [`NativeEffect`] and [`StereoEffect`] implementations must clone processing
state independently. Effects run at the native chip rate; tails are truncated
at the source's end. Changes affect newly captured PCM, not queued audio or
resampler history.

### Callbacks and state tracking

Register [`on_write`](SequencerAccess::on_write),
[`on_state_change`](SequencerAccess::on_state_change),
[`track_state`](SequencerAccess::track_state), and
[`track_state_with_voice_clocks`](SequencerAccess::track_state_with_voice_clocks)
before rendering, via [`play_configured`](Chipstream::play_configured).
Otherwise they return [`SequencerAlreadyStarted`].

State-only callbacks may drop events on overflow; check
[`take_state_event_overflow`](SequencerAccess::take_state_event_overflow). Add
`soundlog` from the same source as a direct dependency for tracker types and
other typed writes.

Closures sent to the Worker must be `Send + 'static`. Operations, filters,
callbacks, and effects run on the shared render Worker and must not block or
panic. Use a non-blocking handoff to communicate results to Bevy systems.

## Timing & Limitations

### Render and output timing

The plugin renders 48 kHz stereo in 256-frame blocks. Native output defaults
to a four-block bounded PCM queue. Insert [`NativeOutputConfig`] before
[`ChipstreamPlugin`] to increase its capacity if the decoder underruns:

```rust,ignore
use std::num::NonZeroUsize;
use chipstream_bevy::{ChipstreamPlugin, NativeOutputConfig};

app.insert_resource(NativeOutputConfig {
    buffer_blocks: NonZeroUsize::new(16).unwrap(),
});
app.add_plugins(ChipstreamPlugin);
```

The configuration is read when the plugin is added and is native-only; the
Web AudioWorklet queue is unchanged. Commands apply to audio not yet rendered,
not to queued PCM.

Larger queues may reduce underruns but increase control latency. Queue depth
does not guarantee device latency. Underruns insert silence.

Use [`OutputControl`] to pause the entire mix, including effects, on native
and Web without pausing Bevy time or suspending the device:

```rust,no_run
use bevy::prelude::*;
use chipstream_bevy::OutputControl;

fn toggle_output(output: Res<OutputControl>) {
    if output.is_paused() {
        output.resume();
    } else {
        output.pause();
    }
}
```

The decoder switches to silence at a stereo frame (native) or buffer (Web)
boundary. It preserves queued PCM and advances neither the output frame
counter nor underruns. Already submitted audio may still play. The worker
can render ahead until the queue fills and continues to process commands
for the next unrendered frame. Resuming does not start a suspended browser
audio context or resume individually paused songs.

Clock observations are unavailable during a mix pause and re-anchor on
resume, even if the pause begins and ends between Bevy updates, so native
speed correction does not try to catch up for paused time.

[`PlaybackClock`] compares frames delivered to the output decoder against Bevy
`Time<Virtual>`; it does not observe the hardware playback clock. For example:

```rust,no_run
use bevy::prelude::*;
use chipstream_bevy::PlaybackClock;

fn report_clock(clock: Res<PlaybackClock>) {
    if let Some(observation) = clock.observation() {
        println!(
            "drift={} frames, rendered ahead={}, underrun={}",
            observation.drift_frames,
            observation.rendered_ahead,
            observation.underrun_frames
        );
    }
}
```

On native targets, optional
[`set_sync_enabled(true)`](PlaybackClock::set_sync_enabled) adjusts the entire
output speed by at most 1%, changing pitch; it cannot guarantee screen or
device synchronization. While sync is enabled, pausing virtual time also
pauses output; disabling sync releases a pause made by the plugin.

Web supports observation, not speed correction. See
[`vgm_live_crossfade`](examples/vgm_live_crossfade.rs) for an example with
`--sync`.

The `Started` message includes the song's first frame on the shared mixer
timeline. During successful [`play_configured`](Chipstream::play_configured),
[`SequencerAccess::output_frame`] provides the same origin. Add an event's
sequencer frame to that origin with wrapping arithmetic and compare it with
[`PlaybackClock::output_frames`], which excludes underrun silence and device
latency.

These 32-bit counters wrap; use [`frame_difference`] to compare frames less
than half the counter range apart. State and write events can arrive before
audible output.

Song-level seek is not exposed by this plugin.
[`WebAudio::pause`](https://docs.rs/crate/chipstream-bevy/latest/source/src/web.rs)
pauses the entire browser output, not an individual song.

The native output path allocates and uses channels, so it is not real-time
safe. A device-free Rodio player test showed an initial stereo channel
mismatch; its effect on real devices has not been verified.

### Web build requirements

Web builds must enable WebAssembly atomics for shared memory backed by
`SharedArrayBuffer`.

`chipstream-bevy` depends on `ymfm-sys` through `chipstream`. Building for
`wasm32-unknown-unknown` requires the atomics-enabled
`wasm32-unknown-unknown-libcxx-atomics` C++ sysroot and a rebuilt Rust standard
library. Obtain and configure the sysroot as described in the
[ymfm-sys WebAssembly build instructions](https://github.com/h1romas4/ymfm-sys#wasm32-unknown-unknown).

Use nightly Rust with the `rust-src` component, and include the following in
the application's `.cargo/config.toml`:

```toml
[target.wasm32-unknown-unknown]
rustflags = [
    "-C", "target-feature=+atomics,+bulk-memory,+mutable-globals",
    "-C", "link-arg=--shared-memory",
    "-C", "link-arg=--import-memory",
]

[env]
CFLAGS_wasm32_unknown_unknown = "-matomics -mbulk-memory"

[unstable]
build-std = ["std", "panic_abort"]
```

These settings are required in addition to the sysroot and C++ compiler flags
described by `ymfm-sys`; they do not configure the C++ sysroot by themselves.

### Browser requirements

Serve the page in a secure, cross-origin-isolated context (HTTPS or localhost).
For example, set these HTTP response headers on the page:

```http
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
```

With `require-corp`, cross-origin resources must permit loading through CORS
or an appropriate `Cross-Origin-Resource-Policy` response header. Verify
`window.crossOriginIsolated` is `true` in the browser.

The browser must support Web Workers, shared WebAssembly memory, and AudioWorklet.
`wasm_thread` starts a blob-backed module Worker and resolves the wasm-bindgen
shim URL from the JavaScript stack; the deployment's CSP and bundler must
permit this.

The worklet consumes a bounded lock-free PCM queue; sequencing remains on the
Worker. CPAL may allocate its scratch buffer on the first callback or when the
browser's callback size increases, so the complete AudioWorklet path is not
allocation-free.

While the output callback is running, five seconds without render progress is
reported as a Worker failure; browser throttling can also cause this warning.

When deploying to itch.io, enable **SharedArrayBuffer support** under **Embed
Options > Frame Options** on the project edit page to opt in to the required
headers. See itch.io's [SharedArrayBuffer support announcement](https://itch.io/t/2025776/experimental-sharedarraybuffer-support)
for browser compatibility and cross-origin restrictions.

### Running the examples

The complete sources in [`examples/`](examples/) are native examples. Run
them from the repository root. `song.vgm`, `first.vgm`, and `second.vgm` below
are filesystem paths; the MDX path is relative to Bevy's asset directory.

- [`piano_roll`](examples/piano_roll.rs): Display a 3D piano roll and repeat the
    bundled VGM with 20 seconds between plays. Left-click to pause or resume, and
    press any key for a tap sound. The overlay shows FPS, frame time, queued
    audio, and cumulative decoder underruns.

    `cargo run --release -p chipstream-bevy --example piano_roll`
- [`vgm_streaming`](examples/vgm_streaming.rs): Stream VGM; add `--render-only`
    for device-free rendering.

    `cargo run --release -p chipstream-bevy --example vgm_streaming -- song.vgm`
- [`vgm_playback_options`](examples/vgm_playback_options.rs): Play a looping VGM
    twice and fade out after the final loop boundary.

    `cargo run --release -p chipstream-bevy --example vgm_playback_options -- song.vgm`
- [`mdx_asset_loading`](examples/mdx_asset_loading.rs): Load MDX and its
    referenced PDX.

    `cargo run --release -p chipstream-bevy --features mdx --example mdx_asset_loading -- music/song.mdx`
- [`vgm_channel_mute`](examples/vgm_channel_mute.rs): Change a YM2151 key-on
    filter during playback.

    `cargo run --release -p chipstream-bevy --example vgm_channel_mute -- song.vgm`
- [`vgm_native_effects`](examples/vgm_native_effects.rs): Configure native
    output and stereo group effects.

    `cargo run --release -p chipstream-bevy --example vgm_native_effects -- song.vgm`
- [`vgm_ym2151_effects`](examples/vgm_ym2151_effects.rs): Play a song and
    independent YM2151 effects.

    `cargo run --release -p chipstream-bevy --example vgm_ym2151_effects -- song.vgm`
- [`vgm_live_crossfade`](examples/vgm_live_crossfade.rs): Crossfade, schedule
    effects, and observe the clock; optional `--sync`.

    `cargo run --release -p chipstream-bevy --example vgm_live_crossfade -- first.vgm second.vgm`
- [`vgm_offline_crossfade`](examples/vgm_offline_crossfade.rs): Offline mixing
    with the underlying chipstream mixer, not the plugin; optional `--render-only`.

    `cargo run --release -p chipstream-bevy --example vgm_offline_crossfade -- first.vgm second.vgm`

The real-time examples configure a 16-block native output queue to reduce
underruns. This increases control latency compared with the plugin's default
four-block queue. The offline crossfade example does not use this queue.

For faster native development builds, replace `--release` with
`--profile bevy-dev`. This optimizes workspace code at level 1 and external dependencies
at level 3. The opt-in `bevy-dist` profile uses full optimization, LTO, one
codegen unit, and stripped symbols.

Both profiles take longer to build; regular workspace profiles are unchanged.

## API Reference

### Setup and song data

- [`ChipstreamPlugin`]: Registers song assets, the render Worker, output,
    [`Chipstream`], [`OutputControl`], and [`PlaybackClock`].
- [`ChipSong`]: VGM or feature-enabled MDX / XGM / S98 song asset.
- [`ChipSong::vgm(bytes)`](ChipSong::vgm): Construct from uncompressed VGM bytes.
- [`ChipSong::vgm_with_options(bytes, options)`](ChipSong::vgm_with_options):
    Construct a VGM song with sequencer options.
- [`ChipSong::mdx(mdx, pdx)`][mdx] / [`mdx_with_options(mdx, pdx, options)`][mdx-options]:
    Construct an MDX song with optional PDX bytes; requires `mdx`.
- [`ChipSong::xgm(bytes)`][xgm] / [`xgm_with_options(bytes, options)`][xgm-options]:
    Construct an XGM v1 song; requires `xgm`.
- [`ChipSong::s98(bytes)`][s98] / [`s98_with_options(bytes, options)`][s98-options]:
    Construct an S98 song; requires `s98`.
- [`PlaybackOptions`], [`VgmSequencerOptions`], [`MdxSequencerOptions`][mdx-type],
    [`XgmSequencerOptions`][xgm-type], [`S98SequencerOptions`][s98-type]: Playback
    options; MDX, XGM, and S98 types require their respective features.

[mdx]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.ChipSong.html#method.mdx
[mdx-options]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.ChipSong.html#method.mdx_with_options
[mdx-type]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.MdxSequencerOptions.html
[xgm]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.ChipSong.html#method.xgm
[xgm-options]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.ChipSong.html#method.xgm_with_options
[s98]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.ChipSong.html#method.s98
[s98-options]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.ChipSong.html#method.s98_with_options
[xgm-type]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.XgmSequencerOptions.html
[s98-type]: https://docs.rs/chipstream-bevy/latest/chipstream_bevy/struct.S98SequencerOptions.html

### `Chipstream`

- [`play(song, gain)`](Chipstream::play): Queue another song instance.
- [`play_repeating(song, gain, gap_frames)`](Chipstream::play_repeating):
    Repeat a finite song on one channel with a gap.
- [`play_configured(song, gain, configure)`](Chipstream::play_configured):
    Configure its sequencer before rendering.
- [`play_configured_with_factories(song, gain, factories, configure)`](Chipstream::play_configured_with_factories):
    Configure chip factories and the sequencer before rendering.
- [`schedule(song, gain, frame)`](Chipstream::schedule):
    Prepare a song for a future mixer frame.
- [`schedule_configured_with_factories(song, gain, frame, factories, configure)`](Chipstream::schedule_configured_with_factories):
    Prepare a song for a future mixer frame.
- [`with_sequencer(channel, operation)`](Chipstream::with_sequencer):
    Queue a sequencer operation and return its ID.
- [`set_gain(channel, gain, duration_frames)`](Chipstream::set_gain):
    Fade a song to the target gain.
- [`pause(channel)`](Chipstream::pause) / [`resume(channel)`](Chipstream::resume):
    Pause or resume rendering one song.
- [`request_position(channel)`](Chipstream::request_position):
    Request the song's rendered position and state.
- [`stop(channel)`](Chipstream::stop): Stop rendering a song.
- [`crossfade(outgoing, incoming, gain, duration_frames)`](Chipstream::crossfade):
    Crossfade without stopping the outgoing song.
- [`crossfade_and_stop(outgoing, incoming, gain, duration_frames)`](Chipstream::crossfade_and_stop):
    Crossfade, then stop the outgoing song.
- [`create_effect(chip, clock, gain)`](Chipstream::create_effect):
    Create a supported independent effect chip.
- [`create_effect_with_config(config, gain)`](Chipstream::create_effect_with_config):
    Create an effect chip with typed hardware settings.
- [`write_effect(channel, writes)`](Chipstream::write_effect):
    Schedule typed register writes for an effect chip.
- [`replace_effect_writes(channel, writes)`](Chipstream::replace_effect_writes):
    Atomically replace pending effect writes.
- [`set_effect_gain(channel, gain, duration_frames)`](Chipstream::set_effect_gain):
    Fade an effect chip to the target gain.
- [`stop_effect(channel)`](Chipstream::stop_effect):
    Remove an effect chip and its pending writes.

### `SequencerAccess`

- [`output_frame()`](SequencerAccess::output_frame) /
    [`position_frames()`](SequencerAccess::position_frames):
    Mixer operation position / sequencer output position.
- [`chip_instances()`](SequencerAccess::chip_instances): List playable chip instances.
- [`set_channel_mute(policy)`](SequencerAccess::set_channel_mute):
    Install or clear a mute policy.
- [`set_chip_gain(chip, instance, gain)`](SequencerAccess::set_chip_gain):
    Set a chip instance's post-resampling gain.
- [`output_layout(chip, instance)`](SequencerAccess::output_layout):
    Get a chip's native output layout.
- [`set_output_gains(chip, instance, gains)`](SequencerAccess::set_output_gains):
    Set native output gains in layout order.
- [`set_output_pan(chip, instance, output, pan)`](SequencerAccess::set_output_pan):
    Set or clear an output pan.
- [`add_output_effect(chip, instance, output, effect)`](SequencerAccess::add_output_effect):
    Append an effect to a native output.
- [`create_output_group(chip, instance, outputs)`](SequencerAccess::create_output_group):
    Group outputs for stereo effects.
- [`remove_output_group(group)`](SequencerAccess::remove_output_group):
    Remove a group and its effects.
- [`add_group_effect(group, effect)`](SequencerAccess::add_group_effect):
    Append a stereo group effect.
- [`effect_mut(id)`](SequencerAccess::effect_mut) /
    [`remove_effect(id)`](SequencerAccess::remove_effect) /
    [`move_effect(id, position)`](SequencerAccess::move_effect):
    Modify, remove, or reorder an effect.
- [`filter_write(filter)`](SequencerAccess::filter_write): Install a typed write filter.
- [`on_write(callback)`](SequencerAccess::on_write) /
    [`on_state_change(callback)`](SequencerAccess::on_state_change):
    Install a write or state callback before rendering.
- [`track_state(instance, clock)`](SequencerAccess::track_state):
    Enable a chip state tracker before rendering.
- [`track_state_with_voice_clocks()`](SequencerAccess::track_state_with_voice_clocks):
    Enable matching trackers using effective chip clocks before rendering.
- [`take_state_event_overflow()`](SequencerAccess::take_state_event_overflow):
    Report and clear state-only callback overflow.

### Clock and Web output

- [`OutputControl::pause`] / [`OutputControl::resume`] / [`OutputControl::is_paused`]:
    Request, release or query a pause of the entire mix.
- [`PlaybackClock::observation()`](PlaybackClock::observation):
    Most recent [`ClockObservation`], if available.
- [`PlaybackClock::output_frames()`](PlaybackClock::output_frames) /
    [`sample_rate()`](PlaybackClock::sample_rate):
    Frames delivered to output / mixer sample rate.
- [`frame_difference(frame, origin)`](frame_difference):
    Compare wrapping mixer timeline positions.
- [`PlaybackClock::set_sync_enabled(enabled)`](PlaybackClock::set_sync_enabled) /
    [`sync_enabled()`](PlaybackClock::sync_enabled) / [`speed()`](PlaybackClock::speed):
    Experimental correction control and state; native only.
- [`ClockObservation`]: `game_frames`, `source_frames`, `drift_frames`,
    `rendered_ahead`, and `underrun_frames`.
- [`WebAudio::new()`][web-audio]: Create a Web output handle; Wasm only.
- [`WebAudio::start()` / `pause()`][web-audio]: Start or resume / pause browser output.
- [`WebAudio::shutdown()` / `try_error()`][web-audio]:
    Permanently stop output / retrieve an asynchronous failure.

[web-audio]: https://docs.rs/crate/chipstream-bevy/latest/source/src/web.rs

### Identifiers, events, and re-exports

- [`SongChannel`]: Identifies a song instance for the lifetime of a
    [`Chipstream`] resource.
- [`SongPlaybackState`]: Whether a song is scheduled, playing, or paused on the
    render Worker.
- [`EffectChannel`]: Identifies an independent effect chip.
- [`SongOperation`] / [`EffectOperation`]: Identifies the kind of a failed song /
    effect command.
- [`SequencerOperationId`]: Identifies a queued sequencer operation.
- [`SequencerOperationResult`]: Result type returned from a sequencer operation.
- [`SequencerAlreadyStarted`]: A tracker or callback was configured after
    rendering began.
- [`ControlError`]: Immediate error: `InvalidGain`, `SameChannel`, `QueueFull`,
    `TooManyEffectWrites`, `WorkerDisconnected`, `ChannelIdsExhausted`, or
    `OperationIdsExhausted`.
- [`MAX_PENDING_EFFECT_WRITES`]: Maximum writes in one effect command and pending
    on one effect channel.
- [`PlaybackEvent`]: Song events `Scheduled`, `Started`, `Repeated`, `Paused`,
    `Resumed`, `Position`, `Finished`, `Stopped`, `GainChanged`; operation events
    `SequencerOperationFinished`, `CrossfadeStarted`; effect events `EffectStarted`,
    `EffectWritesScheduled`, `EffectGainChanged`, `EffectStopped`, `EffectError`;
    and `Error`.
- Audio re-exports: [`AudioError`], [`Gain`], [`NativeEffect`], [`StereoBalance`],
    [`StereoBlock`], [`StereoEffect`], [`SampleRate`].
- Sequencer re-exports: [`Chip`], [`Instance`], [`NativeOutput`], [`EffectId`],
    [`OutputGroupId`].
- Write re-exports: [`ChipRegisterWrite`], [`Ym2151Spec`], [`PsgSpec`], and all
    chip specs in [`chip_specs`].

## Cargo Features

Optional format features:

| Feature | Purpose |
| --- | --- |
| `mdx` | Enable MDX song loading and playback, including the OKIM6258 backend for PDX PCM. |
| `s98` | Enable S98 v1–v3 song loading and playback. |
| `xgm` | Enable XGM v1 song loading and playback, including the SN76496 backend for PSG. |

```toml
[dependencies]
chipstream-bevy = { version = "0.6.0", features = ["mdx", "xgm", "s98"] }
```

`chipstream-bevy` provides the following optional effect chip features. Each
also enables its corresponding `chipstream` backend:

| Feature | Purpose |
| --- | --- |
| `ay8910` | AY-3-8910. |
| `gb_dmg` | Game Boy DMG. |
| `huc6280` | HuC6280. |
| `k051649` | Konami SCC. |
| `mikey` | Atari Lynx Mikey. |
| `nes_apu` | NES APU. |
| `nes_fds` | NES APU with FDS expansion; also enables `nes_apu`. |
| `pokey` | POKEY. |
| `saa1099` | SAA1099. |
| `sn76496` | SN76489. |
| `vsu` | Virtual Boy VSU. |
| `wonderswan` | WonderSwan. |
| `ymf271` | YMF271. |

```toml
[dependencies]
chipstream-bevy = { version = "0.6.0", features = ["sn76496"] }
```

VGM support and YMFM chips are available without additional features. Other
`chipstream` chip backends are optional:

| Feature | Chip backends |
| --- | --- |
| `ay8910` | AY-3-8910 / 8912 / 8913 |
| `c140` | C140 / ASIC219 |
| `c352` | C352 |
| `es5503` | ES5503 |
| `es550x` | ES5505 / ES5506 |
| `ga20` | Irem GA20 |
| `gb_dmg` | Game Boy DMG |
| `huc6280` | HuC6280 PSG |
| `k051649` | Konami SCC / SCC+ |
| `k053260` | K053260 |
| `k054539` | K054539 |
| `mikey` | Atari Lynx Mikey |
| `multipcm` | Yamaha MultiPCM |
| `nes_apu` | NES APU |
| `nes_fds` | FDS expansion audio (also enables `nes_apu`) |
| `okim6295` | OKIM6295 |
| `pokey` | POKEY |
| `qsound` | QSound |
| `pwm` | PWM |
| `rf5c` | RF5C68 / RF5C164 |
| `saa1099` | SAA1099 |
| `scsp` | SCSP |
| `segapcm` | SegaPCM |
| `sn76496` | SN76489 / SN76496 / T6W28 |
| `upd7759` | uPD7759 |
| `vsu` | Virtual Boy VSU |
| `wonderswan` | WonderSwan |
| `x1010` | Seta X1-010 |
| `ymf271` | Yamaha YMF271 |
| `ymz280b` | Yamaha YMZ280B |

Enable the desired features through a direct dependency on `chipstream` from
the same source and compatible version as `chipstream-bevy`. For example,
`chipstream-bevy` 0.6.0 uses `chipstream` 0.12:

```toml
[dependencies]
chipstream-bevy = "0.6.0"
chipstream = { version = "0.12.0", features = ["sn76496"] }
```

Cargo unifies these dependency features for song playback. To use an optional
chip as an effect, enable its feature on `chipstream-bevy` itself. For example,
`xgm` enables the SN76496 backend for songs but not the `sn76496` effect feature.

See the [chipstream Cargo feature reference](../chipstream/README.md#cargo-features)
for backend sources, licenses, and format details.

## Bevy Compatibility

| Bevy | `chipstream-bevy` |
| --- | --- |
| 0.20.1 | 0.1.0 - 0.6.0 |

## License

BSD-3-Clause
