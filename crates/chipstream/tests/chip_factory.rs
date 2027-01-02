use std::sync::{Arc, Mutex};

use chipstream::chip::{ChipError, ChipRegisterWrite, ScheduledChip, SoundChip, SoundChipState};
#[cfg(feature = "mdx")]
use chipstream::sequencer::MdxSequencer;
use chipstream::sequencer::{
    Ay8910Variant, C140Variant, Chip, ChipBackendSettings, ChipFactoryRegistry, ExternalRom,
    ExternalRomKind, GeneratorConfig, Instance, NativeOutput, Okim6258Divider, VgmSequencer,
    VgmSequencerError, VgmSequencerOptions,
};
use soundlog::chip::{Ay8910Spec, GameGearPsgSpec, Ym2151Spec, Ym2612Spec};
use soundlog::vgm::command::{
    Ay8910StereoMask, DataBlock, PcmRamWrite, StreamChipType, VgmCommand, WaitSamples,
    Ym2612Port0Address2AWriteAndWaitN,
};
use soundlog::vgm::header::{Ay8910ChipType, ChipClock, ChipId};
use soundlog::vgm::{VgmBuilder, VgmDocument, VgmExtraHeader};

#[cfg(feature = "mdx")]
const MDX: &[u8] = include_bytes!("../assets/mdx/mdx_fm_loop.mdx");
#[cfg(feature = "mdx")]
const PDX: &[u8] = include_bytes!("../assets/mdx/mdx_fm_loop.pdx");

#[test]
fn custom_nes_factory_receives_fds_settings_even_without_builtin_feature() {
    for fds in [false, true] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(
            Chip::NesApu,
            Instance::Primary,
            1_789_773 | if fds { 0x8000_0000 } else { 0 },
        );
        builder.add_vgm_command(WaitSamples(10));
        let mut factories = ChipFactoryRegistry::new();
        factories.register(Chip::NesApu, move |config| {
            assert_eq!(
                *config.settings(),
                if fds {
                    ChipBackendSettings::NesApuFds
                } else {
                    ChipBackendSettings::Standard
                }
            );
            Ok(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            )))
        });
        VgmSequencer::new_with_factories(
            builder.finalize(),
            44_100,
            64,
            Default::default(),
            factories,
        )
        .unwrap();
    }
}

#[test]
fn extra_clock_variant_flags_apply_to_secondary_only() {
    let mut builder = VgmBuilder::new();
    for (chip, clock) in [
        (Chip::NesApu, 1_789_773),
        (Chip::Okim6295, 1_000_000),
        (Chip::Ym2610b, 8_000_000),
        (Chip::Upd7759, 640_000),
        (Chip::C352, 24_000_000),
    ] {
        builder.register_chip(chip.clone(), Instance::Primary, clock);
        builder.register_chip(chip, Instance::Secondary, clock);
    }
    builder.set_extra_header(VgmExtraHeader {
        chip_clocks: vec![
            ChipClock::new(ChipId::NesApu, 0x8000_0000 | 1_789_773),
            ChipClock::new(ChipId::Okim6295, 0x8000_0000 | 1_000_000),
            ChipClock::new(ChipId::Ym2610, 8_000_000),
            ChipClock::new(ChipId::Upd7759, 0x8000_0000 | 640_000),
            ChipClock::new(ChipId::C352, 0x8000_0000 | 24_000_000),
        ],
        ..Default::default()
    });
    builder.add_vgm_command(WaitSamples(10));
    let bytes: Vec<u8> = builder.finalize().try_into().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    for chip in [
        Chip::NesApu,
        Chip::Okim6295,
        Chip::Ym2610b,
        Chip::Upd7759,
        Chip::C352,
    ] {
        let seen = Arc::clone(&seen);
        factories.register(chip, move |config| {
            seen.lock().unwrap().push((
                config.chip().clone(),
                config.instance(),
                *config.settings(),
            ));
            Ok(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            )))
        });
    }
    VgmSequencer::from_vgm_with_factories(bytes, 44_100, 64, Default::default(), factories)
        .unwrap();
    let seen = seen.lock().unwrap();
    for (chip, primary, secondary) in [
        (
            Chip::NesApu,
            ChipBackendSettings::Standard,
            ChipBackendSettings::NesApuFds,
        ),
        (
            Chip::Okim6295,
            ChipBackendSettings::Okim6295 { pin7_high: false },
            ChipBackendSettings::Okim6295 { pin7_high: true },
        ),
        (
            Chip::Ym2610b,
            ChipBackendSettings::Ym2610 { is_b: true },
            ChipBackendSettings::Ym2610 { is_b: false },
        ),
        (
            Chip::Upd7759,
            ChipBackendSettings::Upd7759 { slave: false },
            ChipBackendSettings::Upd7759 { slave: true },
        ),
        (
            Chip::C352,
            ChipBackendSettings::C352 {
                divider: 1,
                disable_rear: false,
            },
            ChipBackendSettings::C352 {
                divider: 1,
                disable_rear: true,
            },
        ),
    ] {
        assert!(seen.contains(&(chip.clone(), Instance::Primary, primary)));
        assert!(seen.contains(&(chip, Instance::Secondary, secondary)));
    }
}

#[test]
fn new_variant_flags_reach_factories_per_instance() {
    let cases = [
        (Chip::Ym2413, ChipId::Ym2413, 3_579_545),
        (Chip::Ym2612, ChipId::Ym2612, 7_670_454),
        (Chip::Ym2151, ChipId::Ym2151, 4_000_000),
        (Chip::Ym3812, ChipId::Ym3812, 3_579_545),
        (Chip::K051649, ChipId::K051649, 3_579_545),
    ];
    let mut builder = VgmBuilder::new();
    for (chip, _, clock) in &cases {
        builder.register_chip(chip.clone(), Instance::Primary, *clock | 0x8000_0000);
        builder.register_chip(chip.clone(), Instance::Secondary, *clock);
    }
    builder.set_extra_header(VgmExtraHeader {
        chip_clocks: cases
            .iter()
            .map(|(_, id, clock)| ChipClock::new(*id, *clock))
            .collect(),
        ..Default::default()
    });
    builder.add_vgm_command(WaitSamples(10));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    for (chip, _, _) in cases {
        let seen = Arc::clone(&seen);
        factories.register(chip, move |config| {
            seen.lock().unwrap().push((
                config.chip().clone(),
                config.instance(),
                *config.settings(),
            ));
            Ok(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            )))
        });
    }
    VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    let seen = seen.lock().unwrap();
    for (chip, primary, secondary) in [
        (
            Chip::Ym2413,
            ChipBackendSettings::Ym2413 { is_vrc7: true },
            ChipBackendSettings::Ym2413 { is_vrc7: false },
        ),
        (
            Chip::Ym2612,
            ChipBackendSettings::Ym2612 { is_ym3438: true },
            ChipBackendSettings::Ym2612 { is_ym3438: false },
        ),
        (
            Chip::Ym2151,
            ChipBackendSettings::Ym2151 { is_ym2164: true },
            ChipBackendSettings::Ym2151 { is_ym2164: false },
        ),
        (
            Chip::Ym3812,
            ChipBackendSettings::Ym3812 { stereo: true },
            ChipBackendSettings::Ym3812 { stereo: false },
        ),
        (
            Chip::K051649,
            ChipBackendSettings::K051649 { is_k052539: true },
            ChipBackendSettings::K051649 { is_k052539: false },
        ),
    ] {
        assert!(seen.contains(&(chip.clone(), Instance::Primary, primary)));
        assert!(seen.contains(&(chip, Instance::Secondary, secondary)));
    }
}

#[derive(Debug)]
struct Commands(std::vec::IntoIter<VgmCommand>);

impl soundlog::VgmCommandGenerator for Commands {
    fn next_command(&mut self) -> Result<Option<VgmCommand>, soundlog::ParseError> {
        Ok(self.0.next())
    }
}

fn generator(commands: Vec<VgmCommand>) -> Box<dyn soundlog::VgmCommandGenerator> {
    Box::new(Commands(commands.into_iter()))
}

