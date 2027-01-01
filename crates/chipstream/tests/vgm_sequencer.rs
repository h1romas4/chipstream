use chipstream::sequencer::{
    ChipFactoryRegistry, PlaybackOptions, VgmSequencer, VgmSequencerError, VgmSequencerOptions,
};
#[cfg(feature = "okim6258")]
use soundlog::chip::Okim6258Spec;
#[cfg(feature = "sn76496")]
use soundlog::chip::PsgSpec;
use soundlog::chip::{Chip, Ym2608Spec, Ym2610Spec, Ym2612Spec, Ymf278bSpec};
use soundlog::vgm::command::{Instance, WaitSamples};
use soundlog::vgm::{VgmBuilder, VgmDocument};

fn render_all(player: &mut VgmSequencer) -> Vec<[f32; 2]> {
    let mut out = Vec::new();
    while let Some(block) = player.render().unwrap() {
        out.extend_from_slice(block.frames());
    }
    out
}

#[test]
fn from_vgm_accepts_owned_and_borrowed_bytes() {
    let bytes = include_bytes!("../assets/vgm/ym2151_a4.vgm").to_vec();
    let mut borrowed =
        VgmSequencer::from_vgm(bytes.as_slice(), 48_000, 256, Default::default()).unwrap();
    let mut owned = VgmSequencer::from_vgm(bytes, 48_000, 256, Default::default()).unwrap();

    let expected = render_all(&mut owned);
    assert!(!expected.is_empty());
    assert_eq!(render_all(&mut borrowed), expected);
}

#[test]
fn construction_options_apply_to_all_file_and_document_paths() {
    let mut builder = VgmBuilder::new();
    builder.set_loop_index(0);
    builder.add_vgm_command(WaitSamples(400));
    let mut document = builder.finalize();
    document.header.loop_modifier = 0x20;
    let bytes: Vec<u8> = document.clone().try_into().unwrap();

    for (loop_base, loop_modifier, expected_frames) in [
        (None, None, 1_600),
        (None, Some(0x10), 800),
        (Some(1), Some(0x10), 400),
    ] {
        let options = VgmSequencerOptions {
            playback: PlaybackOptions {
                loop_count: Some(2),
                fadeout: None,
                ..Default::default()
            },
            loop_base,
            loop_modifier,
            ..Default::default()
        };
        let mut players = [
            VgmSequencer::from_vgm(bytes.as_slice(), 44_100, 64, options.clone()).unwrap(),
            VgmSequencer::from_vgm_with_factories(
                bytes.as_slice(),
                44_100,
                64,
                options.clone(),
                ChipFactoryRegistry::new(),
            )
            .unwrap(),
            VgmSequencer::new(document.clone(), 44_100, 64, options.clone()).unwrap(),
            VgmSequencer::new_with_factories(
                document.clone(),
                44_100,
                64,
                options,
                ChipFactoryRegistry::new(),
            )
            .unwrap(),
        ];
        for player in &mut players {
            let first = player.render().unwrap().unwrap().frames().len();
            let checkpoint = player.checkpoint().unwrap();
            let output = render_all(player);
            assert_eq!(first + output.len(), expected_frames);
            player.restore_checkpoint(&checkpoint).unwrap();
            assert_eq!(render_all(player), output);
        }
    }
}

#[test]
fn construction_options_reject_fadeout_overflow() {
    let mut builder = VgmBuilder::new();
    builder.add_vgm_command(WaitSamples(1));
    let document = builder.finalize();
    let bytes: Vec<u8> = document.clone().try_into().unwrap();
    let options = VgmSequencerOptions {
        playback: PlaybackOptions {
            fadeout: Some(std::time::Duration::MAX),
            ..Default::default()
        },
        ..Default::default()
    };
    for result in [
        VgmSequencer::from_vgm(bytes.as_slice(), 44_100, 64, options.clone()),
        VgmSequencer::from_vgm_with_factories(
            bytes.as_slice(),
            44_100,
            64,
            options.clone(),
            ChipFactoryRegistry::new(),
        ),
        VgmSequencer::new(document.clone(), 44_100, 64, options.clone()),
        VgmSequencer::new_with_factories(document, 44_100, 64, options, ChipFactoryRegistry::new()),
    ] {
        assert!(matches!(result, Err(VgmSequencerError::DurationOverflow)));
    }
}

#[test]
fn current_sample_tracks_the_soundlog_command_position() {
    let mut builder = VgmBuilder::new();
    builder.add_vgm_command(WaitSamples(4410));
    let mut player =
        VgmSequencer::new(builder.finalize(), 44_100, 256, Default::default()).unwrap();

    assert_eq!(player.current_sample(), 0);
    player.render().unwrap();
    assert!(player.current_sample() > 0);
}

