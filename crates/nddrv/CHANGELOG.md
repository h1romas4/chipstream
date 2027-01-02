# Changelog

## v1.4.0

- Update `ymfm-sys` to v0.7.0 (ymfm `de0929f`), including these emulation fixes:
  - Correct YMF278B wavetable envelope speed, DAMP, and pseudo-reverb
    ([aaronsgiles/ymfm#98](https://github.com/aaronsgiles/ymfm/pull/98)).
  - Synchronize OPLL operator phase resets at the carrier attack
    ([aaronsgiles/ymfm#108](https://github.com/aaronsgiles/ymfm/pull/108)).
  - Correct OPN SSG-EG inversion and hold behavior
    ([aaronsgiles/ymfm#92](https://github.com/aaronsgiles/ymfm/pull/92)).
  - Release CSM key-on at the next sample
    ([aaronsgiles/ymfm#97](https://github.com/aaronsgiles/ymfm/pull/97)).
  - Trigger CSM key-on when timer A starts and correct slow attacks
    ([aaronsgiles/ymfm#114](https://github.com/aaronsgiles/ymfm/pull/114)).
  - Correct slow envelope rates and decay-to-sustain transitions
    ([aaronsgiles/ymfm#118](https://github.com/aaronsgiles/ymfm/pull/118),
    [aaronsgiles/ymfm#119](https://github.com/aaronsgiles/ymfm/pull/119)).
  - Apply YM2151 and YM2164 DT2 to key scaling and detune
    ([aaronsgiles/ymfm#101](https://github.com/aaronsgiles/ymfm/pull/101)).
- Load an optional `yrw801.rom` for YMF278B software playback from beside the
  track or the working directory.

## v1.3.0

- Show third-party notices as Markdown in the settings window.
- Include the license and third-party notices in distribution archives.
- Allow disabling the automatic GitHub Releases update check.
- Reduce the weight of NDDRV headings and emphasized labels on Linux.
- Focus a Piano Roll channel and dim other channels instead of hiding notes.
- Update `gpui-kit` to 1.1.0.

## v1.2.0

- Fix playback of RF5C68 and RF5C164 songs containing writes to unused
  registers.
- Allow VGM songs with many small data blocks while retaining a memory budget.
- Improve playback safety limits to account for processing work over time, and
  reject malformed MDX repeat loops that could cause unbounded memory growth.
- Limit the number of commands retained when parsing song documents to prevent
  excessive memory use.

## v1.1.1

- Fix MDX playback compatibility for FM notes and PCM across rests preceded by
  key-off disable (`$F7`).

## v1.1.0

- Fix WonderSwan playback for songs that omit output initialization.
- Fix NES playback and piano roll for songs that omit channel initialization.
- Prevent excessive CPU and memory use during software playback and report an
  error when a song exceeds the playback safety limits.
- Correct YMZ280B emulation to honor the external sample memory enable setting.

## v1.0.0

- Update `ymfm-sys` to v0.5.0, including YM2413 envelope accuracy fixes.
- Use chipstream's shared channel-mute implementation.
- Support NES APU and FDS channel mute and solo, including noise and DMC.
- Support Game Boy DMG channel mute and solo, including noise.
- Support POKEY channel mute and solo, including noise and volume-only output.
- Support HuC6280 channel mute and solo, including DDA and noise.
- Support YMF271 FM and PCM channel mute and solo, grouping slots by
  synchronization mode.
- Support K051649, SAA1099, WonderSwan, and VSU channel mute and solo,
  including VSU noise.
- Fix S98 playback and duration estimation for files with short timer intervals.
- Add a Diagnostics settings page with copyable configuration and device information.
- Document configuration and library cache locations for each platform.
- Filter chip tags by instance count, such as `YM2203x2`.
- Add Music folder properties with a saved -12 dB to +12 dB emulation volume
  adjustment, live updates during playback, and an indicator for configured folders.
- Update `jiff` to 1.1.1, `serde` to 1.0.230, `serde_json` to 1.0.157 and `ureq` to 3.6.0.
- Update `walkdir` to 3.1.0.
- Update `gpui-kit` to 0.13.0.

## v0.22.0

- Add seeking from the Piano Roll playback bar for software-only playback with
  a known finite duration, with reconstruction progress in the status.
- Speed up forward seeks by continuing from the current rendered state.
- Keep recent 10-second checkpoints to speed up backward seeks.
- Seek by 5 seconds with the Left / Right keys in the Piano Roll.
- Show the target time by the seek handle while dragging.
- Increase the duration scan limit to 15 million stream results.
- Display shortcuts as keycaps in the keyboard shortcuts dialog.
- Prevent opening multiple MAME HOME directory selection dialogs.
- Update ymfm-sys to v0.4.0, improving YM2413 envelope behavior: apply key
  scaling to fixed rates, hold melodic modulators on key-off, and correct
  rhythm hi-hat and tom release rates.

## v0.21.0

- Add advanced search for chip-specific flag bytes and require an active chip
  when filtering VGM clock flags.
- Hide VGM chip-specific properties for inactive chips.
- Add a Windows initial library scan tip to the empty-library message.
- Prevent opening multiple library directory selection dialogs.
- Add an advanced search condition for nonzero VGM Volume Modifier values.
- Show the SHA-1 hash of the original file in Music properties.
- Add a Copy button to copy all Music properties.
- Show VGM clock flag interpretations in Music properties for applicable
  main-header and secondary extra-header clock entries.
- Show clock-selected chip variant names on the routing page without changing
  routing assignments.
- Show VGM clock-selected chip variants in Piano Roll and offer them as chip
  search tags, including secondary extra-header overrides.
- Add a file properties dialog for Music tracks.
- Add VGM clock-flag conditions to advanced search.
- Support VGM YM3438, YM2164, YM3812 stereo, K052539, and AY ZX-stereo flags
  in software playback.
- Approximate VGM VRC7 in software playback using ymfm's DS1001.
- Support legacy VGM SCSP clock values.

## v0.20.0

- Add advanced search for VGM header properties.
- Improve VGM compatibility for older files and DAC streams with soundlog v0.20.0.
- Use VGM extra-header clocks for second-chip playback and visualization.
- Align the PCM spectrum with the piano roll's audio presentation position.
- Refactor GUI modules for improved maintainability.

## v0.19.0

- Animate album track expansion and collapse.
- Toggle album tracks by clicking the album row in Music.
- Cache library scan results as gzip-compressed JSON for faster startup; use Rescan to refresh external changes.
- Swap the Update button's normal and hover background colors.

## v0.18.0

- Add per-channel mute and solo for YM SSG, SN76489 PSG, and AY-8910 PSG.
- Add a PCM chip spectrum analyzer to the Piano Roll.
- Update GPUI Kit to v0.12.0.

## v0.17.0

- Add S98 playback with library, Piano Roll, and NanoDrive routing support.
- Fix MDX PCM1 playback using the wrong PDX bank after bank-selection commands.
- Show elapsed and estimated total playback time in Library and Piano Roll, including before playback.
- Show the current or planned track's emulation and NanoDrive outputs in Playlist Routing.
- Improve audio processing efficiency and reduce stack usage.
- Update GPUI Kit to v0.11.0.
- Update rfd to v0.18.0.
- Replace the direct chrono dependency with jiff for recording timestamps.

## v0.16.1

- Include a desktop entry and icon in the Linux release archive.
- Fix NanoDrive 8 YM2151 stereo positioning during MDX playback.

## v0.16.0

- Add XGM/XGZ playback with library, Piano Roll, and NanoDrive routing support.
- Add initial software emulation support for all VGM sound chips.
- Show YMF271 FM voices in Piano Roll previews and playback.
- Correct YM2151 stereo positioning for NanoDrive 8 playback and MAME.

## v0.15.0

- Add NanoDrive 7 MAME plugin and routing support.
- Update ymfm-sys to 0.3.0.
- Add YM2413 Melodic/Rhythm and YMF262 A/B and C/D output gain controls to the Piano Roll.

## v0.14.0

- Handle Music album shortcuts throughout the Library screen.
- Support Ctrl+F and Cmd+F for Library search.
- Add a keyboard shortcuts dialog beside the Settings button.
- Restore the Library selection and Music album collapse state on startup.
- Shorten the library scan success notification.
- Queue direct OKIM6258 writes during MDX playback.
- Match the idle Update button color to the reference blue.
- Fix noise in emulated OKIM6258 VGM playback with direct data writes.
- Always show English system names in TRACK INFO.
- Add connection points on both sides of the MAME Bridge routing node.

## v0.13.0

- Group Music tracks by folder with artwork, English system names, and release-date details.
- Add per-album collapse controls, a folder toggle, and shortcuts to expand or collapse all albums.
- Expand Music album groups when selecting a Library folder.
- Use a matching charcoal background behind album and details artwork.
- Show system names as tags, enlarge album headers, and preserve Music track row height.
- Set MDX system metadata to Sharp X68000 and support system tags in Music search.
- Show all MAME systems in the Routing patchbay and connect supported systems to the selected NanoDrive.
- Pass MAME's YM2151 clock through the NanoDrive 8 bridge, including 4,026,987 Hz.

## v0.12.0

- Add MAME input support for NanoDrive 6 and 8, with built-in plugin installation.
- Reduce DC-related clicks in emulated OKIM6258 VGM playback.
- Show Library track counts and refine the remove button.
- Show a subtle animated meter for the playing track in Music and Playlist.
- Nudge the Playlist Routing row down slightly.
- Align Piano Roll panel bottom padding.
- Prevent early PSG notes during NanoDrive 6 playback start delay.
- Set playback fade-out and start delay in milliseconds.
- Reduce noise in emulated OKIM6258 VGM playback.
- Add master-volume control to the Piano Roll.
- Show the composer below the track title in the Piano Roll.
- Mute NanoDrive outputs before resetting between tracks to reduce reset noise.

## v0.11.0

- Allow selecting a preferred YM2608 rhythm ROM in General settings.
- Align ROM and recording folder path controls and allow clearing the WAV output folder.
- Use PipeWire playback and recording devices on Linux when available, with ALSA fallback and an option to show all devices.
- Add a macOS application menu and Command+Q shortcut to quit, even after the
  window is closed.
- Restore Music search text and tags on startup.
- Show chip routing destinations in the Piano Roll Channels panel.
- Separate routing sources, targets, adapters and playback plans without changing
  existing NanoDrive or YM2149 assignment behavior.

## v0.10.0

- Reflect YM2149 assignments in Routing, Music, and Playlist support indicators.
- Add opt-in YMFM YM2149 emulation for unrouted VGM AY8910-family chips.
- Show AY8910 and YM2149 tone channels in Piano Roll, including NanoDrive routes.
- Route YM2149 VGM writes to NanoDrive 7's AY-compatible YM2203 SSG.

## v0.9.0

- Play a single selected Playlist track with Enter.
- Focus the Music search box with Ctrl+F on the Library page.
- Allow Tab focus and Shift+Arrow range selection in the Music and Playlist lists.
- Use source filenames and readable timestamps for recordings, and warn about
  recoverable input interruptions.
- Add experimental per-track WAV recording from an audio input device.
- Add F5 playback and Piano Roll navigation, Shift+F5 stop, and sidebar icon tooltips.
- Add a playback start delay and show the initial silence in Piano Roll.
- Show full-path copying for a single selected Music or Playlist track.
- Reduce staggered Piano Roll updates when playback advances.
- Increase the spacing above the Routing connection boxes.
- Adjust the update notification button's default and hover colors.

## v0.8.0

- Improve NanoDrive playback buffering and avoid processing silent hardware
  audio, helping prevent timed DAC playback interruptions on Windows.
- Place the Routing editing warning beside the title to keep the layout stable,
  and remove the redundant connection-in-progress warning.
- Reduce the gap between NanoDrive connection status and chip ports.
- Add a button to clear Music search text and tags.
- Restore the window size and maximized state on startup, including on Wayland
  when the primary display is unavailable.

## v0.7.0

- Add a General setting to choose English or original VGM metadata.
- Add Playback settings for play count and fade-out duration.
- Add Playback settings to select the emulated audio output device and sample rate.
- Update gpui-kit to 0.9.0 and refresh other dependencies.
- Refine Routing labels and NanoDrive boxes, and update Playlist routing tags.
- Fix volume LFO reset handling during MDX playback when an LFO delay is configured.
- Prevent a console window from opening when launching the Windows MSVC build.
- Stop writing application and NanoDrive cleanup errors to standard error.

## v0.6.0

- Normalize NanoDrive 6/6.1 VGM startup writes before starting the timed DAC,
  reducing event FIFO pressure for dense initial register dumps.
- Preserve DAC buffering when dense FM/PSG writes exceed the timed-event FIFO,
  with ordered host-paced fallback and asynchronous DAC status polling.
- Restore normal STATUS polling after a successful retry so a lost response
  cannot throttle DAC transfers until the buffer underruns.

## v0.5.0

- Add a copy button to notifications, including full error details.
- Match the update notification button's blue to the reference color.
- Fix NanoDrive 8 startup prebuffer gaps caused by ADPCM render-ahead.
- Fix NanoDrive 8 ADPCM source playback resets while keeping the device decoder continuous.
- Add a Music context menu action to copy a track's full path.
- Fix timing discontinuities when VGM DAC stream frequency changes during playback.

## v0.4.0

- Publish an icon-bearing portable Windows executable and macOS DMG bundles,
  alongside the existing archives.
- Prepare transparent multi-size Windows and macOS application icons.
- Ignore OKIM6258 writes to `0x10`–`0x17` emitted by VGMMAME.
- Increase the Playlist playback title and elapsed time text sizes.
- Show a concise playback status without the file path.
- Show chip tags in Track Info.
- Simplify the Piano Roll Chip Gain panel and spell out NanoDrive in chip labels.
- Show an indeterminate progress meter in library scan notifications.
- Update scan progress in place instead of repeatedly showing the notification.
- Widen NanoDrive boxes to give serial port selectors more room.
- Add a NanoDrive Music search tag for chips advertised by connected devices.
- Number only connected NanoDrives, keep the last box available, and place the
  sequencer between emulation and NanoDrive routes.
- Accept fixed NanoDrive clocks within 10 ppm of the track's requested clock.
- Place NanoDrive connect and disconnect icons beside the port selector.
- Suppress scan error notifications on startup and directory removal; show them
  for Add directory and Rescan.
- Automatically route connected NanoDrive chips and replace routing profiles
  with connection boxes in the routing view.
- Show connected NanoDrive names in the Playlist transport.
- Refresh serial ports from the icon beside each port selector.
- Recognize NanoDrive 7 AY8910 and chip aliases, route AY to hardware, and
  reject conflicting shared chips or clocks before playback.
- Account for connected hardware routes in Music and Playlist support indicators.
- Group NanoDrive 6/6.1 YM2612 page 1 with its primary chip in Routing.
- Allow hardware SN76489 playback when the header enables Game Gear stereo
  but the track does not use non-default stereo masks.
- Adapt the timed DAC startup lead to the device's record and event capacities.
- Bound unanswered timed DAC traffic and collapse consecutive identical DAC
  writes at tick zero to avoid overloading NanoDrive during initialization.
- Pack DAC sample waits into data records to reduce streaming bandwidth.
- Retry delayed read-only timed DAC status queries to recover from incomplete
  NanoDrive serial responses without replaying writes.

## v0.3.0

- Show an Add directory hint when the library has no registered folders.
- Show SN76489 tone channels in the Piano Roll.
- Increase Track Info artwork to up to 192 x 192 pixels.
- Improve the quality of Track Info artwork downscaling.
- Preview the first playlist track and its Piano Roll controls before playback.
- Add per-instance FM channel mute/solo controls and distinct Piano Roll voice colors.
- Add per-chip and FM/SSG software gain controls (0-100%) to the Piano Roll.
- Rebalance emulated SN76489 and YM2203/YM2608/YM2610 SSG output against FM.
- Prepare Piano Roll previews with soundlog without rendering audio.
- Add keyboard navigation to Music and Playlist, with Enter to add tracks and Delete to remove entries.

## v0.2.0

- Filter Music by MDX or VGM format using search tags.
- Show format tags and right-align chip tags in Music.
- Improve Music and Playlist title hierarchy and show playlist positions.
- Show a warning on Playlist entries with chips not emulated by chipstream.
- Dim Music entries that declare chips unsupported by chipstream.
- Disable Add device until a serial port is selected.
- Show the number of selected Music or Playlist entries in the status bar.
- Add playlist playback controls to the Piano Roll view.
- Hide folders without tracks from the library tree.

## v0.1.0

- Initial release.
