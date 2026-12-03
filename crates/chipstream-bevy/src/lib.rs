#![doc = include_str!("../README.md")]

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
