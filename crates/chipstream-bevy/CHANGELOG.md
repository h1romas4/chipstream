# Changelog

## Unreleased

## v0.6.0

- Update `chipstream` to v0.12.0.
- Add `OutputControl` to pause and resume the entire mix on native and Web
  without consuming queued PCM or advancing the output frame counter.
- Re-anchor `PlaybackClock` after a mix pause even when it begins and ends
  between Bevy updates.
- Configure external ROMs through song sequencer options instead of
  `SequencerAccess` ROM setters. Re-export `ExternalRom` and `ExternalRomKind`.

## v0.5.0

- Update `chipstream` to v0.11.0 and `soundlog` to v0.23.0.
- Re-export `StreamWorkLimits`; MDX, S98, and XGM options now use time-based
  work limits instead of wait-reset command limits.
- Add `PlaybackOptions::max_document_commands` for MDX, S98, and XGM playback.

## v0.4.0

- Update the `chipstream` dependency to v0.10.0.

## v0.3.0

- Add song controls, event subscriptions, and a playback counter independent
  of Bevy updates.

## v0.2.0

- Update the `chipstream` dependency to v0.9.0.
- Bound native capture and GB/NES clock work when rendering effect channels;
  limit errors are reported as effect playback errors.
- Mark `PlaybackEvent`, `SongPlaybackState`, `SongOperation`, `EffectOperation`,
  `ControlError`, and `ClockObservation` as
  `#[non_exhaustive]`. This is a breaking change: downstream exhaustive matches
  need a wildcard arm, and `ClockObservation` can no longer be constructed or
  exhaustively destructured outside the crate.
- Replace the `mdx` package keyword with `bevy`.
- Add `create_effect_with_config` and typed chip settings for YM2413, YM2151,
  YM2612, YM2610, AY-family chips, SN76489, K051649, and NES APU.
- Add the `nes_fds` feature for NES APU effects with FDS expansion audio.
