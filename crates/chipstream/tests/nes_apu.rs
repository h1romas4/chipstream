#![cfg(feature = "nes_apu")]

use chipstream::chip::{ChipError, NesApu, SoundChip};
use chipstream::sequencer::{
    GeneratorConfig, PlaybackOptions, VgmSequencer, VgmSequencerError, VgmSequencerOptions,
};
use soundlog::chip::event::StateEvent;
use soundlog::chip::state::NesApuState;
use soundlog::chip::{Chip, NesApuSpec};
use soundlog::vgm::VgmBuilder;
use soundlog::vgm::command::{DataBlock, Instance, VgmCommand, WaitSamples};
use std::cell::RefCell;
use std::rc::Rc;

fn write(chip: &mut NesApu, register: u8, value: u8) {
    chip.write(NesApuSpec { register, value }).unwrap();
}

fn setup(mode: usize) -> NesApu {
    let mut chip = NesApu::new(if mode == 4 { 1_662_607 } else { 1_789_773 }).unwrap();
    let memory: Vec<u8> = (0..64).map(|i| (i * 37 + 19) as u8).collect();
    chip.write_ram(0xc000, &memory).unwrap();
    let writes: &[(u8, u8)] = match mode {
        0 | 4 => &[(0x15, 1), (0, 0xbf), (2, 0x40), (3, 8)],
        1 => &[(0x15, 4), (8, 0xff), (0x0a, 0x48), (0x0b, 8)],
        2 => &[(0x15, 8), (0x0c, 0x3f), (0x0e, 4), (0x0f, 8)],
        _ => &[(0x10, 0x4f), (0x11, 0x40), (0x12, 0), (0x13, 3), (0x15, 16)],
    };
    for &(register, value) in writes {
        write(&mut chip, register, value);
    }
    chip
}

#[test]
fn channels_match_jsnes_native_reference() {
    let expected = [
        [3964, 3955, -106, 3150, 1994, 1972, 1960],
        [0, 0, 0, 0, 961, -826, -2825],
        [4559, 4640, 4483, 3644, 1877, -251, -2254],
        [9347, 9502, 7961, 5002, -402, 1945, -579],
        [3964, 3955, -115, -492, 1969, 1958, -2031],
    ];
    let indexes = [0, 1, 16, 128, 1000, 5000, 10000];
    for (mode, expected) in expected.iter().enumerate() {
        let mut chip = setup(mode);
        let mut samples = vec![0; 10001];
        chip.generate(&mut samples).unwrap();
        for (&index, &target) in indexes.iter().zip(expected) {
            assert!(
                (samples[index] - target).abs() <= 1,
                "mode {mode}, sample {index}: {} != {target}",
                samples[index]
            );
        }
    }
}

#[test]
fn channel_masks_silence_apu_inputs_without_stopping_them() {
    for channel in 0..5 {
        let mut chip = match channel {
            0 => setup(0),
            1 => {
                let mut chip = NesApu::new(1_789_773).unwrap();
                for (register, value) in [(0x15, 2), (4, 0xbf), (6, 0x40), (7, 8)] {
                    write(&mut chip, register, value);
                }
                chip
            }
            2 => setup(1),
            3 => setup(2),
            _ => setup(3),
        };
        let mut reference = chip.clone();
        chip.set_channel_mute_mask(1 << channel);
        let mut muted = [0; 4096];
        let mut audible = [0; 4096];
        chip.generate(&mut muted).unwrap();
        reference.generate(&mut audible).unwrap();
        assert!(muted.iter().all(|&sample| sample == 0), "channel {channel}");
        assert!(
            audible.iter().any(|&sample| sample != 0),
            "channel {channel}"
        );

        let snapshot = chip.save_state().unwrap();
        chip.set_channel_mute_mask(0xc0);
        let mut resumed = [0; 44_100];
        let mut expected = [0; 44_100];
        chip.generate(&mut resumed).unwrap();
        reference.generate(&mut expected).unwrap();
        assert!(
            resumed.iter().any(|&sample| sample != 0),
            "channel {channel}"
        );
        assert!(
            resumed[40_000..]
                .iter()
                .zip(&expected[40_000..])
                .all(|(a, b)| (a - b).abs() <= 4),
            "channel {channel}"
        );
        chip.restore_state(snapshot.as_ref()).unwrap();
        chip.generate(&mut muted).unwrap();
        assert!(muted.iter().all(|&sample| sample == 0), "channel {channel}");
        chip.reset();
        chip.set_channel_mute_mask(0xc0);
        assert!(chip.write_ram(0xc000, &[0x55]).is_ok());
    }
}

