use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use chipstream::{
    chip::{ChipError, ChipRegisterWrite, ScheduledChip, SoundChip},
    sequencer::{
        Chip, ChipFactoryRegistry, ExternalRom, ExternalRomKind, Instance, PlaybackOptions,
        VgmSequencer, VgmSequencerError, VgmSequencerOptions,
    },
};
use chipstream_ndsif::{
    NdsifOkim6258, NdsifSn76489, NdsifSoundChip, ndsif::register_ymfm_factories,
    register_okim6258_factory,
};
use ndsif::{Divider, RegisterWrite, WriteId, ZeroPair};
use ndsif_transport::{
    NdsifAdpcmEvent, NdsifAudioControl, NdsifAudioControlEvent, NdsifPsgEvent, NdsifRegisterEvent,
    NdsifTransport,
};
use soundlog::{
    chip::{
        Okim6258Spec, PsgSpec, Ym2151Spec, Ym2413Spec, Ym2608Spec, Ym2610Spec, Ym2612Spec,
        Ymf262Spec, Ymf278bSpec,
    },
    vgm::{VgmBuilder, command::WaitSamples},
};

#[test]
fn automatic_vrc7_emulation_fallback_matches_builtin() {
    for vrc7 in [false, true] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(
            Chip::Ym2413,
            Instance::Primary,
            3_579_545 | if vrc7 { 0x8000_0000 } else { 0 },
        );
        for (register, value) in [(0x30, 0x10), (0x10, 0x80), (0x20, 0x15)] {
            builder.add_chip_write(Instance::Primary, Ym2413Spec { register, value });
        }
        builder.add_vgm_command(WaitSamples(2_000));
        let document = builder.finalize();
        let factories = chipstream_ndsif::create_chip_factories(&[]).unwrap();
        let mut builtin =
            VgmSequencer::new(document.clone(), 48_000, 256, Default::default()).unwrap();
        let mut fallback =
            VgmSequencer::new_with_factories(document, 48_000, 256, Default::default(), factories)
                .unwrap();
        let render = |player: &mut VgmSequencer<'_>| {
            let mut frames = Vec::new();
            while let Some(block) = player.render().unwrap() {
                frames.extend_from_slice(block.frames());
            }
            frames
        };
        let expected = render(&mut builtin);
        assert!(expected.iter().flatten().any(|sample| sample.abs() > 0.001));
        assert_eq!(render(&mut fallback), expected);
    }
}

#[test]
fn automatic_yamaha_fallback_uses_sequencer_external_memory() {
    for (chip, clock, kind) in [
        (Chip::Ym2608, 8_000_000, ExternalRomKind::Ym2608Rhythm),
        (Chip::Ymf278b, 33_868_800, ExternalRomKind::Ymf278bPcm),
    ] {
        for instance in [Instance::Primary, Instance::Secondary] {
            let mut builder = VgmBuilder::new();
            builder.register_chip(chip.clone(), Instance::Primary, clock);
            if instance == Instance::Secondary {
                builder.register_chip(chip.clone(), instance, clock);
            }
            let rom = match kind {
                ExternalRomKind::Ym2608Rhythm => {
                    for (register, value) in [(0x11, 0x3f), (0x18, 0xdf), (0x10, 0x01)] {
                        builder.add_chip_write(
                            instance,
                            Ym2608Spec {
                                port: 0,
                                register,
                                value,
                            },
                        );
                    }
                    vec![0x77; 8192]
                }
                ExternalRomKind::Ymf278bPcm => {
                    for (port, register, value) in [
                        (1, 0x05, 0x03),
                        (2, 0xf9, 0),
                        (2, 0x08, 0),
                        (2, 0x20, 0),
                        (2, 0x38, 0),
                        (2, 0x50, 1),
                        (2, 0x68, 0x80),
                    ] {
                        builder.add_chip_write(
                            instance,
                            Ymf278bSpec {
                                port,
                                register,
                                value,
                            },
                        );
                        builder.add_vgm_command(WaitSamples(4));
                    }
                    let mut rom = vec![0; 512];
                    rom[..12].copy_from_slice(&[0, 1, 0, 0, 0, 0xff, 0x80, 0, 0xf0, 0, 0xf0, 0]);
                    for (i, sample) in rom[256..384].iter_mut().enumerate() {
                        *sample = if i % 32 < 16 { 0x70 } else { 0x90 };
                    }
                    rom
                }
                _ => unreachable!(),
            };
            builder.add_vgm_command(WaitSamples(4410));
            let document = builder.finalize();
            let options = VgmSequencerOptions {
                external_roms: vec![ExternalRom::new(kind, instance, rom)],
                ..Default::default()
            };
            let mut builtin =
                VgmSequencer::new(document.clone(), 44_100, 256, options.clone()).unwrap();
            let mut fallback = VgmSequencer::new_with_factories(
                document,
                44_100,
                256,
                options,
                chipstream_ndsif::create_chip_factories(&[]).unwrap(),
            )
            .unwrap();
            let render = |player: &mut VgmSequencer<'_>| {
                let mut frames = Vec::new();
                while let Some(block) = player.render().unwrap() {
                    frames.extend_from_slice(block.frames());
                }
                frames
            };
            let expected = render(&mut builtin);
            assert!(expected.iter().flatten().any(|sample| sample.abs() > 0.001));
            assert_eq!(render(&mut fallback), expected);
        }
    }
}

#[test]
fn automatic_ym2610_fallback_reads_embedded_rom_blocks() {
    use soundlog::vgm::command::DataBlock;

    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2610b, Instance::Primary, 8_000_000);
    let mut data = 256_u32.to_le_bytes().to_vec();
    data.extend_from_slice(&0_u32.to_le_bytes());
    data.extend_from_slice(&[0x77; 256]);
    builder.add_vgm_command(DataBlock {
        marker: 0x66,
        chip_instance: 0,
        data_type: 0x82,
        size: data.len() as u32,
        data,
    });
    for (register, value) in [
        (1, 0x3f),
        (8, 0xdf),
        (0x10, 0),
        (0x18, 0),
        (0x20, 0),
        (0x28, 0),
        (0, 1),
    ] {
        builder.add_chip_write(
            Instance::Primary,
            Ym2610Spec {
                port: 1,
                register,
                value,
            },
        );
    }
    builder.add_vgm_command(WaitSamples(4410));
    let document = builder.finalize();
    let mut builtin = VgmSequencer::new(document.clone(), 44_100, 256, Default::default()).unwrap();
    let mut fallback = VgmSequencer::new_with_factories(
        document,
        44_100,
        256,
        Default::default(),
        chipstream_ndsif::create_chip_factories(&[]).unwrap(),
    )
    .unwrap();
    let render = |player: &mut VgmSequencer<'_>| {
        let mut frames = Vec::new();
        while let Some(block) = player.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }
        frames
    };
    let expected = render(&mut builtin);
    assert!(expected.iter().flatten().any(|sample| sample.abs() > 0.001));
    assert_eq!(render(&mut fallback), expected);
}