#[test]
fn generator_strict_chip_writes_check_instances_and_allow_opt_out() {
    let write = |instance| {
        VgmCommand::Ym2151Write(
            instance,
            Ym2151Spec {
                register: 0x20,
                value: 1,
            },
        )
    };
    for (strict, instance, expected_error) in [
        (false, Instance::Secondary, false),
        (true, Instance::Primary, false),
        (true, Instance::Secondary, true),
    ] {
        let config = GeneratorConfig {
            header: soundlog::vgm::VgmHeader {
                ym2151_clock: 4_000_000,
                ..Default::default()
            },
            strict_chip_writes: strict,
            ..Default::default()
        };
        let mut player = VgmSequencer::from_generator(
            generator(vec![write(instance), WaitSamples(10).into()]),
            config,
            44_100,
            64,
        )
        .unwrap();
        if expected_error {
            assert!(matches!(
                player.render(),
                Err(VgmSequencerError::ChipNotFound {
                    chip: Chip::Ym2151,
                    instance: Instance::Secondary
                })
            ));
            assert!(matches!(
                player.render(),
                Err(VgmSequencerError::StreamFailed)
            ));
        } else {
            assert!(player.render().unwrap().is_some());
        }
    }

    let config = GeneratorConfig::default();
    let mut player = VgmSequencer::from_generator(
        generator(vec![write(Instance::Primary)]),
        config,
        44_100,
        64,
    )
    .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ChipNotFound {
            chip: Chip::Ym2151,
            instance: Instance::Primary
        })
    ));
    let mut builder = VgmBuilder::new();
    builder.add_vgm_command(write(Instance::Primary));
    builder.add_vgm_command(WaitSamples(10));
    let mut player = VgmSequencer::new(builder.finalize(), 44_100, 64, Default::default()).unwrap();
    assert!(player.render().unwrap().is_some());
}

#[test]
fn generator_default_strict_mode_requires_an_ay8910_factory() {
    let config = GeneratorConfig {
        header: soundlog::vgm::VgmHeader {
            ay8910_clock: 2_000_000,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut player = VgmSequencer::from_generator(
        generator(vec![VgmCommand::Ay8910Write(
            Instance::Primary,
            Ay8910Spec {
                register: 0,
                value: 1,
            },
        )]),
        config,
        44_100,
        64,
    )
    .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ChipNotFound {
            chip: Chip::Ay8910,
            instance: Instance::Primary
        })
    ));
}

#[test]
fn generator_strict_chip_writes_check_expanded_dac_writes() {
    let commands = vec![
        VgmCommand::DataBlock(Box::new(DataBlock {
            marker: 0x66,
            chip_instance: 0,
            data_type: 0,
            size: 1,
            data: vec![42],
        })),
        VgmCommand::YM2612Port0Address2AWriteAndWaitN(Ym2612Port0Address2AWriteAndWaitN(1)),
    ];
    let config = GeneratorConfig {
        strict_chip_writes: true,
        ..Default::default()
    };
    let mut player = VgmSequencer::from_generator(generator(commands), config, 44_100, 64).unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ChipNotFound {
            chip: Chip::Ym2612,
            instance: Instance::Primary
        })
    ));
}

#[test]
fn generator_strict_chip_writes_check_masks_and_memory_targets() {
    let block = |data_type, data: Vec<u8>| {
        VgmCommand::DataBlock(Box::new(DataBlock {
            marker: 0x66,
            chip_instance: 1,
            data_type,
            size: data.len() as u32,
            data,
        }))
    };
    let commands = [
        (
            VgmCommand::AY8910StereoMask(Ay8910StereoMask::from_mask(0xff)),
            Chip::Ym2203,
        ),
        (
            VgmCommand::AY8910StereoMask(Ay8910StereoMask::from_mask(0xbf)),
            Chip::Ay8910,
        ),
        (block(0x80, vec![1, 0, 0, 0, 0, 0, 0, 0, 42]), Chip::SegaPcm),
        (
            block(0x90, vec![1, 0, 0, 0, 0, 0, 0, 0, 42]),
            Chip::Es5506U8,
        ),
        (block(0xc0, vec![0, 0, 42]), Chip::Rf5c68),
        (block(0xe1, vec![0, 0, 0, 0, 42]), Chip::Es5503),
        (
            VgmCommand::PcmRamWrite(Box::new(PcmRamWrite {
                marker: 0x66,
                chip_type: StreamChipType::Rf5c164Pcm,
                instance: Instance::Secondary,
                read_offset: 0,
                write_offset: 0,
                size: 1,
            })),
            Chip::Rf5c164,
        ),
    ];
    for (command, chip) in commands {
        let config = GeneratorConfig {
            strict_chip_writes: true,
            ..Default::default()
        };
        let mut player =
            VgmSequencer::from_generator(generator(vec![command]), config, 44_100, 64).unwrap();
        assert!(
            matches!(player.render(), Err(VgmSequencerError::ChipNotFound {
            chip: actual, instance: Instance::Secondary
        }) if actual == chip)
        );
    }
    // Sample banks are not chip-specific memory writes.
    let config = GeneratorConfig {
        strict_chip_writes: true,
        ..Default::default()
    };
    let mut player = VgmSequencer::from_generator(
        generator(vec![block(0x00, vec![42]), WaitSamples(10).into()]),
        config,
        44_100,
        64,
    )
    .unwrap();
    assert!(player.render().unwrap().is_some());
}

#[test]
fn strict_chip_writes_remain_enabled_after_generator_checkpoint_restore() {
    use soundlog::{ParseError, VgmCommandGenerator};
    let factory = || -> Result<Box<dyn VgmCommandGenerator>, ParseError> {
        Ok(generator(vec![
            WaitSamples(1000).into(),
            VgmCommand::Ym2151Write(
                Instance::Secondary,
                Ym2151Spec {
                    register: 0x20,
                    value: 1,
                },
            ),
        ]))
    };
    let config = GeneratorConfig::default();
    let mut player = VgmSequencer::from_generator_factory(factory, config, 44_100, 64).unwrap();
    player.render().unwrap();
    let checkpoint = player.checkpoint().unwrap();
    player.restore_checkpoint(&checkpoint).unwrap();
    loop {
        match player.render() {
            Ok(Some(_)) => {}
            Err(VgmSequencerError::ChipNotFound {
                chip: Chip::Ym2151,
                instance: Instance::Secondary,
            }) => break,
            result => panic!("unexpected rendering result: {result:?}"),
        }
    }
}

#[test]
fn ay_output_layout_matches_each_custom_backend() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ay8910, Instance::Primary, 2_000_000);
    builder.register_chip(Chip::Ay8910, Instance::Secondary, 2_000_000);
    builder.add_vgm_command(WaitSamples(10));
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Ay8910, |config| {
        let mut chip = FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        );
        if config.instance() == Instance::Primary {
            chip.channels = 3;
        }
        Ok(Box::new(chip))
    });
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    assert_eq!(
        player
            .output_layout(Chip::Ay8910, Instance::Primary)
            .unwrap(),
        &[
            NativeOutput::SsgChannel(0),
            NativeOutput::SsgChannel(1),
            NativeOutput::SsgChannel(2)
        ]
    );
    assert_eq!(
        player
            .output_layout(Chip::Ay8910, Instance::Secondary)
            .unwrap(),
        &[NativeOutput::Mono]
    );
    player
        .set_output_gains(Chip::Ay8910, Instance::Primary, &[1.0, 0.5, 0.0])
        .unwrap();
    player
        .set_output_gains(Chip::Ay8910, Instance::Secondary, &[0.5])
        .unwrap();
}

