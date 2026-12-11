//! Adapters between sequencer sources and software targets.

use crate::routing::{Adapter, ChipInstance, RoutingPlan, SoftwareTarget, Source, Target};
use std::sync::Arc;

use chipstream::chip::{
    Ay8910, ChipError, ChipRegisterWrite, GbDmg, Huc6280, NesApu, Pokey, SampleRate, SoundChip,
    SoundChipState, Vsu, YmfmChip,
};
use chipstream::sequencer::{
    Ay8910Settings, Chip, ChipBackendSettings, ChipFactoryConfig, ChipFactoryRegistry, Instance,
};

use crate::channel_mute::ChannelMute;

#[derive(Clone, Copy)]
pub enum AdapterMode {
    Playback,
    Preview,
}

pub fn register_software_adapters(
    factories: &mut ChipFactoryRegistry,
    plan: &RoutingPlan,
    mode: AdapterMode,
) {
    let plan = plan.clone();
    factories.register_fallback(Chip::Ay8910, move |config| {
        let source = Source {
            chip: Chip::Ay8910,
            instance: match config.instance() {
                Instance::Primary => ChipInstance::Primary,
                Instance::Secondary => ChipInstance::Secondary,
            },
        };
        let assignment = match mode {
            AdapterMode::Playback => plan.assignment(&source).clone(),
            AdapterMode::Preview => plan.software_fallback(source),
        };
        match (&assignment.target, assignment.adapter) {
            (
                Target::Software {
                    chip: SoftwareTarget::Ym2149,
                    ..
                },
                Adapter::AyToYm2149,
            ) => ym2149_backend(config),
            (
                Target::Software {
                    chip: SoftwareTarget::Native(Chip::Ay8910),
                    ..
                },
                Adapter::Direct,
            ) => native_ay8910_backend(config),
            (Target::Hardware { .. }, _) => Err(ChipError::InvalidConfiguration {
                chip: Chip::Ay8910,
                reason: "the selected hardware route has no active factory",
            }),
            _ => Err(ChipError::UnsupportedChip(Chip::Ay8910)),
        }
    });
}

fn native_ay8910_backend(config: &ChipFactoryConfig) -> Result<Box<dyn SoundChip>, ChipError> {
    let settings = config
        .ay8910_settings()
        .ok_or(ChipError::UnsupportedChip(Chip::Ay8910))?;
    if !settings.supports_native_ay8910() {
        return Err(ChipError::InvalidConfiguration {
            chip: Chip::Ay8910,
            reason: "native AY8910 does not support this model or output configuration",
        });
    }
    Ok(Box::new(Ay8910::new(config.clock())?))
}

fn ym2149_backend(config: &ChipFactoryConfig) -> Result<Box<dyn SoundChip>, ChipError> {
    let divide = config
        .ay8910_settings()
        .and_then(Ay8910Settings::ym2149_clock_divider)
        .ok_or(ChipError::InvalidConfiguration {
            chip: Chip::Ay8910,
            reason: "YM2149 emulation does not support this AY variant or output flags",
        })?;
    Ok(Box::new(YmfmChip::new_ym2149(config.clock(), divide)?))
}

trait ChannelMuteOutput: SoundChip {
    const CHANNEL_COUNT: u8;
    fn set_channel_mute_mask(&mut self, mask: u8);
}

impl ChannelMuteOutput for Vsu {
    const CHANNEL_COUNT: u8 = 6;

    fn set_channel_mute_mask(&mut self, mask: u8) {
        Vsu::set_channel_mute_mask(self, mask);
    }
}

impl ChannelMuteOutput for Huc6280 {
    const CHANNEL_COUNT: u8 = 6;

    fn set_channel_mute_mask(&mut self, mask: u8) {
        Huc6280::set_channel_mute_mask(self, mask);
    }
}

impl ChannelMuteOutput for Pokey {
    const CHANNEL_COUNT: u8 = 4;

    fn set_channel_mute_mask(&mut self, mask: u8) {
        Pokey::set_channel_mute_mask(self, mask);
    }
}

impl ChannelMuteOutput for GbDmg {
    const CHANNEL_COUNT: u8 = 4;

    fn set_channel_mute_mask(&mut self, mask: u8) {
        GbDmg::set_channel_mute_mask(self, mask);
    }
}