#[test]
fn position_frames_counts_returned_pcm_across_loops() {
    let mut builder = VgmBuilder::new();
    builder.add_vgm_command(WaitSamples(1000));
    builder.set_loop_index(0);
    builder.add_vgm_command(WaitSamples(1000));
    let mut player = VgmSequencer::new(
        builder.finalize(),
        44_100,
        256,
        VgmSequencerOptions {
            playback: PlaybackOptions {
                loop_count: Some(2),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();

    let mut returned_frames = 0;
    while let Some(block) = player.render().unwrap() {
        returned_frames += block.frames().len();
        assert_eq!(player.position_frames(), returned_frames);
    }
    assert_eq!(player.position_frames(), returned_frames);
}

#[test]
fn supplied_vgm_examples_produce_stereo_audio() {
    let fixtures: &[(&str, &[u8])] = &[
        ("ym2151", include_bytes!("../assets/vgm/ym2151_a4.vgm")),
        (
            "ym2203_fm",
            include_bytes!("../assets/vgm/ym2203_fm_a4.vgm"),
        ),
        (
            "ym2203_psg",
            include_bytes!("../assets/vgm/ym2203_psg_a4.vgm"),
        ),
        ("ym2413", include_bytes!("../assets/vgm/ym2413_fm_a4.vgm")),
        (
            "ym2608_fm",
            include_bytes!("../assets/vgm/ym2608_fm_a4.vgm"),
        ),
        (
            "ym2608_psg",
            include_bytes!("../assets/vgm/ym2608_psg_a4.vgm"),
        ),
        (
            "ym2610_fm",
            include_bytes!("../assets/vgm/ym2610b_fm_a4.vgm"),
        ),
        (
            "ym2610_psg",
            include_bytes!("../assets/vgm/ym2610b_psg_a4.vgm"),
        ),
        ("ym2612", include_bytes!("../assets/vgm/ym2612_a4.vgm")),
        ("ym3526", include_bytes!("../assets/vgm/ym3526_fm_a4.vgm")),
        ("y8950", include_bytes!("../assets/vgm/y8950_fm_a4.vgm")),
        ("ym3812", include_bytes!("../assets/vgm/ym3812_fm_a4.vgm")),
        ("ymf262", include_bytes!("../assets/vgm/ymf262_fm_a4.vgm")),
        ("ymf278b", include_bytes!("../assets/vgm/ymf278b_fm_a4.vgm")),
    ];
    for (name, data) in fixtures {
        let mut player = VgmSequencer::from_vgm(*data, 48_000, 512, Default::default())
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let samples = render_all(&mut player);
        let document = VgmDocument::try_from(*data).unwrap();
        let mut document_player =
            VgmSequencer::new(document, 48_000, 257, Default::default()).unwrap();
        assert_eq!(samples, render_all(&mut document_player), "{name}");
        assert!(samples.len() > 8_000, "{name}: {}", samples.len());
        assert!(
            samples.iter().all(|f| f[0].is_finite() && f[1].is_finite()),
            "{name}"
        );
        assert!(
            samples
                .iter()
                .any(|f| f[0].abs() > 0.0001 && f[1].abs() > 0.0001),
            "{name}"
        );
    }
}

#[cfg(feature = "okim6258")]
fn add_oki_data(builder: &mut VgmBuilder, instance: Instance, count: usize) {
    for _ in 0..count {
        builder.add_chip_write(
            instance,
            Okim6258Spec {
                register: 1,
                value: 0x78,
            },
        );
    }
}

#[cfg(feature = "okim6258")]
fn oki_document() -> VgmDocument {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    add_oki_data(&mut builder, Instance::Primary, 1024);
    builder.add_vgm_command(WaitSamples(2_000));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 2,
            value: 1,
        },
    );
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0x0c,
            value: 2,
        },
    );
    builder.add_vgm_command(WaitSamples(3_000));
    builder.finalize()
}