type DacNotifications = (Instance, Arc<Mutex<Vec<(Instance, bool)>>>);
type ScheduleTrace = (Instance, Arc<Mutex<Vec<(&'static str, Instance, usize)>>>);

type RomTrace = Arc<Mutex<Vec<(Instance, ExternalRomKind, Vec<u8>)>>>;

struct RomChip {
    inner: FakeChip,
    instance: Instance,
    rom: Vec<u8>,
    trace: RomTrace,
    fail: bool,
}

impl SoundChip for RomChip {
    fn chip_type(&self) -> &Chip {
        self.inner.chip_type()
    }

    fn clock(&self) -> u32 {
        self.inner.clock()
    }

    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn channels(&self) -> usize {
        self.inner.channels()
    }

    fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
        self.inner.apply_register_write(write)
    }

    fn set_external_rom(&mut self, kind: ExternalRomKind, data: &[u8]) -> Result<(), ChipError> {
        if self.fail {
            return Err(ChipError::InvalidConfiguration {
                chip: self.chip_type().clone(),
                reason: "ROM rejected",
            });
        }
        self.rom = data.to_vec();
        self.trace
            .lock()
            .unwrap()
            .push((self.instance, kind, self.rom.clone()));
        Ok(())
    }

    fn generate(&mut self, samples: &mut [i32]) -> Result<(), ChipError> {
        self.inner.generate(samples)
    }

    fn reset(&mut self) {}

    fn save_state(&mut self) -> Result<Box<dyn SoundChipState>, ChipError> {
        Ok(Box::new(self.rom.clone()))
    }

    fn restore_state(&mut self, state: &dyn SoundChipState) -> Result<(), ChipError> {
        self.rom = state
            .as_any()
            .downcast_ref::<Vec<u8>>()
            .ok_or_else(|| ChipError::InvalidStateSnapshot(self.chip_type().clone()))?
            .clone();
        self.trace.lock().unwrap().push((
            self.instance,
            ExternalRomKind::Ymf278bPcm,
            self.rom.clone(),
        ));
        Ok(())
    }
}

fn rom_factories(chip: Chip, trace: RomTrace, fail: bool) -> ChipFactoryRegistry {
    let mut factories = ChipFactoryRegistry::new();
    factories.register(chip, move |config| {
        Ok(Box::new(RomChip {
            inner: FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            ),
            instance: config.instance(),
            rom: Vec::new(),
            trace: Arc::clone(&trace),
            fail,
        }))
    });
    factories
}

#[test]
fn custom_external_rom_reaches_only_the_requested_instance() {
    for (chip, clock, kind) in [
        (Chip::Ym2608, 8_000_000, ExternalRomKind::Ym2608Rhythm),
        (Chip::Ymf278b, 33_868_800, ExternalRomKind::Ymf278bPcm),
    ] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(chip.clone(), Instance::Primary, clock);
        builder.register_chip(chip.clone(), Instance::Secondary, clock);
        let trace = Arc::new(Mutex::new(Vec::new()));
        VgmSequencer::new_with_factories(
            builder.finalize(),
            44_100,
            64,
            VgmSequencerOptions {
                external_roms: vec![ExternalRom::new(kind, Instance::Secondary, &[1, 2][..])],
                ..Default::default()
            },
            rom_factories(chip, Arc::clone(&trace), false),
        )
        .unwrap();
        assert_eq!(
            *trace.lock().unwrap(),
            [(Instance::Secondary, kind, vec![1, 2])]
        );
    }
}

#[test]
fn custom_external_rom_supports_optional_factory_fallback() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2608, Instance::Primary, 8_000_000);
    builder.register_chip(Chip::Ym2608, Instance::Secondary, 8_000_000);
    let trace = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&trace);
    let mut factories = ChipFactoryRegistry::new();
    factories.register_optional(Chip::Ym2608, move |config| {
        if config.instance() == Instance::Primary {
            return Ok(None);
        }
        Ok(Some(Box::new(RomChip {
            inner: FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            ),
            instance: config.instance(),
            rom: Vec::new(),
            trace: Arc::clone(&captured),
            fail: false,
        })))
    });
    VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        VgmSequencerOptions {
            external_roms: vec![
                ExternalRom::new(ExternalRomKind::Ym2608Rhythm, Instance::Primary, &[1][..]),
                ExternalRom::new(ExternalRomKind::Ym2608Rhythm, Instance::Secondary, &[2][..]),
            ],
            ..Default::default()
        },
        factories,
    )
    .unwrap();
    assert_eq!(
        *trace.lock().unwrap(),
        [(Instance::Secondary, ExternalRomKind::Ym2608Rhythm, vec![2])]
    );
}

#[test]
fn custom_external_rom_errors_are_reported() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2608, Instance::Primary, 8_000_000);
    let document = builder.finalize();
    let options = VgmSequencerOptions {
        external_roms: vec![ExternalRom::new(
            ExternalRomKind::Ym2608Rhythm,
            Instance::Primary,
            &[1][..],
        )],
        ..Default::default()
    };
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Ym2608, |config| {
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        )))
    });
    assert!(matches!(
        VgmSequencer::new_with_factories(document.clone(), 44_100, 64, options.clone(), factories),
        Err(VgmSequencerError::Chip(ChipError::UnsupportedExternalRom {
            chip: Chip::Ym2608,
            kind: ExternalRomKind::Ym2608Rhythm,
        }))
    ));
    assert!(matches!(
        VgmSequencer::new_with_factories(
            document,
            44_100,
            64,
            options,
            rom_factories(Chip::Ym2608, Arc::new(Mutex::new(Vec::new())), true),
        ),
        Err(VgmSequencerError::Chip(ChipError::InvalidConfiguration {
            reason: "ROM rejected",
            ..
        }))
    ));
}

#[cfg(feature = "s98")]
#[test]
fn custom_external_rom_is_applied_to_s98_and_generators() {
    use chipstream::sequencer::{S98Sequencer, S98SequencerOptions};
    use soundlog::s98::{S98Builder, S98Command, S98Header, S98Version, S98VgmGenerator};

    let mut builder = S98Builder::new(S98Header::new(S98Version::V3));
    builder.push(S98Command::Wait(100));
    let document = builder.finalize().unwrap();
    let source = S98VgmGenerator::new(document.clone(), Default::default()).unwrap();
    let header = source.vgm_header().clone();
    let rom = ExternalRom::new(
        ExternalRomKind::Ym2608Rhythm,
        Instance::Primary,
        &[3, 4][..],
    );
    let trace = Arc::new(Mutex::new(Vec::new()));
    S98Sequencer::new_with_factories(
        document.clone(),
        44_100,
        64,
        S98SequencerOptions {
            external_roms: vec![rom.clone()],
            ..Default::default()
        },
        rom_factories(Chip::Ym2608, Arc::clone(&trace), false),
    )
    .unwrap();
    let config = || GeneratorConfig {
        header: header.clone(),
        external_roms: vec![rom.clone()],
        ..Default::default()
    };
    VgmSequencer::from_generator_with_factories(
        Box::new(source),
        config(),
        44_100,
        64,
        rom_factories(Chip::Ym2608, Arc::clone(&trace), false),
    )
    .unwrap();
    VgmSequencer::from_generator_factory_with_factories(
        move || {
            Ok(Box::new(S98VgmGenerator::new(
                document.clone(),
                Default::default(),
            )?))
        },
        config(),
        44_100,
        64,
        rom_factories(Chip::Ym2608, Arc::clone(&trace), false),
    )
    .unwrap();
    assert_eq!(
        *trace.lock().unwrap(),
        vec![(Instance::Primary, ExternalRomKind::Ym2608Rhythm, vec![3, 4]); 3]
    );
}

#[test]
fn custom_external_rom_tracks_vgm_blocks_and_checkpoint_restore() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ymf278b, Instance::Primary, 33_868_800);
    let mut data = 4_u32.to_le_bytes().to_vec();
    data.extend_from_slice(&1_u32.to_le_bytes());
    data.push(9);
    builder.add_vgm_command(VgmCommand::DataBlock(Box::new(DataBlock {
        marker: 0x66,
        chip_instance: 0,
        data_type: 0x84,
        size: data.len() as u32,
        data,
    })));
    builder.add_vgm_command(WaitSamples(100));
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        VgmSequencerOptions {
            external_roms: vec![ExternalRom::new(
                ExternalRomKind::Ymf278bPcm,
                Instance::Primary,
                &[1, 2, 3, 4][..],
            )],
            ..Default::default()
        },
        rom_factories(Chip::Ymf278b, Arc::clone(&trace), false),
    )
    .unwrap();
    let checkpoint = player.checkpoint().unwrap();
    player.render().unwrap();
    player.restore_checkpoint(&checkpoint).unwrap();
    player.render().unwrap();
    let values: Vec<_> = trace.lock().unwrap().iter().map(|x| x.2.clone()).collect();
    assert_eq!(
        values,
        [
            vec![1, 2, 3, 4],
            vec![1, 9, 3, 4],
            vec![1, 2, 3, 4],
            vec![1, 9, 3, 4]
        ]
    );
}