#[test]
fn automatic_okim6258_emulation_fallback_matches_builtin_decoder() {
    use soundlog::vgm::command::{
        DacStreamChipType, SetStreamData, SetStreamFrequency, SetupStreamControl,
        StartStreamFastCall, StartStreamFastCallFlags,
    };
    use soundlog::vgm::detail::{StreamChipType, UncompressedStream};
    use soundlog::vgm::header::ChipId;

    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    for (register, value) in [(0, 2), (1, 0x21), (1, 0x43)] {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
    }
    builder.add_vgm_command(WaitSamples(300));
    builder.attach_data_block(UncompressedStream {
        chip_type: StreamChipType::Okim6258Adpcm,
        data: vec![0x71, 0x28, 0x93, 0x64, 0x19, 0xa2],
    });
    builder.add_vgm_command(SetupStreamControl {
        stream_id: 0,
        chip_type: DacStreamChipType::new(ChipId::Okim6258, Instance::Primary),
        write_port: 0,
        write_command: 1,
    });
    builder.add_vgm_command(SetStreamData {
        stream_id: 0,
        data_bank_id: 4,
        step_size: 1,
        step_base: 0,
    });
    builder.add_vgm_command(SetStreamFrequency {
        stream_id: 0,
        frequency: 5208,
    });
    builder.add_vgm_command(StartStreamFastCall {
        stream_id: 0,
        block_id: 0,
        flags: StartStreamFastCallFlags {
            reverse: false,
            looped: false,
        },
    });
    builder.add_vgm_command(WaitSamples(300));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 1,
            value: 0x87,
        },
    );
    builder.add_vgm_command(WaitSamples(300));
    let mut document = builder.finalize();
    document.header.okim6258_flags.clock_divider = 1;
    document.header.okim6258_flags.output_12bit = true;

    let factories = chipstream_ndsif::create_chip_factories(&[]).unwrap();
    let mut builtin = VgmSequencer::new(document.clone(), 48_000, 31, Default::default()).unwrap();
    let mut fallback =
        VgmSequencer::new_with_factories(document, 48_000, 127, Default::default(), factories)
            .unwrap();
    let render = |player: &mut VgmSequencer| {
        let mut frames = Vec::new();
        while let Some(block) = player.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }
        frames
    };
    let expected = render(&mut builtin);
    assert!(expected.iter().flatten().any(|sample| sample.abs() > 0.001));
    assert_eq!(render(&mut fallback), expected);
}

#[test]
fn automatic_t6w28_fallback_matches_builtin_pair() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Sn76489, instance, 3_072_000);
    }
    for value in [0x82, 0x05, 0x90] {
        builder.add_chip_write(Instance::Primary, PsgSpec { value });
    }
    builder.add_chip_write(Instance::Secondary, PsgSpec { value: 0x90 });
    builder.add_vgm_command(WaitSamples(500));
    let mut document = builder.finalize();
    document.header.sn76489_clock |= 0x8000_0000;
    let factories = chipstream_ndsif::create_chip_factories(&[]).unwrap();
    let mut builtin = VgmSequencer::new(document.clone(), 44_100, 31, Default::default()).unwrap();
    let mut fallback =
        VgmSequencer::new_with_factories(document, 44_100, 127, Default::default(), factories)
            .unwrap();
    let render = |player: &mut VgmSequencer<'_>| {
        let mut frames = Vec::new();
        while let Some(block) = player.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }
        frames
    };
    let expected = render(&mut builtin);
    assert!(expected.iter().flatten().any(|sample| sample.abs() > 0.001));
    assert_eq!(render(&mut fallback), expected);
}

#[derive(Default)]
struct FakeTransport {
    configured: Vec<(WriteId, u8, u32)>,
    events: Vec<NdsifRegisterEvent>,
    psg_events: Vec<NdsifPsgEvent>,
    audio_streams: Vec<(u8, u32, Divider, u32)>,
    adpcm_events: Vec<NdsifAdpcmEvent>,
    audio_controls: Vec<NdsifAudioControlEvent>,
    flushed: Vec<(usize, u32)>,
    finished: Vec<(u8, usize, u32)>,
    fail_writes: bool,
    vgm_initialization: bool,
    initial_events: Vec<NdsifRegisterEvent>,
    initialization_finishes: usize,
}

impl NdsifTransport for FakeTransport {
    fn supports_vgm_initialization(&self) -> bool {
        self.vgm_initialization
    }

    fn schedule_vgm_initial_register_write(
        &mut self,
        event: NdsifRegisterEvent,
    ) -> Result<(), String> {
        self.initial_events.push(event);
        Ok(())
    }

    fn finish_vgm_initialization(&mut self) -> Result<(), String> {
        self.initialization_finishes += 1;
        Ok(())
    }
    fn configure_chip(
        &mut self,
        write_id: WriteId,
        instance: u8,
        clock_hz: u32,
    ) -> Result<(), String> {
        self.configured.push((write_id, instance, clock_hz));
        Ok(())
    }

    fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
        if self.fail_writes {
            return Err("simulated scheduler failure".to_owned());
        }

        self.events.push(event);
        Ok(())
    }

    fn schedule_psg_write(&mut self, event: NdsifPsgEvent) -> Result<(), String> {
        self.psg_events.push(event);
        Ok(())
    }

    fn configure_audio_stream(
        &mut self,
        instance: u8,
        clock_hz: u32,
        divider: Divider,
        output_rate: u32,
    ) -> Result<(), String> {
        self.audio_streams
            .push((instance, clock_hz, divider, output_rate));
        Ok(())
    }

    fn schedule_adpcm_data(&mut self, event: NdsifAdpcmEvent) -> Result<(), String> {
        self.adpcm_events.push(event);
        Ok(())
    }

    fn schedule_audio_control(&mut self, event: NdsifAudioControlEvent) -> Result<(), String> {
        self.audio_controls.push(event);
        Ok(())
    }

    fn flush_scheduled_until(
        &mut self,
        sample_frame: usize,
        output_rate: u32,
    ) -> Result<(), String> {
        self.flushed.push((sample_frame, output_rate));
        Ok(())
    }

    fn finish_audio_stream(
        &mut self,
        instance: u8,
        sample_frame: usize,
        output_rate: u32,
    ) -> Result<(), String> {
        self.finished.push((instance, sample_frame, output_rate));
        Ok(())
    }
}

