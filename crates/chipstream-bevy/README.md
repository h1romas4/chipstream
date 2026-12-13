# chipstream-bevy

`chipstream-bevy` integrates chipstream playback with Bevy. It loads VGM and
MDX songs, mixes multiple song instances and independent YM2151 effect chips,
and produces one audio stream. Rendering runs on a worker, not in the audio
decoder. Native output uses Bevy Audio; browser output uses an AudioWorklet.

## Native setup and playback

Use Bevy 0.20.1 and this crate from the repository. For an application whose
manifest is at the repository root:

```toml
[dependencies]
bevy = { version = "0.20.1", default-features = false, features = ["std", "bevy_asset", "bevy_audio"] }
chipstream-bevy = { path = "crates/chipstream-bevy" }
```

Add `ChipstreamPlugin` after Bevy's asset and audio plugins. The following
example loads uncompressed VGM bytes directly, starts playback and drains
worker events. Press Ctrl-C to exit.

```rust,no_run
use std::{error::Error, fs};
use bevy::{audio::AudioPlugin, prelude::*};
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin};

#[derive(Resource)]
struct Song(ChipSong);

fn start(song: Res<Song>, mut audio: ResMut<Chipstream>) {
    match audio.play(&song.0, 0.25) {
        Ok(channel) => println!("queued {channel:?}"),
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

`play` returns a `SongChannel` identifying one song instance; it is not a
sound-chip channel. Initialization is asynchronous: `PlaybackEvent::Started`
confirms success, and `PlaybackEvent::Error` reports failures. `Finished` and
`Stopped` describe rendering rather than device playback. Drain `try_event`
regularly: the event queue is unbounded. Commands use a bounded queue and can
return `ControlError::QueueFull`; retry when appropriate.

For per-channel muting, install a `ChannelMutePolicy` with
`SequencerAccess::set_channel_mute` in `play_configured`. Write-based muting
affects future register writes, not notes already active. For native chips that
require an output mask, use `play_configured_with_factories` to register
`MutedChip` backends before the sequencer is constructed. Both setup closures
run on the render worker; drain asynchronous errors as usual.

For VGM playback with custom loop counts or fade-out, construct the song with
`ChipSong::vgm_with_options` and `chipstream::sequencer::VgmSequencerOptions`.
The options apply separately to every instance started from that song.

## Browser setup

On `wasm32-unknown-unknown`, use Bevy without its `audio` or `bevy_audio`
feature. Bevy Audio currently uses a different CPAL version whose Wasm exports
conflict with the AudioWorklet backend. For example:

```toml
[dependencies]
bevy = { version = "0.20.1", default-features = false, features = ["2d"] }
chipstream-bevy = { path = "../chipstream/crates/chipstream-bevy" }
```

Create a `WebAudio` handle and insert it before the plugin:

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
later Bevy update. It starts or resumes output; `pause()` preserves queued
audio. `shutdown()` permanently stops this handle and its worker without
blocking. After shutdown, create a new application and handle to restart.
Dropping the `Chipstream` resource also stops the worker.

Worklet initialization is asynchronous. Check `WebAudio::try_error()`
regularly as well as `Chipstream::try_event()`: a successful `start()` only
means initialization was requested. While the output callback is running,
five seconds without render progress is reported as a worker failure; browser
throttling can also cause this warning. An initialization error after the
worklet has taken the PCM queue requires a new application and handle.

The browser build requires WebAssembly atomics and shared memory, a rebuilt
standard library, and an atomics-compatible C++ sysroot. Serve the page in a
secure, cross-origin-isolated context with COOP/COEP headers. The browser
must support Web Workers, shared WebAssembly memory and AudioWorklet.
`wasm_thread` starts a blob-backed module worker and resolves the
wasm-bindgen shim URL from the JavaScript stack; the deployment's CSP and
bundler must permit this. The worklet consumes a bounded lock-free PCM queue
and inserts silence on underrun; sequencing remains on the worker. The queue
holds four 256-frame blocks. CPAL may allocate its scratch buffer on the first
callback or when the browser's callback size increases, so the complete
AudioWorklet path is not allocation-free.

## Loading songs

Bevy's `AssetServer` can load `.vgm`, `.mdx`, and `.MDX` as `ChipSong`.
Wait for the asset to load before calling `play`, and check `LoadState::Failed`
for errors. See `mdx_asset_loading` for a complete example.

MDX files may name a PDX file. The loader uses its final path component, in
the MDX's directory and asset source. It tries the exact name first, then
`.pdx` and `.PDX` if the name has no extension. Case matching depends on the
asset source. Missing, unreadable or invalid referenced PDX data fails the
asset load. PDX is tracked as a loader dependency; already playing instances
retain their original bytes. Processed asset deployments must include the PDX
alongside the MDX.

Alternatively, `ChipSong::vgm(bytes)` accepts uncompressed VGM bytes and
`ChipSong::mdx(mdx_bytes, Some(pdx_bytes.into()))` supplies PDX bytes
explicitly. `ChipSong::mdx(mdx_bytes, None)` disables PCM even if the MDX names
a PDX. VGZ decompression is the caller's responsibility. S98 and XGM are not
currently exposed by this plugin.

YMFM chips are available by default; optional chip backends need the
corresponding `chipstream` feature. The plugin enables `mdx` and `okim6258`
for MDX/PDX playback. To enable another chip, add `chipstream` from the same
source as a direct dependency with the desired feature, such as `sn76496`.
Unsupported or disabled chip backends have the limitations described in the
chipstream documentation.

## Song controls

`Chipstream::set_gain` fades a song to a target gain over output frames;
`stop` stops rendering it. `crossfade` fades an outgoing song and an incoming
song together without stopping the outgoing song. Start the incoming song at
gain zero first. `crossfade_and_stop` additionally stops the outgoing song
after the fade, rounded up to a render-block boundary. An already scheduled
stop is not cancelled by a later gain change.

Commands apply on the worker to audio not yet rendered. Previously queued PCM
cannot be changed. The plugin currently renders 48 kHz stereo in 256-frame
blocks with a four-block bounded PCM queue. This is not a device-latency
guarantee.

## Sequencer access and channel mute

`play_configured` runs a configuration closure on the worker before the
first render. `with_sequencer` queues a later operation and returns a
`SequencerOperationId`; check `PlaybackEvent::SequencerOperationFinished`
for its result. An operation that returns an error does not roll back earlier
changes. Configuration failures prevent playback and arrive as
`PlaybackEvent::Error`.

The closure receives `SequencerAccess`, a safe subset of the VGM and MDX
sequencer APIs. It can inspect chip instances and native outputs, change chip
gain, native output gains and pan, register typed filters and callbacks, and
configure state trackers. Rendering and seeking remain under the plugin's
control. Register state trackers and callbacks before rendering via
`play_configured`; check `take_state_event_overflow` when using state-only
callbacks, since overflow can drop events. For tracker types and other typed
chip writes, add `soundlog` from the same source as a direct dependency.

For example, filter key-on writes for YM2151 channel 1:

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

This is a write filter, not an instant per-channel PCM mute: it affects the
next key-on and not a note already sounding. `with_sequencer` can replace the
filter later; a new filter replaces the previous filter for that write type.
Observers and state trackers receive the original writes. The
`vgm_channel_mute` example shows changing the filter during playback.
The plugin does not yet provide a general per-channel mute/solo state API.

Closures sent to the worker must be `Send + 'static`. Operations, filters,
callbacks and effects execute on the shared render worker and must not block
or panic. Use a non-blocking handoff to communicate results to Bevy systems.
State and write events may be observed before the corresponding audio reaches
the device. During `play_configured`, `SequencerAccess::output_frame()` gives
the song's first frame on the shared mixer timeline once playback succeeds.
Add a sequencer event's frame position to that origin with wrapping arithmetic
and compare it with `PlaybackClock::output_frames()`. The latter counts source
frames delivered to the decoder, excluding underrun silence; it does not
include device latency. `PlaybackClock::sample_rate()` gives the timeline rate.
The 32-bit counters wrap, so compare positions using wrapping differences
within half the counter range.