struct FakeChip {
    chip: Chip,
    clock: u32,
    channels: usize,
    writes: Arc<Mutex<Vec<Chip>>>,
    dac_notifications: Option<DacNotifications>,
    scheduled_checkpoint: Option<bool>,
    restore_fails: bool,
    stop_dac: bool,
    schedule_trace: Option<ScheduleTrace>,
}

impl FakeChip {
    fn new(chip: Chip, clock: u32, writes: Arc<Mutex<Vec<Chip>>>) -> Self {
        let channels = match &chip {
            Chip::Ym2203 | Chip::Ymf262 | Chip::C352 => 4,
            Chip::Ym2608 | Chip::Ym2610b => 3,
            Chip::Ymf278b => 6,
            Chip::Ym2413
            | Chip::Ym2151
            | Chip::Ym2612
            | Chip::Pwm
            | Chip::Sn76489
            | Chip::C140
            | Chip::Scsp
            | Chip::SegaPcm => 2,
            _ => 1,
        };
        Self {
            chip,
            clock,
            channels,
            writes,
            dac_notifications: None,
            scheduled_checkpoint: None,
            restore_fails: false,
            stop_dac: false,
            schedule_trace: None,
        }
    }
}

impl SoundChip for FakeChip {
    fn chip_type(&self) -> &Chip {
        &self.chip
    }

    fn clock(&self) -> u32 {
        self.clock
    }

    fn sample_rate(&self) -> u32 {
        if self.chip == Chip::Okim6258 {
            7_812
        } else {
            44_100
        }
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
        if write.chip() != self.chip {
            return Err(ChipError::ChipMismatch {
                expected: write.chip(),
                actual: self.chip.clone(),
            });
        }
        self.writes.lock().unwrap().push(self.chip.clone());
        Ok(())
    }

    fn scheduled(&mut self) -> Option<&mut dyn ScheduledChip> {
        if self.dac_notifications.is_some()
            || self.scheduled_checkpoint.is_some()
            || self.schedule_trace.is_some()
        {
            Some(self)
        } else {
            None
        }
    }

    fn generate(&mut self, samples: &mut [i32]) -> Result<(), ChipError> {
        samples.fill(0);
        Ok(())
    }

    fn reset(&mut self) {}

    fn save_state(&mut self) -> Result<Box<dyn SoundChipState>, ChipError> {
        Ok(Box::new(0_u8))
    }

    fn restore_state(&mut self, state: &dyn SoundChipState) -> Result<(), ChipError> {
        if !self.restore_fails && state.as_any().is::<u8>() {
            Ok(())
        } else {
            Err(ChipError::InvalidStateSnapshot(self.chip.clone()))
        }
    }
}

impl ScheduledChip for FakeChip {
    fn prepare_scheduled(&mut self) -> Result<(), ChipError> {
        if let Some((instance, trace)) = &self.schedule_trace {
            trace.lock().unwrap().push(("prepare", *instance, 0));
        }
        Ok(())
    }

    fn flush_scheduled_until(&mut self, frame: usize, _rate: u32) -> Result<(), ChipError> {
        if let Some((instance, trace)) = &self.schedule_trace {
            trace.lock().unwrap().push(("flush", *instance, frame));
        }
        Ok(())
    }

    fn supports_checkpoint(&self) -> bool {
        self.scheduled_checkpoint.unwrap_or(false)
    }

    fn stops_dac_stream_on_write(&self, write: &ChipRegisterWrite) -> bool {
        self.stop_dac
            && matches!(write, ChipRegisterWrite::Okim6258(spec) if spec.register == 0 && spec.value & 1 != 0)
    }

    fn set_dac_stream_playing_at(
        &mut self,
        playing: bool,
        _sample_frame: usize,
        _output_rate: u32,
    ) -> Result<(), ChipError> {
        if let Some((instance, notifications)) = &self.dac_notifications {
            notifications.lock().unwrap().push((*instance, playing));
        }
        Ok(())
    }
}

fn ymfm_chips() -> [Chip; 11] {
    [
        Chip::Ym2413,
        Chip::Ym2612,
        Chip::Ym2151,
        Chip::Ym2203,
        Chip::Ym2608,
        Chip::Ym2610b,
        Chip::Ym3812,
        Chip::Ym3526,
        Chip::Y8950,
        Chip::Ymf262,
        Chip::Ymf278b,
    ]
}

#[test]
fn generator_uses_configuration_factories_and_callbacks() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Sn76489, instance, 3_579_545);
        builder.add_chip_write(instance, GameGearPsgSpec { value: 0x10 });
    }
    builder.add_vgm_command(WaitSamples(100));
    builder.set_extra_header(VgmExtraHeader {
        chip_clocks: vec![ChipClock::new(ChipId::Sn76489, 4_000_000)],
        ..Default::default()
    });
    let mut document = builder.finalize();
    document.header.sn76489_flags.gamegear_stereo = true;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    let created = Arc::clone(&seen);
    let fake_writes = Arc::clone(&writes);
    factories.register(Chip::Sn76489, move |config| {
        let ChipBackendSettings::Sn76489(settings) = config.settings() else {
            panic!("missing PSG settings");
        };
        created
            .lock()
            .unwrap()
            .push((config.instance(), config.clock(), settings.stereo_used));
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::clone(&fake_writes),
        )))
    });
    let config = GeneratorConfig {
        header: document.header,
        extra_header: document.extra_header,
        sn76489_stereo_used: [false, true],
        ..Default::default()
    };
    let mut player = VgmSequencer::from_generator_with_factories(
        generator(document.commands),
        config,
        44_100,
        64,
        factories,
    )
    .unwrap();
    assert!(matches!(
        player.checkpoint(),
        Err(VgmSequencerError::CheckpointUnsupported)
    ));
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&events);
    player.on_write::<GameGearPsgSpec, _>(move |instance, _, _, _| {
        observed.lock().unwrap().push(instance);
    });
    while player.render().unwrap().is_some() {}
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (Instance::Primary, 3_579_545, false),
            (Instance::Secondary, 4_000_000, true)
        ]
    );
    assert_eq!(events.lock().unwrap().len(), 2);
    assert_eq!(writes.lock().unwrap().len(), 2);
}

#[test]
fn generator_with_either_end_marker_matches_document() {
    let document = VgmDocument::parse(include_bytes!("../assets/vgm/ym2151_a4.vgm")).unwrap();
    let header = document.header.clone();
    let explicit_end = document.commands.clone();
    let mut implicit_end = explicit_end.clone();
    assert!(matches!(implicit_end.pop(), Some(VgmCommand::EndOfData(_))));
    let mut parsed = VgmSequencer::new(document, 48_000, 128, Default::default()).unwrap();
    let collect = |player: &mut VgmSequencer<'_>| {
        let mut blocks = Vec::new();
        while let Some(block) = player.render().unwrap() {
            blocks.push(block.frames().to_vec());
        }
        assert!(player.render().unwrap().is_none());
        blocks
    };
    let expected = collect(&mut parsed);
    assert!(expected.len() > 1);
    assert!(
        expected
            .last()
            .is_some_and(|block| !block.is_empty() && block.len() < 128)
    );
    assert!(expected.iter().flatten().any(|frame| *frame != [0.0; 2]));
    for commands in [explicit_end, implicit_end] {
        let config = GeneratorConfig {
            header: header.clone(),
            ..Default::default()
        };
        let mut generated =
            VgmSequencer::from_generator(generator(commands), config, 48_000, 128).unwrap();
        assert_eq!(collect(&mut generated), expected);
    }
}