#[test]
fn muting_a_sounding_channel_leaves_only_a_decaying_filter_tail() {
    let mut chip = setup(0);
    let mut before = [0; 4096];
    chip.generate(&mut before).unwrap();
    let peak = before.iter().map(|sample| sample.abs()).max().unwrap();
    chip.set_channel_mute_mask(1);
    let mut after = [0; 8_820];
    chip.generate(&mut after).unwrap();
    let tail = after[4_410..]
        .iter()
        .map(|sample| sample.abs())
        .max()
        .unwrap();
    assert!(peak > 1000);
    assert!(tail < peak / 100, "peak={peak}, tail={tail}");
}

#[test]
fn envelope_sweep_and_frame_counter_match_reference() {
    let mut chip = NesApu::new(1_789_773).unwrap();
    for (register, value) in [
        (0x15, 3),
        (0, 0x82),
        (1, 0x91),
        (2, 0x70),
        (3, 0x18),
        (4, 0x5c),
        (6, 0x38),
        (7, 0x18),
    ] {
        write(&mut chip, register, value);
    }
    let mut samples = [0; 10001];
    chip.generate(&mut samples[..1000]).unwrap();
    write(&mut chip, 0x17, 0x80);
    chip.generate(&mut samples[1000..]).unwrap();
    for (index, expected) in [
        (0, 3226),
        (1, 3218),
        (16, -31),
        (128, -147),
        (1000, -1303),
        (5000, 0),
        (10000, 0),
    ] {
        assert!(
            (samples[index] - expected).abs() <= 1,
            "sample {index}: {}",
            samples[index]
        );
    }
}

#[test]
fn snapshot_restores_dmc_ram_and_decoder() {
    let mut chip = setup(3);
    let mut prefix = [0; 50];
    chip.generate(&mut prefix).unwrap();
    let state = chip.save_state().unwrap();
    let mut expected = [0; 2000];
    chip.generate(&mut expected).unwrap();
    chip.write_ram(0xc000, &[0; 64]).unwrap();
    chip.restore_state(state.as_ref()).unwrap();
    let mut actual = [0; 2000];
    chip.generate(&mut actual).unwrap();
    assert_eq!(actual, expected);
    assert!(matches!(
        chip.write_ram(65535, &[1, 2]),
        Err(ChipError::RamOutOfRange { .. })
    ));
}

#[test]
fn vgm_rejects_out_of_range_dmc_ram() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
    builder.add_vgm_command(DataBlock {
        marker: 0x66,
        chip_instance: 0,
        data_type: 0xc2,
        size: 4,
        data: vec![0xff, 0xff, 1, 2],
    });
    builder.add_vgm_command(WaitSamples(20));
    let mut player = VgmSequencer::new(builder.finalize(), 44_100, 64, Default::default()).unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::Chip(ChipError::RamOutOfRange {
            chip: Chip::NesApu,
            start: 65535,
            length: 2,
        }))
    ));
}

#[test]
fn vgm_dmc_ram_upload_produces_audio() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
    let mut data = vec![0, 0xc0];
    data.extend((0..64).map(|i| (i * 37 + 19) as u8));
    builder.add_vgm_command(DataBlock {
        marker: 0x66,
        chip_instance: 0,
        data_type: 0xc2,
        size: data.len() as u32,
        data,
    });
    for (register, value) in [(0x10, 0x4f), (0x11, 0x40), (0x12, 0), (0x13, 3), (0x15, 16)] {
        builder.add_chip_write(Instance::Primary, NesApuSpec { register, value });
    }
    builder.add_vgm_command(WaitSamples(1500));
    let document = builder.finalize();
    let bytes: Vec<u8> = document.clone().try_into().unwrap();
    let mut document_player = VgmSequencer::new(document, 44_100, 128, Default::default()).unwrap();
    let mut stream_player = VgmSequencer::from_vgm(bytes, 44_100, 128, Default::default()).unwrap();
    let first = document_player.render().unwrap().unwrap();
    assert!(first.frames().iter().any(|frame| frame[0].abs() > 0.01));
    assert_eq!(first, stream_player.render().unwrap().unwrap());
    let checkpoint = document_player.checkpoint().unwrap();
    let second = document_player.render().unwrap().unwrap();
    document_player.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(second, document_player.render().unwrap().unwrap());
}

