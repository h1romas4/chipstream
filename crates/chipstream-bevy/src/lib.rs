//! Bevy integration for chipstream.
//!
//! The `crossfade` example mixes two VGM files offline. The `streaming` example
//! renders one VGM on a worker and sends bounded PCM blocks to a Bevy audio
//! source; pass `--render-only` to either example to run without an audio
//! device. Streaming currently inserts silence on underrun and does not
//! synchronize with game time. It is a PoC, not a real-time-safe audio path.
//! The `live_crossfade` example adds worker-side track controls and a live
//! crossfade; its controls apply after already-rendered audio. It logs progress
//! relative to game time, but decoder consumption is not device playback and
//! its opt-in `--sync` speed correction cannot guarantee screen sync.
//! It also demonstrates timed YM2151 sound effects on independent chips.
