#![doc = include_str!("../README.md")]

mod clock;
mod effect;
mod output;
mod playback;
mod sequencer;
mod song;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(any(test, target_arch = "wasm32"))]
mod web_output;

#[cfg(not(target_arch = "wasm32"))]
use std::thread;
#[cfg(not(target_arch = "wasm32"))]
use std::{num::NonZeroUsize, sync::Mutex};

use bevy::asset::{AssetApp, AssetPlugin};
#[cfg(not(target_arch = "wasm32"))]
use bevy::audio::{AddAudioSource, AudioPlugin};
use bevy::prelude::*;

#[cfg(not(target_arch = "wasm32"))]
use output::{MixerSource, PendingOutput, native_output_channel, setup_output};
#[cfg(feature = "mdx")]
use song::MdxLoader;
#[cfg(feature = "s98")]
use song::S98Loader;
use song::VgmLoader;
#[cfg(feature = "xgm")]
use song::XgmLoader;

pub use chipstream::audio::{
    AudioError, Gain, NativeEffect, StereoBalance, StereoBlock, StereoEffect,
};
pub use chipstream::chip::{ChipRegisterWrite, SampleRate};
#[cfg(feature = "mdx")]
pub use chipstream::sequencer::MdxSequencerOptions;
#[cfg(feature = "s98")]
pub use chipstream::sequencer::S98SequencerOptions;
#[cfg(feature = "xgm")]
pub use chipstream::sequencer::XgmSequencerOptions;
pub use chipstream::sequencer::{
    Chip, EffectId, ExternalRom, ExternalRomKind, Instance, NativeOutput, OutputGroupId,
};
pub use chipstream::sequencer::{PlaybackOptions, StreamWorkLimits, VgmSequencerOptions};
pub use clock::{ClockObservation, PlaybackClock, PlaybackCounter, frame_difference};
#[cfg(feature = "k051649")]
pub use effect::K051649EffectConfig;
#[cfg(feature = "nes_apu")]
pub use effect::NesApuEffectConfig;
pub use effect::{
    Ay8910EffectConfig, Ay8910Variant, EffectChipConfig, MAX_PENDING_EFFECT_WRITES,
    Ym2151EffectConfig, Ym2151Variant, Ym2413EffectConfig, Ym2413Variant, Ym2610EffectConfig,
    Ym2610Variant, Ym2612EffectConfig, Ym2612Variant,
};
#[cfg(feature = "sn76496")]
pub use effect::{Sn76489EffectConfig, Sn76496Config};
pub use output::OutputControl;
pub use playback::{
    Chipstream, ControlError, EffectChannel, EffectOperation, PlaybackEvent, PlaybackEventReceiver,
    SequencerOperationId, SongChannel, SongController, SongOperation, SongPlaybackState,
};
pub use sequencer::{SequencerAccess, SequencerAlreadyStarted, SequencerOperationResult};
pub use song::ChipSong;
pub use soundlog::chip::{self as chip_specs, PsgSpec, Ym2151Spec};
#[cfg(target_arch = "wasm32")]
pub use web::WebAudio;

/// Mixer output rate in stereo frames per second.
const RATE: u32 = 48_000;
/// Number of stereo frames rendered per mixer block.
const CHUNK: usize = 256;