#[test]
fn rendered_audio_reaches_pcm_block_boundary() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    for _ in 0..800 {
        builder.add_chip_write(
            Instance::Primary,
            Okim6258Spec {
                register: 1,
                value: 0x77,
            },
        );
        builder.add_vgm_command(WaitSamples(6));
    }
    let mut document = builder.finalize();
    document.header.okim6258_flags.clock_divider = 2;
    let capture = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_okim6258_factory(&mut factories, Rc::clone(&capture));
    let mut player =
        VgmSequencer::new_with_factories(document, 48_000, 1024, Default::default(), factories)
            .unwrap();
    for _ in 0..4 {
        player.render().unwrap().unwrap();
    }
    let capture = capture.borrow();
    let events: Vec<_> = capture
        .adpcm_events
        .iter()
        .filter(|event| event.sample_frame <= 4096)
        .collect();
    assert_eq!(events.len(), 666);
    for (position, event) in events.iter().enumerate() {
        assert_eq!(event.position.get(), position as u32);
    }
}

#[test]
fn vgm_initialization_is_not_lost_to_paced_writes() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2612, Instance::Primary, 7_670_454);
    for value in 0..100 {
        builder.add_chip_write(
            Instance::Primary,
            Ym2612Spec {
                port: 0,
                register: 0x22,
                value,
            },
        );
    }
    builder.add_vgm_command(WaitSamples(1));
    builder.add_chip_write(
        Instance::Primary,
        Ym2612Spec {
            port: 0,
            register: 0x22,
            value: 0xff,
        },
    );
    builder.add_vgm_command(WaitSamples(1024));
    let transport = Rc::new(RefCell::new(FakeTransport {
        vgm_initialization: true,
        ..FakeTransport::default()
    }));
    let mut factories = ChipFactoryRegistry::new();
    register_ymfm_factories(&mut factories, Rc::clone(&transport)).unwrap();
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        1024,
        Default::default(),
        factories,
    )
    .unwrap();
    player.render().unwrap();
    let capture = transport.borrow();
    assert_eq!(capture.initial_events.len(), 100);
    assert!(
        capture
            .initial_events
            .iter()
            .all(|event| event.sample_frame == 0)
    );
    assert_eq!(capture.initialization_finishes, 1);
    assert_eq!(capture.events.len(), 1);
    assert_eq!(capture.events[0].write.value, 0xff);
}

#[test]
fn write_filters_patch_timed_hardware_writes_but_preserve_observers() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    builder.register_chip(Chip::Ym2151, Instance::Secondary, 4_000_000);
    builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.add_chip_write(
            instance,
            Ym2151Spec {
                register: 0x20,
                value: 0xc7,
            },
        );
    }
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 2,
            value: 1,
        },
    );
    builder.add_vgm_command(WaitSamples(441));

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_ymfm_factories(&mut factories, Rc::clone(&transport)).unwrap();
    register_okim6258_factory(&mut factories, Rc::clone(&transport));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    player.filter_write(|_, mut spec: Ym2151Spec, _| {
        spec.value = 0xff;
        spec
    });
    let positions = Rc::new(RefCell::new(Vec::new()));
    let filtered_positions = Rc::clone(&positions);
    player.filter_write(move |instance, mut spec: Ym2151Spec, frame| {
        filtered_positions.borrow_mut().push((instance, frame));
        if instance == Instance::Primary {
            spec.value &= 0x3f;
        }
        spec
    });
    player.filter_write(|_, mut spec: Okim6258Spec, _| {
        if spec.register == 2 {
            spec.value = 3;
        }
        spec
    });
    let observed = Rc::new(RefCell::new(Vec::new()));
    let observer = Rc::clone(&observed);
    player.on_write(move |instance, spec: Ym2151Spec, frame, _| {
        observer.borrow_mut().push((instance, spec.value, frame));
    });
    while player.render().unwrap().is_some() {}
    let device = transport.borrow();
    assert_eq!(device.events.len(), 2);
    for event in &device.events {
        let expected = if event.instance == 0 { 0x07 } else { 0xc7 };
        assert_eq!(event.write, RegisterWrite::new(0x20, expected));
        let source = if event.instance == 0 {
            Instance::Primary
        } else {
            Instance::Secondary
        };
        assert!(positions.borrow().contains(&(source, event.sample_frame)));
        assert!(
            observed
                .borrow()
                .contains(&(source, 0xc7, event.sample_frame))
        );
    }
    assert!(
        device
            .audio_controls
            .iter()
            .any(|event| matches!(event.control, NdsifAudioControl::Pan(ndsif::Pan::Off)))
    );
}