#[test]
fn dual_vgm_uses_independent_ram_and_callbacks() {
    fn document(secondary_byte: u8) -> soundlog::vgm::VgmDocument {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
        builder.register_chip(Chip::NesApu, Instance::Secondary, 1_789_773);
        for (instance, byte) in [
            (Instance::Primary, 0),
            (Instance::Secondary, secondary_byte),
        ] {
            let mut data = vec![0, 0xc0];
            data.extend([byte; 17]);
            builder.add_vgm_command(DataBlock {
                marker: 0x66,
                chip_instance: instance as u8,
                data_type: 0xc2,
                size: data.len() as u32,
                data,
            });
            for (register, value) in [(0x10, 0x4f), (0x11, 0x40), (0x12, 0), (0x13, 1), (0x15, 16)]
            {
                builder.add_chip_write(instance, NesApuSpec { register, value });
            }
        }
        builder.add_vgm_command(WaitSamples(1000));
        builder.finalize()
    }

    fn render(doc: soundlog::vgm::VgmDocument, serialized: bool) -> (Vec<[f32; 2]>, Vec<Instance>) {
        let mut player = if serialized {
            VgmSequencer::from_vgm(
                Vec::<u8>::try_from(doc).unwrap(),
                44_100,
                128,
                Default::default(),
            )
            .unwrap()
        } else {
            VgmSequencer::new(doc, 44_100, 57, Default::default()).unwrap()
        };
        player
            .set_chip_gain(Chip::NesApu, Instance::Primary, 0.0)
            .unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let output = Rc::clone(&events);
        player.on_write(move |instance, spec: NesApuSpec, _, _| {
            if spec.register == 0x15 {
                output.borrow_mut().push(instance);
            }
        });
        let mut frames = Vec::new();
        while let Some(block) = player.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }
        let observed = events.borrow().clone();
        (frames, observed)
    }

    let doc = document(0xff);
    let (expected, events) = render(doc.clone(), false);
    assert_eq!(
        events,
        vec![
            Instance::Primary,
            Instance::Primary,
            Instance::Secondary,
            Instance::Secondary
        ]
    );
    assert_eq!(render(doc, true), (expected.clone(), events));
    assert_ne!(expected, render(document(0), false).0);
}

#[test]
fn vgm_initializes_each_nes_instance_and_restores_compatibility_state() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::NesApu, instance, 1_789_773);
    }
    for instance in [Instance::Primary, Instance::Secondary] {
        for (register, value) in [(0, 0xbf), (2, 0x40), (3, 8)] {
            builder.add_chip_write(instance, NesApuSpec { register, value });
        }
    }
    builder.add_vgm_command(WaitSamples(512));
    let document = builder.finalize();

    for serialized in [false, true] {
        let mut player = if serialized {
            VgmSequencer::from_vgm(
                Vec::<u8>::try_from(document.clone()).unwrap(),
                44_100,
                128,
                Default::default(),
            )
            .unwrap()
        } else {
            VgmSequencer::new(document.clone(), 44_100, 128, Default::default()).unwrap()
        };
        assert_eq!(player.track_state_with_voice_clocks::<NesApuState>(), 2);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let output = Rc::clone(&seen);
        player.on_write(move |instance, spec: NesApuSpec, _, events| {
            output.borrow_mut().push((instance, spec, events));
        });

        let initial = player.checkpoint().unwrap();
        let first = player.render().unwrap().unwrap();
        assert!(
            first
                .frames()
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.01)
        );
        {
            let events = seen.borrow();
            for instance in [Instance::Primary, Instance::Secondary] {
                let writes: Vec<_> = events.iter().filter(|event| event.0 == instance).collect();
                assert_eq!(writes.len(), 4);
                assert_eq!((writes[0].1.register, writes[0].1.value), (0x15, 0x0f));
                assert!(writes.iter().any(|event| {
                    event.2.as_ref().is_some_and(|events| {
                        events
                            .iter()
                            .any(|event| matches!(event, StateEvent::KeyOn { channel: 0, .. }))
                    })
                }));
            }
        }
        let after_first = player.checkpoint().unwrap();
        let second = player.render().unwrap().unwrap();
        player.restore_checkpoint(&after_first).unwrap();
        assert_eq!(player.render().unwrap().unwrap(), second);
        seen.borrow_mut().clear();
        player.restore_checkpoint(&initial).unwrap();
        assert_eq!(player.render().unwrap().unwrap(), first);
        assert_eq!(
            seen.borrow()
                .iter()
                .filter(|event| event.1.register == 0x15 && event.1.value == 0x0f)
                .count(),
            2
        );
    }
}

