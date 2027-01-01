# chipstream

![](https://github.com/h1romas4/chipstream/workflows/Build/badge.svg)

`chipstream` is a toolkit suite for running and working with retro sound chips.
This repository is organized as a monorepo containing multiple crates and provides
utilities for building and parsing register-write logs such as the VGM
(Video Game Music) format.

## Quick Start

![NDDRV piano roll and music library](crates/nddrv/assets/images/nddrv-overview.png)

NDDRV and workspace builds require Rust 1.100.0 or later.

Install the NDDRV desktop player:

```bash
cargo install --git https://github.com/h1romas4/chipstream --bin nddrv --locked --force nddrv
nddrv
```

Alternatively, download a prebuilt binary for Linux, Windows, or macOS from the [GitHub Releases](https://github.com/h1romas4/chipstream/releases) page.

### chipstream-bevy

ChipStream Player is a web-based music player built with the
[Bevy game engine](https://bevy.org/) and `chipstream-bevy`.

![ChipStream Player](crates/chipstream-bevy/assets/images/chipstream-bevy-web.png)

🌐[Try ChipStream Player](https://chipstream.netlify.app/)

### soundlog

```bash
cargo install --git https://github.com/h1romas4/chipstream --bin soundlog --locked --force soundlog-cli
soundlog --help
```

```bash
Command-line tools for soundlog.

Usage: soundlog <COMMAND>

Commands:
  test         Test a VGM or VGZ file with a parse/build round trip and display its header
  redump       Re-dump a VGM or VGZ file, expanding DAC streams to chip writes
  parse        Parse a VGM or VGZ file and display its commands, offsets, and lengths
  completions  Generate shell completion scripts
  stream       Stream a VGM or VGZ file and display its register writes and detected events
  mdx          MDX file operations
  xgm          XGM v1 file operations
  s98          S98 file operations
  pdx          PDX file operations
  help         Print this message or the help of the given subcommand(s)

Options:
  -h, --help     Print help
  -V, --version  Print version
```

### cstools

```bash
cargo install --git https://github.com/h1romas4/chipstream --bin csplay --locked --force cstools
csplay --help
```

```bash
Play retro sound-chip music

Usage: csplay [OPTIONS] <FILE> [OUTPUT]
       csplay <COMMAND>

Commands:
  device  Manage audio output devices
  help    Print this message or the help of the given subcommand(s)

Arguments:
  <FILE>    VGM, VGZ, MDX, MML, XGM, XGZ, or S98 input file
  [OUTPUT]  Render a stereo 16-bit PCM WAV file instead of using the audio device; use - for stdout

Options:
      --output-device <ID>             Audio output device ID from `csplay device list`
      --sample-rate <HZ>               Output sample rate in Hz (WAV default: 44100; device default otherwise)
      --pdx <PDX_FILE>                 PDX sample file for MDX/MML (otherwise resolved alongside the input)
      --xgm-track <INDEX>              Zero-based track index for XGM/XGZ (default: 0)
      --ym2608-rhythm-rom <ROM_FILE>   Raw YM2608 rhythm ROM for VGM/VGZ or S98 playback
      --ymf278b-rom <ROM_FILE>         Raw YMF278B ROM for VGM/VGZ playback
      --loop-count <COUNT>             Number of playthroughs (default: 2; 0 means 1) [default: 2]
      --fadeout-samples <SAMPLES>      Fade after the final loop, in 44,100 Hz samples (default: 88,200; 0 disables) [default: 88200]
      --infinite                       Repeat indefinitely when the file has a loop point
      --loop-modifier <LOOP_MODIFIER>  Override the VGM loop modifier (0 means the default multiplier)
      --loop-base <LOOP_BASE>          Override the VGM signed loop base
      --compat-vgm-pwm <BOOL>          Enable the VGM PWM bad-rip workaround (default: true) [possible values: true, false]
      --ay8910-ym2149 <BOOL>           Approximate VGM or S98 AY8910 with YM2149 (default: true) [possible values: true, false]
      --ay8910-native                  Use native AY-3-8910/8912/8913 emulation instead of YM2149 approximation
      --no-progress                    Do not display playback progress on standard output
  -h, --help                           Print help
  -V, --version                        Print version
```

## Crates

| Crate | Type | Description | Documentation | crates.io |
| --- | --- | --- | --- | --- |
| `chipstream` | `lib` | Sound-chip emulation and device-independent VGM, MDX, XGM v1, and S98 playback. | [README](crates/chipstream/README.md) | [0.11.0](https://crates.io/crates/chipstream) |
| `chipstream-bevy` | `lib` | [Bevy game engine](https://bevy.org/) integration for chipstream playback, mixing, and sound effects. | [README](crates/chipstream-bevy/README.md) | [0.5.0](https://crates.io/crates/chipstream-bevy) |
| `chipstream-ndsif` | `lib` | NDSIF hardware adapters and routing for chipstream. | [README](crates/chipstream-ndsif/README.md) | [0.11.0](https://crates.io/crates/chipstream-ndsif) |
| `chipstream-gstreamer` | `plugin` | GStreamer source for VGM, MDX, XGM v1, and S98 playback through chipstream. | [README](crates/chipstream-gstreamer/README.md) | - |
| `cstools` | `bin` | VGM/VGZ, MDX, MML, XGM/XGZ, and S98 player using chipstream. | [README](crates/cstools/README.md) | - |
| `nddrv` | `bin` | Desktop VGM/VGZ, MDX, XGM/XGZ, and S98 library and player using GPUI Kit. | [README](crates/nddrv/README.md) | - |
| `mmlx` | `lib` | MML parser and compiler; currently supports MXDRV MML input and MDX output. | [README](crates/mmlx/README.md) | [0.8.0](https://crates.io/crates/mmlx) |
| `ndsif` | `lib` | I/O-independent, allocation-free NDSIF protocol codec. | [README](crates/ndsif/README.md) | [0.1.0](https://crates.io/crates/ndsif) |
| `ndsif-transport` | `lib` | Serial NDSIF transport and scheduled playback. | [README](crates/ndsif-transport/README.md) | [0.1.0](https://crates.io/crates/ndsif-transport) |
| `soundlog` | `lib` | Parses and builds sound logs and converts MDX and XGM v1 playback to VGM commands. | [README](crates/soundlog/README.md) | [0.23.0](https://crates.io/crates/soundlog) |
| `soundlog-cli` | `bin` | Command-line tools for working with soundlog-supported formats. | [README](crates/soundlog-cli/README.md) | - |
| `soundlog-gui` | `bin` | `soundlog-inspector` GUI for inspecting soundlog-supported audio files; temporarily excluded from the workspace. | [README](crates/soundlog-gui/README.md) | - |

### Related Repositories

| Project | Type | Description | Documentation | crates.io |
| --- | --- | --- | --- | --- |
| [ymfm-sys](https://github.com/h1romas4/ymfm-sys) | `lib` | Rust bindings to the ymfm Yamaha sound-chip emulation library. | [README](https://github.com/h1romas4/ymfm-sys#readme) | [0.6.0](https://crates.io/crates/ymfm-sys) |
| [mmlx-lsp](https://github.com/h1romas4/mmlx-lsp) | `tool` | MML language support for VS Code and Helix. | [README](https://github.com/h1romas4/mmlx-lsp#readme) | - |
| [chipstream-web](https://github.com/h1romas4/chipstream-web) | `chipstream-bevy` example | ChipStream Player — Browser-based chip music player and visualizer | - | - |

## License

Each crate in this repository follows its own `LICENSE` file or the `license`
field declared in its `Cargo.toml`.