#[test]
fn target_instance_can_differ_from_source_for_each_ndsif_adapter() {
    let mut builder = VgmBuilder::new();
    for chip in [Chip::Ym2151, Chip::Sn76489, Chip::Okim6258] {
        builder.register_chip(chip, Instance::Primary, 4_000_000);
    }
    builder.add_chip_write(
        Instance::Primary,
        Ym2151Spec {
            register: 0x20,
            value: 0xc7,
        },
    );
    builder.add_chip_write(Instance::Primary, PsgSpec { value: 0x90 });
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0x01,
            value: 0x12,
        },
    );
    builder.add_vgm_command(WaitSamples(441));

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    let target = Rc::clone(&transport);
    factories.register(Chip::Ym2151, move |config| {
        Ok(Box::new(NdsifSoundChip::with_target_instance(
            config,
            Instance::Secondary,
            Rc::clone(&target),
        )?))
    });
    let target = Rc::clone(&transport);
    factories.register(Chip::Sn76489, move |config| {
        Ok(Box::new(NdsifSn76489::with_target_instance(
            config,
            Instance::Secondary,
            Rc::clone(&target),
        )?))
    });
    let target = Rc::clone(&transport);
    factories.register(Chip::Okim6258, move |config| {
        Ok(Box::new(NdsifOkim6258::with_target_instance(
            config,
            Instance::Secondary,
            Rc::clone(&target),
        )?))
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
    let device = transport.borrow();
    assert!(device.configured.contains(&(WriteId::YM2151, 1, 4_000_000)));
    assert!(
        device
            .configured
            .contains(&(WriteId::SN76489_SECOND, 1, 4_000_000))
    );
    assert!(
        device
            .configured
            .contains(&(WriteId::OKIM6258, 1, 4_000_000))
    );
    assert!(!device.events.is_empty());
    assert!(device.events.iter().all(|event| event.instance == 1));
    assert!(!device.psg_events.is_empty());
    assert!(device.psg_events.iter().all(|event| event.instance == 1));
    assert!(!device.adpcm_events.is_empty());
    assert!(device.adpcm_events.iter().all(|event| event.instance == 1));
}

#[test]
fn factory_schedules_absolute_frames_and_protocol_registers() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    builder.register_chip(Chip::Ym2612, Instance::Primary, 7_670_454);
    builder.register_chip(Chip::Ym2608, Instance::Primary, 8_000_000);
    builder.register_chip(Chip::Ym2610b, Instance::Primary, 8_000_000);
    builder.register_chip(Chip::Ymf262, Instance::Primary, 14_318_180);
    builder.register_chip(Chip::Ymf278b, Instance::Primary, 33_868_800);
    builder.add_chip_write(
        Instance::Primary,
        Ym2151Spec {
            register: 0x20,
            value: 0xc7,
        },
    );
    builder.add_vgm_command(WaitSamples(441));
    builder.add_chip_write(
        Instance::Primary,
        Ym2612Spec {
            port: 1,
            register: 0x2a,
            value: 0x80,
        },
    );
    builder.add_chip_write(
        Instance::Primary,
        Ym2608Spec {
            port: 1,
            register: 0x08,
            value: 0x78,
        },
    );
    builder.add_chip_write(
        Instance::Primary,
        Ym2610Spec {
            port: 1,
            register: 0x10,
            value: 0x34,
        },
    );
    builder.add_chip_write(
        Instance::Primary,
        Ymf262Spec {
            port: 1,
            register: 0x20,
            value: 0x56,
        },
    );
    builder.add_chip_write(
        Instance::Primary,
        Ymf278bSpec {
            port: 2,
            register: 0x05,
            value: 0x67,
        },
    );

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_ymfm_factories(&mut factories, Rc::clone(&transport)).unwrap();
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        256,
        Default::default(),
        factories,
    )
    .unwrap();
    while let Some(block) = player.render().unwrap() {
        assert!(block.frames().iter().all(|frame| *frame == [0.0, 0.0]));
    }

    let transport = transport.borrow();
    assert!(
        transport
            .configured
            .contains(&(WriteId::YM2151, 0, 4_000_000))
    );
    assert!(transport.audio_streams.is_empty());
    assert_eq!(transport.events.len(), 6);
    assert_eq!(
        transport.events[0],
        NdsifRegisterEvent {
            write_id: WriteId::YM2151,
            instance: 0,
            page: 0,
            write: RegisterWrite::new(0x20, 0xc7),
            sample_frame: 0,
            sample_rate: 44_100,
        }
    );
    assert_eq!(
        transport.events[1].write_id,
        WriteId::try_from(0x53).unwrap()
    );
    assert_eq!(transport.events[1].page, 1);
    assert_eq!(transport.events[1].instance, 0);
    assert_eq!(transport.events[1].write, RegisterWrite::new(0x2a, 0x80));
    assert_eq!(transport.events[1].sample_frame, 441);
    let writes = transport
        .events
        .iter()
        .map(|event| (event.write_id.get(), event.page, event.write))
        .collect::<Vec<_>>();
    assert!(writes.contains(&(0x57, 0, RegisterWrite::new(0x08, 0x78))));
    assert!(writes.contains(&(0x59, 0, RegisterWrite::new(0x10, 0x34))));
    assert!(writes.contains(&(0x5f, 1, RegisterWrite::new(0x20, 0x56))));
    assert!(writes.contains(&(0xd0, 2, RegisterWrite::new(0x05, 0x67))));
    assert!(
        transport.events[1..]
            .iter()
            .all(|event| event.sample_frame == 441)
    );
}

#[test]
fn transport_errors_are_returned_by_render() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    builder.add_chip_write(
        Instance::Primary,
        Ym2151Spec {
            register: 0x20,
            value: 0xc7,
        },
    );
    builder.add_vgm_command(WaitSamples(1));

    let transport = Rc::new(RefCell::new(FakeTransport {
        fail_writes: true,
        ..FakeTransport::default()
    }));
    let mut factories = ChipFactoryRegistry::new();
    register_ymfm_factories(&mut factories, transport).unwrap();
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        256,
        Default::default(),
        factories,
    )
    .unwrap();

    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::Chip(ChipError::External {
            chip: Chip::Ym2151,
            ..
        }))
    ));
}

#[test]
fn invalid_register_ports_are_reported() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2612, Instance::Primary, 7_670_454);
    builder.add_chip_write(
        Instance::Primary,
        Ym2612Spec {
            port: 2,
            register: 0x2a,
            value: 0x80,
        },
    );
    builder.add_vgm_command(WaitSamples(1));

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_ymfm_factories(&mut factories, transport).unwrap();
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        256,
        Default::default(),
        factories,
    )
    .unwrap();

    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::Chip(ChipError::InvalidRegisterBank {
            chip: Chip::Ym2612,
            bank: 2,
        }))
    ));
}