#[test]
#[cfg(feature = "okim6258")]
fn chunks_preserve_oki_pan_rate_and_duration() {
    let doc = oki_document();
    let mut small = VgmSequencer::new(doc.clone(), 48_000, 31, Default::default()).unwrap();
    let mut large = VgmSequencer::new(doc, 48_000, 1024, Default::default()).unwrap();
    let a = render_all(&mut small);
    let b = render_all(&mut large);
    assert_eq!(a.len(), (5000_u32 * 48_000 + 22_050) as usize / 44_100);
    assert_eq!(a, b);
    assert!(
        a[100..2000]
            .iter()
            .any(|f| f[0].abs() > 0.001 && f[1].abs() > 0.001)
    );
    assert!(a[3000..].iter().all(|f| f[0].abs() < 0.00001));
    assert!(a[3000..].iter().any(|f| f[1].abs() > 0.001));

    let mut checkpointed =
        VgmSequencer::new(oki_document(), 48_000, 31, Default::default()).unwrap();
    checkpointed.render().unwrap();
    let checkpoint = checkpointed.checkpoint().unwrap();
    let continuation = render_all(&mut checkpointed);
    checkpointed.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(render_all(&mut checkpointed), continuation);
}

#[test]
#[cfg(feature = "okim6258")]
fn vgm_okim6258_matches_explicit_dc_filtered_decoder() {
    use chipstream::chip::{ClockDivider, Okim6258, Okim6258Stream, OutputBits};
    use chipstream::sequencer::ChipFactoryRegistry;

    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    for (register, value) in [(0, 2), (1, 0x21), (1, 0x43)] {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
    }
    builder.add_vgm_command(WaitSamples(200));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 1,
            value: 0x87,
        },
    );
    builder.add_vgm_command(WaitSamples(300));
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 1,
        },
    );
    builder.add_vgm_command(WaitSamples(100));
    let mut document = builder.finalize();
    document.header.okim6258_flags.clock_divider = 2;
    document.header.okim6258_flags.output_12bit = true;

    for rate in [44_100, 48_000] {
        let mut factories = ChipFactoryRegistry::new();
        factories.register(Chip::Okim6258, |config| {
            let mut chip = Okim6258::new(config.clock())?;
            chip.set_divider(ClockDivider::Div512)?;
            chip.set_output_bits(OutputBits::Bits12);
            Ok(Box::new(
                Okim6258Stream::new(chip)
                    .with_direct_write_queue()
                    .with_dc_blocker(),
            ))
        });
        let mut builtin =
            VgmSequencer::new(document.clone(), rate, 31, Default::default()).unwrap();
        let mut direct = VgmSequencer::new_with_factories(
            document.clone(),
            rate,
            127,
            Default::default(),
            factories,
        )
        .unwrap();
        let actual = render_all(&mut builtin);
        assert!(actual.iter().flatten().any(|sample| sample.abs() > 0.001));
        assert_eq!(actual, render_all(&mut direct));

        let mut latch_factories = ChipFactoryRegistry::new();
        latch_factories.register(Chip::Okim6258, |config| {
            let mut chip = Okim6258::new(config.clock())?;
            chip.set_divider(ClockDivider::Div512)?;
            chip.set_output_bits(OutputBits::Bits12);
            Ok(Box::new(Okim6258Stream::new(chip).with_dc_blocker()))
        });
        let mut latch = VgmSequencer::new_with_factories(
            document.clone(),
            rate,
            127,
            Default::default(),
            latch_factories,
        )
        .unwrap();
        assert_ne!(actual, render_all(&mut latch));
    }
}

