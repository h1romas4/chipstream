//! Adapters between sequencer sources and software targets.

use crate::routing::{Adapter, ChipInstance, RoutingPlan, SoftwareTarget, Source, Target};
use std::sync::Arc;

use chipstream::chip::{
    Ay8910, ChipError, GbDmg, Huc6280, MutedChip, NesApu, Pokey, SoundChip, Vsu, YmfmChip,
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

pub fn register_vsu_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::Vsu, move |config| {
        Ok(Box::new(MutedChip::new(
            Vsu::new(config.clock())?,
            config.instance(),
            mute.clone(),
        )))
    });
}

pub fn register_huc6280_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::Huc6280, move |config| {
        Ok(Box::new(MutedChip::new(
            Huc6280::new(config.clock())?,
            config.instance(),
            mute.clone(),
        )))
    });
}

pub fn register_pokey_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::Pokey, move |config| {
        Ok(Box::new(MutedChip::new(
            Pokey::for_vgm(config.clock())?,
            config.instance(),
            mute.clone(),
        )))
    });
}

pub fn register_gb_dmg_mute(factories: &mut ChipFactoryRegistry, mute: Arc<ChannelMute>) {
    factories.register_fallback(Chip::GbDmg, move |config| {
        Ok(Box::new(MutedChip::new(
            GbDmg::new(config.clock())?,
            config.instance(),
            mute.clone(),
        )))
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
        Ok(Box::new(MutedChip::new(
            chip,
            config.instance(),
            mute.clone(),
        )))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundlog::chip::{GbDmgSpec, Huc6280Spec, NesApuSpec, PokeySpec, VsuSpec};

    #[test]
    fn nes_apu_mute_and_solo_change_output_without_stopping_channels() {
        let mute = Arc::new(ChannelMute::default());
        let mut chip = MutedChip::new(
            NesApu::with_fds(1_789_773).unwrap(),
            Instance::Secondary,
            mute.clone(),
        );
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
            chip.inner_mut()
                .write(NesApuSpec { register, value })
                .unwrap();
        }
        let mut output = [0; 4096];
        let mut expected = [0; 4096];
        let mut reference = chip.inner().clone();
        assert!(mute.set_muted(&Chip::NesApu, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(!mute.set_muted(&Chip::NesApu, Instance::Secondary, 6, true));

        assert!(mute.set_soloed(&Chip::NesApu, Instance::Secondary, 3, true));
        let mut solo = chip.inner().clone();
        solo.set_channel_mute_mask(0b110111);
        chip.generate(&mut output).unwrap();
        solo.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));

        let snapshot = chip.save_state().unwrap();
        let mut only_noise = chip.inner().clone();
        assert!(mute.set_soloed(&Chip::NesApu, Instance::Secondary, 3, false));
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, true));
        only_noise.set_channel_mute_mask(0x3f);
        chip.generate(&mut output).unwrap();
        only_noise.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        chip.restore_state(snapshot.as_ref()).unwrap();
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, 0, false));
        assert!(mute.set_soloed(&Chip::NesApu, Instance::Secondary, 3, true));
        let mut solo_again = chip.inner().clone();
        solo_again.set_channel_mute_mask(0b110111);
        chip.generate(&mut output).unwrap();
        solo_again.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
    }

    #[test]
    fn gb_dmg_mute_changes_output_without_writes_and_preserves_playback_state() {
        let mute = Arc::new(ChannelMute::default());
        let mut chip = MutedChip::new(
            GbDmg::new(4_194_304).unwrap(),
            Instance::Secondary,
            mute.clone(),
        );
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
            chip.inner_mut()
                .write(GbDmgSpec { register, value })
                .unwrap();
        }
        let mut reference = chip.inner().clone();
        let mut output = [0; 1024];
        let mut expected = [0; 1024];
        assert!(mute.set_muted(&Chip::GbDmg, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(!mute.set_muted(&Chip::GbDmg, Instance::Secondary, 4, true));

        assert!(mute.set_soloed(&Chip::GbDmg, Instance::Secondary, 3, true));
        let mut solo = chip.inner().clone();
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
        let mut chip = MutedChip::new(
            Pokey::for_vgm(1_789_790).unwrap(),
            Instance::Secondary,
            mute.clone(),
        );
        for channel in 0..4 {
            for (register, value) in [(channel * 2, 4 + channel), (channel * 2 + 1, 0xa6)] {
                chip.inner_mut()
                    .write(PokeySpec { register, value })
                    .unwrap();
            }
        }
        chip.inner_mut()
            .write(PokeySpec {
                register: 8,
                value: 0x44,
            })
            .unwrap();
        chip.inner_mut()
            .write(PokeySpec {
                register: 9,
                value: 0,
            })
            .unwrap();
        let mut reference = chip.inner().clone();
        let mut output = [0; 4096];
        let mut expected = [0; 4096];
        assert!(mute.set_muted(&Chip::Pokey, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));
        assert!(!mute.set_muted(&Chip::Pokey, Instance::Secondary, 4, true));

        assert!(mute.set_soloed(&Chip::Pokey, Instance::Secondary, 2, true));
        let mut solo = chip.inner().clone();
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
        let mut chip = MutedChip::new(
            Huc6280::new(3_579_545).unwrap(),
            Instance::Secondary,
            mute.clone(),
        );
        chip.inner_mut()
            .write(Huc6280Spec {
                register: 1,
                value: 0xff,
            })
            .unwrap();
        for channel in 0..6 {
            chip.inner_mut()
                .write(Huc6280Spec {
                    register: 0,
                    value: channel,
                })
                .unwrap();
            for index in 0..32 {
                chip.inner_mut()
                    .write(Huc6280Spec {
                        register: 6,
                        value: if index < 16 { 31 } else { 0 },
                    })
                    .unwrap();
            }
            for (register, value) in [(2, 4 + channel), (5, 0xff), (4, 0x9f)] {
                chip.inner_mut()
                    .write(Huc6280Spec { register, value })
                    .unwrap();
            }
        }
        let mut reference = chip.inner().clone();
        let mut output = [0; 1024];
        let mut expected = [0; 1024];
        assert!(mute.set_muted(&Chip::Huc6280, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));

        assert!(mute.set_soloed(&Chip::Huc6280, Instance::Secondary, 5, true));
        let mut solo = chip.inner().clone();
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
        let mut chip = MutedChip::new(
            Vsu::new(5_000_000).unwrap(),
            Instance::Secondary,
            mute.clone(),
        );
        for offset in 0..32 {
            chip.inner_mut()
                .write(VsuSpec { offset, value: 63 })
                .unwrap();
        }
        for base in [0x100, 0x150] {
            for (offset, value) in [(1, 0xff), (2, 0xa0), (3, 7), (4, 0xf0), (0, 0x80)] {
                chip.inner_mut()
                    .write(VsuSpec {
                        offset: base + offset,
                        value,
                    })
                    .unwrap();
            }
        }
        let mut reference = chip.inner().clone();
        let mut output = [0; 1024];
        let mut expected = [0; 1024];
        assert!(mute.set_muted(&Chip::Vsu, Instance::Primary, 0, true));
        chip.generate(&mut output).unwrap();
        reference.generate(&mut expected).unwrap();
        assert_eq!(output, expected);
        assert!(output.iter().any(|&value| value != 0));

        assert!(mute.set_soloed(&Chip::Vsu, Instance::Secondary, 5, true));
        let mut noise_only = chip.inner().clone();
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