#[test]
fn generator_reports_generation_errors() {
    #[derive(Debug)]
    struct Fails;
    impl soundlog::VgmCommandGenerator for Fails {
        fn next_command(&mut self) -> Result<Option<VgmCommand>, soundlog::ParseError> {
            Err(soundlog::ParseError::UnexpectedEof)
        }
    }
    let mut player =
        VgmSequencer::from_generator(Box::new(Fails), GeneratorConfig::default(), 44_100, 64)
            .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::Parse(
            soundlog::ParseError::UnexpectedEof
        ))
    ));
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::StreamFailed)
    ));
}

#[test]
fn generator_rejects_invalid_clock_ranges() {
    for (chip, instance, range) in [
        (Chip::Ym2151, Instance::Primary, 1..=4),
        (Chip::Okim6258, Instance::Secondary, 1..=4),
        (Chip::Okim6258, Instance::Primary, 0..=4),
        (
            Chip::Okim6258,
            Instance::Primary,
            std::ops::RangeInclusive::new(4, 1),
        ),
    ] {
        let config = GeneratorConfig {
            header: soundlog::vgm::VgmHeader {
                okim6258_clock: 4_000_000,
                ..Default::default()
            },
            clock_ranges: vec![(chip, instance, range)],
            ..Default::default()
        };
        assert!(matches!(
            VgmSequencer::from_generator(generator(vec![]), config, 44_100, 64),
            Err(VgmSequencerError::InvalidGeneratorClockRange { .. })
        ));
    }
}

#[test]
#[cfg(feature = "okim6258")]
fn generator_declared_clock_range_matches_document_playback() {
    use soundlog::chip::Okim6258Spec;
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    for (register, value) in [(0, 2), (1, 0x71)] {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
    }
    builder.add_vgm_command(WaitSamples(1000));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0x0a,
            value: 0x60,
        },
    );
    builder.add_vgm_command(WaitSamples(2000));
    let document = builder.finalize();
    let config = GeneratorConfig {
        header: document.header.clone(),
        clock_ranges: vec![(Chip::Okim6258, Instance::Primary, 0x601200..=8_000_000)],
        ..Default::default()
    };
    let mut generated =
        VgmSequencer::from_generator(generator(document.commands.clone()), config, 48_000, 257)
            .unwrap();
    let mut parsed = VgmSequencer::new(document, 48_000, 257, Default::default()).unwrap();
    let collect = |player: &mut VgmSequencer<'_>| {
        let mut frames = Vec::new();
        while let Some(block) = player.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }
        frames
    };
    let expected = collect(&mut parsed);
    assert!(!expected.is_empty());
    assert_eq!(collect(&mut generated), expected);
}

#[test]
#[cfg(feature = "okim6258")]
fn generator_fails_when_clock_exceeds_resampler_range() {
    use chipstream::audio::AudioError;
    use soundlog::chip::Okim6258Spec;
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0x0b,
            value: 1,
        },
    );
    builder.add_vgm_command(WaitSamples(1000));
    let document = builder.finalize();
    let config = GeneratorConfig {
        header: document.header,
        ..Default::default()
    };
    let mut player =
        VgmSequencer::from_generator(generator(document.commands), config, 48_000, 256).unwrap();
    let error = loop {
        match player.render() {
            Err(error) => break error,
            result => assert!(result.unwrap().is_some(), "expected rate error"),
        }
    };
    assert!(matches!(
        error,
        VgmSequencerError::Audio(AudioError::RateOutOfRange { .. })
    ));
}

#[test]
fn factory_fallback_only_handles_declined_instances_and_propagates_errors() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ay8910, Instance::Primary, 2_000_000);
    builder.register_chip(Chip::Ay8910, Instance::Secondary, 2_000_000);
    builder.add_vgm_command(WaitSamples(10));
    let document = builder.finalize();
    let called = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    factories.register_optional(Chip::Ay8910, |config| {
        if config.instance() == Instance::Primary {
            Ok(Some(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            ))))
        } else {
            Ok(None)
        }
    });
    let seen = Arc::clone(&called);
    factories.register_fallback(Chip::Ay8910, move |config| {
        seen.lock().unwrap().push(config.instance());
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        )))
    });
    let player = VgmSequencer::new_with_factories(
        document.clone(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    assert_eq!(player.chip_instances().count(), 2);
    assert_eq!(*called.lock().unwrap(), vec![Instance::Secondary]);

    let mut factories = ChipFactoryRegistry::new();
    factories.register_optional(Chip::Ay8910, |_| {
        Err(ChipError::External {
            chip: Chip::Ay8910,
            message: "route failed".into(),
        })
    });
    factories.register_fallback(Chip::Ay8910, |_| panic!("errors must not fall back"));
    assert!(matches!(
        VgmSequencer::new_with_factories(document, 44_100, 64, Default::default(), factories),
        Err(VgmSequencerError::Chip(ChipError::External { .. }))
    ));
}

#[test]
fn state_callbacks_work_with_external_chip_factories() {
    use chipstream::sequencer::StateEvent;
    use soundlog::chip::state::Ym2151State;

    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    let fake_writes = Arc::clone(&writes);
    factories.register(Chip::Ym2151, move |config| {
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::clone(&fake_writes),
        )))
    });
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    for (register, value) in [(0x28, 0x4c), (0x30, 0), (0x08, 0x78)] {
        builder.add_chip_write(Instance::Primary, Ym2151Spec { register, value });
    }
    builder.add_vgm_command(WaitSamples(100));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    player.track_state_with_voice_clocks::<Ym2151State>();
    let events = Arc::new(Mutex::new(Vec::new()));
    let output = Arc::clone(&events);
    player.on_state_change::<Ym2151Spec, _>(move |instance, frame, changes| {
        output.lock().unwrap().push((instance, frame, changes));
    });
    while player.render().unwrap().is_some() {}
    assert_eq!(writes.lock().unwrap().len(), 3);
    assert!(matches!(
        events.lock().unwrap()[0].2.as_slice(),
        [StateEvent::KeyOn { channel: 0, .. }]
    ));
}

#[test]
fn factory_receives_per_instance_clocks_and_stereo_for_both_vgm_inputs() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Sn76489, instance, 3_579_545);
    }
    builder.add_chip_write(Instance::Primary, GameGearPsgSpec { value: 0xff });
    builder.add_chip_write(Instance::Secondary, GameGearPsgSpec { value: 0x10 });
    builder.add_vgm_command(WaitSamples(10));
    builder.set_extra_header(VgmExtraHeader {
        chip_clocks: vec![ChipClock::new(ChipId::Sn76489, 4_000_000)],
        ..Default::default()
    });
    let mut document = builder.finalize();
    document.header.sn76489_flags.gamegear_stereo = true;
    let bytes: Vec<u8> = document.try_into().unwrap();
    let document = VgmDocument::try_from(bytes.as_slice()).unwrap();

    for from_bytes in [false, true] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut factories = ChipFactoryRegistry::new();
        let created = Arc::clone(&seen);
        factories.register(Chip::Sn76489, move |config| {
            let ChipBackendSettings::Sn76489(settings) = config.settings() else {
                return Err(ChipError::UnsupportedChip(config.chip().clone()));
            };
            created
                .lock()
                .unwrap()
                .push((config.instance(), config.clock(), settings.stereo_used));
            Ok(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            )))
        });
        if from_bytes {
            VgmSequencer::from_vgm_with_factories(
                bytes.clone(),
                44_100,
                64,
                Default::default(),
                factories,
            )
            .unwrap();
        } else {
            VgmSequencer::new_with_factories(
                document.clone(),
                44_100,
                64,
                Default::default(),
                factories,
            )
            .unwrap();
        }
        assert_eq!(
            *seen.lock().unwrap(),
            [
                (Instance::Primary, 3_579_545, false),
                (Instance::Secondary, 4_000_000, true),
            ]
        );
    }
}