#[test]
#[cfg(feature = "okim6258")]
fn okim6258_dac_stream_preserves_bytes_across_chunk_sizes_and_checkpoints() {
    use chipstream::chip::{ClockDivider, Okim6258, OutputBits};
    use chipstream::sequencer::ChipFactoryRegistry;
    use soundlog::vgm::command::{
        DacStreamChipType, SetStreamData, SetStreamFrequency, SetupStreamControl,
        StartStreamFastCall, StartStreamFastCallFlags,
    };
    use soundlog::vgm::detail::{StreamChipType, UncompressedStream};
    use soundlog::vgm::header::ChipId;

    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.attach_data_block(UncompressedStream {
        chip_type: StreamChipType::Okim6258Adpcm,
        data: [0x13, 0x93, 0x31, 0xb1, 0x70, 0x89, 0x28, 0x2a]
            .into_iter()
            .cycle()
            .take(4096)
            .collect(),
    });
    builder.add_vgm_command(SetupStreamControl {
        stream_id: 7,
        chip_type: DacStreamChipType::new(ChipId::Okim6258, Instance::Primary),
        write_port: 0,
        write_command: 1,
    });
    builder.add_vgm_command(SetStreamData {
        stream_id: 7,
        data_bank_id: 4,
        step_size: 1,
        step_base: 0,
    });
    builder.add_vgm_command(SetStreamFrequency {
        stream_id: 7,
        frequency: 7813,
    });
    builder.add_chip_write(
        Instance::Primary,
        Okim6258Spec {
            register: 0,
            value: 2,
        },
    );
    builder.add_vgm_command(StartStreamFastCall {
        stream_id: 7,
        block_id: 0,
        flags: StartStreamFastCallFlags {
            reverse: false,
            looped: false,
        },
    });
    builder.add_vgm_command(WaitSamples(24_000));
    let mut document = builder.finalize();
    document.header.okim6258_flags.clock_divider = 2;
    document.header.okim6258_flags.output_12bit = true;

    for rate in [44_100, 48_000] {
        let mut builtin =
            VgmSequencer::new(document.clone(), rate, 31, Default::default()).unwrap();
        let mut large =
            VgmSequencer::new(document.clone(), rate, 1024, Default::default()).unwrap();
        let expected = render_all(&mut large);
        assert_eq!(render_all(&mut builtin), expected);

        let mut checkpointed =
            VgmSequencer::new(document.clone(), rate, 127, Default::default()).unwrap();
        checkpointed.render().unwrap();
        let checkpoint = checkpointed.checkpoint().unwrap();
        let continuation = render_all(&mut checkpointed);
        checkpointed.restore_checkpoint(&checkpoint).unwrap();
        assert_eq!(render_all(&mut checkpointed), continuation);

        let mut factories = ChipFactoryRegistry::new();
        factories.register(Chip::Okim6258, |config| {
            let mut chip = Okim6258::new(config.clock())?;
            chip.set_divider(ClockDivider::Div512)?;
            chip.set_output_bits(OutputBits::Bits12);
            Ok(Box::new(chip))
        });
        let mut latch = VgmSequencer::new_with_factories(
            document.clone(),
            rate,
            127,
            Default::default(),
            factories,
        )
        .unwrap();
        let latch_audio = render_all(&mut latch);
        let max_difference = expected
            .iter()
            .zip(latch_audio)
            .map(|(a, b)| (a[0] - b[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(max_difference > 0.001, "difference: {max_difference}");
    }
}

#[test]
#[cfg(feature = "sn76496")]
fn sn76489_vgm_produces_audio() {
    let data = include_bytes!("../assets/vgm/sn76489_a4.vgm");
    let mut player =
        VgmSequencer::from_vgm(data.as_slice(), 44_100, 1000, Default::default()).unwrap();
    let audio = render_all(&mut player);
    assert!(!audio.is_empty());
    assert!(
        audio
            .iter()
            .any(|f| f[0].abs() > 0.001 && f[1].abs() > 0.001)
    );
}

#[test]
#[cfg(feature = "sn76496")]
fn t6w28_header_plays_for_document_and_stream() {
    let mut builder = VgmBuilder::new();
    for instance in [Instance::Primary, Instance::Secondary] {
        builder.register_chip(Chip::Sn76489, instance, 3_579_545);
    }
    for value in [0x82, 0x05, 0x90] {
        builder.add_chip_write(Instance::Primary, PsgSpec { value });
    }
    builder.add_vgm_command(WaitSamples(1000));
    let mut doc = builder.finalize();
    assert_eq!(doc.header.misc().t6w28_detected, Some(false));
    assert!(VgmSequencer::new(doc.clone(), 44_100, 128, Default::default()).is_ok());
    doc.header.sn76489_clock |= 0x8000_0000;
    assert_eq!(doc.header.misc().t6w28_detected, Some(true));
    let bytes: Vec<u8> = doc.clone().try_into().unwrap();
    let mut document = VgmSequencer::new(doc, 44_100, 128, Default::default()).unwrap();
    let mut stream = VgmSequencer::from_vgm(bytes, 44_100, 128, Default::default()).unwrap();
    let expected = render_all(&mut document);
    assert!(expected.iter().any(|frame| frame[0].abs() > 0.001));
    assert_eq!(render_all(&mut stream), expected);
}

#[test]
fn ym2610_header_variant_selects_correct_fm_channels() {
    let bytes = include_bytes!("../assets/vgm/ym2610b_fm_a4.vgm");
    let mut doc = VgmDocument::try_from(bytes.as_slice()).unwrap();
    for is_b in [false, true] {
        if is_b {
            doc.header.ym2610b_clock |= 0x8000_0000;
        } else {
            doc.header.ym2610b_clock &= !0x8000_0000;
        }
        assert_eq!(doc.header.misc().ym2610b_detected, Some(is_b));
        let mut document_player =
            VgmSequencer::new(doc.clone(), 44_100, 256, Default::default()).unwrap();
        let bytes: Vec<u8> = doc.clone().try_into().unwrap();
        let mut stream_player =
            VgmSequencer::from_vgm(bytes, 44_100, 512, Default::default()).unwrap();
        let samples = render_all(&mut document_player);
        assert_eq!(samples, render_all(&mut stream_player));
        let audible = samples.iter().flatten().any(|sample| sample.abs() > 0.001);
        assert_eq!(audible, is_b);
    }
}

#[test]
#[cfg(feature = "okim6258")]
fn gain_applies_to_the_correct_chip_and_buffered_audio() {
    let doc = oki_document();
    let mut player = VgmSequencer::new(doc, 48_000, 100, Default::default()).unwrap();
    player.render().unwrap();
    player
        .set_chip_gain(Chip::Okim6258, Instance::Primary, 0.0)
        .unwrap();
    assert!(
        player
            .render()
            .unwrap()
            .unwrap()
            .frames()
            .iter()
            .all(|f| *f == [0.0; 2])
    );
    assert!(matches!(
        player.set_chip_gain(Chip::Okim6258, Instance::Primary, f32::NAN),
        Err(VgmSequencerError::InvalidGain)
    ));
    assert!(matches!(
        player.set_chip_gain(Chip::Ym2151, Instance::Primary, 1.0),
        Err(VgmSequencerError::ChipNotFound { .. })
    ));
}

#[test]
#[cfg(feature = "okim6258")]
fn dual_chip_and_independent_gains_survive_serialization() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.register_chip(Chip::Okim6258, Instance::Secondary, 8_000_000);
    for (instance, pan) in [(Instance::Primary, 2), (Instance::Secondary, 1)] {
        builder.add_chip_write(
            instance,
            Okim6258Spec {
                register: 0,
                value: 2,
            },
        );
        add_oki_data(&mut builder, instance, 512);
        builder.add_chip_write(
            instance,
            Okim6258Spec {
                register: 2,
                value: pan,
            },
        );
    }
    builder.add_vgm_command(WaitSamples(4000));
    let bytes: Vec<u8> = builder.finalize().try_into().unwrap();
    let mut player =
        VgmSequencer::from_vgm(bytes.as_slice(), 48_000, 256, Default::default()).unwrap();
    player
        .set_chip_gain(Chip::Okim6258, Instance::Primary, 0.0)
        .unwrap();
    let samples = render_all(&mut player);
    assert!(samples.iter().all(|f| f[0] == 0.0));
    assert!(samples.iter().any(|f| f[1].abs() > 0.001));
}

#[test]
fn loop_count_and_short_final_chunk() {
    let mut builder = VgmBuilder::new();
    builder.add_vgm_command(WaitSamples(100));
    builder.set_loop_index(1);
    builder.add_vgm_command(WaitSamples(300));
    let doc = builder.finalize();
    let mut player = VgmSequencer::new(
        doc,
        44_100,
        256,
        VgmSequencerOptions {
            playback: PlaybackOptions {
                loop_count: Some(2),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(player.render().unwrap().unwrap().frames().len(), 256);
    assert_eq!(player.render().unwrap().unwrap().frames().len(), 256);
    assert_eq!(player.render().unwrap().unwrap().frames().len(), 188);
    assert!(player.render().unwrap().is_none());
}

#[test]
fn ym2610_adpcm_reads_vgm_rom_block() {
    use soundlog::vgm::command::DataBlock;
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2610b, Instance::Primary, 8_000_000);
    let mut data = Vec::new();
    data.extend_from_slice(&256_u32.to_le_bytes());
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
    let bytes: Vec<u8> = builder.finalize().try_into().unwrap();
    let mut player =
        VgmSequencer::from_vgm(bytes.as_slice(), 44_100, 128, Default::default()).unwrap();
    let audio = render_all(&mut player);
    let document = VgmDocument::try_from(bytes.as_slice()).unwrap();
    let mut document_player = VgmSequencer::new(document, 44_100, 257, Default::default()).unwrap();
    assert_eq!(audio, render_all(&mut document_player));
    assert!(
        audio
            .iter()
            .any(|frame| frame[0].abs() > 0.001 && frame[1].abs() > 0.001)
    );
}

#[test]
fn invalid_input_and_missing_end_are_reported() {
    assert!(
        VgmSequencer::from_vgm(b"not vgm".as_slice(), 48_000, 100, Default::default()).is_err()
    );
    let doc = VgmDocument::default();
    assert!(matches!(
        VgmSequencer::new(doc.clone(), 0, 100, Default::default()),
        Err(VgmSequencerError::InvalidSampleRate)
    ));
    assert!(matches!(
        VgmSequencer::new(doc, 48_000, 0, Default::default()),
        Err(VgmSequencerError::InvalidChunkSize)
    ));
    let mut doc = VgmDocument::default();
    doc.commands.push(WaitSamples(1).into());
    let mut player = VgmSequencer::new(doc, 44_100, 100, Default::default()).unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::UnexpectedEnd)
    ));
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::StreamFailed)
    ));
}

