# chipstream

`chipstream` provides retro sound-chip emulation, device-independent playback
of VGM, MDX, XGM v1, and S98 files, and audio-processing components for applications
and games.

It uses [`soundlog`](https://crates.io/crates/soundlog) for format
definitions and typed chip writes. Use `soundlog` directly to parse files,
inspect timed commands, or track chip state without rendering PCM.

## APIs

| Area | Key APIs | Purpose |
| --- | --- | --- |
| Playback | [`VgmSequencer`](sequencer::VgmSequencer), [`MdxSequencer`](sequencer/struct.MdxSequencer.html), [`XgmSequencer`](sequencer/struct.XgmSequencer.html), [`S98Sequencer`](sequencer/struct.S98Sequencer.html), [`PlaybackOptions`](sequencer::PlaybackOptions) | Render songs to stereo PCM with loop and fade options. |
| Custom sources | [`GeneratorConfig`](sequencer::GeneratorConfig), [`VgmSequencer::from_generator`](sequencer::VgmSequencer::from_generator) | Render commands supplied by a generator. |
| Duration and seeking | [`PlaybackDuration`](sequencer::PlaybackDuration), [`measure_vgm_duration_frames`](sequencer::measure_vgm_duration_frames), [`checkpoint`](sequencer::VgmSequencer::checkpoint), [`seek_to_frame`](sequencer::VgmSequencer::seek_to_frame) | Measure playback duration and seek using checkpoints. |
| Playback control and observation | [`set_chip_gain`](sequencer::VgmSequencer::set_chip_gain), [`track_state`](sequencer::VgmSequencer::track_state), [`on_write`](sequencer::VgmSequencer::on_write), [`filter_write`](sequencer::VgmSequencer::filter_write), [`set_channel_mute`](sequencer::VgmSequencer::set_channel_mute) | Adjust output gain, track chip state, observe and filter writes. |
| Chip backends | [`SoundChip`](chip::SoundChip), [`ScheduledChip`](chip::ScheduledChip), [`ChipFactoryRegistry`](sequencer::ChipFactoryRegistry) | Generate native samples or schedule writes; replace built-in backends. |
| Audio processing | [`ChipCapture`](audio::ChipCapture), [`StereoMatrix`](audio::StereoMatrix), [`StereoResampler`](audio::StereoResampler), [`StereoMixer`](audio::StereoMixer) | Capture, route, resample, and mix audio blocks. |
| Effects | [`NativeEffect`](audio::NativeEffect), [`StereoEffect`](audio::StereoEffect), [`DcBlocker`](audio::DcBlocker) | Process native outputs or stereo audio. |
| Metadata | [`TrackMetadata`](metadata::TrackMetadata), [`probe_vgm_bytes`](metadata::probe_vgm_bytes) | Extract metadata from supported formats. |

These components can be used without an audio device or an engine. For API
details and limitations, see the rustdoc (`cargo doc -p chipstream --all-features
--open`). Feature-gated APIs require their corresponding Cargo features.

Public error enums are non-exhaustive; matches in downstream crates must
include a fallback arm for future error variants.

## How chip audio becomes PCM

The sequencer creates a backend for each chip instance, applies timed register
writes, and renders each chip independently. Each native output is mapped to
stereo and resampled before aligned sources are mixed into the output block.

![Chip audio flow from VGM, MDX, or XGM v1 input to stereo PCM](https://raw.githubusercontent.com/h1romas4/chipstream/main/crates/chipstream/assets/audio-flow.svg)

`StereoMixer::mix_ramp` applies a per-frame linear gain ramp when combining
aligned blocks, for example to crossfade independent sources. Its end gain
is reached at the next block boundary. `GainRamp` and `StereoMixer::mix_timed`
instead specify the transition in absolute output frames, so it remains
independent of block boundaries. The caller provides a common timeline and
aligns blocks; these APIs do not synchronize audio with an output device.
Timed ramps use `u32` frame positions and `f32` interpolation. Position
overflow is an error; applications running beyond the timeline must establish
a new shared origin for their pending ramps and blocks.

`TimelineMixer` manages multiple independent PCM channels and scheduled gain
changes on a shared output-frame timeline. Callers supply aligned blocks for
each render; omitted channels contribute silence. It neither owns sound chips
nor synchronizes with an audio device. `rebase` moves the timeline origin to
the current render position while preserving pending gain changes; the caller
must rebase its other timeline positions too. Gain changes are scheduled in
start-frame order; `cancel_pending_gains` removes future changes when a new
transition needs to interrupt them.

The factory selects or creates a `SoundChip`; it is not part of the audio
signal path. Resampling can downsample or upsample. The final mix is not clipped.

## Cargo features

YMFM chips are always available; optional features are disabled by default.

The `mdx`, `xgm`, and `s98` features enable their respective sequencers and duration
APIs, and the corresponding `soundlog` format support. The `mdx` feature also
enables MDX metadata probing; `s98` enables S98 metadata decoding. VGM support is always available. Enable chip
features separately as needed.

S98 v1–v3 playback uses soundlog's S98-to-VGM generator. Unsupported devices,
nonzero PAN, and differently clocked instances of the same chip are rejected.
S98 metadata is decoded as BOM-prefixed UTF-8 for v3 or Shift_JIS otherwise;
invalid text is reported as an error.

| Feature | Chip | Source | Source license |
| --- | --- | --- | --- |
| `ay8910` | AY-3-8910 / 8912 / 8913 | [MAME](https://github.com/mamedev/mame), via [libvgm](https://github.com/ValleyBell/libvgm) | BSD-3-Clause |
| `c140` | C140 / ASIC219 | MAME | BSD-3-Clause |
| `c352` | Namco C352 | MAME | BSD-3-Clause |
| `es5503` | Ensoniq ES5503 | MAME | BSD-3-Clause |
| `es550x` | Ensoniq ES5505 / ES5506 | MAME | BSD-3-Clause |
| `gb_dmg` | Game Boy DMG | MAME, via [Tetorica](https://github.com/kyorohiro/tetorica-soundchip-native) | BSD-3-Clause |
| `ga20` | Irem GA20 | MAME | BSD-3-Clause |
| `huc6280` | HuC6280 PSG | MAME | BSD-3-Clause |
| `k051649` | K051649 / K052539 (SCC / SCC+) | MAME | BSD-3-Clause |
| `k053260` | Konami K053260 | MAME | BSD-3-Clause |
| `k054539` | Konami K054539 | MAME | BSD-3-Clause |
| `mikey` | Atari Lynx Mikey | libvgm | MIT |
| `multipcm` | Yamaha MultiPCM | MAME | BSD-3-Clause |
| `nes_apu` | NES APU | [JSNES](https://github.com/bfirsh/jsnes), via Tetorica | Apache-2.0 |
| `nes_fds` | FDS expansion audio (includes `nes_apu`) | [fixNES](https://github.com/FIX94/fixNES), via Tetorica | MIT and Apache-2.0 |
| `upd7759` | NEC uPD7759 | MAME | BSD-3-Clause |
| `okim6258` | OKIM6258 | MAME | BSD-3-Clause |
| `okim6295` | OKIM6295 | MAME | BSD-3-Clause |
| `pokey` | POKEY | MAME | BSD-3-Clause |
| `qsound` | Capcom QSound | qsound-hle | BSD-3-Clause |
| `pwm` | PWM | MAME | BSD-3-Clause |
| `rf5c` | RF5C68 / RF5C164 | MAME | BSD-3-Clause |
| `saa1099` | SAA1099 | MAME | BSD-3-Clause |
| `scsp` | Sega/Yamaha SCSP (YMF292) | MAME | BSD-3-Clause |
| `segapcm` | SegaPCM | MAME | BSD-3-Clause |
| `sn76496` | SN76489 / SN76496 / T6W28 | MAME | BSD-3-Clause |
| `vsu` | Virtual Boy VSU | [Rustual Boy](https://github.com/emu-rs/rustual-boy) | MIT |
| `wonderswan` | WonderSwan | MAME, via Tetorica | BSD-3-Clause |
| `x1010` | Seta X1-010 | MAME | BSD-3-Clause |
| `ymf271` | Yamaha YMF271 | MAME | BSD-3-Clause |
| `ymz280b` | Yamaha YMZ280B | MAME | BSD-3-Clause |

See [third-party notices](https://github.com/h1romas4/chipstream/blob/main/crates/chipstream/THIRD_PARTY_NOTICES.md) for source revisions and
license terms.

Enable the formats and chips your application needs. Add `soundlog` as a
direct dependency when using its types, as in the examples below:

```toml
[dependencies]
chipstream = { version = "0.12", features = ["mdx", "xgm", "s98", "okim6258", "sn76496"] }
soundlog = { version = "0.23", features = ["mdx", "xgm", "s98"] }
```

Except for AY8910, if a VGM header declares one of these chips without its
feature enabled, sequencer construction returns
[`VgmSequencerError::FeatureDisabled`](sequencer::VgmSequencerError::FeatureDisabled).
Unsupported chips without implementations remain silent.

MDX playback with a supplied PDX requires `okim6258`, even when the song does
not use PCM notes. Without a PDX, FM-only playback does not require it.

## Sequencers

[`render()`](sequencer::VgmSequencer::render) returns stereo PCM at the configured
output rate. The final block can be shorter than requested. `Ok(None)` marks the end of
playback. The PCM is not clipped. Rendering can read ahead and allocate and
is not guaranteed real-time safe. Render ahead into a buffer and let the
audio device callback read from that buffer.

Rendering and seeking have finite limits on queued frames, native samples, and
estimated GB/NES clock work. Configure [`VgmRenderLimits`](sequencer::VgmRenderLimits)
with `set_render_limits` before playback; exceeding a limit fails the sequencer.
These limits do not cover construction or bound time spent in backends,
generators, or user callbacks.

[`position_frames()`](sequencer::VgmSequencer::position_frames) tracks the PCM
output timeline, not device playback. On all sequencers,
[`current_sample()`](sequencer::VgmSequencer::current_sample)
reports the underlying command position in 44.1 kHz samples, which can run
ahead of returned PCM. For VGM, it resets when a loop begins; MDX and XGM
generators handle their own loops without resetting it.

Render an uncompressed VGM containing a YM2151 with
[`VgmSequencer::from_vgm`](sequencer::VgmSequencer::from_vgm) (decompress VGZ first):

```rust,no_run
use chipstream::sequencer::{Chip, Instance, VgmSequencer};

let bytes = std::fs::read("song.vgm")?;
let mut player = VgmSequencer::from_vgm(bytes, 48_000, 512, Default::default())?;
player.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.5)?;
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

Render MDX with a PDX loaded by the host (requires `mdx` and `okim6258`):

```rust,no_run
# #[cfg(feature = "mdx")]
# {
use chipstream::sequencer::{Chip, Instance, MdxSequencer};

let mdx = std::fs::read("song.mdx")?;
let pdx = std::fs::read("song.pdx")?;
let mut player = MdxSequencer::from_mdx(mdx, Some(pdx), 48_000, 512, Default::default())?;
player.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.8)?;
player.set_chip_gain(Chip::Okim6258, Instance::Primary, 0.5)?;
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

Render an XGM v1 track (requires `xgm` and `sn76496`):

```rust,no_run
# #[cfg(feature = "xgm")]
# {
use chipstream::sequencer::XgmSequencer;

let xgm = std::fs::read("song.xgm")?;
let mut player = XgmSequencer::from_xgm(xgm, 48_000, 512, Default::default())?;
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

Render an S98 track (requires `s98` and the chip features used by the file):

```rust,no_run
# #[cfg(feature = "s98")]
# {
use chipstream::sequencer::S98Sequencer;

let s98 = std::fs::read("song.s98")?;
let mut player = S98Sequencer::from_s98(s98, 48_000, 512, Default::default())?;
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Custom command sources

For a custom command source, implement [`soundlog::VgmCommandGenerator`] and
pass it to [`VgmSequencer::from_generator`](sequencer::VgmSequencer::from_generator)
with a [`GeneratorConfig`](sequencer::GeneratorConfig) containing
the chip header. The sequencer creates a `VgmStream` with
[`VgmStream::from_generator`](soundlog::VgmStream::from_generator) internally.
Use [`from_generator_with_factories`](sequencer::VgmSequencer::from_generator_with_factories)
to replace backends.

Declare per-instance OKIM6258/OKIM6295 clock ranges, including
intermediate clock-byte values, and SN76489 stereo-mask use in the config:
the generator cannot be scanned ahead of playback.

By default, supported register, stereo mask, and chip ROM/RAM writes fail when
the target voice is absent. Set `GeneratorConfig::strict_chip_writes` to `false`
to ignore such writes. Validation happens during rendering, and an error
invalidates the sequencer. Unsupported commands and DAC streams that produce
no writes are not checked. AY8910 requires a registered factory even when
declared in the header. VGM, MDX, and XGM playback retain their existing behavior.

Either `EndOfData` or `Ok(None)` ends playback normally. The sequencer returns
any remaining PCM before `render()` returns `Ok(None)`. Return `Err` if
command generation fails. The generator handles its own loops, is called
synchronously, and may be read ahead. Single-pass generators do not support
checkpoints.

For checkpoint and seek support, use
[`from_generator_factory`](sequencer::VgmSequencer::from_generator_factory).
The factory must recreate the same command sequence every time. Restoration
replays the consumed commands without rendering audio, so generator side
effects may occur again.

This wait-only source demonstrates both constructors:

```rust
use chipstream::sequencer::{GeneratorConfig, VgmSequencer};
use soundlog::{ParseError, VgmCommandGenerator};
use soundlog::vgm::{VgmHeader, command::{VgmCommand, WaitSamples}};

#[derive(Debug)]
struct Source(Option<WaitSamples>);
impl VgmCommandGenerator for Source {
    fn next_command(&mut self) -> Result<Option<VgmCommand>, ParseError> {
        Ok(self.0.take().map(VgmCommand::WaitSamples))
    }
}
let config = || GeneratorConfig {
    header: VgmHeader {
        ym2151_clock: 4_000_000,
        ..Default::default()
    },
    ..Default::default()
};
let source = || Source(Some(WaitSamples(441)));
let mut player = VgmSequencer::from_generator(Box::new(source()), config(), 48_000, 512)?;
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}

let factory = move || -> Result<Box<dyn VgmCommandGenerator>, ParseError> {
    Ok(Box::new(source()))
};
let mut player = VgmSequencer::from_generator_factory(factory, config(), 48_000, 512)?;
let checkpoint = player.checkpoint()?;
let block = player.render()?;
player.restore_checkpoint(&checkpoint)?;
assert_eq!(player.render()?, block);
# Ok::<(), Box<dyn std::error::Error>>(())
```

#### Custom generator stream limits

Set [`GeneratorStreamLimits`](sequencer::GeneratorStreamLimits) in
`GeneratorConfig` to control the internal VGM stream's command, DAC expansion,
and data-block budgets:

```rust
use chipstream::sequencer::{GeneratorConfig, GeneratorStreamLimits, StreamWorkLimits};

let config = GeneratorConfig {
    stream_limits: GeneratorStreamLimits {
        work_limits: Some(StreamWorkLimits {
            max_burst: 200_000,
            ..Default::default()
        }),
        max_data_block_size: 16 * 1024 * 1024,
        ..Default::default()
    },
    ..Default::default()
};
# let _ = config;
```

Defaults:

- Work: 150,000 shared command and DAC-step units, replenished at 1,000,000
  units per second of source time.
- Data blocks: 32 MiB of payloads, decoded data, and per-block metadata. This
  is an accounting budget, not an exact heap-memory measurement.

`None` disables an optional limit; a zero burst rejects all work. Exceeding a
limit stops playback with a parsing error. Limits also apply to duration scans
and checkpoint reconstruction.

MDX, S98, and XGM source generators have separate work limits. External
generators can still block inside `next_command`. The soundlog input-buffer
limit applies only to chunk-fed input.

For other sequencers, call `set_stream_work_limits` before rendering or seeking
to configure the VGM stream's work budget. This does not replace the source
generator's own limits.

#### Custom generator loop boundaries and fade

For loop-boundary fades, share a fresh
[`GeneratorLoopMarker`](sequencer::GeneratorLoopMarker) between the generator
and `GeneratorConfig`. The generator controls looping, reports the boundary
in absolute 44,100 Hz samples before the stream passes it, and continues
generating commands for the fade. A natural ending may stop the fade early.
Marker observation may precede PCM output and is not a device playback position.

```rust
use std::time::Duration;
use chipstream::sequencer::{GeneratorConfig, GeneratorLoopMarker, VgmSequencer};
use soundlog::{ParseError, VgmCommandGenerator};
use soundlog::vgm::command::{VgmCommand, WaitSamples};

#[derive(Debug)]
struct Source {
    marker: GeneratorLoopMarker,
    step: u8,
}
impl VgmCommandGenerator for Source {
    fn next_command(&mut self) -> Result<Option<VgmCommand>, ParseError> {
        let command = match self.step {
            0 => Some(WaitSamples(441).into()),
            1 => {
                self.marker.mark(441)?;
                Some(WaitSamples(441).into())
            }
            _ => None,
        };
        self.step += 1;
        Ok(command)
    }
}
let marker = GeneratorLoopMarker::default();
let source_marker = marker.clone();
let factory = move || -> Result<Box<dyn VgmCommandGenerator>, ParseError> {
    Ok(Box::new(Source { marker: source_marker.clone(), step: 0 }))
};
let config = GeneratorConfig {
    loop_marker: Some(marker),
    fadeout: Some(Duration::from_millis(10)),
    ..Default::default()
};
let mut player = VgmSequencer::from_generator_factory(factory, config, 44_100, 128)?;
let checkpoint = player.checkpoint()?;
while player.render()?.is_some() {}
assert_eq!(player.fade_start_frame(), Some(441));
player.restore_checkpoint(&checkpoint)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

The factory must use that same marker for each reconstructed generator.
Restoration clears the marker and replays the generator, so notifications and
other generator side effects can occur again. Use a fresh marker and generator
for each player or [`measure_generator_duration_frames`](sequencer::measure_generator_duration_frames)
scan. Duration scanning does not validate chip configuration or writes.

#### Execution notifications

Custom generators can report typed source positions using
[`execution_event_channel`](sequencer::execution_event_channel) and
[`VgmSequencer::on_execution`](sequencer::VgmSequencer::on_execution).
Register the receiver before rendering, seeking, or creating checkpoints, and
reuse its sender in every generator created by the factory.

```rust
use chipstream::sequencer::{
    execution_event_channel, ExecutionEventSender, GeneratorConfig, VgmSequencer,
};
use soundlog::{ExecutionEvent, ParseError, VgmCommandGenerator};
use soundlog::vgm::command::{VgmCommand, WaitSamples};

#[derive(Debug)]
struct Source {
    events: ExecutionEventSender<usize>,
    done: bool,
}
impl VgmCommandGenerator for Source {
    fn next_command(&mut self) -> Result<Option<VgmCommand>, ParseError> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        self.events.send(ExecutionEvent { sample: 0, data: 42 })
            .map_err(|error| ParseError::GeneratorError(Box::new(error)))?;
        Ok(Some(WaitSamples(441).into()))
    }
}
let (sender, receiver) = execution_event_channel();
let factory = move || -> Result<Box<dyn VgmCommandGenerator>, ParseError> {
    Ok(Box::new(Source { events: sender.clone(), done: false }))
};
let mut player = VgmSequencer::from_generator_factory(
    factory, GeneratorConfig::default(), 48_000, 128,
)?;
player.on_execution(receiver, |frame, event| {
    println!("output frame {frame}: source position {}", event.data);
})?;
while player.render()?.is_some() {}
# Ok::<(), Box<dyn std::error::Error>>(())
```

Events use nondecreasing absolute 44,100 Hz `u32` source samples (about 27 hours
maximum). Send them synchronously before their source time is consumed: late
events or more than 4096 pending events fail playback. Same-sample events keep
their order; ordering relative to chip-write callbacks is unspecified.

Callbacks receive output frames before `render` returns, not device playback
positions. Final-frame events are delivered even without a final PCM block;
later events are discarded. Seeking discards events before the target, but
retains those at it. Checkpoints preserve pending events and suppress replayed
notifications, but not other generator side effects or external callback state.

With the `mdx` feature, `MdxSequencer::on_execution` follows these rules and
reports track and command indices. MDX tracks the generated position even
without a callback, returning `MdxConvertError::SamplePositionOverflow` on
overflow.

### Playback options

The sequencers accept options at construction; their defaults request one
traversal without fading. VGM header loop base and modifier values may change
the effective number of traversals. Use [`PlaybackOptions`](sequencer::PlaybackOptions)
to set the loop count and fade duration. `max_document_commands` also controls
the retained command limit when the MDX, S98, and XGM playback constructors
parse their input (default one million; `None` disables the limit). It does not
apply to already parsed documents or VGM streaming playback:

```rust,no_run
use std::time::Duration;
use chipstream::sequencer::{PlaybackOptions, VgmSequencer, VgmSequencerOptions};
# #[cfg(feature = "mdx")]
use chipstream::sequencer::{MdxSequencer, MdxSequencerOptions};
# #[cfg(feature = "mdx")]
use soundlog::mdx::package::MdxPackage;
# #[cfg(feature = "xgm")]
use chipstream::sequencer::{XgmSequencer, XgmSequencerOptions};

let playback = PlaybackOptions {
    loop_count: Some(2),
    fadeout: Some(Duration::from_secs(2)),
    ..Default::default()
};
let vgm = VgmSequencer::from_vgm(
    std::fs::read("song.vgm")?,
    48_000,
    512,
    VgmSequencerOptions { playback, ..Default::default() },
)?;
# #[cfg(feature = "mdx")]
# {
let package = MdxPackage::parse_owned(std::fs::read("song.mdx")?, None)?;
let mdx = MdxSequencer::new(
    package,
    48_000,
    512,
    MdxSequencerOptions { playback, ..Default::default() },
)?;
# }
# #[cfg(feature = "xgm")]
# {
let xgm_bytes = std::fs::read("song.xgm")?;
let xgm = XgmSequencer::from_xgm(
    xgm_bytes,
    48_000,
    512,
    XgmSequencerOptions { playback, track: 0, ..Default::default() },
)?;
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

For VGM, [`VgmSequencerOptions`](sequencer::VgmSequencerOptions) can also override the header's `loop_base` and
`loop_modifier`; `None` preserves the respective header value.
Its `pwm_compatibility` option enables a malformed-rip workaround by default;
set it to `false` to disable the heuristic. For generator sources, configure
the same setting using [`GeneratorConfig`](sequencer::GeneratorConfig).

For VGM, [`new`](sequencer::VgmSequencer::new) accepts a parsed document,
while [`from_vgm`](sequencer::VgmSequencer::from_vgm) accepts file bytes.
Both have `_with_factories` variants for custom chip factories.

`None` allows unlimited looping, subject to resource limits. MDX, S98 and XGM
default to a 20-minute source-time limit per traversal; their `max_duration`
options adjust or disable it. The limit resets at song-loop boundaries. MDX
waits for all active tracks to loop or end; finite nested repeats do not reset it.
XGM track indices are zero-based.

S98 and XGM sample positions accumulate across loops, including unlimited
loops. Beyond `u32::MAX` samples (about 27 hours at 44.1 kHz), they return
`S98PlaybackError::TimeOverflow` and `ParseError::DataInconsistency` respectively.

The caller resolves PDX files; omitting PDX disables MDX PCM playback.

[`measure_vgm_duration_frames`](sequencer::measure_vgm_duration_frames),
[`measure_mdx_duration_frames`], and [`measure_xgm_duration_frames`] use their
sequencers' options and return [`PlaybackDuration::Finite`](sequencer::PlaybackDuration::Finite),
`Unbounded`, or `Unknown`. An MDX loop exceeding the scan limit or a duration
exceeding `u32::MAX` output frames is `Unknown`; these limits do not affect playback.

### External ROMs

External ROMs are supplied as `ExternalRom` entries in
`VgmSequencerOptions`, `S98SequencerOptions`, or `GeneratorConfig` before
construction. Each entry identifies a ROM kind and chip instance. ROM files
are not bundled or automatically discovered. VGM ROM blocks are not scanned
in advance and can replace the supplied contents during playback.
Use `ExternalRom::new(kind, instance, bytes)` with a byte slice, `Vec<u8>`,
or `Arc<[u8]>`; borrowed bytes are copied.

Registered chip backends must implement `SoundChip::set_external_rom` for
the requested kind or construction fails. When an external YMF278B ROM is
supplied, later VGM ROM blocks replace the backend's ROM as playback progresses.

Backends supporting checkpoints must include their external ROM contents in
their snapshots. Other Yamaha external-memory VGM blocks, including YM2608
ADPCM-B and YMF278B RAM, are not routed to registered backends.

### Seeking

Use [`checkpoint()`](sequencer::VgmSequencer::checkpoint) and
[`seek_to_frame()`](sequencer::VgmSequencer::seek_to_frame) to seek to an
absolute output PCM frame at or after the checkpoint, counting across loops.
The next `render()` starts exactly there. Soundlog's
[`seek_to_sample()`](soundlog::VgmStream::seek_to_sample) instead follows the
command timeline and may overshoot a wait.

Checkpoints belong to their sequencer and require source and backend support.
A failed restore invalidates the sequencer; cancellation leaves it at the
reached position. Skipped write notifications are discarded, and the host
should discard audio queued for the old position.

### Gain control

All sequencers provide [`set_chip_gain`](sequencer::VgmSequencer::set_chip_gain)
for the post-resampling gain of a chip instance. Use
[`output_layout`](sequencer::VgmSequencer::output_layout) and
[`set_output_gains`](sequencer::VgmSequencer::set_output_gains) for its native outputs.

For example, YM2203 uses `[Fm, SsgChannel(0), SsgChannel(1),
SsgChannel(2)]`; YM2608 and YM2610(B) use `[FmAdpcmLeft, FmAdpcmRight,
SsgMixed]`. These are backend outputs, not necessarily individual sound
channels.

Gains multiply the existing matrix and header levels, preserving VGM stereo
masks. Output-gain changes affect newly captured samples; buffered audio and
resampler history retain their previous levels. Chip gain also affects unmixed
buffered PCM, but not audio already mixed during a seek. Neither gain controls
physical hardware audio.

### Native-output and stereo-group effects

All sequencers can process each native output before matrix routing
and apply stereo effects to groups of routed outputs before resampling:

```rust,no_run
use chipstream::audio::{Gain, StereoBalance};
use chipstream::sequencer::{Chip, Instance, VgmSequencer};

let bytes = std::fs::read("song.vgm")?;
let mut player = VgmSequencer::from_vgm(bytes, 48_000, 512, Default::default())?;
// YM2608 layout: [FmAdpcmLeft, FmAdpcmRight, SsgMixed]
let ssg = player.add_output_effect(
    Chip::Ym2608,
    Instance::Primary,
    2,
    Gain::new(0.8)?,
)?;
player.set_output_pan(Chip::Ym2608, Instance::Primary, 2, Some(-0.5))?;
let fm = player.create_output_group(Chip::Ym2608, Instance::Primary, &[0, 1])?;
let balance = player.add_group_effect(&fm, StereoBalance::new(0.0)?)?;

// Between render calls, update parameters using the typed handles.
player.effect_mut(&ssg)?.set_gain(0.6)?;
player.effect_mut(&balance)?.set_balance(0.3)?;
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

[`NativeEffect`](audio::NativeEffect) processes one output's `f32` samples in native backend units,
at the current native rate. Output effects run before gain, pan, and matrix
routing. A group sums its routed outputs and applies its [`StereoEffect`](audio::StereoEffect) chain.
Ungrouped outputs use the ordinary mix.

An output can belong to at most one group. Removing a group removes its
effects; [`move_effect`](sequencer::VgmSequencer::move_effect) and
[`remove_effect`](sequencer::VgmSequencer::remove_effect) manage individual effects.

Pan is linear from -1 (left) to 1 (right), with both sides at full level at
zero. `None` restores the original routing; explicit pan can route a
left- or right-only output to either side. VGM channel masks apply before
group effects, and backend stereo mutes apply afterward. Group effects can
produce audio on either side.

Effects must be `Clone + 'static`; cloning must independently capture all
parameters and processing state for checkpoints. Restoring a checkpoint
requires the same groups and effect order; it restores their state and pan.
After a checkpoint restore or rendering error, create a new sequencer; playback
and further restoration cannot continue on the failed sequencer.

Stereo effects must preserve frame count and sample rate. Errors and non-finite
output fail rendering. Effect tails are truncated at the source's end.

For custom stereo effects, [`StereoBlock::try_transform`](audio::StereoBlock::try_transform) uses a reusable
scratch buffer and leaves the block unchanged on error:

```rust
use chipstream::audio::{AudioError, StereoBlock, StereoEffect};

#[derive(Clone, Default)]
struct SwapChannels {
    scratch: Vec<[f32; 2]>,
}

impl StereoEffect for SwapChannels {
    fn process(&mut self, block: &mut StereoBlock) -> Result<(), AudioError> {
        block.try_transform(&mut self.scratch, |frames| {
            for frame in frames {
                frame.swap(0, 1);
            }
            Ok(())
        })
    }
}
```

Mutate effects between `render` calls with exclusive sequencer access. Changes
affect newly captured PCM, not buffered audio or resampler history. Effects do
not control physical hardware.

### Write callbacks and filters

![Chip write observation, filtering, and backend selection](https://raw.githubusercontent.com/h1romas4/chipstream/main/crates/chipstream/assets/write-control-flow.svg)

For a keyboard display, use tracked `KeyOn` and `KeyOff` events to maintain
channel state and `KeyOn` tone frequency, when present, to select a key. The
events describe the original writes, so a muted channel can still appear active.

All sequencers expose [`chip_instances`](sequencer::VgmSequencer::chip_instances)
and typed write callbacks.
Register them with [`on_write`](sequencer::VgmSequencer::on_write)
and state tracking with [`track_state`](sequencer::VgmSequencer::track_state) before
rendering:

```rust,no_run
use chipstream::sequencer::{Instance, StateEvent, VgmSequencer};
use soundlog::chip::{Ym2151Spec, state::Ym2151State};

let bytes = std::fs::read("song.vgm")?;
let mut player = VgmSequencer::from_vgm(bytes, 48_000, 512, Default::default())?;
player.track_state::<Ym2151State>(Instance::Primary, 3_579_545.0)?;
player.on_write(|instance, spec: Ym2151Spec, sample, events| {
    if let Some(events) = events {
        for event in events {
            if let StateEvent::KeyOn { channel, tone } = event {
                println!(
                    "{instance:?} sample {sample}: channel {channel} at {:?}",
                    tone.freq_hz
                );
            }
        }
    }
});
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

Callbacks receive the instance, typed write, output-frame position, and
optional state changes. They run synchronously during `render`, not when
the audio device plays the corresponding frames. Unlike soundlog's write
callbacks, their timestamps are on the PCM output timeline.

For SN76489, state tracking uses the VGM header's clock-divider and zero-period
settings. [`track_state_with_voice_clocks`](sequencer::VgmSequencer::track_state_with_voice_clocks) also accounts for per-instance
extra-header clock overrides. `track_state` returns an error for an absent
instance; `track_state_with_voice_clocks` returns the number of matching voices
and allows zero for optional bulk registration.

All sequencers support [`on_state_change`](sequencer::VgmSequencer::on_state_change)
with [`track_state_with_voice_clocks`](sequencer::VgmSequencer::track_state_with_voice_clocks).
When using state-change callbacks,
check [`take_state_event_overflow()`](sequencer::VgmSequencer::take_state_event_overflow) after
rendering. Overflow or a seek can leave a display built from event history
out of sync.

All sequencers provide [`filter_write`](sequencer::VgmSequencer::filter_write) to transform a typed register write before
it reaches the chip, including external chip backends:

```rust,no_run
use chipstream::sequencer::{Instance, VgmSequencer};
use soundlog::chip::Ym2151Spec;

let bytes = std::fs::read("song.vgm")?;
let mut player = VgmSequencer::from_vgm(bytes, 48_000, 512, Default::default())?;
player.filter_write(|instance, mut write: Ym2151Spec, _frame| {
    if instance == Instance::Primary && write.register == 0x20 {
        write.value &= 0x3f;
    }
    write
});
while let Some(block) = player.render()? {
    // Send block.frames() to the host.
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

A filter returns one write of the same type. Another filter for that type
replaces it; callbacks and state trackers still see the original writes.
Filters may execute ahead of returned audio, without global ordering across
voices, and cannot change already generated audio or queued hardware events.
[`ChannelMuteTracker`](sequencer::channel_mute::ChannelMuteTracker) and
[`ChannelMutePolicy`](sequencer::channel_mute::ChannelMutePolicy) provide
chip-specific channel grouping and write muting with application-defined
selection. Install the policy with [`set_channel_mute`](sequencer::VgmSequencer::set_channel_mute);
it runs after the typed filter and supports external backends. For native
VSU, HuC6280, POKEY, Game Boy DMG, and NES APU output muting, wrap the
software backend in [`MutedChip`](chip::MutedChip).
Write-based mute changes do not rewrite existing chip registers.

[`StandardChannelMute`](sequencer::channel_mute::StandardChannelMute) supplies
an optional shared mute/solo policy. Multiple solos apply across all supported
chips and instances; eligible solos override manual mutes.

```rust
use std::sync::Arc;
use chipstream::sequencer::{Chip, Instance, VgmSequencer};
use chipstream::sequencer::channel_mute::StandardChannelMute;

fn install_mute(player: &mut VgmSequencer<'_>) -> Arc<StandardChannelMute> {
    let mute = Arc::new(StandardChannelMute::default());
    mute.set_muted(&Chip::Ym2151, Instance::Primary, 0, true);
    player.set_channel_mute(Some(mute.clone()));
    mute
}
```

Filter closure state is not part of checkpoints. The caller must restore it
before restoring or seeking; seeking calls the filter while advancing. The
caller must likewise snapshot and restore channel-mute tracking separately;
mute selections need not be rolled back.

## Chips

Use soundlog's chip-specific `*Spec` values with [`SoundChip::write`](chip::SoundChip::write):

```rust
use chipstream::chip::{SoundChip, YmfmChip};
use soundlog::chip::{Chip, Ym2151Spec};

let mut chip = YmfmChip::new(Chip::Ym2151, 4_000_000)?;
chip.write(Ym2151Spec { register: 0x20, value: 0xc7 })?;
let mut samples = vec![0_i32; chip.channels() * 256];
chip.generate(&mut samples)?;
# Ok::<(), chipstream::chip::ChipError>(())
```

Backends with addressable sample memory accept ROM and RAM writes separately
through [`SoundChip::write_rom`](chip::SoundChip::write_rom) and
[`SoundChip::write_ram`](chip::SoundChip::write_ram).

The [`chip`](chip) module provides these `SoundChip` implementations. Optional
features are disabled by default.

| Implementation | Required feature |
| --- | --- |
| [`YmfmChip`](chip::YmfmChip) | Always available |
| [`Ay8910`](chip/struct.Ay8910.html) | `ay8910` |
| [`C140`](chip/struct.C140.html) | `c140` |
| [`C352`](chip/struct.C352.html) | `c352` |
| [`Es5503`](chip/struct.Es5503.html) | `es5503` |
| [`Es550x`](chip/struct.Es550x.html) | `es550x` |
| [`Ga20`](chip/struct.Ga20.html) | `ga20` |
| [`GbDmg`](chip/struct.GbDmg.html) | `gb_dmg` |
| [`Huc6280`](chip/struct.Huc6280.html) | `huc6280` |
| [`K051649`](chip/struct.K051649.html) | `k051649` |
| [`K053260`](chip/struct.K053260.html) | `k053260` |
| [`K054539`](chip/struct.K054539.html) | `k054539` |
| [`Mikey`](chip/struct.Mikey.html) | `mikey` |
| [`MultiPcm`](chip/struct.MultiPcm.html) | `multipcm` |
| [`NesApu`](chip/struct.NesApu.html) | `nes_apu` |
| [`Okim6258`](chip/struct.Okim6258.html), [`Okim6258Stream`](chip/struct.Okim6258Stream.html) | `okim6258` |
| [`Okim6295`](chip/struct.Okim6295.html) | `okim6295` |
| [`Pokey`](chip/struct.Pokey.html) | `pokey` |
| [`Pwm`](chip/struct.Pwm.html) | `pwm` |
| [`Qsound`](chip/struct.Qsound.html) | `qsound` |
| [`Rf5c`](chip/struct.Rf5c.html) | `rf5c` |
| [`Saa1099`](chip/struct.Saa1099.html) | `saa1099` |
| [`Scsp`](chip/struct.Scsp.html) | `scsp` |
| [`SegaPcm`](chip/struct.SegaPcm.html) | `segapcm` |
| [`Sn76496`](chip/struct.Sn76496.html) | `sn76496` |
| [`Upd7759`](chip/struct.Upd7759.html) | `upd7759` |
| [`Vsu`](chip/struct.Vsu.html) | `vsu` |
| [`WonderSwan`](chip/struct.WonderSwan.html) | `wonderswan` |
| [`X1010`](chip/struct.X1010.html) | `x1010` |
| [`Ymf271`](chip/struct.Ymf271.html) | `ymf271` |
| [`Ymz280b`](chip/struct.Ymz280b.html) | `ymz280b` |

The `nes_fds` feature adds FDS expansion audio to `NesApu`. T6W28 playback
uses an internal implementation under `sn76496`; it is not a public chip type.

`Okim6258` models direct writes with a single-byte latch. VGM DAC streams use
`Okim6258Stream` for ordered byte delivery.
VGM software playback applies a 20 Hz high-pass filter to the decoded output
to reduce DC-related clicks; direct chip use and MDX playback are unchanged.
The same mono filter is available independently as [`audio::DcBlocker`](audio::DcBlocker).

See its API documentation for queue, underrun, and stop behavior.
[`Okim6258Adpcm`] provides the 12-bit predictor and encoder separately.

### External chip backends

Implement [`SoundChip`](chip::SoundChip) and register it with a
[`ChipFactoryRegistry`](sequencer::ChipFactoryRegistry). Pass the registry to
[`from_vgm_with_factories`](sequencer::VgmSequencer::from_vgm_with_factories),
[`new_with_factories`](sequencer::VgmSequencer::new_with_factories), or the
corresponding [`MdxSequencer`] constructor.

| Factory API | Behavior |
| --- | --- |
| [`register`](sequencer::ChipFactoryRegistry::register) | Replace the factory for a chip type. Unregistered types use their built-in backend, if available. |
| [`register_optional`](sequencer::ChipFactoryRegistry::register_optional) | Return `Ok(None)` to select the built-in backend for an instance. Errors propagate. |
| [`register_fallback`](sequencer::ChipFactoryRegistry::register_fallback) | Handle instances declined by an existing factory. Errors propagate. |
| [`ChipFactoryConfig`](sequencer::ChipFactoryConfig) | Supplies the chip, instance, effective clock, output rate, and chip-specific settings. |

Factories receive VRC7, YM3438, YM2164, YM3812 stereo, and K052539 settings
with effective per-instance clocks, including secondary extra-header overrides.
The sequencer applies YM3812 stereo routing to backend outputs. VRC7 uses
ymfm's DS1001 approximation, substitute instruments, and shared nine-channel
OPLL behavior.

#### AY8910 and YM2149 factories

| API / setting | Behavior |
| --- | --- |
| Default | AY8910 has no default backend: unregistered sources remain silent; a registered factory that declines an instance causes an error. |
| [`register_native_ay8910`], [`register_native_ay8910_fallback`] | Opt into native AY-3-8910/8912/8913 playback; requires the `ay8910` feature. See [`Ay8910`] for details. |
| [`register_ym2149`](sequencer::ChipFactoryRegistry::register_ym2149), [`register_ym2149_fallback`](sequencer::ChipFactoryRegistry::register_ym2149_fallback) | Opt into the YM2149 approximation. |
| [`create_native_ay8910`](https://docs.rs/chipstream/latest/chipstream/sequencer/fn.create_native_ay8910.html), [`create_ym2149`](sequencer::create_ym2149) | Validate source settings and create a backend inside a per-instance factory. Native AY requires `ay8910`. |
| VGM stereo masks | YM2149's three outputs support per-channel masks. ZX stereo initially routes A left, B center, and C right; a subsequent mask replaces that routing. ZX stereo requires three separate channel outputs. |

#### Backend requirements

| Requirement | Details |
| --- | --- |
| Chip type and clock | The backend must report the configured chip type and clock. |
| Native output | `generate()` supplies samples; YMFM replacements must match the output counts below. Hardware audio must be mixed separately from host PCM. |
| Checkpoints | Implement `save_state()` and `restore_state()`. Scheduled backends must also opt into `supports_checkpoint`; DAC-interrupting backends cannot currently use checkpoints. See [`SoundChip`](chip::SoundChip) and [`ScheduledChip`](chip::ScheduledChip). |

YMFM-backed chip types can be replaced individually:

| Chip type | Native outputs per frame |
|---|---:|
| `Ym2413` | 2 |
| `Ym2151` | 2 |
| `Ym2203` | 4 |
| `Ym2608` | 3 |
| `Ym2610b` | 3 |
| `Ym2612` | 2 |
| `Ym3526` | 1 |
| `Y8950` | 1 |
| `Ym3812` | 1 |
| `Ymf262` | 4 |
| `Ymf278b` | 6 |

#### VGM output balancing

These gains apply to built-in and custom backends:

| Output | Gain |
|---|---:|
| C352, YMZ280B, YMF271, QSound | 2.0 |
| SN76489, MultiPCM | 0.5 |
| YM2203 SSG | 0.25 |
| YM2608/YM2610(B) SSG | 0.375 |

When the VGM declares a YM2612, other chip levels are additionally multiplied
by 2/3 while the YM2612 level remains unchanged.
VGM header volume settings, `set_chip_gain`, and `set_output_gains` multiply
these levels.

### NDSIF scheduled output

Use `chipstream-ndsif` for hardware-backed chip adapters and routing. Hardware
audio is emitted by the physical device and must be mixed separately from
host PCM. See the `chipstream-ndsif` README for supported chips and examples.

## Audio processing

For example, the following code mixes a YM2203's four native outputs into
stereo, then resamples and adds them to a stereo bus. It centers FM and pans
SSG channels A and B left and right, respectively:

```rust
use chipstream::audio::{ChipCapture, StereoBlock, StereoMatrix, StereoMixer, StereoResampler};
use chipstream::chip::{SampleRate, SoundChip, YmfmChip};
use soundlog::chip::{Chip, Ym2203Spec};

let chip = YmfmChip::new(Chip::Ym2203, 4_000_000)?;
let native_rate = chip.sample_rate();
let mut capture = ChipCapture::new(chip);
for (register, value) in [(0, 0x24), (1, 0x01), (2, 0x90), (3, 0x01),
                          (7, 0x3c), (8, 0x0f), (9, 0x0f)] {
    capture.chip_mut().write(Ym2203Spec { register, value })?;
}
let scale = 1.0 / 32768.0;
let matrix = StereoMatrix::new(vec![
    [scale, scale], // FM
    [scale, 0.0],   // SSG A
    [0.0, scale],   // SSG B
    [scale, scale], // SSG C
])?;
let mut src = StereoResampler::new(48_000, native_rate, native_rate, 4096)?;

let mut samples = [0; 4 * 4096];
let native = capture.capture(&mut samples)?;
# assert!(native.samples().chunks_exact(4).any(|frame| frame[1] != 0 && frame[2] != 0));
let stereo = matrix.convert(&native)?;
# assert!(stereo.frames().iter().any(|frame| frame[0] != frame[1]));
let converted = src.process(&stereo)?;
let tail = src.finish()?; // Drain once at the end of the stream.
# assert!(converted.frames().iter().chain(tail.frames())
#     .any(|frame| frame[0] != 0.0 && frame[1] != 0.0));
for block in [converted, tail] {
    let mut bus = StereoBlock::silence(SampleRate::from_hz(48_000), block.frames().len())?;
    StereoMixer::mix(&mut bus, &block, 1.0)?;
    // Send bus.frames() to the host.
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

The coefficients control routing and scaling; mixing does not clip. Mix
additional stereo sources into the bus after aligning their rates and frame
counts. [`Gain`](audio::Gain) and [`StereoBalance`](audio::StereoBalance) provide additional processing.

## VGM compatibility

The following VGM header settings have partial software playback support:

| Header setting | Supported | Limitation |
|---|---|---|
| VGM 1.00 / 1.01 FM clock | YM2612 / YM2151 inferred from the clock value | Does not inspect commands; unusual clocks may select the wrong chip. The YM2413 instance is retained. |
| YM2413 VRC7 clock flag | DS1001 approximation | Uses ymfm's substitute instruments rather than the original VRC7 instruments. |
| AY flags (`0x79`) | ZX stereo and YM2149 clock division | The provided AY backends reject raw and discrete output modes. AY playback requires an explicitly registered backend. |
| YM2203 / YM2608 SSG flags (`0x7A` / `0x7B`) | Passed to custom factories | The built-in YMFM backend does not apply these flags. |
| OKIM6258 flags (`0x94`) | Clock division and output precision | 3-bit ADPCM is decoded as 4-bit; native 3-bit decoding is not supported. |

## Build

For `wasm32-unknown-unknown` and `wasm32-wasip1` targets, see the
[ymfm-sys build instructions](https://crates.io/crates/ymfm-sys#user-content-building).

## License

BSD-3-Clause License

## Third-party notices

See [THIRD_PARTY_NOTICES.md](https://github.com/h1romas4/chipstream/blob/main/crates/chipstream/THIRD_PARTY_NOTICES.md) for implementation
attributions and licenses. Distributors should also review the licenses of
transitive dependencies.

[`MdxSequencer`]: https://docs.rs/chipstream/latest/chipstream/sequencer/struct.MdxSequencer.html
[`measure_mdx_duration_frames`]: https://docs.rs/chipstream/latest/chipstream/sequencer/fn.measure_mdx_duration_frames.html
[`measure_xgm_duration_frames`]: https://docs.rs/chipstream/latest/chipstream/sequencer/fn.measure_xgm_duration_frames.html
[`Okim6258Adpcm`]: https://docs.rs/chipstream/latest/chipstream/chip/struct.Okim6258Adpcm.html
[`Ay8910`]: https://docs.rs/chipstream/latest/chipstream/chip/struct.Ay8910.html
[`register_native_ay8910`]: https://docs.rs/chipstream/latest/chipstream/sequencer/struct.ChipFactoryRegistry.html#method.register_native_ay8910
[`register_native_ay8910_fallback`]: https://docs.rs/chipstream/latest/chipstream/sequencer/struct.ChipFactoryRegistry.html#method.register_native_ay8910_fallback