#[test]
fn adapter_generates_silence_with_the_expected_channel_count() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    builder.add_vgm_command(WaitSamples(1));

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let shared = Rc::clone(&transport);
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Ym2151, move |config| {
        assert_eq!(config.output_rate(), 44_100);
        let mut chip = NdsifSoundChip::new(config, Rc::clone(&shared))?;
        assert_eq!(chip.channels(), 2);
        assert!(chip.has_no_audio_output());
        let mut samples = [1; 8];
        chip.generate(&mut samples)?;
        assert_eq!(samples, [0; 8]);
        Ok(Box::new(chip))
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

#[test]
fn skipping_silent_capture_preserves_audio_and_write_timing() {
    struct SilentChip {
        skip_capture: bool,
        captures: Rc<Cell<usize>>,
        writes: Rc<RefCell<Vec<usize>>>,
    }

    impl SoundChip for SilentChip {
        fn chip_type(&self) -> &Chip {
            &Chip::Ym2151
        }
        fn clock(&self) -> u32 {
            4_000_000
        }
        fn sample_rate(&self) -> u32 {
            62_500
        }
        fn channels(&self) -> usize {
            2
        }
        fn has_no_audio_output(&self) -> bool {
            self.skip_capture
        }
        fn apply_register_write(&mut self, _: ChipRegisterWrite) -> Result<(), ChipError> {
            Ok(())
        }
        fn scheduled(&mut self) -> Option<&mut dyn ScheduledChip> {
            Some(self)
        }
        fn generate(&mut self, samples: &mut [i32]) -> Result<(), ChipError> {
            self.captures.set(self.captures.get() + 1);
            samples.fill(0);
            Ok(())
        }
        fn reset(&mut self) {}
    }

    impl ScheduledChip for SilentChip {
        fn apply_register_write_at(
            &mut self,
            _: ChipRegisterWrite,
            frame: usize,
            _: u32,
        ) -> Result<(), ChipError> {
            self.writes.borrow_mut().push(frame);
            Ok(())
        }
    }

    for mixed in [false, true] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        if mixed {
            builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
            for (register, value) in [(0, 2), (1, 0x71), (1, 0x2f)] {
                builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
            }
        }
        for value in [0x11, 0x22, 0x33] {
            builder.add_chip_write(
                Instance::Primary,
                Ym2151Spec {
                    register: 0x20,
                    value,
                },
            );
            builder.add_vgm_command(WaitSamples(350));
        }
        let document = builder.finalize();
        for rate in [44_100, 48_000] {
            let render = |skip_capture| {
                let captures = Rc::new(Cell::new(0));
                let writes = Rc::new(RefCell::new(Vec::new()));
                let mut factories = ChipFactoryRegistry::new();
                let (chip_captures, chip_writes) = (Rc::clone(&captures), Rc::clone(&writes));
                factories.register(Chip::Ym2151, move |_| {
                    Ok(Box::new(SilentChip {
                        skip_capture,
                        captures: Rc::clone(&chip_captures),
                        writes: Rc::clone(&chip_writes),
                    }))
                });
                let mut sequencer = VgmSequencer::new_with_factories(
                    document.clone(),
                    rate,
                    73,
                    Default::default(),
                    factories,
                )
                .unwrap();
                let mut frames = Vec::new();
                while let Some(block) = sequencer.render().unwrap() {
                    frames.extend_from_slice(block.frames());
                }
                let writes = writes.borrow().clone();
                (frames, writes, captures.get())
            };
            let (expected, expected_writes, captured) = render(false);
            let (actual, actual_writes, skipped) = render(true);
            assert!(captured > 0);
            assert_eq!(skipped, 0);
            assert_eq!(expected_writes.len(), 3);
            assert_eq!(actual_writes, expected_writes);
            assert_eq!(actual, expected);
            if mixed {
                assert!(actual.iter().flatten().any(|sample| sample.abs() > 0.001));
            } else {
                assert!(actual.iter().flatten().all(|sample| *sample == 0.0));
            }
        }
    }
}

#[test]
fn okim6258_coalesces_clock_bytes_and_tracks_divider_changes() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    builder.add_vgm_command(WaitSamples(4410));
    for (register, value) in (0x08..=0x0b).zip(8_000_000_u32.to_le_bytes()) {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
    }
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0x0c,
            value: 1,
        },
    );
    builder.add_vgm_command(WaitSamples(4410));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 1,
            value: 0x34,
        },
    );
    builder.add_vgm_command(WaitSamples(441));

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_okim6258_factory(&mut factories, Rc::clone(&transport));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        1024,
        Default::default(),
        factories,
    )
    .unwrap();
    while player.render().unwrap().is_some() {}

    let transport = transport.borrow();
    let changes: Vec<_> = transport
        .audio_controls
        .iter()
        .filter(|event| matches!(event.control, NdsifAudioControl::Clock { .. }))
        .collect();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].sample_frame, 4410);
    assert_eq!(changes[0].position.get(), 195);
    assert_eq!(
        changes[0].control,
        NdsifAudioControl::Clock {
            clock_hz: 8_000_000,
            divider: Divider::Div768
        }
    );
    assert!(
        transport
            .adpcm_events
            .iter()
            .any(|event| event.position.get() == 716)
    );
}

#[test]
fn okim6258_ignores_vgmmame_registers_without_affecting_scheduled_audio() {
    let render = |include_ignored| {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
        builder.add_chip_write(
            Instance::Primary,
            Okim6258Spec {
                register: 0,
                value: 2,
            },
        );
        for (index, value) in 8_000_000_u32.to_le_bytes().into_iter().enumerate() {
            builder.add_chip_write(
                Instance::Primary,
                Okim6258Spec {
                    register: 0x08 + index as u8,
                    value,
                },
            );
            if include_ignored {
                for register in [0x10 + index as u8, 0x14 + index as u8] {
                    builder.add_chip_write(
                        Instance::Primary,
                        Okim6258Spec {
                            register,
                            value: 0xff,
                        },
                    );
                }
            }
        }
        builder.add_chip_write(
            Instance::Primary,
            Okim6258Spec {
                register: 1,
                value: 0x34,
            },
        );
        builder.add_vgm_command(WaitSamples(100));
        let transport = Rc::new(RefCell::new(FakeTransport::default()));
        let mut factories = ChipFactoryRegistry::new();
        register_okim6258_factory(&mut factories, Rc::clone(&transport));
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let mut player =
            VgmSequencer::from_vgm_with_factories(bytes, 44_100, 64, Default::default(), factories)
                .unwrap();
        while player.render().unwrap().is_some() {}
        let transport = transport.borrow();
        (
            transport.adpcm_events.clone(),
            transport.audio_controls.clone(),
        )
    };
    let baseline = render(false);
    assert!(!baseline.0.is_empty());
    assert_eq!(render(true), baseline);
}