#[test]
fn ym2612_pcm_dac_stream_is_expanded() {
    use soundlog::vgm::command::{DataBlock, Ym2612Port0Address2AWriteAndWaitN};
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2612, Instance::Primary, 7_670_454);
    builder.add_vgm_command(DataBlock {
        marker: 0x66,
        chip_instance: 0,
        data_type: 0,
        size: 600,
        data: vec![0xff; 600],
    });
    builder.add_chip_write(
        Instance::Primary,
        Ym2612Spec {
            port: 0,
            register: 0x2b,
            value: 0x80,
        },
    );
    for _ in 0..600 {
        builder.add_vgm_command(Ym2612Port0Address2AWriteAndWaitN(15));
    }
    let bytes: Vec<u8> = builder.finalize().try_into().unwrap();
    let mut player =
        VgmSequencer::from_vgm(bytes.as_slice(), 48_000, 256, Default::default()).unwrap();
    let audio = render_all(&mut player);
    let document = VgmDocument::try_from(bytes.as_slice()).unwrap();
    let mut document_player = VgmSequencer::new(document, 48_000, 257, Default::default()).unwrap();
    assert_eq!(audio, render_all(&mut document_player));
    assert_eq!(audio.len(), (9000_u32 * 48_000 + 22_050) as usize / 44_100);
    assert!(audio.iter().any(|frame| frame[0].abs() > 0.01));
}