impl ChannelMuteOutput for NesApu {
    const CHANNEL_COUNT: u8 = 6;

    fn set_channel_mute_mask(&mut self, mask: u8) {
        NesApu::set_channel_mute_mask(self, mask);
    }
}

struct MutedChip<C> {
    chip: C,
    instance: Instance,
    mute: Arc<ChannelMute>,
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

    fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
        self.chip.apply_register_write(write)
    }

    fn write_ram(&mut self, start: usize, data: &[u8]) -> Result<(), ChipError> {
        self.chip.write_ram(start, data)
    }

    fn generate(&mut self, buffer: &mut [i32]) -> Result<(), ChipError> {
        if !buffer.len().is_multiple_of(self.channels()) {
            return Err(ChipError::InvalidBufferLength {
                length: buffer.len(),
                channels: self.channels(),
            });
        }
        let mut mask = 0;
        for channel in 0..C::CHANNEL_COUNT {
            if self
                .mute
                .is_effectively_muted(self.chip.chip_type(), self.instance, channel)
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

pub fn register_vsu_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::Vsu, move |config| {
        Ok(Box::new(MutedChip {
            chip: Vsu::new(config.clock())?,
            instance: config.instance(),
            mute: Arc::clone(&mute),
        }))
    });
}

pub fn register_huc6280_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::Huc6280, move |config| {
        Ok(Box::new(MutedChip {
            chip: Huc6280::new(config.clock())?,
            instance: config.instance(),
            mute: Arc::clone(&mute),
        }))
    });
}

pub fn register_pokey_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::Pokey, move |config| {
        Ok(Box::new(MutedChip {
            chip: Pokey::for_vgm(config.clock())?,
            instance: config.instance(),
            mute: Arc::clone(&mute),
        }))
    });
}

pub fn register_gb_dmg_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::GbDmg, move |config| {
        Ok(Box::new(MutedChip {
            chip: GbDmg::new(config.clock())?,
            instance: config.instance(),
            mute: Arc::clone(&mute),
        }))
    });
}