#[test]
fn okim6258_divider_changes_remain_monotonic_during_loops() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
    builder.set_loop_index(0);
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0x0c,
            value: 2,
        },
    );
    builder.add_vgm_command(WaitSamples(441));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0x0c,
            value: 0,
        },
    );
    builder.add_vgm_command(WaitSamples(441));
    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_okim6258_factory(&mut factories, Rc::clone(&transport));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        256,
        VgmSequencerOptions {
            playback: PlaybackOptions {
                loop_count: Some(50),
                ..Default::default()
            },
            ..Default::default()
        },
        factories,
    )
    .unwrap();
    while player.render().unwrap().is_some() {
        let frame = player.position_frames();
        let transport = transport.borrow();
        let mut timeline = ndsif::AudioPositionClock::new(
            ndsif::AudioTiming::new(ndsif::OkiClock::Mhz4, Divider::Div1024),
            44_100,
        )
        .unwrap();
        for event in &transport.audio_controls {
            if let NdsifAudioControl::Clock { clock_hz, divider } = event.control
                && event.sample_frame <= frame
            {
                timeline = timeline
                    .change_at(
                        event.sample_frame,
                        44_100,
                        event.position,
                        ndsif::AudioTiming::new(
                            ndsif::OkiClock::try_from(clock_hz).unwrap(),
                            divider,
                        ),
                    )
                    .unwrap();
            }
        }
        let required = timeline.position_for_frame(frame, 44_100).unwrap().get() as usize;
        let due = transport
            .adpcm_events
            .iter()
            .filter(|event| event.sample_frame <= frame)
            .count();
        assert_eq!(due, required, "frame {frame}");
    }
    let transport = transport.borrow();
    let changes: Vec<_> = transport
        .audio_controls
        .iter()
        .filter(|event| matches!(event.control, NdsifAudioControl::Clock { .. }))
        .collect();
    assert_eq!(changes.len(), 100);
    assert!(changes.windows(2).all(|pair| {
        pair[0].sample_frame < pair[1].sample_frame && pair[0].position < pair[1].position
    }));
    assert_eq!(changes[0].position.get(), 0);
    assert_eq!(changes[1].position.get(), 39);
}

#[test]
fn okim6258_reports_an_unsupported_dynamic_clock() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
    for (register, value) in (0x08..=0x0b).zip(3_000_000_u32.to_le_bytes()) {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
    }
    builder.add_vgm_command(WaitSamples(441));
    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_okim6258_factory(&mut factories, Rc::clone(&transport));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        1024,
        Default::default(),
        factories,
    )
    .unwrap();
    let error = player.render().unwrap_err().to_string();
    assert!(
        error.contains("unsupported OKIM6258 clock 3000000 Hz"),
        "{error}"
    );
    assert!(
        transport
            .borrow()
            .audio_controls
            .iter()
            .all(|event| !matches!(event.control, NdsifAudioControl::Clock { .. }))
    );
}

#[test]
fn okim6258_factory_schedules_adpcm_stream_and_flushes_at_block_boundaries() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 1,
            value: 0x12,
        },
    );
    builder.add_vgm_command(WaitSamples(441));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 1,
            value: 0x34,
        },
    );
    builder.add_vgm_command(WaitSamples(441));

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_okim6258_factory(&mut factories, Rc::clone(&transport));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        44_100,
        128,
        Default::default(),
        factories,
    )
    .unwrap();
    while player.render().unwrap().is_some() {}

    let transport = transport.borrow();
    assert_eq!(
        transport.audio_streams,
        [(0, 4_000_000, Divider::Div1024, 44_100)]
    );
    assert_eq!(transport.adpcm_events.len(), 71);
    assert_eq!(transport.adpcm_events[0].instance, 0);
    assert_eq!(transport.adpcm_events[0].position.get(), 0);
    assert_eq!(transport.adpcm_events[19].position.get(), 19);
    assert!(transport.flushed.contains(&(882, 44_100)));
    assert_eq!(transport.finished, [(0, 882, 44_100)]);
    assert_eq!(transport.audio_controls.len(), 2);
    assert_eq!(
        transport.audio_controls[0].control,
        NdsifAudioControl::Pan(ndsif::Pan::Both)
    );
    assert!(matches!(
        transport.audio_controls.last().map(|event| event.control),
        Some(NdsifAudioControl::End(ZeroPair::Byte80 | ZeroPair::Byte08))
    ));
    assert_eq!(transport.audio_controls.last().unwrap().position.get(), 71);
}

#[test]
fn okim6258_alternating_stream_frequency_preserves_source_timing() {
    use soundlog::vgm::{
        command::{
            DacStreamChipType, SetStreamData, SetStreamFrequency, SetupStreamControl,
            StartStreamFastCall, StartStreamFastCallFlags,
        },
        detail::{StreamChipType, UncompressedStream},
        header::ChipId,
    };

    let data: Vec<u8> = (0..46_875)
        .map(|index| ((index * 73 + 19) % 256) as u8)
        .collect();
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.attach_data_block(UncompressedStream {
        chip_type: StreamChipType::Okim6258Adpcm,
        data: data.clone(),
    });
    builder.add_vgm_command(SetupStreamControl {
        stream_id: 0,
        chip_type: DacStreamChipType {
            chip_id: ChipId::Okim6258,
            instance: Instance::Primary,
        },
        write_port: 0,
        write_command: 1,
    });
    builder.add_vgm_command(SetStreamData {
        stream_id: 0,
        data_bank_id: 4,
        step_size: 1,
        step_base: 0,
    });
    builder.add_vgm_command(SetStreamFrequency {
        stream_id: 0,
        frequency: 7_813,
    });
    builder.add_vgm_command(StartStreamFastCall {
        stream_id: 0,
        block_id: 0,
        flags: StartStreamFastCallFlags {
            reverse: false,
            looped: false,
        },
    });
    for second in 0..6 {
        if second != 0 {
            builder.add_vgm_command(SetStreamFrequency {
                stream_id: 0,
                frequency: if second % 2 == 0 { 7_813 } else { 7_812 },
            });
        }
        builder.add_vgm_command(WaitSamples(44_100));
    }
    let mut document = builder.finalize();
    document.header.okim6258_flags.clock_divider = 2;
    for output_rate in [44_100, 48_000] {
        let transport = Rc::new(RefCell::new(FakeTransport::default()));
        let mut factories = ChipFactoryRegistry::new();
        register_okim6258_factory(&mut factories, Rc::clone(&transport));
        let mut player = VgmSequencer::new_with_factories(
            document.clone(),
            output_rate,
            1024,
            Default::default(),
            factories,
        )
        .unwrap();
        while player.render().unwrap().is_some() {}
        let transport = transport.borrow();
        let sent: Vec<_> = transport
            .adpcm_events
            .iter()
            .take(data.len())
            .map(|event| event.value)
            .collect();
        let source = soundlog::mdx::pcm::decode_adpcm(&data);
        let mut samples = vec![-2];
        samples.extend(source);
        let encoded = soundlog::mdx::pcm::encode_adpcm(&samples);
        let nibble = |index: usize| (encoded[index / 2] >> ((index % 2) * 4)) & 15;
        let mismatch = sent.iter().enumerate().find(|(index, actual)| {
            let expected = nibble(1 + index * 2) | (nibble(2 + index * 2) << 4);
            **actual != expected
        });
        assert_eq!(sent.len(), data.len());
        assert!(
            mismatch.is_none(),
            "ADPCM diverged at {output_rate} Hz: {mismatch:?}"
        );
    }
}