#[test]
fn ym2203_ssg_stereo_mask_is_applied_before_resampling() {
    use soundlog::vgm::command::{Ay8910StereoMask, VgmCommand};
    let bytes = include_bytes!("../assets/vgm/ym2203_psg_a4.vgm");
    let mut doc = VgmDocument::try_from(&bytes[..]).unwrap();
    // YM2203 SSG: enable all three channels on the right only.
    doc.commands.insert(
        0,
        VgmCommand::AY8910StereoMask(Ay8910StereoMask::from_mask(0b0110_1010)),
    );
    let mut player = VgmSequencer::new(doc, 48_000, 512, Default::default()).unwrap();
    let audio = render_all(&mut player);
    assert!(audio.iter().all(|frame| frame[0].abs() < 0.00001));
    assert!(audio.iter().any(|frame| frame[1].abs() > 0.001));
}

#[test]
#[cfg(feature = "okim6258")]
fn oki_clock_byte_changes_keep_time() {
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
    let mut player =
        VgmSequencer::new(builder.finalize(), 48_000, 257, Default::default()).unwrap();
    assert_eq!(
        render_all(&mut player).len(),
        (3000_u32 * 48_000 + 22_050) as usize / 44_100
    );
}

#[test]
#[cfg(feature = "okim6258")]
fn extra_header_clock_does_not_override_primary() {
    use soundlog::vgm::VgmExtraHeader;
    use soundlog::vgm::header::{ChipClock, ChipId};
    let mut overridden = oki_document();
    overridden.extra_header = Some(VgmExtraHeader {
        chip_clocks: vec![ChipClock::new(ChipId::Okim6258, 4_000_000)],
        ..Default::default()
    });
    let direct = oki_document();
    let mut a = VgmSequencer::new(overridden, 48_000, 256, Default::default()).unwrap();
    let mut b = VgmSequencer::new(direct, 48_000, 256, Default::default()).unwrap();
    assert_eq!(render_all(&mut a), render_all(&mut b));
}

