# chipstream-gstreamer

GStreamer plugin for VGM, MDX, XGM v1, and S98 playback with `chipstream`.

## Element API

### `chipstreamsrc`

| API | Description |
|---|---|
| Source caps | Interleaved stereo `audio/x-raw`, `F32LE` |
| Input formats | `.vgm`, `.vgz`, `.mdx`, `.xgm`, `.xgz` (gzip-compressed XGM), `.s98` (uncompressed) |
| Tags | VGM and selected XGM track GD3 tags; MDX title; S98 tags |
| URI protocol | `chipstream://` with an absolute local file path; supported by `playbin` and `playbin3` |
| Duration query | Exact finite duration when it fits the bounded command scan, including configured loops and fadeout; unbounded or very long playback may be unknown |
| Seek | Time-format, normal-rate seeks; uses prefetched PCM when available, otherwise advances from the current state when seeking forward or restores the initial state or nearest of two recent checkpoints when seeking backward. Checkpoints are captured about every 30 seconds during playback and forward seeks. If snapshots are unavailable, backward seeks render from the start |

### Properties

| Property | Type | Default | Description |
|---|---|---:|---|
| `location` | string | — | Input file path |
| `pdx-location` | string | — | Optional MDX PDX path; otherwise resolved beside the MDX |
| `xgm-track` | uint | 0 | Zero-based track index for XGM/XGZ input |
| `sample-rate` | uint | 48000 | Output rate in Hz (8000–192000) |
| `chunk-frames` | uint | 512 | Stereo frames per output buffer (64–8192) |
| `cache-size-bytes` | uint64 | 67108864 | Maximum prefetched PCM bytes; `0` disables prefetch |
| `play-count` | uint | 2 | Total traversals; `0` repeats indefinitely |
| `fadeout-seconds` | double | 2.0 | Fade after the final loop point; `0` disables it (maximum 3600) |
| `ay8910-ym2149` | boolean | true | Emulate AY8910-compatible VGM sources using YM2149 |
| `ay8910-native` | boolean | false | Use native AY-3-8910/8912/8913 instead of YM2149 approximation |
| `ndsif-port` | string | — | Optional NDSIF serial port; unset uses emulation for every chip |
| `ndsif-ports` | string | — | Optional comma-separated serial ports; compatible chips use the first matching device |
| `ndsif-baud-rate` | uint | 115200 | NDSIF serial baud rate |
| `ndsif-timeout-ms` | uint | 500 | Serial request/response timeout |
| `ndsif-reset` | boolean | true | Reset the device when opening the serial port |

### Playback behavior

| Condition | Behavior |
|---|---|
| Property changes | Available through the `READY` state |
| No loop point | Plays to the natural end; embedded MDX fadeout may end playback earlier |
| Infinite playback (`play-count=0`) | `fadeout-seconds` is not applied |
| Adjacent `ym2608_adpcm_rom.bin` | Automatically loaded for VGM/VGZ and applied to software YM2608 instances |
| Adjacent `yrw801.rom` | Automatically loaded for VGM/VGZ and applied to software YMF278B instances |

The plugin does not scan for embedded YMF278B ROM blocks before loading
`yrw801.rom`; embedded blocks can replace its contents during playback.
ROM files are not bundled.
For NDSIF-routed instances, the plugin uses the device's ROM instead and
reports a warning; NDSIF does not transfer external ROM files.

Input files and decompressed gzip data are limited to 64 MiB. XGM parsing and
playback also use soundlog's default structural and per-frame command limits;
finite playback uses its default total-frame limit.

For software playback, a separate worker renders a PCM cache from the start of
the song. The cache holds complete stereo f32 frames (8 bytes each), so its
capacity is rounded down to a whole frame. The default 64 MiB covers about
175 seconds at 48 kHz. Cached seeks are fast once the requested audio has
been generated; outside the cache, playback uses the normal seek path. The
limit applies to cached PCM, not the additional sequencer and input memory.
Prefetch uses additional CPU and is disabled for NDSIF playback.

AY8910 software playback defaults to a YM2149 approximation that honors
YM-family clock dividers. Set `ay8910-ym2149=false` to disable it, leaving AY
sources without a hardware route silent. `ay8910-native=true` selects native
AY-3-8910/8912/8913 playback instead and takes precedence over that setting.
Both backends reject unsupported models, raw/discrete output and reserved
flags; the native backend also rejects AY8914, AY8930 and YM-family models.
Hardware routes take precedence and have their own compatibility restrictions.