#[test]
fn okim6258_prebuffer_contains_all_bytes_due_through_each_output_block() {
    use soundlog::vgm::{
        command::{
            DacStreamChipType, SetStreamData, SetStreamFrequency, SetupStreamControl,
            StartStreamFastCall, StartStreamFastCallFlags,
        },
        detail::{StreamChipType, UncompressedStream},
        header::ChipId,
    };

    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.attach_data_block(UncompressedStream {
        chip_type: StreamChipType::Okim6258Adpcm,
        data: vec![0x77; 8_000],
    });
    builder.add_vgm_command(SetupStreamControl {
        stream_id: 0,
        chip_type: DacStreamChipType::new(ChipId::Okim6258, Instance::Primary),
        write_port: 0,
        write_command: 1,
    });
    builder.add_vgm_command(SetStreamData {
        stream_id: 0,
        data_bank_id: 4,
        step_size: 1,
        step_base: 0,
    });
    builder.add_vgm_command(SetStreamFrequency {
        stream_id: 0,
        frequency: 7_813,
    });
    builder.add_vgm_command(StartStreamFastCall {
        stream_id: 0,
        block_id: 0,
        flags: StartStreamFastCallFlags {
            reverse: false,
            looped: false,
        },
    });
    builder.add_vgm_command(WaitSamples(44_100));
    let mut document = builder.finalize();
    document.header.okim6258_flags.clock_divider = 2;
    for rate in [44_100, 48_000, 96_000] {
        let transport = Rc::new(RefCell::new(FakeTransport::default()));
        let mut factories = ChipFactoryRegistry::new();
        register_okim6258_factory(&mut factories, Rc::clone(&transport));
        let mut player = VgmSequencer::new_with_factories(
            document.clone(),
            rate,
            1024,
            Default::default(),
            factories,
        )
        .unwrap();
        let timeline = ndsif::AudioPositionClock::new(
            ndsif::AudioTiming::new(ndsif::OkiClock::Mhz8, Divider::Div512),
            rate,
        )
        .unwrap();
        for _ in 0..4 {
            player.render().unwrap().unwrap();
            let frame = player.position_frames();
            let required = timeline.position_for_frame(frame, rate).unwrap().get() as usize;
            let transport = transport.borrow();
            let due = transport
                .adpcm_events
                .iter()
                .filter(|event| event.sample_frame <= frame)
                .count();
            assert_eq!(due, required, "frame {frame} at {rate} Hz");
        }
    }
}

#[test]
fn okim6258_stop_resets_only_source_and_discards_pending_bytes() {
    let first = [0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77];
    let second = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0];
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    for &value in &first {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register: 1, value });
    }
    // A repeated PLAY must not clear the input or reset its predictor.
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    // This extra byte must be discarded by STOP, not played after restart.
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 1,
            value: 0xff,
        },
    );
    builder.add_vgm_command(WaitSamples(181));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 1,
        },
    );
    builder.add_vgm_command(WaitSamples(45));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    for &value in &second {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register: 1, value });
    }
    builder.add_vgm_command(WaitSamples(181));
    let mut document = builder.finalize();
    document.header.okim6258_flags.output_12bit = true;

    let mut samples = vec![-2];
    samples.extend(soundlog::mdx::pcm::decode_adpcm(&first));
    samples.extend([0; 4]);
    samples.extend(soundlog::mdx::pcm::decode_adpcm(&second));
    let encoded = soundlog::mdx::pcm::encode_adpcm(&samples);
    let nibble = |index: usize| (encoded[index / 2] >> ((index % 2) * 4)) & 15;
    let expected: Vec<_> = (0..18)
        .map(|index| nibble(1 + index * 2) | nibble(2 + index * 2) << 4)
        .collect();

    for output_12bit in [false, true] {
        document.header.okim6258_flags.output_12bit = output_12bit;
        for chunk_frames in [1, 64, 1024] {
            let transport = Rc::new(RefCell::new(FakeTransport::default()));
            let mut factories = ChipFactoryRegistry::new();
            register_okim6258_factory(&mut factories, Rc::clone(&transport));
            let mut player = VgmSequencer::new_with_factories(
                document.clone(),
                44_100,
                chunk_frames,
                Default::default(),
                factories,
            )
            .unwrap();
            while player.render().unwrap().is_some() {}
            let actual: Vec<_> = transport
                .borrow()
                .adpcm_events
                .iter()
                .take(18)
                .map(|event| event.value)
                .collect();
            assert_eq!(
                actual, expected,
                "chunk size {chunk_frames}, 12-bit flag {output_12bit}"
            );
        }
    }
}