#[test]
#[cfg(feature = "okim6258")]
fn streamed_dual_oki_matches_document_with_loop_and_extra_header() {
    use soundlog::vgm::VgmExtraHeader;
    use soundlog::vgm::header::{ChipClock, ChipId, ChipVolume};

    let mut builder = VgmBuilder::new();
    for (instance, pan) in [(Instance::Primary, 2), (Instance::Secondary, 1)] {
        builder.register_chip(Chip::Okim6258, instance, 8_000_000);
        for (register, value) in [(0, 2), (1, 0x71), (2, pan)] {
            builder.add_chip_write(instance, Okim6258Spec { register, value });
        }
    }
    builder.set_extra_header(VgmExtraHeader {
        chip_clocks: vec![ChipClock::new(ChipId::Okim6258, 6_000_000)],
        chip_volumes: vec![
            ChipVolume::new(ChipId::Okim6258, Instance::Primary, 0x70),
            ChipVolume::new(ChipId::Okim6258, Instance::Secondary, 0x1c0),
        ],
        ..Default::default()
    });
    builder.add_vgm_command(WaitSamples(1000));
    builder.set_loop_index(7);
    for (instance, register, value) in [
        (Instance::Primary, 0x0a, 0x60),
        (Instance::Secondary, 0x0a, 0x70),
        (Instance::Secondary, 0x0c, 1),
    ] {
        builder.add_chip_write(instance, Okim6258Spec { register, value });
    }
    builder.add_vgm_command(WaitSamples(2000));
    let mut document = builder.finalize();
    document.header.volume_modifier = 0xe0;
    let bytes: Vec<u8> = document.try_into().unwrap();
    let document = VgmDocument::try_from(bytes.as_slice()).unwrap();
    let extra = document.extra_header.as_ref().unwrap();
    assert_eq!(
        extra.chip_clocks,
        vec![ChipClock::new(ChipId::Okim6258, 6_000_000)]
    );
    assert_eq!(extra.chip_volumes.len(), 2);
    let options = VgmSequencerOptions {
        playback: PlaybackOptions {
            loop_count: Some(2),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut streamed = VgmSequencer::from_vgm(bytes, 48_000, 73, options.clone()).unwrap();
    let mut parsed = VgmSequencer::new(document, 48_000, 257, options).unwrap();
    let actual = render_all(&mut streamed);
    assert!(actual.iter().flatten().any(|sample| sample.abs() > 0.001));
    let expected = render_all(&mut parsed);
    assert_eq!(actual.len(), (5000_u32 * 48_000 + 22_050) as usize / 44_100);
    assert_eq!(actual.len(), expected.len(), "loop duration");
    assert!(
        actual.iter().zip(&expected).all(|(a, b)| a == b),
        "first differing frame: {:?}",
        actual.iter().zip(&expected).position(|(a, b)| a != b)
    );
}

#[test]
fn malformed_commands_are_reported_when_scanned_or_rendered() {
    use soundlog::vgm::VgmHeader;

    let mut bytes: Vec<u8> = VgmBuilder::new().finalize().try_into().unwrap();
    let header = VgmHeader::from_bytes(&bytes).unwrap();
    let start = VgmHeader::command_start(header.version, header.data_offset);
    bytes.truncate(start);
    bytes.push(0x61);
    let mut player = VgmSequencer::from_vgm(bytes, 44_100, 100, Default::default()).unwrap();
    assert!(player.render().is_err());
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::StreamFailed)
    ));

    #[cfg(feature = "okim6258")]
    {
        let mut bytes: Vec<u8> = oki_document().try_into().unwrap();
        let header = VgmHeader::from_bytes(&bytes).unwrap();
        let start = VgmHeader::command_start(header.version, header.data_offset);
        bytes.truncate(start);
        bytes.extend_from_slice(&[0x67, 0x66, 0, 5, 0, 0, 0, 1]);
        assert!(VgmSequencer::from_vgm(bytes, 44_100, 100, Default::default()).is_err());
    }
}