pub fn register_nes_apu_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::NesApu, move |config| {
        let chip = match config.settings() {
            ChipBackendSettings::Standard => NesApu::new(config.clock())?,
            ChipBackendSettings::NesApuFds => NesApu::with_fds(config.clock())?,
            _ => {
                return Err(ChipError::InvalidConfiguration {
                    chip: Chip::NesApu,
                    reason: "unsupported NES APU settings",
                });
            }
        };
        Ok(Box::new(MutedChip {
            chip,
            instance: config.instance(),
            mute: Arc::clone(&mute),
        }))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundlog::chip::{GbDmgSpec, Huc6280Spec, NesApuSpec, PokeySpec, VsuSpec};

    #[test]
    fn nes_apu_mute_and_solo_change_output_without_stopping_channels() {
        let mute = Arc::new(ChannelMute::default());
        let mut chip = MutedChip {
            chip: NesApu::with_fds(1_789_773).unwrap(),
            instance: Instance::Secondary,
            mute: Arc::clone(&mute),
        };
        chip.write_ram(0xc000, &[0x55; 64]).unwrap();
        assert!(matches!(
            chip.write_ram(65535, &[1, 2]),
            Err(ChipError::RamOutOfRange { .. })
        ));
        for (register, value) in [
            (0x15, 9),
            (0, 0xbf),
            (2, 0x40),
            (3, 8),
            (0x0c, 0x3f),
            (0x0e, 4),
            (0x0f, 8),
        ] {
            chip.chip.write(NesApuSpec { register, value }).unwrap();
        }
        let mut output = [0; 4096];
        let mut expected = [0; 4096];
        let mut reference = chip.chip.clone();
        assert!(mute.set_muted(&Chip::NesApu, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(!mute.set_muted(&Chip::NesApu, Instance::Secondary, 6, true));

        assert!(mute.set_soloed(&Chip::NesApu, Instance::Secondary, 3, true));
        let mut solo = chip.chip.clone();
        solo.set_channel_mute_mask(0b110111);
        chip.generate(&mut output).unwrap();
        solo.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));

        let snapshot = chip.save_state().unwrap();
        let mut only_noise = chip.chip.clone();
        assert!(mute.set_soloed(&Chip::NesApu, Instance::Secondary, 3, false));
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, true));
        only_noise.set_channel_mute_mask(0x3f);
        chip.generate(&mut output).unwrap();
        only_noise.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        chip.restore_state(snapshot.as_ref()).unwrap();
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, false));
        assert!(mute.set_soloed(&Chip::NesApu, Instance::Secondary, 3, true));
        let mut solo_again = chip.chip.clone();
        solo_again.set_channel_mute_mask(0b110111);
        chip.generate(&mut output).unwrap();
        solo_again.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
    }

    #[test]
    fn gb_dmg_mute_changes_output_without_writes_and_preserves_playback_state() {
        let mute = Arc::new(ChannelMute::default());
        let mut chip = MutedChip {
            chip: GbDmg::new(4_194_304).unwrap(),
            instance: Instance::Secondary,
            mute: Arc::clone(&mute),
        };
        for (register, value) in [
            (0x16, 0x80),
            (0x14, 0x77),
            (0x15, 0x99),
            (0x01, 0x80),
            (0x02, 0xf0),
            (0x03, 0x80),
            (0x04, 0x87),
            (0x10, 0),
            (0x11, 0xf0),
            (0x12, 0x34),
            (0x13, 0x80),
        ] {
            chip.chip.write(GbDmgSpec { register, value }).unwrap();
        }
        let mut reference = chip.chip.clone();
        let mut output = [0; 1024];
        let mut expected = [0; 1024];
        assert!(mute.set_muted(&Chip::GbDmg, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(!mute.set_muted(&Chip::GbDmg, Instance::Secondary, 4, true));

        assert!(mute.set_soloed(&Chip::GbDmg, Instance::Secondary, 3, true));
        let mut solo = chip.chip.clone();
        solo.set_channel_mute_mask(0b0111);
        chip.generate(&mut output).unwrap();
        solo.generate(&mut expected).unwrap();
        reference.generate(&mut [0; 1024]).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(mute.set_soloed(&Chip::GbDmg, Instance::Secondary, 3, false));

        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, true));
        let snapshot = chip.save_state().unwrap();
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert!(output.iter().all(|&value| value == 0));
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, false));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);

        chip.restore_state(snapshot.as_ref()).unwrap();
        assert!(mute.set_muted(&Chip::GbDmg, Instance::Secondary, 0, true));
        assert!(mute.set_muted(&Chip::GbDmg, Instance::Secondary, 3, true));
        chip.generate(&mut output).unwrap();
        assert!(output.iter().all(|&value| value == 0));
    }

    #[test]
    fn pokey_mute_changes_output_without_writes_and_preserves_playback_state() {
        let mute = Arc::new(ChannelMute::default());
        let mut chip = MutedChip {
            chip: Pokey::for_vgm(1_789_790).unwrap(),
            instance: Instance::Secondary,
            mute: Arc::clone(&mute),
        };
        for channel in 0..4 {
            for (register, value) in [(channel * 2, 4 + channel), (channel * 2 + 1, 0xa6)] {
                chip.chip.write(PokeySpec { register, value }).unwrap();
            }
        }
        chip.chip
            .write(PokeySpec {
                register: 8,
                value: 0x44,
            })
            .unwrap();
        chip.chip
            .write(PokeySpec {
                register: 9,
                value: 0,
            })
            .unwrap();
        let mut reference = chip.chip.clone();
        let mut output = [0; 4096];
        let mut expected = [0; 4096];
        assert!(mute.set_muted(&Chip::Pokey, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(!mute.set_muted(&Chip::Pokey, Instance::Secondary, 4, true));

        assert!(mute.set_soloed(&Chip::Pokey, Instance::Secondary, 2, true));
        let mut solo = chip.chip.clone();
        solo.set_channel_mute_mask(0x0b);
        chip.generate(&mut output).unwrap();
        solo.generate(&mut expected).unwrap();
        reference.generate(&mut [0; 4096]).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(mute.set_soloed(&Chip::Pokey, Instance::Secondary, 2, false));

        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, true));
        let snapshot = chip.save_state().unwrap();
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert!(output.iter().all(|&value| value == 0));
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, false));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);

        chip.restore_state(snapshot.as_ref()).unwrap();
        for channel in 0..4 {
            assert!(mute.set_muted(&Chip::Pokey, Instance::Secondary, channel, true));
        }
        chip.generate(&mut output).unwrap();
        assert!(output.iter().all(|&value| value == 0));
    }

    #[test]
    fn huc6280_mute_changes_output_without_writes_and_preserves_playback_state() {
        let mute = Arc::new(ChannelMute::default());
        let mut chip = MutedChip {
            chip: Huc6280::new(3_579_545).unwrap(),
            instance: Instance::Secondary,
            mute: Arc::clone(&mute),
        };
        chip.chip
            .write(Huc6280Spec {
                register: 1,
                value: 0xff,
            })
            .unwrap();
        for channel in 0..6 {
            chip.chip
                .write(Huc6280Spec {
                    register: 0,
                    value: channel,
                })
                .unwrap();
            for index in 0..32 {
                chip.chip
                    .write(Huc6280Spec {
                        register: 6,
                        value: if index < 16 { 31 } else { 0 },
                    })
                    .unwrap();
            }
            for (register, value) in [(2, 4 + channel), (5, 0xff), (4, 0x9f)] {
                chip.chip.write(Huc6280Spec { register, value }).unwrap();
            }
        }
        let mut reference = chip.chip.clone();
        let mut output = [0; 1024];
        let mut expected = [0; 1024];
        assert!(mute.set_muted(&Chip::Huc6280, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));

        assert!(mute.set_soloed(&Chip::Huc6280, Instance::Secondary, 5, true));
        let mut solo = chip.chip.clone();
        solo.set_channel_mute_mask(0x1f);
        chip.generate(&mut output).unwrap();
        solo.generate(&mut expected).unwrap();
        reference.generate(&mut [0; 1024]).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(mute.set_soloed(&Chip::Huc6280, Instance::Secondary, 5, false));

        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, true));
        let snapshot = chip.save_state().unwrap();
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert!(output.iter().all(|&value| value == 0));
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, false));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);

        chip.restore_state(snapshot.as_ref()).unwrap();
        for channel in 0..6 {
            assert!(mute.set_muted(&Chip::Huc6280, Instance::Secondary, channel, true));
        }
        chip.generate(&mut output).unwrap();
        assert!(output.iter().all(|&value| value == 0));
    }

    #[test]
    fn vsu_mute_changes_output_without_writes_and_preserves_playback_state() {
        let mute = Arc::new(ChannelMute::default());
        let mut chip = MutedChip {
            chip: Vsu::new(5_000_000).unwrap(),
            instance: Instance::Secondary,
            mute: Arc::clone(&mute),
        };
        for offset in 0..32 {
            chip.chip.write(VsuSpec { offset, value: 63 }).unwrap();
        }
        for base in [0x100, 0x150] {
            for (offset, value) in [(1, 0xff), (2, 0xa0), (3, 7), (4, 0xf0), (0, 0x80)] {
                chip.chip
                    .write(VsuSpec {
                        offset: base + offset,
                        value,
                    })
                    .unwrap();
            }
        }
        let mut reference = chip.chip.clone();
        let mut output = [0; 1024];
        let mut expected = [0; 1024];
        assert!(mute.set_muted(&Chip::Vsu, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));

        assert!(mute.set_soloed(&Chip::Vsu, Instance::Secondary, 5, true));
        let mut noise_only = chip.chip.clone();
        noise_only.set_channel_mute_mask(0x1f);
        chip.generate(&mut output).unwrap();
        noise_only.generate(&mut expected).unwrap();
        reference.generate(&mut [0; 1024]).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(mute.set_soloed(&Chip::Vsu, Instance::Secondary, 5, false));

        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, true));
        let checkpoint = chip.save_state().unwrap();
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert!(output.iter().all(|&value| value == 0));

        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, false));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        chip.restore_state(checkpoint.as_ref()).unwrap();
        assert!(mute.set_muted(&Chip::Vsu, Instance::Secondary, 0, true));
        assert!(mute.set_muted(&Chip::Vsu, Instance::Secondary, 5, true));
        chip.generate(&mut output).unwrap();
        assert!(output.iter().all(|&value| value == 0));
    }
}