/// Native output queue configuration, read when [`ChipstreamPlugin`] is added.
///
/// Insert this resource before the plugin to change the queue capacity. A
/// larger queue can prevent underruns when the audio device requests large
/// bursts, but delays changes to playback and effects. The default is four
/// blocks; each block currently contains 256 stereo frames at 48 kHz.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Resource, Clone, Copy, Debug)]
pub struct NativeOutputConfig {
    /// Number of PCM blocks that may be queued for the audio decoder.
    pub buffer_blocks: NonZeroUsize,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for NativeOutputConfig {
    /// Use a four-block native PCM queue.
    fn default() -> Self {
        Self {
            buffer_blocks: NonZeroUsize::new(4).expect("four is nonzero"),
        }
    }
}

/// Registers song assets and worker-backed audio output.
///
/// On native targets, add Bevy's asset and audio plugins before this plugin.
/// On WebAssembly, add the asset plugin and insert a `WebAudio` non-send resource
/// first; Bevy Audio must not be enabled.
///
/// Supports VGM playback and gain control, with optional MDX, XGM v1, and S98
/// playback. Independent effects support YMFM chips and feature-gated non-PCM
/// backends.
///
/// With `mdx` enabled, MDX PDX references use the final path component in the
/// same directory and asset source. The exact spelling is tried first; when no
/// extension is present, `.pdx` then `.PDX` are tried. Case matching depends
/// on the asset source; no directory-wide case-insensitive search is performed.
///
/// Missing or invalid PDX data fails the MDX asset load. PDX is tracked as a
/// loader dependency; existing song instances retain their original bytes.
/// Processed asset deployments must include referenced PDX files alongside MDX.
///
/// Optional experimental speed correction changes pitch and does not
/// guarantee device synchronization. Native output uses channels and is not
/// real-time safe; the Web AudioWorklet uses a bounded PCM queue.
pub struct ChipstreamPlugin;

impl Plugin for ChipstreamPlugin {
    /// Register assets, start the render worker, and install output systems.
    fn build(&self, app: &mut App) {
        #[cfg(not(target_arch = "wasm32"))]
        assert!(
            app.is_plugin_added::<AssetPlugin>() && app.is_plugin_added::<AudioPlugin>(),
            "ChipstreamPlugin requires Bevy's AssetPlugin and AudioPlugin first"
        );
        #[cfg(target_arch = "wasm32")]
        assert!(
            app.is_plugin_added::<AssetPlugin>(),
            "ChipstreamPlugin requires Bevy's AssetPlugin first"
        );
        app.init_asset::<ChipSong>()
            .init_asset_loader::<VgmLoader>();
        #[cfg(feature = "mdx")]
        app.init_asset_loader::<MdxLoader>();
        #[cfg(feature = "s98")]
        app.init_asset_loader::<S98Loader>();
        #[cfg(feature = "xgm")]
        app.init_asset_loader::<XgmLoader>();
        let (control, worker) = Chipstream::new();
        let metrics = worker.metrics();
        #[cfg(not(target_arch = "wasm32"))]
        {
            app.init_resource::<NativeOutputConfig>();
            app.add_audio_source::<MixerSource>();
            let (sender, receiver) =
                native_output_channel(*app.world().resource::<NativeOutputConfig>());
            thread::Builder::new()
                .name("chipstream-render".into())
                .spawn(move || worker.run(sender))
                .expect("failed to spawn chipstream render worker");
            app.insert_resource(PendingOutput(Mutex::new(Some(receiver)), metrics.clone()))
                .add_systems(Startup, setup_output);
        }
        #[cfg(target_arch = "wasm32")]
        app.world()
            .get_non_send::<WebAudio>()
            .expect("insert WebAudio as a non-send resource before ChipstreamPlugin")
            .attach(worker, metrics.clone())
            .expect("failed to initialize chipstream Web output");
        app.insert_resource(control)
            .insert_resource(OutputControl(metrics.clone()))
            .insert_resource(PlaybackClock::new(metrics))
            .add_message::<PlaybackEvent>()
            .add_systems(PreUpdate, dispatch_events)
            .add_systems(Update, clock::update_clock);
    }
}

/// Forward worker events to Bevy messages and report a disconnected worker once.
fn dispatch_events(
    audio: Res<Chipstream>,
    mut messages: MessageWriter<PlaybackEvent>,
    mut failed: Local<bool>,
) {
    if *failed {
        return;
    }
    loop {
        match audio.try_event() {
            Ok(Some(event)) => {
                messages.write(event);
            }
            Ok(None) => break,
            Err(error) => {
                messages.write(PlaybackEvent::Error {
                    channel: None,
                    operation: None,
                    message: error.to_string(),
                });
                *failed = true;
                break;
            }
        }
    }
}