#[test]
fn supplied_ym2608_rhythm_rom_reaches_the_chip() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2608, Instance::Primary, 8_000_000);
    for (register, value) in [(0x11, 0x3f), (0x18, 0xdf), (0x10, 0x01)] {
        builder.add_chip_write(
            Instance::Primary,
            Ym2608Spec {
                port: 0,
                register,
                value,
            },
        );
    }
    builder.add_vgm_command(WaitSamples(4410));
    let mut player = VgmSequencer::new(
        builder.finalize(),
        44_100,
        256,
        VgmSequencerOptions {
            external_roms: vec![chipstream::sequencer::ExternalRom {
                kind: chipstream::sequencer::ExternalRomKind::Ym2608Rhythm,
                instance: Instance::Primary,
                data: std::sync::Arc::from([0x77; 8192]),
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let audio = render_all(&mut player);
    assert!(
        audio
            .iter()
            .any(|frame| frame[0].abs() > 0.001 && frame[1].abs() > 0.001)
    );
}

#[test]
fn supplied_ymf278b_rom_reaches_the_chip() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ymf278b, Instance::Primary, 33_868_800);
    for (port, register, value) in [
        (1, 0x05, 0x03),
        (2, 0xf9, 0x00),
        (2, 0x08, 0x00),
        (2, 0x20, 0x00),
        (2, 0x38, 0x00),
        (2, 0x50, 0x01),
        (2, 0x68, 0x80),
    ] {
        builder.add_chip_write(
            Instance::Primary,
            Ymf278bSpec {
                port,
                register,
                value,
            },
        );
        builder.add_vgm_command(WaitSamples(4));
    }
    builder.add_vgm_command(WaitSamples(4410));
    let document = builder.finalize();
    let mut rom = vec![0; 512];
    rom[..12].copy_from_slice(&[0, 1, 0, 0, 0, 0xff, 0x80, 0, 0xf0, 0, 0xf0, 0]);
    for (i, sample) in rom[256..384].iter_mut().enumerate() {
        *sample = if i % 32 < 16 { 0x70 } else { 0x90 };
    }
    let mut player = VgmSequencer::new(
        document,
        44_100,
        256,
        VgmSequencerOptions {
            external_roms: vec![chipstream::sequencer::ExternalRom {
                kind: chipstream::sequencer::ExternalRomKind::Ymf278bPcm,
                instance: Instance::Primary,
                data: rom.into(),
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        render_all(&mut player)
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.001)
    );
}

#[test]
#[cfg(feature = "okim6258")]
fn very_short_wait_includes_the_first_native_sample() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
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
            value: 0x77,
        },
    );
    builder.add_vgm_command(WaitSamples(1));
    let mut player = VgmSequencer::new(builder.finalize(), 44_100, 8, Default::default()).unwrap();
    let output = render_all(&mut player);
    assert_eq!(output.len(), 1);
    assert!(output[0][0].abs() > 0.0001);
}

#[test]
#[cfg(feature = "okim6258")]
fn three_bit_okim6258_flag_uses_four_bit_compatibility() {
    let make_document = |three_bit| {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
        for (register, value) in [(0, 2), (1, 0x71), (1, 0x27), (1, 0xe4)] {
            builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
        }
        builder.add_vgm_command(WaitSamples(4410));
        let mut document = builder.finalize();
        document.header.okim6258_flags.adpcm_3bit_select = three_bit;
        document
    };

    let mut four_bit =
        VgmSequencer::new(make_document(false), 44_100, 256, Default::default()).unwrap();
    let mut three_bit =
        VgmSequencer::new(make_document(true), 44_100, 256, Default::default()).unwrap();
    let four_bit_output = render_all(&mut four_bit);
    let three_bit_output = render_all(&mut three_bit);

    assert_eq!(three_bit_output, four_bit_output);
    assert!(
        three_bit_output
            .iter()
            .any(|frame| frame[0].abs() > 0.0001 && frame[1].abs() > 0.0001)
    );
}

#[test]
#[cfg(feature = "okim6258")]
fn chips_with_different_native_rates_mix_on_the_same_timeline() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
    builder.register_chip(Chip::Ym2612, Instance::Primary, 7_670_454);
    for (register, value) in [(0, 2), (1, 0x71), (2, 2)] {
        builder.add_chip_write(Instance::Primary, Okim6258Spec { register, value });
    }

    for (register, value) in [(0xb6, 0x40), (0x2a, 0xff), (0x2b, 0x80)] {
        builder.add_chip_write(
            Instance::Primary,
            Ym2612Spec {
                port: 0,
                register,
                value,
            },
        );
    }
    builder.add_vgm_command(WaitSamples(4410));
    let doc = builder.finalize();
    let mut full = VgmSequencer::new(doc.clone(), 48_000, 73, Default::default()).unwrap();
    let mut oki = VgmSequencer::new(doc.clone(), 48_000, 409, Default::default()).unwrap();
    let mut ym = VgmSequencer::new(doc, 48_000, 255, Default::default()).unwrap();
    oki.set_chip_gain(Chip::Ym2612, Instance::Primary, 0.0)
        .unwrap();
    ym.set_chip_gain(Chip::Okim6258, Instance::Primary, 0.0)
        .unwrap();
    let all = render_all(&mut full);
    let left = render_all(&mut oki);
    let right = render_all(&mut ym);
    assert_eq!(all.len(), 4800);
    assert_eq!(all.len(), left.len());
    assert_eq!(all.len(), right.len());
    assert!(left.iter().any(|f| f[0].abs() > 0.001));
    assert!(right.iter().any(|f| f[1].abs() > 0.001));
    for ((a, b), c) in all.iter().zip(left).zip(right) {
        assert!((a[0] - b[0] - c[0]).abs() < 1e-6);
        assert!((a[1] - b[1] - c[1]).abs() < 1e-6);
    }
}
