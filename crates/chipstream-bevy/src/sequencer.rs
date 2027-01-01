//! Worker-side access to song sequencer configuration and state.

use chipstream::audio::{NativeEffect, StereoEffect};
use chipstream::sequencer::{
    Chip, EffectId, Instance, NativeOutput, OutputGroupId, VgmStateTracker, VgmWriteCallbackTarget,
    channel_mute::ChannelMutePolicy,
};
use soundlog::chip::event::StateEvent;
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use crate::playback::Sequencer;

/// Result returned by a worker-side sequencer operation.
pub type SequencerOperationResult = Result<(), Box<dyn Error>>;

/// Access to a song's sequencer on the render worker.
///
/// The exposed methods mirror the corresponding format sequencer methods.
/// Rendering and seeking remain under the plugin's control. Filters
/// and callbacks also run on the shared worker; they must not block or panic.
pub struct SequencerAccess<'a> {
    /// Sequencer owned by the active song track.
    sequencer: &'a mut Sequencer,
    /// Whether rendering has started and setup-only operations are closed.
    started: bool,
    /// Mixer frame at which the operation is applied.
    output_frame: u32,
    /// Whether mutable access has invalidated a repeat checkpoint.
    modified: bool,
}

/// A sequencer operation cannot be performed at the current playback stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequencerAlreadyStarted;

impl fmt::Display for SequencerAlreadyStarted {
    /// Describe why setup-only operations are unavailable.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("setup-only operations must be configured before rendering")
    }
}

impl Error for SequencerAlreadyStarted {}

