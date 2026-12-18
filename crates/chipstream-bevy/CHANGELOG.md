# Changelog

## Unreleased

- Mark `PlaybackEvent`, `SongPlaybackState`, `SongOperation`, `EffectOperation`,
    `ControlError`, and `ClockObservation` as
  `#[non_exhaustive]`. This is a breaking change: downstream exhaustive matches
    need a wildcard arm, and `ClockObservation` can no longer be constructed or
    exhaustively destructured outside the crate.
- Replace the `mdx` package keyword with `bevy`.