#[test]
fn legacy_vgm_clock_aliases_reach_the_correct_factories() {
    for (clock, alias, opcode) in [
        (4_000_000_u32, Chip::Ym2151, 0x54),
        (7_670_454_u32, Chip::Ym2612, 0x52),
    ] {
        let mut bytes = vec![0_u8; 0x40];
        bytes[..4].copy_from_slice(b"Vgm ");
        bytes[8..12].copy_from_slice(&0x0000_0101_u32.to_le_bytes());
        bytes[0x10..0x14].copy_from_slice(&clock.to_le_bytes());
        bytes.extend_from_slice(&[opcode, 0x28, 0x4c, 0x61, 100, 0, 0x66]);
        let eof = (bytes.len() as u32 - 4).to_le_bytes();
        bytes[4..8].copy_from_slice(&eof);
        let document = VgmDocument::try_from(bytes.as_slice()).unwrap();

        for from_bytes in [false, true] {
            let created = Arc::new(Mutex::new(Vec::new()));
            let writes = Arc::new(Mutex::new(Vec::new()));
            let mut factories = ChipFactoryRegistry::new();
            for chip in [Chip::Ym2413, alias.clone()] {
                let created = Arc::clone(&created);
                let writes = Arc::clone(&writes);
                factories.register(chip, move |config| {
                    created.lock().unwrap().push((
                        config.chip().clone(),
                        config.instance(),
                        config.clock(),
                    ));
                    Ok(Box::new(FakeChip::new(
                        config.chip().clone(),
                        config.clock(),
                        Arc::clone(&writes),
                    )))
                });
            }
            let mut player = if from_bytes {
                VgmSequencer::from_vgm_with_factories(
                    bytes.clone(),
                    44_100,
                    64,
                    Default::default(),
                    factories,
                )
                .unwrap()
            } else {
                VgmSequencer::new_with_factories(
                    document.clone(),
                    44_100,
                    64,
                    Default::default(),
                    factories,
                )
                .unwrap()
            };
            assert_eq!(
                *created.lock().unwrap(),
                [
                    (Chip::Ym2413, Instance::Primary, clock),
                    (alias.clone(), Instance::Primary, clock)
                ]
            );
            while player.render().unwrap().is_some() {}
            assert_eq!(
                writes.lock().unwrap().as_slice(),
                std::slice::from_ref(&alias)
            );
        }
    }
}

#[test]
fn scsp_legacy_clocks_are_normalized_per_instance_for_factories() {
    for (primary, secondary, expected_primary, expected_secondary) in [
        (999_999, 1_000_000, 999_999 * 512, 1_000_000),
        (1_000_000, 44_100, 1_000_000, 22_579_200),
    ] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Scsp, Instance::Primary, primary);
        builder.register_chip(Chip::Scsp, Instance::Secondary, primary);
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Scsp, secondary)],
            ..Default::default()
        });
        builder.add_vgm_command(WaitSamples(10));
        let document = builder.finalize();
        let bytes: Vec<u8> = document.clone().try_into().unwrap();
        for from_bytes in [false, true] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let mut factories = ChipFactoryRegistry::new();
            let captured = Arc::clone(&seen);
            factories.register(Chip::Scsp, move |config| {
                captured
                    .lock()
                    .unwrap()
                    .push((config.instance(), config.clock()));
                Ok(Box::new(FakeChip::new(
                    config.chip().clone(),
                    config.clock(),
                    Arc::new(Mutex::new(Vec::new())),
                )))
            });
            if from_bytes {
                VgmSequencer::from_vgm_with_factories(
                    bytes.clone(),
                    44_100,
                    64,
                    Default::default(),
                    factories,
                )
                .unwrap();
            } else {
                VgmSequencer::new_with_factories(
                    document.clone(),
                    44_100,
                    64,
                    Default::default(),
                    factories,
                )
                .unwrap();
            }
            assert_eq!(
                *seen.lock().unwrap(),
                [
                    (Instance::Primary, expected_primary),
                    (Instance::Secondary, expected_secondary),
                ]
            );
        }
    }
}

#[test]
fn psg_factory_scan_reports_malformed_commands_before_creating_a_backend() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
    let mut document = builder.finalize();
    document.header.sn76489_flags.gamegear_stereo = true;
    let mut bytes: Vec<u8> = document.try_into().unwrap();
    let header = soundlog::vgm::VgmHeader::from_bytes(&bytes).unwrap();
    let start = soundlog::vgm::VgmHeader::command_start(header.version, header.data_offset);
    bytes.truncate(start);
    bytes.push(0x61);

    let called = Arc::new(Mutex::new(false));
    let mut factories = ChipFactoryRegistry::new();
    let created = Arc::clone(&called);
    factories.register(Chip::Sn76489, move |config| {
        *created.lock().unwrap() = true;
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        )))
    });
    assert!(matches!(
        VgmSequencer::from_vgm_with_factories(bytes, 44_100, 64, Default::default(), factories),
        Err(VgmSequencerError::Parse(_))
    ));
    assert!(!*called.lock().unwrap());
}

#[test]
fn vgm_factories_receive_chip_settings_and_source_timing_without_headers() {
    let chips = [
        (Chip::Ay8910, 2_000_000),
        (Chip::Sn76489, 3_579_545),
        (Chip::Okim6258, 8_000_000),
        (Chip::Okim6295, 1_000_000),
        (Chip::C140, 44_100),
        (Chip::SegaPcm, 4_000_000),
        (Chip::Ym2203, 4_000_000),
        (Chip::Ym2608, 8_000_000),
        (Chip::Ym2610b, 8_000_000),
    ];
    let mut builder = VgmBuilder::new();
    for (chip, clock) in &chips {
        builder.register_chip(chip.clone(), Instance::Primary, *clock);
    }
    builder.add_chip_write(Instance::Primary, GameGearPsgSpec { value: 0x10 });
    builder.add_vgm_command(WaitSamples(10));
    builder.set_extra_header(VgmExtraHeader {
        chip_clocks: vec![ChipClock::new(ChipId::Okim6258, 4_000_000)],
        ..Default::default()
    });
    let mut document = builder.finalize();
    document.header.ay_chip_type = Ay8910ChipType::Ym2149;
    document.header.ay8910_flags.ym_pin26_low = true;
    document.header.sn76489_flags.gamegear_stereo = true;
    document.header.sn76489_flags.output_negate = true;
    document.header.okim6258_flags.clock_divider = 1;
    document.header.okim6258_flags.output_12bit = true;
    document.header.okim6295_clock |= 0x8000_0000;
    document.header.c140_chip_type = 2.into();
    document.header.spcm_interface = 0x0003_000c;
    document.header.ym2203_ay8910_flags.discrete_output = true;
    document.header.ym2608_ay8910_flags.raw_output = true;
    document.header.ym2610b_clock |= 0x8000_0000;
    let bytes: Vec<u8> = document.try_into().unwrap();
    let document = VgmDocument::try_from(bytes.as_slice()).unwrap();

    for from_bytes in [false, true] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut factories = ChipFactoryRegistry::new();
        for (chip, _) in &chips {
            let seen = Arc::clone(&seen);
            factories.register(chip.clone(), move |config| {
                seen.lock().unwrap().push((
                    config.chip().clone(),
                    config.clock(),
                    *config.settings(),
                    config.source_okim6258_clock(),
                ));
                Ok(Box::new(FakeChip::new(
                    config.chip().clone(),
                    config.clock(),
                    Arc::new(Mutex::new(Vec::new())),
                )))
            });
        }
        if from_bytes {
            VgmSequencer::from_vgm_with_factories(
                bytes.clone(),
                44_100,
                64,
                Default::default(),
                factories,
            )
            .unwrap();
        } else {
            VgmSequencer::new_with_factories(
                document.clone(),
                44_100,
                64,
                Default::default(),
                factories,
            )
            .unwrap();
        }
        let seen = seen.lock().unwrap();
        let settings = |chip| seen.iter().find(|entry| entry.0 == chip).unwrap();
        assert!(seen.iter().all(|entry| entry.3 == Some(8_000_000)));
        let ChipBackendSettings::Ay8910(ay) = settings(Chip::Ay8910).2 else {
            panic!("missing AY settings");
        };
        assert_eq!(ay.variant, Ay8910Variant::Ym2149);
        assert_eq!(ay.ym2149_clock_divider(), Some(true));
        let ChipBackendSettings::Sn76489(psg) = settings(Chip::Sn76489).2 else {
            panic!("missing SN76489 settings");
        };
        assert_eq!((psg.feedback, psg.shift_width), (9, 16));
        assert!(psg.stereo && psg.stereo_used && psg.negate);
        let oki = settings(Chip::Okim6258);
        assert_eq!(oki.1, 8_000_000);
        let ChipBackendSettings::Okim6258(oki) = oki.2 else {
            panic!("missing OKIM6258 settings");
        };
        assert_eq!(oki.divider, Okim6258Divider::Div768);
        assert!(oki.output_12bit);
        assert_eq!(
            settings(Chip::Okim6295).2,
            ChipBackendSettings::Okim6295 { pin7_high: true }
        );
        let c140 = settings(Chip::C140);
        assert_eq!(
            (c140.1, c140.2),
            (25_056_500, ChipBackendSettings::C140(C140Variant::Asic219))
        );
        assert_eq!(
            settings(Chip::SegaPcm).2,
            ChipBackendSettings::SegaPcm {
                bank_shift: 12,
                bank_mask: 3
            }
        );
        let ChipBackendSettings::Ym2203 { ssg } = settings(Chip::Ym2203).2 else {
            panic!("missing YM2203 PSG settings");
        };
        assert!(ssg.discrete_output);
        let ChipBackendSettings::Ym2608 { ssg } = settings(Chip::Ym2608).2 else {
            panic!("missing YM2608 PSG settings");
        };
        assert!(ssg.raw_output);
        assert_eq!(
            settings(Chip::Ym2610b).2,
            ChipBackendSettings::Ym2610 { is_b: true }
        );
    }
}