impl SequencerAccess<'_> {
    /// Create an operation view with modification tracking initially clear.
    pub(crate) fn new(
        sequencer: &mut Sequencer,
        started: bool,
        output_frame: u32,
    ) -> SequencerAccess<'_> {
        SequencerAccess {
            sequencer,
            started,
            output_frame,
            modified: false,
        }
    }

    /// Report whether the operation requested mutable sequencer access.
    pub(crate) fn modified(&self) -> bool {
        self.modified
    }

    /// Mark the sequencer as modified before exposing mutable access.
    fn sequencer_mut(&mut self) -> &mut Sequencer {
        self.modified = true;
        self.sequencer
    }

    /// Mixer output frame at which this operation is applied.
    ///
    /// During `play_configured`, this is the first frame of the song on the
    /// mixer timeline, provided playback starts successfully. Sequencer event
    /// frame positions are relative to that frame. The counter wraps at
    /// `u32::MAX` and describes rendering, not device playback.
    pub fn output_frame(&self) -> u32 {
        self.output_frame
    }

    /// Return the song's playable chip instances.
    pub fn chip_instances(&self) -> Vec<(Chip, Instance)> {
        match &*self.sequencer {
            Sequencer::Vgm(player) => player.chip_instances().collect(),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.chip_instances().collect(),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.chip_instances().collect(),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.chip_instances().collect(),
        }
    }

    /// Supply the unbundled YM2608 rhythm ROM for a VGM chip before rendering.
    ///
    /// Returns an error for an empty ROM, an absent chip, a non-VGM song, or
    /// an operation performed after rendering has started.
    pub fn set_ym2608_rhythm_rom(
        &mut self,
        instance: Instance,
        data: &[u8],
    ) -> SequencerOperationResult {
        if self.started {
            return Err(SequencerAlreadyStarted.into());
        }
        if data.is_empty() {
            return Err("YM2608 rhythm ROM is empty".into());
        }
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.set_ym2608_rhythm_rom(instance, data)?,
            #[cfg(any(feature = "mdx", feature = "xgm", feature = "s98"))]
            _ => return Err("YM2608 rhythm ROM is supported only for VGM songs".into()),
        }
        Ok(())
    }

    /// Supply an external YMF278B ROM for a VGM chip before rendering.
    ///
    /// The caller is responsible for deciding whether the song needs the ROM.
    /// VGM ROM blocks may replace its contents during playback.
    pub fn set_ymf278b_rom(&mut self, instance: Instance, data: &[u8]) -> SequencerOperationResult {
        if self.started {
            return Err(SequencerAlreadyStarted.into());
        }
        if data.is_empty() {
            return Err("YMF278B ROM is empty".into());
        }
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.set_ymf278b_rom(instance, data)?,
            #[cfg(any(feature = "mdx", feature = "xgm", feature = "s98"))]
            _ => return Err("YMF278B ROM is supported only for VGM songs".into()),
        }
        Ok(())
    }

    /// Install or clear the channel-mute write stage.
    ///
    /// Write-based muting affects later writes, not already rendered audio or
    /// registers already written. Native output-mask chips additionally require
    /// a muted backend factory configured before the sequencer is created.
    pub fn set_channel_mute(&mut self, policy: Option<Arc<dyn ChannelMutePolicy>>) {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.set_channel_mute(policy),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.set_channel_mute(policy),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.set_channel_mute(policy),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.set_channel_mute(policy),
        }
    }

    /// Set the post-resampling gain of a chip instance.
    pub fn set_chip_gain(
        &mut self,
        chip: Chip,
        instance: Instance,
        gain: f32,
    ) -> SequencerOperationResult {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.set_chip_gain(chip, instance, gain)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.set_chip_gain(chip, instance, gain)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.set_chip_gain(chip, instance, gain)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.set_chip_gain(chip, instance, gain)?,
        }
        Ok(())
    }

    /// Return the native output layout of a chip instance.
    pub fn output_layout(
        &self,
        chip: Chip,
        instance: Instance,
    ) -> Result<&'static [NativeOutput], Box<dyn Error>> {
        Ok(match &*self.sequencer {
            Sequencer::Vgm(player) => player.output_layout(chip, instance)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.output_layout(chip, instance)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.output_layout(chip, instance)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.output_layout(chip, instance)?,
        })
    }

    /// Set gains for the native outputs in [`Self::output_layout`] order.
    pub fn set_output_gains(
        &mut self,
        chip: Chip,
        instance: Instance,
        gains: &[f32],
    ) -> SequencerOperationResult {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.set_output_gains(chip, instance, gains)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.set_output_gains(chip, instance, gains)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.set_output_gains(chip, instance, gains)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.set_output_gains(chip, instance, gains)?,
        }
        Ok(())
    }

    /// Set or clear a native output's pan.
    pub fn set_output_pan(
        &mut self,
        chip: Chip,
        instance: Instance,
        output: usize,
        pan: Option<f32>,
    ) -> SequencerOperationResult {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.set_output_pan(chip, instance, output, pan)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.set_output_pan(chip, instance, output, pan)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.set_output_pan(chip, instance, output, pan)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.set_output_pan(chip, instance, output, pan)?,
        }
        Ok(())
    }

    /// Append an effect to a native output before gain and stereo routing.
    ///
    /// The effect's `Clone` must snapshot its processing state independently.
    /// Effects run on the render worker at the chip's native rate and must not
    /// block or panic. Their tails are truncated at the source's end.
    pub fn add_output_effect<T: NativeEffect + Clone + 'static>(
        &mut self,
        chip: Chip,
        instance: Instance,
        output: usize,
        effect: T,
    ) -> Result<EffectId<T>, Box<dyn Error>> {
        Ok(match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.add_output_effect(chip, instance, output, effect)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.add_output_effect(chip, instance, output, effect)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.add_output_effect(chip, instance, output, effect)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.add_output_effect(chip, instance, output, effect)?,
        })
    }

    /// Group native outputs for stereo effects.
    pub fn create_output_group(
        &mut self,
        chip: Chip,
        instance: Instance,
        outputs: &[usize],
    ) -> Result<OutputGroupId, Box<dyn Error>> {
        Ok(match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.create_output_group(chip, instance, outputs)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.create_output_group(chip, instance, outputs)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.create_output_group(chip, instance, outputs)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.create_output_group(chip, instance, outputs)?,
        })
    }

    /// Remove an output group and its effects.
    pub fn remove_output_group(&mut self, group: &OutputGroupId) -> SequencerOperationResult {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.remove_output_group(group)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.remove_output_group(group)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.remove_output_group(group)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.remove_output_group(group)?,
        }
        Ok(())
    }

    /// Append a stereo effect to an output group.
    ///
    /// The effect's `Clone` must snapshot its processing state independently.
    /// Effects run on the render worker at the chip's native rate and must not
    /// block or panic. Their tails are truncated at the source's end.
    pub fn add_group_effect<T: StereoEffect + Clone + 'static>(
        &mut self,
        group: &OutputGroupId,
        effect: T,
    ) -> Result<EffectId<T>, Box<dyn Error>> {
        Ok(match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.add_group_effect(group, effect)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.add_group_effect(group, effect)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.add_group_effect(group, effect)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.add_group_effect(group, effect)?,
        })
    }

    /// Access an installed effect between render calls.
    ///
    /// Changes affect newly captured PCM, not queued audio or resampler history.
    pub fn effect_mut<T: 'static>(&mut self, id: &EffectId<T>) -> Result<&mut T, Box<dyn Error>> {
        Ok(match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.effect_mut(id)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.effect_mut(id)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.effect_mut(id)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.effect_mut(id)?,
        })
    }

    /// Remove an installed effect.
    pub fn remove_effect<T>(&mut self, id: &EffectId<T>) -> SequencerOperationResult {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.remove_effect(id)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.remove_effect(id)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.remove_effect(id)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.remove_effect(id)?,
        }
        Ok(())
    }

    /// Move an effect to a zero-based position within its existing chain.
    pub fn move_effect<T>(
        &mut self,
        id: &EffectId<T>,
        position: usize,
    ) -> SequencerOperationResult {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.move_effect(id, position)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.move_effect(id, position)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.move_effect(id, position)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.move_effect(id, position)?,
        }
        Ok(())
    }

    /// Register a typed write filter, replacing the existing filter for its type.
    ///
    /// Filters run on the render worker, may run ahead of output, and do not
    /// change already rendered PCM. Observers see the original writes.
    /// See [`VgmSequencer::filter_write`](chipstream::sequencer::VgmSequencer::filter_write).
    pub fn filter_write<C, F>(&mut self, filter: F)
    where
        C: VgmWriteCallbackTarget,
        F: FnMut(Instance, C, usize) -> C + 'static,
    {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.filter_write(filter),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.filter_write(filter),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.filter_write(filter),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.filter_write(filter),
        }
    }

    /// Register an output-aligned write callback before rendering starts.
    ///
    /// A callback replaces the existing callback for the same write type.
    pub fn on_write<C, F>(&mut self, callback: F) -> Result<(), SequencerAlreadyStarted>
    where
        C: VgmWriteCallbackTarget,
        F: FnMut(Instance, C, usize, Option<Vec<StateEvent>>) + 'static,
    {
        if self.started {
            return Err(SequencerAlreadyStarted);
        }
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.on_write(callback),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.on_write(callback),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.on_write(callback),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.on_write(callback),
        }
        Ok(())
    }

    /// Register a state-change callback before rendering starts.
    pub fn on_state_change<C, F>(&mut self, callback: F) -> Result<(), SequencerAlreadyStarted>
    where
        C: VgmWriteCallbackTarget,
        F: FnMut(Instance, usize, Vec<StateEvent>) + 'static,
    {
        if self.started {
            return Err(SequencerAlreadyStarted);
        }
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.on_state_change::<C, F>(callback),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.on_state_change::<C, F>(callback),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.on_state_change::<C, F>(callback),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.on_state_change::<C, F>(callback),
        }
        Ok(())
    }

    /// Enable a state tracker for an existing chip instance before rendering.
    pub fn track_state<S: VgmStateTracker>(
        &mut self,
        instance: Instance,
        clock: f32,
    ) -> SequencerOperationResult {
        if self.started {
            return Err(SequencerAlreadyStarted.into());
        }
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.track_state::<S>(instance, clock)?,
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.track_state::<S>(instance, clock)?,
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.track_state::<S>(instance, clock)?,
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.track_state::<S>(instance, clock)?,
        }
        Ok(())
    }

    /// Enable trackers using each matching chip's effective clock before rendering.
    pub fn track_state_with_voice_clocks<S: VgmStateTracker>(
        &mut self,
    ) -> Result<usize, SequencerAlreadyStarted> {
        if self.started {
            return Err(SequencerAlreadyStarted);
        }
        Ok(match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.track_state_with_voice_clocks::<S>(),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.track_state_with_voice_clocks::<S>(),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.track_state_with_voice_clocks::<S>(),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.track_state_with_voice_clocks::<S>(),
        })
    }

    /// Report and clear whether state-only callbacks were dropped.
    pub fn take_state_event_overflow(&mut self) -> bool {
        match self.sequencer_mut() {
            Sequencer::Vgm(player) => player.take_state_event_overflow(),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.take_state_event_overflow(),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.take_state_event_overflow(),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.take_state_event_overflow(),
        }
    }

    /// Return the sequencer output position, not the device playback position.
    pub fn position_frames(&self) -> usize {
        match &*self.sequencer {
            Sequencer::Vgm(player) => player.position_frames(),
            #[cfg(feature = "mdx")]
            Sequencer::Mdx(player) => player.position_frames(),
            #[cfg(feature = "xgm")]
            Sequencer::Xgm(player) => player.position_frames(),
            #[cfg(feature = "s98")]
            Sequencer::S98(player) => player.position_frames(),
        }
    }
}
