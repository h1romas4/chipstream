//! Output-channel muting for native software chips.

use std::sync::Arc;

use super::{
    ChipError, ChipRegisterWrite, ExternalRomKind, SampleRate, SoundChip, SoundChipState,
    StereoMute,
};
use crate::sequencer::channel_mute::ChannelMutePolicy;
use crate::sequencer::{Chip, Instance};

/// A software chip with a native output-channel mute mask.
pub trait ChannelMuteOutput: SoundChip {
    /// Number of output channels represented in the mask, at most eight.
    const CHANNEL_COUNT: u8;
    /// Apply a mask without stopping the chip's internal channel state.
    fn set_channel_mute_mask(&mut self, mask: u8);
}

macro_rules! impl_mute_output {
    ($feature:literal, $chip:ident, $channels:expr) => {
        #[cfg(feature = $feature)]
        impl ChannelMuteOutput for super::$chip {
            const CHANNEL_COUNT: u8 = $channels;
            fn set_channel_mute_mask(&mut self, mask: u8) {
                super::$chip::set_channel_mute_mask(self, mask);
            }
        }
    };
}

impl_mute_output!("vsu", Vsu, 6);
impl_mute_output!("huc6280", Huc6280, 6);
impl_mute_output!("pokey", Pokey, 4);
impl_mute_output!("gb_dmg", GbDmg, 4);
impl_mute_output!("nes_apu", NesApu, 6);

/// Adapts a native chip to a shared channel-mute policy.
///
/// The mask is refreshed at each `generate` call. Generated audio is not
/// changed retroactively, and the wrapped chip's internal state keeps running.
pub struct MutedChip<C> {
    chip: C,
    instance: Instance,
    policy: Arc<dyn ChannelMutePolicy>,
}

impl<C: ChannelMuteOutput> MutedChip<C> {
    /// Wrap a chip, applying the policy before each generated block.
    pub fn new(chip: C, instance: Instance, policy: Arc<dyn ChannelMutePolicy>) -> Self {
        Self {
            chip,
            instance,
            policy,
        }
    }

    /// Access the underlying chip.
    pub fn inner(&self) -> &C {
        &self.chip
    }

    /// Access the underlying chip mutably.
    pub fn inner_mut(&mut self) -> &mut C {
        &mut self.chip
    }
}

impl<C: ChannelMuteOutput> SoundChip for MutedChip<C> {
    fn chip_type(&self) -> &Chip {
        self.chip.chip_type()
    }
    fn clock(&self) -> u32 {
        self.chip.clock()
    }
    fn sample_rate(&self) -> u32 {
        self.chip.sample_rate()
    }
    fn sample_rate_ratio(&self) -> SampleRate {
        self.chip.sample_rate_ratio()
    }
    fn channels(&self) -> usize {
        self.chip.channels()
    }
    fn has_no_audio_output(&self) -> bool {
        self.chip.has_no_audio_output()
    }
    fn stereo_mute(&self) -> Option<StereoMute> {
        self.chip.stereo_mute()
    }
    fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
        self.chip.apply_register_write(write)
    }
    fn apply_dac_stream_write(
        &mut self,
        write: ChipRegisterWrite,
        stream_id: u8,
    ) -> Result<(), ChipError> {
        self.chip.apply_dac_stream_write(write, stream_id)
    }
    fn stop_dac_stream(&mut self, stream_id: Option<u8>) -> Result<(), ChipError> {
        self.chip.stop_dac_stream(stream_id)
    }
    fn write_rom(&mut self, start: usize, data: &[u8]) -> Result<(), ChipError> {
        self.chip.write_rom(start, data)
    }
    fn set_external_rom(&mut self, kind: ExternalRomKind, data: &[u8]) -> Result<(), ChipError> {
        self.chip.set_external_rom(kind, data)
    }
    fn write_ram(&mut self, start: usize, data: &[u8]) -> Result<(), ChipError> {
        self.chip.write_ram(start, data)
    }
    fn generate(&mut self, buffer: &mut [i32]) -> Result<(), ChipError> {
        if C::CHANNEL_COUNT > u8::BITS as u8 {
            return Err(ChipError::InvalidConfiguration {
                chip: self.chip.chip_type().clone(),
                reason: "channel mute mask supports at most eight channels",
            });
        }
        if !buffer.len().is_multiple_of(self.channels()) {
            return Err(ChipError::InvalidBufferLength {
                length: buffer.len(),
                channels: self.channels(),
            });
        }
        let mut mask = 0;
        for channel in 0..C::CHANNEL_COUNT {
            if self
                .policy
                .is_channel_muted(self.chip.chip_type(), self.instance, channel)
            {
                mask |= 1 << channel;
            }
        }
        self.chip.set_channel_mute_mask(mask);
        self.chip.generate(buffer)
    }
    fn reset(&mut self) {
        self.chip.reset();
    }
    fn save_state(&mut self) -> Result<Box<dyn SoundChipState>, ChipError> {
        self.chip.save_state()
    }
    fn restore_state(&mut self, state: &dyn SoundChipState) -> Result<(), ChipError> {
        self.chip.restore_state(state)
    }
}