#[test]
#[cfg(feature = "mdx")]
fn mdx_factories_receive_the_effective_pcm_settings() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    for chip in [Chip::Ym2151, Chip::Okim6258] {
        let seen = Arc::clone(&seen);
        factories.register(chip, move |config| {
            seen.lock().unwrap().push((
                config.chip().clone(),
                config.clock(),
                *config.settings(),
                config.source_okim6258_clock(),
            ));
            Ok(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            )))
        });
    }
    MdxSequencer::from_mdx_with_factories(
        MDX.to_vec(),
        Some(PDX.to_vec()),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|entry| entry.3 == Some(8_000_000)));
    let oki = seen.iter().find(|entry| entry.0 == Chip::Okim6258).unwrap();
    assert_eq!(oki.1, 8_000_000);
    let ChipBackendSettings::Okim6258(settings) = oki.2 else {
        panic!("missing OKIM6258 settings");
    };
    assert_eq!(settings.divider, Okim6258Divider::Div512);
    assert!(!settings.output_12bit);
}

#[test]
fn failed_chip_restore_prevents_playback_and_further_restores() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    builder.register_chip(Chip::Ym2151, Instance::Secondary, 4_000_000);
    for _ in 0..10 {
        builder.add_vgm_command(WaitSamples(128));
    }
    let document = builder.finalize();
    for from_file in [false, true] {
        let mut factories = ChipFactoryRegistry::new();
        factories.register(Chip::Ym2151, |config| {
            let mut chip = FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            );
            chip.restore_fails = config.instance() == Instance::Secondary;
            Ok(Box::new(chip))
        });
        let mut player = if from_file {
            VgmSequencer::from_vgm_with_factories(
                Vec::<u8>::try_from(document.clone()).unwrap(),
                44_100,
                64,
                Default::default(),
                factories,
            )
        } else {
            VgmSequencer::new_with_factories(
                document.clone(),
                44_100,
                64,
                Default::default(),
                factories,
            )
        }
        .unwrap();
        let checkpoint = player.checkpoint().unwrap();
        assert!(player.render().unwrap().is_some());
        assert!(matches!(
            player.restore_checkpoint(&checkpoint),
            Err(VgmSequencerError::Chip(ChipError::InvalidStateSnapshot(
                Chip::Ym2151
            )))
        ));
        assert!(matches!(
            player.render(),
            Err(VgmSequencerError::StreamFailed)
        ));
        assert!(matches!(
            player.checkpoint(),
            Err(VgmSequencerError::StreamFailed)
        ));
        assert!(matches!(
            player.restore_checkpoint(&checkpoint),
            Err(VgmSequencerError::StreamFailed)
        ));
        assert!(matches!(
            player.seek_to_frame(&checkpoint, 0),
            Err(VgmSequencerError::StreamFailed)
        ));
    }
}

#[test]
fn scheduled_voices_prepare_before_shared_flush() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Ym2151, instance, 4_000_000);
    }
    builder.add_vgm_command(WaitSamples(200));
    let trace = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&trace);
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Ym2151, move |config| {
        let mut chip = FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        );
        chip.schedule_trace = Some((config.instance(), Arc::clone(&captured)));
        Ok(Box::new(chip))
    });
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    assert!(player.render().unwrap().is_some());
    let trace = trace.lock().unwrap();
    assert_eq!(trace.len(), 4);
    assert!(trace[..2].iter().all(|(event, _, _)| *event == "prepare"));
    assert!(
        trace[2..]
            .iter()
            .all(|(event, _, frame)| *event == "flush" && *frame == 64)
    );
    assert_ne!(trace[0].1, trace[1].1);
    assert_ne!(trace[2].1, trace[3].1);
}

#[test]
fn scheduled_checkpoint_requires_explicit_support_and_replayable_dac_state() {
    for (supported, stops_dac, expected) in [
        (false, false, false),
        (true, false, true),
        (true, true, false),
    ] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
        builder.add_vgm_command(WaitSamples(200));
        let mut factories = ChipFactoryRegistry::new();
        factories.register(Chip::Okim6258, move |config| {
            let mut chip = FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            );
            chip.scheduled_checkpoint = Some(supported);
            chip.stop_dac = stops_dac;
            Ok(Box::new(chip))
        });
        let mut player = VgmSequencer::new_with_factories(
            builder.finalize(),
            44_100,
            64,
            Default::default(),
            factories,
        )
        .unwrap();
        let checkpoint = player.checkpoint();
        if expected {
            let checkpoint = checkpoint.unwrap();
            assert!(player.render().unwrap().is_some());
            player.restore_checkpoint(&checkpoint).unwrap();
            assert_eq!(player.position_frames(), 0);
        } else {
            assert!(matches!(
                checkpoint,
                Err(VgmSequencerError::Chip(
                    ChipError::UnsupportedStateSnapshot(Chip::Okim6258)
                ))
            ));
        }
    }
}