## Native output effects

`SequencerAccess::output_layout` identifies a chip's native outputs.
`set_output_gains` and `set_output_pan` adjust their mix. Use
`add_output_effect` to process one native output before gain and stereo
routing. `create_output_group` and `add_group_effect` apply a stereo effect
after grouped outputs are routed. `effect_mut`, `move_effect`, `remove_effect`
and `remove_output_group` manage the installed effects.

`EffectId<T>` and `OutputGroupId` identify objects belonging to the sequencer
that created them. Hand these handles back to the application, then move them
into a later `with_sequencer` closure to change an effect. The
`vgm_native_effects` example demonstrates this pattern. `Gain` and
`StereoBalance` are provided; custom `NativeEffect` and `StereoEffect`
implementations must clone their processing state independently. Effects run
at the native chip rate; tails are truncated at the source's end. Changes
affect newly captured PCM, not queued audio or resampler history.

## Independent YM2151 effects

`create_ym2151` creates an `EffectChannel`, separate from song channels.
`write_ym2151` schedules register writes with frame offsets relative to the
next unrendered frame. `replace_ym2151` atomically replaces pending writes,
without resetting the chip. `set_effect_gain` changes its gain and
`stop_effect` removes it. Effect initialization, commands and failures are
reported as `PlaybackEvent` variants. The effect chip uses a fixed
3.072 MHz clock (48 kHz native output). See `vgm_ym2151_effects`.

## Clock and output limitations

`PlaybackClock` compares output-consumed frames with Bevy `Time<Virtual>`;
it does not read the hardware playback clock. `observation` is unavailable
until output starts. On native targets, optional `set_sync_enabled(true)` adjusts the entire
output speed by at most 1%, changing pitch; it cannot guarantee screen or
device synchronization. While enabled, pausing virtual time pauses plugin
output, and disabling sync releases a pause made by the plugin. Speed
correction is not available on Web.

Underruns insert silence. The native output path allocates and uses standard
channels, so it is not real-time safe. A device-free Rodio player test showed
an initial stereo channel mismatch; its effect on real devices has not been
verified.

## Examples

Run examples from the repository root with `cargo run -p chipstream-bevy
--example <name> -- <arguments>`. Each example documents its arguments:

For faster native development playback, use `cargo run --profile bevy-dev
-p chipstream-bevy --example <name> -- <arguments>`. This optimizes workspace
code at level 1 and external dependencies at level 3. The opt-in `bevy-dist`
profile uses full optimization, LTO, one codegen unit and stripped symbols.
Both profiles take longer to build; regular workspace profiles are unchanged.

| Example | Purpose |
| --- | --- |
| `vgm_streaming` | Stream a VGM through the plugin; `--render-only` needs no audio device. |
| `mdx_asset_loading` | Load an MDX and its referenced PDX through the asset server. |
| `vgm_channel_mute` | Toggle a YM2151 channel's key-on filter. |
| `vgm_native_effects` | Configure native output and stereo group effects. |
| `vgm_ym2151_effects` | Play a VGM with independent YM2151 effect chips. |
| `vgm_live_crossfade` | Crossfade songs, schedule effects and observe the playback clock. |
| `vgm_offline_crossfade` | Mix two VGM files offline; `--render-only` needs no audio device. |