Example URI: `chipstream:///music/game%20theme.vgm`

### NDSIF hardware playback

Set `ndsif-port` for one device or `ndsif-ports` for an ordered list. Devices
are opened and their capabilities queried at startup. Each chip instance uses
the first device advertising a matching chip and clock; unsupported instances
continue through software emulation.

| Device | Example hardware targets |
| --- | --- |
| NanoDrive 6 | YM2612, SN76489 |
| NanoDrive 7 | Advertised FM targets |
| NanoDrive 8 | YM2151, OKIM6258 |

Actual routing depends on the capabilities reported by the connected device.
Hardware audio is not included in the GStreamer PCM output; mix it separately.

**Playback notes**

- For devices advertising AY8910, YM2203, YM3526, YM3812, or YMF262, startup
  requires a nonempty model name from NDSIF `GET_INFO`. NanoDrive 7 routes are
  checked for shared-chip and shared-clock conflicts before playback. A
  conflict fails playback; automatic routing does not retry another device.
- YM2149 can use a NanoDrive 7 AY target through its YM2203 SSG, as an
  approximation. YM clock-divider, raw and discrete-output flags remain
  unsupported; other devices do not accept YM2149 through this route.
- Seeking is disabled while an NDSIF port is configured.
- Hardware commands are scheduled against the GStreamer clock and the latest
  latency reported before playback starts. If no latency event has arrived, an
  explicitly configured pipeline latency is used; otherwise latency defaults to
  zero. This is best-effort synchronization: sink buffering, physical audio
  output, serial communication, and device latency can introduce additional
  delay. Latency changes after playback starts are not applied to hardware.
- Pausing after hardware playback starts stops the hardware worker. Resuming
  from `PAUSED` is not supported; transition to `READY` or `NULL` and start
  playback again.
- Hardware fadeout requires a device with output-volume control; other devices
  do not follow the `fadeout-seconds` ramp. Volume changes are best-effort.
- OKIM6258 and timed DAC stream repetition with `play-count` is not guaranteed.
  For hardware playback, use `play-count=1` and `fadeout-seconds=0` when this
  behavior or hardware fade support is uncertain.
- Only the primary OKIM6258 stream is supported.

```sh
GST_PLUGIN_PATH="$HOME/.local/lib/chipstream" gst-launch-1.0 \
  chipstreamsrc location=song.vgm ndsif-port=/dev/ttyACM0 \
    ndsif-baud-rate=115200 ndsif-timeout-ms=500 \
  ! audioconvert ! audioresample ! autoaudiosink
```

Serial communication and hardware playback require connected, compatible
NDSIF devices. Seeking is disabled while an NDSIF port is configured because
device state cannot be restored from a sequencer checkpoint.

## Build requirements

Install Rust and the GStreamer development packages for GStreamer 1.14 or newer.
On Debian or Ubuntu, install `pkg-config`, `libgstreamer1.0-dev`, and
`libgstreamer-plugins-base1.0-dev`.

For real-time playback, build and install the optimized release plugin from the
workspace root. Debug builds can be too slow to render CPU-intensive VGM files and
may cause audio underruns.

```sh
cargo run -p xtasks -- install-gstreamer
```

On Linux, this builds `libgstchipstream.so` and copies it to
`~/.local/lib/chipstream/`.

Inspect the registered element:

```sh
GST_PLUGIN_PATH="$HOME/.local/lib/chipstream" gst-inspect-1.0 chipstreamsrc
```

Play a file through an installed audio sink:

```sh
GST_PLUGIN_PATH="$HOME/.local/lib/chipstream" gst-launch-1.0 chipstreamsrc location=song.vgm play-count=3 fadeout-seconds=4.5 ! audioconvert ! audioresample ! autoaudiosink
```

Play through `playbin3` using the URI source:

```sh
GST_PLUGIN_PATH="$HOME/.local/lib/chipstream" gst-launch-1.0 playbin3 uri=chipstream:///music/song.vgm
```

## Termusic

Termusic requires several patches before it can use the chipstream GStreamer
plugin; these environment variables alone are not sufficient.

```sh
# termusic
export GST_PLUGIN_PATH=/home/hiromasa/.local/lib/chipstream
export TMS_BACKEND=gstreamer
```

## License

BSD-3-Clause License
