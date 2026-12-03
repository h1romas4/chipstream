//! Bevy integration for chipstream.
//!
//! Add [`ChipstreamPlugin`] after Bevy's asset and audio plugins. Load VGM
//! files as [`ChipSong`] assets, or register VGM/MDX bytes directly. Use
//! [`Chipstream`] to start multiple songs, change gains and crossfade; poll
//! [`PlaybackEvent`] for initialization, completion and errors.
//!
//! MDX/PDX pairing is explicit and MDX files do not yet have an asset loader.
//! The worker renders ahead, so control and lifecycle events describe rendered
//! audio rather than device playback. Underruns insert silence. Independent
//! YM2151 effect chips can receive timed register writes. There is no
//! device-clock synchronization in the plugin yet.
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

mod effect;
mod output;
mod playback;
mod song;

use std::sync::{Mutex, mpsc};
use std::thread;

use bevy::asset::{AssetApp, AssetPlugin};
use bevy::audio::{AddAudioSource, AudioPlugin};
use bevy::prelude::*;

use output::{MixerSource, PendingOutput, setup_output};
use song::VgmLoader;

pub use playback::{Chipstream, ControlError, EffectChannel, PlaybackEvent, SongChannel};
pub use song::ChipSong;
pub use soundlog::chip::Ym2151Spec;

const RATE: u32 = 48_000;
const CHUNK: usize = 256;

/// Registers song assets and a worker-backed Bevy audio source.
///
/// Add Bevy's asset and audio plugins before this plugin. This first version
/// supports VGM and MDX playback and gain control; only VGM has an asset
/// loader so far. YM2151 effects use a fixed 3.072 MHz clock (48 kHz native
/// output). The experimental clock correction remains in the examples. The
/// output path allocates and uses standard channels, so is not real-time safe.
pub struct ChipstreamPlugin;

impl Plugin for ChipstreamPlugin {
    fn build(&self, app: &mut App) {
        assert!(
            app.is_plugin_added::<AssetPlugin>() && app.is_plugin_added::<AudioPlugin>(),
            "ChipstreamPlugin requires Bevy's AssetPlugin and AudioPlugin first"
        );
        app.init_asset::<ChipSong>()
            .init_asset_loader::<VgmLoader>()
            .add_audio_source::<MixerSource>();
        let (control, worker) = Chipstream::new();
        let (sender, receiver) = mpsc::sync_channel(4);
        thread::Builder::new()
            .name("chipstream-render".into())
            .spawn(move || worker.run(sender))
            .expect("failed to spawn chipstream render worker");
        app.insert_resource(control)
            .insert_resource(PendingOutput(Mutex::new(Some(receiver))))
            .add_systems(Startup, setup_output);
    }
}
