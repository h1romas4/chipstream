# nddrv

NDDRV is a desktop music library and player for VGM, VGZ, MDX, XGM v1, XGZ, and S98 files. It
supports software emulation with chipstream and NanoDrive hardware routing.

![NDDRV piano roll and music library](assets/images/nddrv-overview.png)

## Supported Files and Notes

| Format | Notes |
| --- | --- |
| VGM / VGZ | VGZ files are decompressed for playback. Input files and decompressed VGZ data are limited to 64 MiB. |
| MDX | A matching PDX sample bank is required when the MDX names one. |
| XGM / XGZ | XGM v1 and its gzip-compressed form. Only the first track is listed and played. |
| S98 | Versions 1–3. Unsupported devices, nonzero PAN, and differently clocked instances of the same chip are rejected. Tags use BOM-prefixed UTF-8 for v3 or Shift_JIS otherwise; invalid text is reported as an error. |

Chip support depends on the file and available software emulation or connected
hardware. Playback errors are shown in the application.

## Installation

### Prebuilt binaries

Download an `nddrv-` release from [GitHub Releases](https://github.com/h1romas4/chipstream/releases).

| Platform | Download | Notes |
| --- | --- | --- |
| Linux x86-64 | Archive | Requires compatible ALSA, PipeWire, and GPUI platform libraries. |
| Windows x86-64 | Archive or standalone executable | Not signed; Windows may show a security warning. |
| macOS, Apple Silicon or Intel | App bundle | Not signed or notarized; macOS may show a security warning. |

The Linux archive also includes `nddrv.desktop` and `nddrv.svg`. To install
them for the current user after extracting the archive:

```sh
install -Dm755 nddrv "$HOME/.local/bin/nddrv"
install -Dm644 nddrv.desktop "$HOME/.local/share/applications/nddrv.desktop"
install -Dm644 nddrv.svg "$HOME/.local/share/icons/hicolor/scalable/apps/nddrv.svg"
```

The desktop entry runs `nddrv` from the desktop session's `PATH`. If
`~/.local/bin` is not on that path, edit `Exec` in the installed desktop file
to use the absolute path to the executable.

### Build from source

Install Rust 1.100.0 or later and the prerequisites in the
[GPUI Kit installation guide](https://gpui-kit.com/docs/installation/).
On Linux, also install the PipeWire and ALSA development packages and libclang
(for example, `libpipewire-0.3-dev`, `libasound2-dev`, and `libclang-dev` on
Debian/Ubuntu).

```sh
cargo install --git https://github.com/h1romas4/chipstream --bin nddrv --locked --force nddrv
```

## Quick Start

1. In Library, choose **Add directory** and select a folder containing music.
2. Select a folder or **All tracks** and filter the Music list.
3. Double-click a track, or select tracks and press Enter, to add them to Playlist.
4. Use the Playlist transport to play, pause, stop, or change tracks.
5. Use **Rescan** to refresh a registered folder after its contents change.

## Library

Library scan results are cached in gzip-compressed `library-cache.json.gz`
next to the library configuration.

On startup, NDDRV uses the cache when it matches the registered
folders; if it is missing or outdated, NDDRV scans the folders and creates it.
Adding or removing a folder and using **Rescan** refresh the cache. Changes to
files made outside NDDRV are reflected after **Rescan**.

Invalid music files are skipped and the remaining tracks are cached. If files or folders cannot be accessed, the scan does not replace the previous cache.

### Search

| Search | Behavior |
| --- | --- |
| Text | Matches title, artist, album, notes, or path. |
| Chip tags | Multiple chip tags require all listed chips. |
| Format tags | `MDX` matches MDX; `VGM` matches VGM/VGZ; `XGM` matches XGM/XGZ; `S98` matches S98. |
| `NanoDrive` tag | Matches chips advertised by a connected device; does not guarantee hardware routing. |
| Advanced search | Use the sliders button to filter by VGM header details. The `Advanced` tag enables all selected conditions; remove it to disable them. |
| Clear button | Removes all search text and tags. |

- VGM version uses an exact match; select a version or `Any`.
- **Volume Modifier is nonzero** matches VGM/VGZ files whose parsed header
  volume modifier is not zero.
- Chip tags include VGM clock-selected variants as well as their base chip names;
  secondary extra-header clock overrides are reflected.
- Select a tag such as `YM2203x2` to match tracks with two instances; the
  unnumbered tag still matches either one or two. Variant tags such as
  `YM3438x2` require two instances of that variant. If a name is both a base
  chip and a variant, its counted tag matches the base chip count.
- Chip flag conditions inspect the main header, not extra-header overrides,
  and require a nonzero clock frequency. Dedicated flag-byte conditions match
  zero or nonzero values, including reserved bits; absent header fields parse
  as zero.
- Search text and tags are restored on startup, except `Advanced`. Invalid
  saved searches are cleared with a notification.
- A restored `NanoDrive` tag matches no tracks while disconnected.
- Advanced conditions are retained separately. Matching library files are
  re-read during search, with progress and read errors reported.
- **Clear conditions** resets the dialog; apply to save the reset and remove
  the `Advanced` tag.

### Selection and actions

| Action | Control |
| --- | --- |
| Expand or collapse an album | Click its album row or folder button |
| Select a row | Click |
| Add or remove a row from the selection | Ctrl-click (Command-click on macOS) |
| Select a range | Shift-click |
| Select all visible rows | Focus Music or Playlist and press Ctrl+A (Command+A on macOS) |
| Add selected Music tracks to Playlist | Focus Music and press Enter |
| Remove selected Playlist entries | Focus Playlist and press Delete |
| Music context menu | Right-click to add selected tracks; a single track also offers its path and properties. |
| Playlist context menu | Right-click selected rows to remove them or clear the playlist. |

Album rows animate when expanded or collapsed, unless reduced motion is enabled.
Folder properties provide a saved -12 dB to +12 dB adjustment for emulated
audio; amplification may clip.

Track Info shows metadata and folder artwork. Properties shows file details,
metadata, and active VGM chip settings. Displayed flags do not guarantee
playback compatibility. SHA-1 identifies the original file, including VGZ/XGZ
compression; it is not a security guarantee. Use **Copy** for all properties,
or right-click a property to copy its value.

For multi-track XGM files, NDDRV currently lists and plays the first track.
XGZ is gzip-compressed XGM. Input and decompressed data are limited to 64 MiB;
XGM parsing and playback also apply soundlog's resource limits.

YM2608 rhythm playback requires a compatible external ROM for software
emulation.

## Settings

Settings are organized into General, Playback, Recording, VGM, and Diagnostics pages.

### General

| Setting | Behavior |
| --- | --- |
| VGM/XGM metadata language | Choose English (default) or original-language GD3 metadata. Missing fields fall back to the other language; search matches both. MDX metadata is unaffected. |
| YM2608 rhythm ROM | Select an optional external ROM for software playback (not bundled); changes apply to the next track. If unset, `ym2608_adpcm_rom.bin` is searched for beside the track, then in the working directory. A selected missing, unreadable, or empty file is an error. |

### Playback

| Setting | Behavior |
| --- | --- |
| Play count | 1–99 plays; default: 2. |
| Fade out (ms) | 0–600,000 ms; default: 2,000. |
| Start delay (ms) | 0–600,000 ms; default: 0. |
| Emulation audio device | Select the software-emulation output, or **System default**. NanoDrive audio is separate. |
| Emulation sample rate | Select a supported 44.1, 48, 96, or 192 kHz rate, or **Device default**. Changing the output device resets this to **Device default**. |
| Show all audio devices | Linux only. See [Linux audio devices](#linux-audio-devices). |

Settings are saved and apply to the next track. Playlist tracks play in order;
previous and next do not wrap. With loop off, playback uses the configured play
count and fade. Enable loop to repeat indefinitely.

### Recording

Recording is experimental.

| Setting | Behavior |
| --- | --- |
| Enable recording (experimental) | Enables recording for the playback controls. |
| Input audio device | Select the source to record, or **System default**. |
| Input sample rate | Select an input rate or **Device default**. |
| WAV output folder | Select or clear the folder using the icons beside the path. A folder is required for recording. |
| Show all audio devices | Linux only. See [Linux audio devices](#linux-audio-devices). |

Use the record button in the playback controls after configuring these settings.
The selected input must receive the audio to be recorded; NanoDrive and
software output may need external mixing or system loopback.

| Recording behavior | Details |
| --- | --- |
| Output | One 16-bit WAV per playlist track, named with the source filename and local timestamp. Existing files are preserved with a numeric suffix. |
| Timing | Recording starts before playback and includes the start delay. Pausing playback does not pause input recording. |
| Seeking | Input recording continues during a seek. The recording may include silence or a jump in playback, depending on the selected input. |
| Stopping or changing tracks | Saves the current file. |
| Notifications | Each saved file is reported. Recoverable input interruptions may cause gaps or timing shifts and are reported as warnings. Other recording errors stop playback and are reported separately. |

### VGM

| Setting | Behavior |
| --- | --- |
| Assign YM2149 to AY8910 | Off by default: uses native AY-3-8910/8912/8913 software emulation. Enable to use the YM2149 approximation instead; changes apply to the next track. |

NanoDrive routes take priority per instance; unrouted instances use the selected
software backend. AY8910 and YM2149 sound different. Native emulation supports
AY-3-8910/8912/8913; YM-family models require the YM2149 option or hardware.

AY8930, AY8914, raw/discrete output, and reserved AY flags are not supported by
either software backend. YM2149 clock division, AY ZX stereo, and per-channel
stereo masks are supported. Music and Playlist indicators reflect each track's
configuration.

### Diagnostics

Diagnostics shows settings, music folder paths and volume adjustments, playback
status, NanoDrive routes, and audio devices found when Settings was opened.
Playlist contents are not included. **Copy diagnostics** copies
the displayed information; review it before sharing because it may contain
local paths and device identifiers. It is not sent automatically.

### Linux audio devices

| Situation | Behavior |
| --- | --- |
| PipeWire available | Playback and recording use PipeWire. Lists contain output and input devices, not individual application streams. Recording also offers **System output (monitor)**. |
| PipeWire unavailable | Playback and recording fall back to ALSA. The default list shows common audio servers and representative hardware devices. |
| Show all audio devices | Includes ALSA devices and plugins. The display choice lasts until Settings is closed; existing selections remain available when filtered. |
| Direct ALSA device is busy | Select **System default** or a PipeWire device and choose the desired device in system sound settings. PipeWire or another application may already be using the hardware. |

## Piano Roll

Open the full-window Piano Roll with the piano icon.
Chip labels reflect VGM clock-selected variants per instance; they describe
the file's requested chip, not a guarantee of hardware compatibility.

| Control or display | Behavior |
| --- | --- |
| Incoming / Trail | Show upcoming / recent notes. |
| Playback position | Click or drag to seek during software-only playback with a known finite duration. The target time appears by the handle while dragging. Left / Right seek by 5 seconds. |
| Channels | Select which tracked voices are visible. |
| Chip Gain | Adjusts software-emulated output. |
| Channel mute / solo | Controls supported FM, SSG, PSG, and wavetable channels. |

Seeking is unavailable while playback is starting. Seeks beyond the rendered
position continue from there; earlier seeks use one of three recent checkpoints
(roughly 10 seconds apart) or start from the beginning. Long seeks show progress,
and paused playback remains paused.

The Piano Roll tracks pitched voices from register writes. Sample playback,
noise, and Mikey are excluded. Envelopes, length counters, and modulation are
not simulated, and envelope-enabled tones are treated as active.

| Chip | Keyboard / note display | Channel mute / solo |
| --- | --- | --- |
| YM2151 | 8 FM | 8 FM |
| YM2203 | 3 FM + 3 SSG | 3 FM + 3 SSG |
| YM2413 | 9 FM | 9 FM, except rhythm-mode channels |
| YM2608 / YM2610(B) | 6 FM + 3 SSG | 6 FM + 3 SSG |
| YM2612 | 6 FM | 6 FM |
| YM3526 / Y8950 / YM3812 | 9 FM | 9 FM, except rhythm-mode channels |
| YMF262 / YMF278B | 18 FM | 18 FM, except rhythm-mode channels; paired channels are controlled together in 4-operator mode |
| SN76489 | 3 tone | 3 tone + noise |
| AY8910 / YM2149 | 3 tone | 3 channels |
| K051649 | 5 wavetable | 5 channels |
| SAA1099 | 6 tone | 6 channels |
| WonderSwan | 4 wavetable | 4 channels |
| VSU | 5 wavetable | 5 wavetable + noise |
| HuC6280 | 6 wavetable | 6 channels, including DDA and noise |
| POKEY | 4 tone | 4 channels, including noise and volume-only output |
| Game Boy DMG | 2 pulse + 1 wave | 2 pulse + wave + noise |
| NES APU / FDS | 2 pulse + triangle + FDS | 2 pulse + triangle + noise + DMC + FDS |
| YMF271 | FM voices, up to 48 physical slots | FM and PCM voices; slots are grouped by synchronization mode |
| Other chips | Not supported | Not supported |

For VSU, HuC6280, POKEY, Game Boy DMG, and NES APU / FDS, mute and solo affect newly generated
audio without waiting for a register write; already buffered audio may still
be heard. For the other
supported chips, they apply to subsequent key-on or volume writes, not
immediately to already sounding notes. Solo affects supported channels only.
NES APU / FDS output filters can retain a short tail after muting.
The PCM and ADPCM parts of other FM chips are not controlled. NanoDrive
routing supports mute and solo for its supported FM and PSG channels.

| Chip | Piano Roll behavior |
| --- | --- |
| YMF271 | FM notes show their fundamental before operator multiplier and detune. Each grouped voice has one color and visibility control, corresponding to its first slot. |
| NES APU | FDS is listed for every track. |
| AY8910 / YM2149 | Tones remain visible when routed to NanoDrive, or are visual-only without an AY hardware route or YM2149 emulation. |

When a software-emulated PCM chip is present, a circular spectrum analyzer appears
below the playback controls, including before the first playlist track starts.
Before playback it shows an inactive display.

It observes native chip output before stereo routing; NanoDrive hardware output
and combined FM/ADPCM outputs are not shown. The spectrum follows the same
estimated audio presentation position as the piano roll, using a trailing
2048-sample window at each chip's native rate.

Chip Gain affects software output only. The **Chip** slider controls the entire
emulated chip; additional sliders are available for the following chips:

| Chip | Additional sliders |
| --- | --- |
| YM2203 | FM and SSG |
| YM2608 / YM2610(B) | FM / ADPCM and SSG |
| YM2413 | Melodic and Rhythm |
| YMF262 | A / B and C / D output pairs |

These group gains multiply the Chip gain and apply equally to both instances of
the same chip type. Other chips have only a Chip slider. Changes affect newly
generated audio; buffered audio may still use the previous gain.

## NanoDrive Routing

1. Open the routing page with the cable icon, select a serial port, and connect.
2. Matching chip instances are routed automatically where possible.
3. To change a route, select a sequencer chip and then a highlighted device or
   software-emulation target.

![NDDRV NanoDrive routing connections](assets/images/nddrv-routing-connections.png)

| Topic | Behavior |
| --- | --- |
| Chip variants | Sequencer and emulation labels list clock-selected variants alongside their base chips. These are shared routing labels, not the current track's selected variant or a guarantee of hardware compatibility. |
| Hardware audio | Comes from the device and must be mixed externally with software output. |
| Timing | Best-effort; playback may not be sample-accurate. |
| Pause | Unavailable while a hardware route is active. |
| Invalid routes | Unsupported or incompatible explicit routes stop playback rather than silently switching to emulation. |
| YM2149 | Tracks appear as AY8910 and can use a NanoDrive 7 AY route. The device uses YM2203 SSG rather than a physical YM2149, so the sound may differ. |
| AY and YM2203 | Routes share physical chips and clocks; incompatible combinations are rejected. YM2149 clock-divider, raw, and discrete-output flags are not supported. |

Internally, each sequencer source resolves to a hardware, software, or silent
target and an adapter. Hardware routes become NDSIF routes; software assignments
use the same plan for playback, preview, and support indicators. This separation
does not yet add conversions between different physical chip types.

### MAME Bridge

1. Connect a NanoDrive and select **MAME** on the routing page. A compatible
   device is selected automatically; you can choose another connected device.
2. Select your **MAME directory** and choose **Install MAME plugins**. This
   replaces existing files with the same names.
3. Start the server, then launch MAME using the example shown in NDDRV.

![NDDRV MAME routing connections](assets/images/nddrv-mame-routing.png)

For example, to play a Mega Drive title with NanoDrive 6:

```sh
mame -plugin nanodrive6 megadrij [softname]
```

Replace `[softname]` with an installed software name. The example in NDDRV can
be copied and includes the appropriate plugin for the selected device.

Stop the server before normal playback or changing devices. MAME audio remains
enabled and may be heard alongside NanoDrive output. Timing is best-effort;
fast-forward can drop DAC samples. Muting on pause requires hardware volume
control.

For NanoDrive 7 and 8, select the directory of the MAME version you use to play. It
must contain one executable named `mame` or `mame64` (Windows: `mame.exe` or
`mame64.exe`).

NanoDrive 7 supports mapped YM2203, YM2413, OPL and AY-family chips. Conflicting
or unavailable chip routes are reported and skipped.

The bundled plugins include Fujix's BSD 3-Clause license, installed alongside
each plugin.

## Configuration files

NDDRV stores the following files in its configuration directory:

| File | Contents |
| --- | --- |
| `library.json` | Library folders, playlist, folder properties, application settings, and registered NanoDrive devices. Back up this file to preserve your settings. |
| `library-cache.json.gz` | Rebuildable library scan cache; use **Rescan** to refresh it. |

| Platform | Configuration directory |
| --- | --- |
| Windows | `%APPDATA%\nddrv\config` |
| macOS | `~/Library/Application Support/nddrv` |
| Linux | `$XDG_CONFIG_HOME/nddrv` when `XDG_CONFIG_HOME` is absolute; otherwise `~/.config/nddrv`. |

The Diagnostics page displays the resolved configuration file path. Close
NDDRV before backing up or restoring the configuration.

## License

BSD-3-Clause License
