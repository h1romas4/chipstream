//! Bevy integration for chipstream.
//!
//! Add [`ChipstreamPlugin`] after Bevy's asset and audio plugins. Load VGM
//! files as [`ChipSong`] assets, or register VGM/MDX bytes directly. Use
//! [`Chipstream`] to start multiple songs, change gains and crossfade; poll
//! [`PlaybackEvent`] for initialization, completion and errors.
//!
//! MDX assets resolve their named PDX beside the MDX in the same asset source.
//! The worker renders ahead, so control and lifecycle events describe rendered
//! audio rather than device playback. Underruns insert silence. Independent
//! YM2151 effect chips can receive timed register writes. [`PlaybackClock`]
//! observes decoder progress against virtual time and offers opt-in
//! experimental speed correction; it does not observe the device clock.
//! [`Chipstream::play_configured`] and [`Chipstream::with_sequencer`] run
//! sequencer operations on the render worker, including typed write filters.
//!
//! The `vgm_offline_crossfade` example mixes two VGM files offline.
//! `vgm_streaming` uses the plugin, while `--render-only` renders without an
//! audio device. `vgm_ym2151_effects` plays a VGM with independent effects.
//! `vgm_live_crossfade` demonstrates song controls, YM2151 effects, clock
//! observations and optional speed correction through the plugin.
//! `mdx_asset_loading` loads an MDX and its PDX through Bevy's asset server.
//! `vgm_channel_mute` filters a YM2151 channel's key-on writes.
//! `vgm_native_effects` configures native-output and stereo group effects.
//! A device-free test of Rodio's player construction showed an initial stereo
//! channel mismatch; its effect on real devices has not been verified.

mod clock;
mod effect;
mod output;
mod playback;
mod sequencer;
mod song;

use std::sync::{Mutex, mpsc};
use std::thread;

use bevy::asset::{AssetApp, AssetPlugin};
use bevy::audio::{AddAudioSource, AudioPlugin};
use bevy::prelude::*;

use output::{MixerSource, PendingOutput, setup_output};
use song::{MdxLoader, VgmLoader};

pub use chipstream::audio::{
    AudioError, Gain, NativeEffect, StereoBalance, StereoBlock, StereoEffect,
};
pub use chipstream::chip::SampleRate;
pub use chipstream::sequencer::{Chip, EffectId, Instance, NativeOutput, OutputGroupId};
pub use clock::{ClockObservation, PlaybackClock};
pub use playback::{
    Chipstream, ControlError, EffectChannel, PlaybackEvent, SequencerOperationId, SongChannel,
};
pub use sequencer::{SequencerAccess, SequencerAlreadyStarted, SequencerOperationResult};
pub use song::ChipSong;
pub use soundlog::chip::Ym2151Spec;

const RATE: u32 = 48_000;
const CHUNK: usize = 256;

/// Registers song assets and a worker-backed Bevy audio source.
///
/// Add Bevy's asset and audio plugins before this plugin. This first version
/// supports VGM and MDX playback and gain control. MDX PDX references use the
/// final path component, in the same directory and asset source. The exact
/// spelling is tried first; when no extension is present, `.pdx` then `.PDX`
/// are tried. Case matching depends on the asset source; no directory-wide
/// case-insensitive search is performed. Missing or invalid PDX data fails
/// the MDX asset load. PDX is tracked as a loader dependency; existing song
/// instances retain the bytes they started with. Processed asset deployments
/// must include the referenced PDX files alongside their MDX files.
/// YM2151 effects use a fixed 3.072 MHz clock (48 kHz native
/// output). Optional experimental speed correction changes pitch and does not
/// guarantee device synchronization. The output path allocates and uses
/// standard channels, so is not real-time safe.
pub struct ChipstreamPlugin;

impl Plugin for ChipstreamPlugin {
    fn build(&self, app: &mut App) {
        assert!(
            app.is_plugin_added::<AssetPlugin>() && app.is_plugin_added::<AudioPlugin>(),
            "ChipstreamPlugin requires Bevy's AssetPlugin and AudioPlugin first"
        );
        app.init_asset::<ChipSong>()
            .init_asset_loader::<VgmLoader>()
            .init_asset_loader::<MdxLoader>()
            .add_audio_source::<MixerSource>();
        let (control, worker) = Chipstream::new();
        let metrics = worker.metrics();
        let (sender, receiver) = mpsc::sync_channel(4);
        thread::Builder::new()
            .name("chipstream-render".into())
            .spawn(move || worker.run(sender))
            .expect("failed to spawn chipstream render worker");
        app.insert_resource(control)
            .insert_resource(PendingOutput(Mutex::new(Some(receiver)), metrics.clone()))
            .insert_resource(PlaybackClock::new(metrics))
            .add_systems(Startup, setup_output)
            .add_systems(Update, clock::update_clock);
    }
}