#[test]
fn okim6258_dac_stream_start_and_stop_control_source_state() {
    use soundlog::vgm::{
        command::{
            DacStreamChipType, SetStreamData, SetStreamFrequency, SetupStreamControl,
            StartStreamFastCall, StartStreamFastCallFlags, StopStream,
        },
        detail::{StreamChipType, UncompressedStream},
        header::ChipId,
    };

    let data = [0x77, 0x77, 0x77, 0x77, 0x12, 0x34, 0x56, 0x78];
    for stop_id in [0, 0xff] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
        builder.attach_data_block(UncompressedStream {
            chip_type: StreamChipType::Okim6258Adpcm,
            data: data.to_vec(),
        });
        builder.add_vgm_command(SetupStreamControl {
            stream_id: 0,
            chip_type: DacStreamChipType::new(ChipId::Okim6258, Instance::Primary),
            write_port: 0,
            write_command: 1,
        });
        builder.add_vgm_command(SetStreamData {
            stream_id: 0,
            data_bank_id: 4,
            step_size: 1,
            step_base: 0,
        });
        builder.add_vgm_command(SetStreamFrequency {
            stream_id: 0,
            frequency: 1_953,
        });
        let start = StartStreamFastCall {
            stream_id: 0,
            block_id: 0,
            flags: StartStreamFastCallFlags {
                reverse: false,
                looped: false,
            },
        };
        builder.add_vgm_command(start.clone());
        builder.add_vgm_command(StopStream { stream_id: 99 });
        builder.add_vgm_command(WaitSamples(181));
        builder.add_vgm_command(StopStream { stream_id: stop_id });
        builder.add_vgm_command(WaitSamples(45));
        builder.add_vgm_command(start);
        builder.add_vgm_command(WaitSamples(181));
        let mut document = builder.finalize();
        document.header.okim6258_flags.output_12bit = true;

        let decoded = soundlog::mdx::pcm::decode_adpcm(&data);
        let mut samples = vec![-2];
        samples.extend_from_slice(&decoded);
        samples.extend([0; 4]);
        samples.extend_from_slice(&decoded);
        let encoded = soundlog::mdx::pcm::encode_adpcm(&samples);
        let nibble = |index: usize| (encoded[index / 2] >> ((index % 2) * 4)) & 15;
        let expected: Vec<_> = (0..18)
            .map(|index| nibble(1 + index * 2) | nibble(2 + index * 2) << 4)
            .collect();

        for output_rate in [44_100, 48_000] {
            let transport = Rc::new(RefCell::new(FakeTransport::default()));
            let mut factories = ChipFactoryRegistry::new();
            register_okim6258_factory(&mut factories, Rc::clone(&transport));
            let mut player = VgmSequencer::new_with_factories(
                document.clone(),
                output_rate,
                64,
                Default::default(),
                factories,
            )
            .unwrap();
            while player.render().unwrap().is_some() {}
            let actual: Vec<_> = transport
                .borrow()
                .adpcm_events
                .iter()
                .take(18)
                .map(|event| event.value)
                .collect();
            assert_eq!(actual, expected, "stop ID {stop_id} at {output_rate} Hz");
        }
    }
}

#[test]
fn okim6258_register_stop_interrupts_dac_until_stream_restarts() {
    use soundlog::vgm::{
        command::{
            DacStreamChipType, SetStreamData, SetStreamFrequency, SetupStreamControl,
            StartStreamFastCall, StartStreamFastCallFlags,
        },
        detail::{StreamChipType, UncompressedStream},
        header::ChipId,
    };

    let data = [0x77; 8];
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
    builder.attach_data_block(UncompressedStream {
        chip_type: StreamChipType::Okim6258Adpcm,
        data: data.to_vec(),
    });
    builder.add_vgm_command(SetupStreamControl {
        stream_id: 0,
        chip_type: DacStreamChipType::new(ChipId::Okim6258, Instance::Primary),
        write_port: 0,
        write_command: 1,
    });
    builder.add_vgm_command(SetStreamData {
        stream_id: 0,
        data_bank_id: 4,
        step_size: 1,
        step_base: 0,
    });
    builder.add_vgm_command(SetStreamFrequency {
        stream_id: 0,
        frequency: 1_953,
    });
    let start = StartStreamFastCall {
        stream_id: 0,
        block_id: 0,
        flags: StartStreamFastCallFlags {
            reverse: false,
            looped: true,
        },
    };
    builder.add_vgm_command(start.clone());
    builder.add_vgm_command(WaitSamples(181));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 1,
        },
    );
    builder.add_vgm_command(WaitSamples(45));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    builder.add_vgm_command(WaitSamples(181));
    builder.add_vgm_command(start);
    builder.add_vgm_command(WaitSamples(181));
    let document = builder.finalize();

    let decoded = soundlog::mdx::pcm::decode_adpcm(&data);
    let mut samples = vec![-2];
    samples.extend_from_slice(&decoded);
    samples.extend([0; 4]);
    samples.extend([-2; 16]);
    samples.extend_from_slice(&decoded);
    let encoded = soundlog::mdx::pcm::encode_adpcm(&samples);
    let nibble = |index: usize| (encoded[index / 2] >> ((index % 2) * 4)) & 15;
    let expected: Vec<_> = (0..26)
        .map(|index| nibble(1 + index * 2) | nibble(2 + index * 2) << 4)
        .collect();

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_okim6258_factory(&mut factories, Rc::clone(&transport));
    let mut player = VgmSequencer::new_with_factories(
        document.clone(),
        44_100,
        64,
        Default::default(),
        factories,
    )
    .unwrap();
    while player.render().unwrap().is_some() {}
    let actual: Vec<_> = transport
        .borrow()
        .adpcm_events
        .iter()
        .take(26)
        .map(|event| event.value)
        .collect();
    assert_eq!(actual, expected);

    let transport = Rc::new(RefCell::new(FakeTransport::default()));
    let mut factories = ChipFactoryRegistry::new();
    register_okim6258_factory(&mut factories, Rc::clone(&transport));
    let mut player =
        VgmSequencer::new_with_factories(document, 44_100, 64, Default::default(), factories)
            .unwrap();
    player.filter_write(|_, mut spec: Okim6258Spec, _| {
        if spec.register == 0 && spec.value == 1 {
            spec.value = 2;
        }
        spec
    });
    while player.render().unwrap().is_some() {}
    let decoded = soundlog::mdx::pcm::decode_adpcm(&[0x77; 26]);
    let mut samples = vec![-2];
    samples.extend(decoded);
    let encoded = soundlog::mdx::pcm::encode_adpcm(&samples);
    let nibble = |index: usize| (encoded[index / 2] >> ((index % 2) * 4)) & 15;
    let expected: Vec<_> = (0..26)
        .map(|index| nibble(1 + index * 2) | nibble(2 + index * 2) << 4)
        .collect();
    let actual: Vec<_> = transport
        .borrow()
        .adpcm_events
        .iter()
        .take(26)
        .map(|event| event.value)
        .collect();
    assert_eq!(
        actual, expected,
        "a filtered STOP must not interrupt the stream"
    );
}

#[test]
fn okim6258_rejects_non_audio_registers() {
    for register in [3, 0x0f, 0x18] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Okim6258, Instance::Primary, 4_000_000);
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value: 0 });
        builder.add_vgm_command(WaitSamples(1));

        let transport = Rc::new(RefCell::new(FakeTransport::default()));
        let mut factories = ChipFactoryRegistry::new();
        register_okim6258_factory(&mut factories, transport);
        let mut player = VgmSequencer::new_with_factories(
            builder.finalize(),
            44_100,
            64,
            Default::default(),
            factories,
        )
        .unwrap();

        assert!(matches!(
            player.render(),
            Err(VgmSequencerError::Chip(ChipError::InvalidRegister {
                chip: Chip::Okim6258,
                register: actual,
            })) if actual == register
        ));
    }
}