#[test]
fn dac_notifications_use_exact_start_ids_and_all_stop_reaches_all_voices() {
    use soundlog::vgm::command::{
        DacStreamChipType, LengthMode, SetStreamData, SetupStreamControl, StartStream,
        StartStreamFastCall, StartStreamFastCallFlags, StopStream,
    };
    use soundlog::vgm::detail::{StreamChipType, UncompressedStream};
    use soundlog::vgm::header::ChipId;

    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Okim6258, instance, 4_000_000);
    }
    builder.attach_data_block(UncompressedStream {
        chip_type: StreamChipType::Okim6258Adpcm,
        data: vec![0x77],
    });
    builder.add_vgm_command(StopStream { stream_id: 0xff });
    for (stream_id, instance) in [(0, Instance::Primary), (0xff, Instance::Secondary)] {
        builder.add_vgm_command(SetupStreamControl {
            stream_id,
            chip_type: DacStreamChipType::new(ChipId::Okim6258, instance),
            write_port: 0,
            write_command: 1,
        });
        builder.add_vgm_command(SetStreamData {
            stream_id,
            data_bank_id: 4,
            step_size: 1,
            step_base: 0,
        });
    }
    builder.add_vgm_command(StartStream {
        stream_id: 0xff,
        data_start_offset: 0,
        length_mode: LengthMode::CommandCount {
            reverse: false,
            looped: false,
        },
        data_length: 1,
    });
    builder.add_vgm_command(StopStream { stream_id: 0 });
    builder.add_vgm_command(StartStreamFastCall {
        stream_id: 0xff,
        block_id: 0,
        flags: StartStreamFastCallFlags {
            reverse: false,
            looped: false,
        },
    });
    builder.add_vgm_command(StopStream { stream_id: 0xff });
    builder.add_vgm_command(WaitSamples(1));

    let notifications = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&notifications);
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Okim6258, move |config| {
        let mut chip = FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        );
        chip.dac_notifications = Some((config.instance(), Arc::clone(&captured)));
        Ok(Box::new(chip))
    });
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    while player.render().unwrap().is_some() {}
    let notifications = notifications.lock().unwrap();
    for (instance, expected) in [
        (Instance::Primary, vec![false, false, false]),
        (Instance::Secondary, vec![false, true, true, false]),
    ] {
        assert_eq!(
            notifications
                .iter()
                .filter_map(|(target, playing)| (*target == instance).then_some(*playing))
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn replaces_ymfm_backends_independently_by_chip_type() {
    let chips = ymfm_chips();
    let mut builder = VgmBuilder::new();
    for chip in &chips {
        builder.register_chip(chip.clone(), Instance::Primary, 4_000_000);
    }
    builder.add_chip_write(
        Instance::Primary,
        Ym2151Spec {
            register: 0x28,
            value: 0x50,
        },
    );
    builder.add_chip_write(
        Instance::Primary,
        Ym2612Spec {
            port: 0,
            register: 0x2a,
            value: 0x80,
        },
    );
    builder.add_vgm_command(WaitSamples(441));

    let created = Arc::new(Mutex::new(Vec::new()));
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    for chip in &chips {
        let expected = chip.clone();
        let created = Arc::clone(&created);
        let writes = Arc::clone(&writes);
        factories.register(chip.clone(), move |config| {
            assert_eq!(config.chip(), &expected);
            assert_eq!(config.instance(), Instance::Primary);
            assert_eq!(config.clock(), 4_000_000);
            created.lock().unwrap().push(expected.clone());
            Ok(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::clone(&writes),
            )))
        });
    }

    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        256,
        Default::default(),
        factories,
    )
    .unwrap();
    while player.render().unwrap().is_some() {}

    assert_eq!(*created.lock().unwrap(), chips);
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 2);
    assert!(writes.contains(&Chip::Ym2151));
    assert!(writes.contains(&Chip::Ym2612));
}

#[test]
fn optional_factory_routes_instances_independently_and_keeps_builtin_backend() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Ym2151, instance, 4_000_000);
        builder.add_chip_write(
            instance,
            Ym2151Spec {
                register: 0x28,
                value: 0x50,
            },
        );
    }
    builder.add_vgm_command(WaitSamples(441));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    let created = Arc::clone(&seen);
    let fake_writes = Arc::clone(&writes);
    factories.register_optional(Chip::Ym2151, move |config| {
        created.lock().unwrap().push(config.instance());
        if config.instance() == Instance::Secondary {
            return Ok(None);
        }
        Ok(Some(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::clone(&fake_writes),
        ))))
    });
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        256,
        Default::default(),
        factories,
    )
    .unwrap();
    while player.render().unwrap().is_some() {}
    assert_eq!(
        *seen.lock().unwrap(),
        [Instance::Primary, Instance::Secondary]
    );
    assert_eq!(*writes.lock().unwrap(), [Chip::Ym2151]);
}

#[test]
fn optional_factory_errors_do_not_fall_back() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    let mut factories = ChipFactoryRegistry::new();
    factories.register_optional(Chip::Ym2151, |_| {
        Err(ChipError::External {
            chip: Chip::Ym2151,
            message: "requested device unavailable".into(),
        })
    });
    assert!(matches!(
        VgmSequencer::new_with_factories(
            builder.finalize(),
            44_100,
            256,
            Default::default(),
            factories
        ),
        Err(VgmSequencerError::Chip(ChipError::External { .. }))
    ));
}

#[test]
fn rejects_factory_chip_type_mismatch() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Ym2151, |_config| {
        Ok(Box::new(FakeChip::new(
            Chip::Ym2612,
            4_000_000,
            Arc::new(Mutex::new(Vec::new())),
        )))
    });

    assert!(matches!(
        VgmSequencer::new_with_factories(
            builder.finalize(),
            44_100,
            256,
            Default::default(),
            factories
        ),
        Err(VgmSequencerError::Chip(ChipError::ChipMismatch {
            expected: Chip::Ym2151,
            actual: Chip::Ym2612,
        }))
    ));
}

#[test]
fn rejects_factory_clock_mismatch_against_extra_header_clock() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    builder.register_chip(Chip::Ym2151, Instance::Secondary, 4_000_000);
    builder.set_extra_header(VgmExtraHeader {
        chip_clocks: vec![ChipClock::new(ChipId::Ym2151, 3_579_545)],
        ..Default::default()
    });
    let document = builder.finalize();
    let bytes: Vec<u8> = document.clone().try_into().unwrap();
    for from_bytes in [false, true] {
        let mut factories = ChipFactoryRegistry::new();
        factories.register(Chip::Ym2151, |config| {
            Ok(Box::new(FakeChip::new(
                config.chip().clone(),
                4_000_000,
                Arc::new(Mutex::new(Vec::new())),
            )))
        });
        let result = if from_bytes {
            VgmSequencer::from_vgm_with_factories(
                bytes.clone(),
                44_100,
                64,
                Default::default(),
                factories,
            )
        } else {
            VgmSequencer::new_with_factories(
                document.clone(),
                44_100,
                64,
                Default::default(),
                factories,
            )
        };
        assert!(matches!(
            result,
            Err(VgmSequencerError::Chip(ChipError::ClockMismatch {
                chip: Chip::Ym2151,
                expected: 3_579_545,
                actual: 4_000_000,
            }))
        ));
    }
}

#[test]
#[cfg(feature = "mdx")]
fn mdx_sequencer_uses_registered_factories() {
    let created = Arc::new(Mutex::new(Vec::new()));
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut factories = ChipFactoryRegistry::new();
    let seen = Arc::clone(&created);
    factories.register(Chip::Ym2151, move |config| {
        seen.lock().unwrap().push(config.chip().clone());
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::clone(&writes),
        )))
    });

    let mut player = MdxSequencer::from_mdx_with_factories(
        MDX.to_vec(),
        None,
        44_100,
        256,
        Default::default(),
        factories,
    )
    .unwrap();
    assert_eq!(*created.lock().unwrap(), [Chip::Ym2151]);
    while player.render().unwrap().is_some() {}
}

#[test]
#[cfg(not(feature = "pwm"))]
fn factory_can_replace_a_chip_with_its_builtin_feature_disabled() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Pwm, Instance::Primary, 4_000_000);
    builder.add_vgm_command(WaitSamples(441));

    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Pwm, |config| {
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        )))
    });

    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        256,
        Default::default(),
        factories,
    )
    .unwrap();
    assert!(player.render().unwrap().is_some());
}

#[cfg(feature = "sn76496")]
#[test]
fn t6w28_factories_must_supply_both_linked_instances() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Sn76489, instance, 3_072_000);
    }
    builder.add_vgm_command(WaitSamples(10));
    let mut document = builder.finalize();
    document.header.sn76489_clock |= 0x8000_0000;

    let mut factories = ChipFactoryRegistry::new();
    factories.register_optional(Chip::Sn76489, |config| {
        if config.instance() == Instance::Primary {
            Ok(Some(Box::new(FakeChip::new(
                config.chip().clone(),
                config.clock(),
                Arc::new(Mutex::new(Vec::new())),
            ))))
        } else {
            Ok(None)
        }
    });
    assert!(matches!(
        VgmSequencer::new_with_factories(
            document.clone(),
            44_100,
            64,
            Default::default(),
            factories
        ),
        Err(VgmSequencerError::Chip(
            ChipError::InvalidConfiguration { .. }
        ))
    ));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let created = Arc::clone(&seen);
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Sn76489, move |config| {
        let ChipBackendSettings::Sn76489(settings) = config.settings() else {
            panic!("missing PSG settings");
        };
        assert!(settings.t6w28);
        created.lock().unwrap().push(config.instance());
        Ok(Box::new(FakeChip::new(
            config.chip().clone(),
            config.clock(),
            Arc::new(Mutex::new(Vec::new())),
        )))
    });
    VgmSequencer::new_with_factories(document, 44_100, 64, Default::default(), factories).unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [Instance::Primary, Instance::Secondary]
    );
}