#[test]
fn vgm_nes_explicit_status_writes_remain_authoritative() {
    for first_status in [true, false] {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
        if !first_status {
            builder.add_chip_write(
                Instance::Primary,
                NesApuSpec {
                    register: 0,
                    value: 0xbf,
                },
            );
        }
        for (register, value) in [(0x15, 0), (0, 0xbf), (2, 0x40), (3, 8)] {
            builder.add_chip_write(Instance::Primary, NesApuSpec { register, value });
        }
        builder.add_vgm_command(WaitSamples(512));
        for (register, value) in [(0x15, 1), (3, 8)] {
            builder.add_chip_write(Instance::Primary, NesApuSpec { register, value });
        }
        builder.add_vgm_command(WaitSamples(512));
        let mut player =
            VgmSequencer::new(builder.finalize(), 44_100, 128, Default::default()).unwrap();
        player.track_state_with_voice_clocks::<NesApuState>();
        let writes = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&writes);
        player.on_write(move |_, spec: NesApuSpec, _, events| {
            observed.borrow_mut().push((spec, events));
        });
        for _ in 0..3 {
            assert!(
                player
                    .render()
                    .unwrap()
                    .unwrap()
                    .frames()
                    .iter()
                    .flatten()
                    .all(|sample| *sample == 0.0)
            );
        }
        assert!(writes.borrow().iter().all(|(_, events)| {
            !events.as_ref().is_some_and(|events| {
                events
                    .iter()
                    .any(|event| matches!(event, StateEvent::KeyOn { .. }))
            })
        }));
        let mut audible = false;
        while let Some(block) = player.render().unwrap() {
            audible |= block
                .frames()
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.01);
        }
        assert!(audible);
        let statuses: Vec<_> = writes
            .borrow()
            .iter()
            .filter_map(|(spec, _)| (spec.register == 0x15).then_some(spec.value))
            .collect();
        assert_eq!(
            statuses,
            if first_status {
                vec![0, 1]
            } else {
                vec![0x0f, 0, 1]
            }
        );
        assert!(writes.borrow().iter().any(|(_, events)| {
            events.as_ref().is_some_and(|events| {
                events
                    .iter()
                    .any(|event| matches!(event, StateEvent::KeyOn { channel: 0, .. }))
            })
        }));
    }
}

#[test]
fn vgm_nes_initialization_is_not_repeated_on_loop() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
    builder.set_loop_index(0);
    for (register, value) in [(0, 0xbf), (0x15, 0)] {
        builder.add_chip_write(Instance::Primary, NesApuSpec { register, value });
    }
    builder.add_vgm_command(WaitSamples(64));
    let options = VgmSequencerOptions {
        playback: PlaybackOptions {
            loop_count: Some(2),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut player = VgmSequencer::new(builder.finalize(), 44_100, 32, options).unwrap();
    let statuses = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&statuses);
    player.on_write(move |_, spec: NesApuSpec, _, _| {
        if spec.register == 0x15 {
            observed.borrow_mut().push(spec.value);
        }
    });
    while player.render().unwrap().is_some() {}
    assert_eq!(*statuses.borrow(), [0x0f, 0, 0]);
}

#[test]
fn generated_nes_commands_receive_initialization() {
    #[derive(Debug)]
    struct Commands(std::vec::IntoIter<VgmCommand>);
    impl soundlog::VgmCommandGenerator for Commands {
        fn next_command(&mut self) -> Result<Option<VgmCommand>, soundlog::ParseError> {
            Ok(self.0.next())
        }
    }

    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::NesApu, Instance::Primary, 1_789_773);
    for (register, value) in [(0, 0xbf), (2, 0x40), (3, 8)] {
        builder.add_chip_write(Instance::Primary, NesApuSpec { register, value });
    }
    builder.add_vgm_command(WaitSamples(512));
    let document = builder.finalize();
    let config = GeneratorConfig {
        header: document.header,
        ..Default::default()
    };
    let mut player = VgmSequencer::from_generator(
        Box::new(Commands(document.commands.into_iter())),
        config,
        44_100,
        128,
    )
    .unwrap();
    player.track_state_with_voice_clocks::<NesApuState>();
    let notes = Rc::new(RefCell::new(0));
    let observed = Rc::clone(&notes);
    player.on_state_change::<NesApuSpec, _>(move |_, _, events| {
        *observed.borrow_mut() += events
            .iter()
            .filter(|event| matches!(event, StateEvent::KeyOn { channel: 0, .. }))
            .count();
    });
    let mut audible = false;
    while let Some(block) = player.render().unwrap() {
        audible |= block
            .frames()
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.01);
    }
    assert!(audible);
    assert!(*notes.borrow() > 0);
}

#[test]
fn vgm_tracker_reports_clocked_register_state() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::NesApu, Instance::Primary, 1_662_607);
    for (register, value) in [(2, 0x40), (3, 0), (0x15, 1)] {
        builder.add_chip_write(Instance::Primary, NesApuSpec { register, value });
    }
    builder.add_vgm_command(WaitSamples(100));
    let mut player = VgmSequencer::new(builder.finalize(), 44_100, 64, Default::default()).unwrap();
    player
        .track_state::<NesApuState>(Instance::Primary, 1_662_607.0)
        .unwrap();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let output = seen.clone();
    player.on_write(move |_, _: NesApuSpec, _, events| {
        if let Some(events) = events {
            output.borrow_mut().extend(events);
        }
    });
    while player.render().unwrap().is_some() {}
    let events = seen.borrow();
    let StateEvent::KeyOn { channel: 0, tone } = events[0] else {
        panic!("expected pulse key on")
    };
    assert_eq!(tone.freq_hz, Some(1_662_607.0 / (16.0 * 65.0)));
}
