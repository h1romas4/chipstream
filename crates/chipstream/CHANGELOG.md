# Changelog

## Unreleased

## v0.12.0

- Update `ymfm-sys` to v0.7.0, including ymfm upstream `de0929f`.
- Configure external YM2608 and YMF278B ROMs with `ExternalRom` in sequencer
  options or `GeneratorConfig` instead of ROM setters. `VgmSequencerOptions`
  and `S98SequencerOptions` are no longer `Copy`.
- Add `ExternalRom::new` to accept owned, borrowed, or shared ROM bytes.
- Deliver external ROMs to registered chip backends via
  `SoundChip::set_external_rom`, or return an error if unsupported.

## v0.11.0

- Update the `soundlog` dependency to v0.23.0.
- Ignore writes to unmapped RF5C68 and RF5C164 registers for VGM compatibility.
- Remove `GeneratorStreamLimits::max_data_block_count`; the data-block size
  budget now includes per-block metadata.
- Add `PlaybackOptions::max_document_commands` for MDX, S98, and XGM
  playback constructors. This changes public `PlaybackOptions` literals.
- Replace generator and format-specific wait-reset command limits with
  source-time-replenished work limits. Configure VGM stream work before
  playback with `set_stream_work_limits`. This changes public options fields.

## v0.10.0

- Enable WonderSwan headphone output for VGM playback when the first register
  write does not set the output-control register.
- Initialize NES APU channels for VGM playback when the first register write
  does not set the channel-enable register.

## v0.9.0

- Add shared native capture work accounting for audio engines.
- Bound per-voice and aggregate queued PCM and native samples during sequencer
  rendering and seeking, including estimated clock ticks for GB and NES.
  Configure these limits with `VgmRenderLimits` before playback; limit
  violations fail the sequencer.
- Add `YmfmChip` constructors for YM2413, YM2151, YM2612, and YM2610
  variants using default callbacks.

## v0.8.0

- Add `StereoMatrix::convert_into` and `StereoBlock::into_frames` to reuse
  frame buffers across stereo conversions.
- Respect the YMZ280B external-memory enable bit during sample playback.
- Add `TimelineMixer` for mixing aligned PCM channels with scheduled gain
  automation, plus `GainRamp` and ramped mixing methods on `StereoMixer`.
- Update `ymfm-sys` to v0.6.0.

## v0.7.0

- Update `ymfm-sys` to v0.5.0, including YM2413 envelope accuracy fixes.
  Building now requires a C++17-compatible compiler.
- Add an optional standard channel mute and solo selection policy.
- Add shared AY8910 and YM2149 factory functions and YM2149 registry helpers.
- Expose the underlying VGM sequencer through `XgmSequencer` dereferencing
  instead of duplicate forwarding methods.
- Add shared channel-mute tracking, write filtering, and native output-mask
  adapters. Mute policy remains application-defined.
- Add `NesApu::set_channel_mute_mask` for the five APU channels and FDS without
  interrupting their internal state. Output filters can retain a short tail;
  snapshots preserve the mask and reset clears it.
- Add `GbDmg::set_channel_mute_mask` to mute pulse, wave, and noise output
  without interrupting channel state. Snapshots preserve the mask; reset clears it.
- Add `Pokey::set_channel_mute_mask` and expose `Pokey::for_vgm` for custom
  VGM backends. Output masking preserves timers and filters; snapshots preserve
  the mask and reset clears it.
- Add `Huc6280::set_channel_mute_mask` to mute wavetable, DDA, and noise output
  without interrupting channel or LFO state. Snapshots preserve the mask; reset
  clears it.
- Add `Vsu::set_channel_mute_mask` to mute wavetable and noise channels in the
  output mix without interrupting their internal state. Snapshots preserve the
  mask; reset clears it.

## v0.6.0

- Update the `soundlog` dependency to v0.22.0.
- Use periodically rebased 32-bit Mikey timer timestamps to avoid long-running saturation.
- Limit XGM's cumulative generated sample position and PCM event index to `u32`;
  exceeding their range returns `ParseError::DataInconsistency`.
- `S98LoopMarker::sample()` now returns `Option<u32>`.
- `ExecutionEvent::sample` is now `u32`. MDX sequencers return
  `MdxConvertError::SamplePositionOverflow` beyond `u32::MAX` generated samples.
- Limit the cumulative S98 generated sample position to `u32::MAX`; exceeding
  it returns `S98PlaybackError::TimeOverflow`, including during unlimited looping.
- Replace MDX and S98 tick limits and the XGM frame limit with a source-time
  limit, `max_duration`, defaulting to 20 minutes per traversal.
- Propagate finite S98 and XGM loop-count overflow errors; unlimited playback
  does not accumulate those counts.
- Propagate MDX loop-count overflow errors.
- Propagate VGM stream sample-position and loop-count overflow errors.
- Reset source-time limits at song-loop boundaries.
- Raise the built-in duration scan limit to 15,000,000 stream results.

## v0.5.0

### Changed

- Updated `ymfm-sys` to v0.4.0, including YMFM playback and state-saving fixes.
- Restore active Y8950 ADPCM playback correctly from snapshots.

## v0.4.0

### Breaking API Changes

- Updated the `soundlog` dependency to v0.21.0.
- Added `AyOutputSettings::zx_stereo` and new `ChipBackendSettings` variants.

### Changed

- Convert legacy SCSP sample-rate clocks to input clocks for all backends.
- Honor VGM YM3438, YM2164, YM3812 stereo, K052539, and AY ZX-stereo flags.
- Approximate VGM VRC7 with ymfm's DS1001 and its substitute instruments.
- Pass the per-instance YM2413, YM2612, YM2151, YM3812, and K051649 settings to factories.
- Reject YMFM snapshots from a different chip variant.

## v0.3.0

### Breaking API Changes

- Updated the `soundlog` dependency to v0.20.0.

### Fixed

- Apply VGM extra-header clocks to the second chip only.

## v0.2.0

### Breaking API Changes

- `GeneratorConfig` now supports configurable VGM stream resource limits shared by custom-generator playback, reconstruction, and duration scans.
- `GeneratorConfig` now includes loop markers and fade configuration for custom generators.
- Custom generators now reject writes to missing chip instances by default. Set `GeneratorConfig::strict_chip_writes` to `false` to ignore them.
- `track_state` now reports missing chip instances, and `track_state_with_voice_clocks` returns the number of enabled trackers.
- `StreamReconstruction` now preserves the underlying `ParseError` instead of converting it to a string.
- Configure generator PWM compatibility through `GeneratorConfig` rather than `set_pwm_compatibility`.

### Added

- S98 playback, duration measurement, and metadata are now supported.
- Custom generators and MDX playback now provide typed execution notifications aligned to output frames, including checkpoint and seek handling.
- Reconstructible generator factories enable checkpoint and seek support.
- Custom-generator playback duration can be measured with a bounded command scan.
- XGM sequencers now support output pan, effects, write callbacks, state tracking, and command-position tracking.

### Improved

- The DC blocker now uses f32 arithmetic.
- Sequencer capture buffers are reused, and resampled frames are appended directly to the output queue.
- Sequencer voice construction uses less stack space.
- MultiPCM lookup tables are shared, reducing stack usage and per-instance memory.
- The SCSP noise table is shared statically instead of being allocated per instance.
- Documentation and playback examples have been clarified.
