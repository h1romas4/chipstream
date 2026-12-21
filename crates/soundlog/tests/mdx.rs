#![cfg(feature = "mdx")]

use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::iter;
use std::path::Path;

use soundlog::ParseError;
use soundlog::mdx::command::{
    MdxAdpcmOrNoiseFrequency, MdxCommand, MdxEndOfTrack, MdxExtended2Command, MdxExtendedCommand,
    MdxKeyOffDisable, MdxLfoWaveform, MdxLoopStart, MdxNote, MdxOpmLfo, MdxOpmRegisterWrite,
    MdxPan, MdxPitchLfo, MdxRawCommand, MdxRelativeOffset, MdxRest, MdxTempo, MdxVoiceOrPcmBank,
    MdxVolume, MdxVolumeDown, MdxVolumeLfo, MdxVolumeUp,
};
use soundlog::mdx::convert::{
    AdpcmMode, MdxConvertError, MdxPlaybackCheckError, MdxPlaybackCheckLimits, MdxToVgmOptions,
    check_playback, to_vgm_document, to_vgm_document_with_diagnostics, to_vgm_stream_generator,
    to_vgm_stream_generator_with_observer,
};
use soundlog::mdx::document::{MdxBuilder, MdxDocument, MdxParseLimits};
use soundlog::mdx::header::parse_mdx_header;
use soundlog::mdx::lz::encode as encode_lz;
use soundlog::mdx::package::MdxPackage;
use soundlog::mdx::parser::parse_mdx_command;
use soundlog::mdx::pcm::Pcm8aFormat;
use soundlog::mdx::pdx::{PdxBuilder, PdxDocument};
use soundlog::mdx::tone::{MdxOperator, MdxTone};
use soundlog::vgm::command::{VgmCommand, WaitSamples};
use soundlog::vgm::stream::{StreamResult, VgmCommandGenerator};
use soundlog::vgm::{VgmCallbackStream, VgmDocument, VgmStream};

#[test]
fn mdx_command_limit_counts_all_tracks_and_can_be_disabled() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 1 });
    builder.add_mdx_command(1, MdxRest { ticks: 1 });
    let bytes = builder.finalize().unwrap().to_bytes().unwrap();
    let document = MdxDocument::parse(&bytes).unwrap();
    let total: usize = document.tracks.iter().map(Vec::len).sum();
    assert!(total > 2);
    for (limit, expected) in [
        (Some(0), false),
        (Some(total - 1), false),
        (Some(total), true),
        (None, true),
    ] {
        let limits = MdxParseLimits {
            max_commands: limit,
        };
        assert_eq!(
            MdxDocument::parse_with_limits(&bytes, limits).is_ok(),
            expected
        );
        assert_eq!(
            MdxPackage::parse_with_limits(&bytes, None, limits).is_ok(),
            expected
        );
        assert_eq!(
            MdxPackage::parse_owned_with_limits(bytes.clone(), None, limits).is_ok(),
            expected
        );
    }
    assert_eq!(MdxParseLimits::default().max_commands, Some(1_000_000));
}

#[test]
fn mdx_observer_reports_execution_positions_without_changing_vgm() {
    use std::{cell::RefCell, rc::Rc};

    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxTempo { value: 200 })
        .add_mdx_command(0, MdxRest { ticks: 2 })
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(1, MdxRest { ticks: 1 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    let expected = drain_finite_stream(VgmStream::from_generator(
        to_vgm_stream_generator(package.clone(), options).unwrap(),
    ));
    let events = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&events);
    let generator = to_vgm_stream_generator_with_observer(package, options, move |event| {
        observed.borrow_mut().push(event);
    })
    .unwrap();
    assert_eq!(
        drain_finite_stream(VgmStream::from_generator(generator)),
        expected
    );
    assert_eq!(
        events
            .borrow()
            .iter()
            .map(|event| (event.data.track, event.data.command_index, event.sample))
            .collect::<Vec<_>>(),
        [
            (0, 0, 0),
            (0, 1, 0),
            (1, 0, 0),
            (1, 1, 632),
            (0, 2, 1264),
            (0, 3, 1896),
        ]
    );
}

#[test]
fn mdx_observer_positions_match_writes_with_pcm_wait_splitting() {
    use std::{cell::RefCell, rc::Rc};

    let write = |value| MdxOpmRegisterWrite {
        register: 0x1a,
        value,
    };
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, write(0x11))
        .add_mdx_command(0, MdxRest { ticks: 2 })
        .add_mdx_command(0, write(0x22))
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(1, MdxRest { ticks: 1 })
        .add_mdx_command(1, write(0x33))
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 3,
            },
        );
    let mut pdx = PdxBuilder::new();
    pdx.set_sample(0, 0, vec![0x12; 512]).unwrap();
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: Some(pdx.finalize()),
    };
    let events = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&events);
    let generator = to_vgm_stream_generator_with_observer(
        package,
        MdxToVgmOptions {
            loop_count: Some(1),
            ..Default::default()
        },
        move |event| observed.borrow_mut().push(event),
    )
    .unwrap();
    let mut stream = VgmStream::from_generator(generator);
    let mut writes = Vec::new();
    loop {
        match stream.next().unwrap().unwrap() {
            StreamResult::Command(VgmCommand::Ym2151Write(_, spec)) if spec.register == 0x1a => {
                writes.push((spec.value, stream.current_sample() as u64));
            }
            StreamResult::Command(_) => {}
            StreamResult::EndOfStream => break,
            StreamResult::NeedsMoreData => panic!("generator unexpectedly needs data"),
        }
    }
    let events = events.borrow();
    for (value, track, command_index) in [(0x11, 0, 0), (0x33, 1, 1), (0x22, 0, 2)] {
        let event = events
            .iter()
            .find(|event| event.data.track == track && event.data.command_index == command_index)
            .unwrap();
        assert!(writes.contains(&(value, u64::from(event.sample))));
    }
    assert_eq!(writes.len(), 3);
}

#[test]
fn mdx_observer_reports_repeated_positions_and_respects_budget() {
    use std::{cell::RefCell, rc::Rc};

    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -4,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let events = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&events);
    let generator = to_vgm_stream_generator_with_observer(
        package,
        MdxToVgmOptions {
            loop_count: Some(2),
            ..Default::default()
        },
        move |event| observed.borrow_mut().push(event),
    )
    .unwrap();
    drain_finite_stream(VgmStream::from_generator(generator));
    let events = events.borrow();
    let rests: Vec<_> = events
        .iter()
        .filter(|event| event.data.command_index == 0)
        .collect();
    assert!(rests.len() >= 2);
    assert_eq!(rests[0].sample, 0);
    assert!(rests[1].sample > rests[0].sample);
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].sample <= pair[1].sample)
    );
    drop(events);

    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxTempo { value: 200 })
        .add_mdx_command(0, MdxRest { ticks: 1 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let events = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&events);
    let mut generator = to_vgm_stream_generator_with_observer(
        package,
        MdxToVgmOptions {
            work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
                max_burst: 1,
                ..Default::default()
            }),
            ..Default::default()
        },
        move |event| observed.borrow_mut().push(event),
    )
    .unwrap();
    assert!(generator.next_command().is_err());
    assert_eq!(
        events
            .borrow()
            .iter()
            .map(|event| (event.data.track, event.data.command_index, event.sample))
            .collect::<Vec<_>>(),
        [(0, 0, 0)]
    );
}

#[test]
fn mdx_try_into_bytes_matches_serialization_and_reports_errors() {
    for compressed in [false, true] {
        let mut builder = MdxBuilder::new();
        builder
            .set_lz_compressed(compressed)
            .add_mdx_command(0, MdxRest { ticks: 1 });
        let mut document = builder.finalize().unwrap();
        let expected = document.to_bytes().unwrap();
        let borrowed: Vec<u8> = (&document).try_into().unwrap();
        let owned: Vec<u8> = document.clone().try_into().unwrap();
        assert_eq!(borrowed, expected);
        assert_eq!(owned, expected);

        document.tracks[0].push(MdxCommand::Rest(MdxRest { ticks: 0 }));
        let expected = document.to_bytes().unwrap_err().to_string();
        let borrowed: Result<Vec<u8>, ParseError> = (&document).try_into();
        let owned: Result<Vec<u8>, ParseError> = document.try_into();
        assert_eq!(borrowed.unwrap_err().to_string(), expected);
        assert_eq!(owned.unwrap_err().to_string(), expected);
    }
}

#[test]
fn conversion_decoded_pcm_limit_reaches_all_paths() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            8,
            soundlog::mdx::command::MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(
            8,
            soundlog::mdx::command::MdxNote {
                note: 0x81,
                length: 1,
            },
        );
    let mut pdx = soundlog::mdx::pdx::PdxBuilder::new();
    pdx.set_sample(0, 0, vec![0x12, 0x34, 0x56, 0x78]).unwrap();
    pdx.set_sample(0, 1, vec![0x12, 0x34, 0x56, 0x78]).unwrap();
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: Some(pdx.finalize()),
    };
    let expected = MdxConvertError::DecodedPcmSampleLimitExceeded {
        max_decoded_pcm_samples: 8,
    };
    let diagnostic = MdxPlaybackCheckError::Conversion {
        error: expected.clone(),
        track: Some(8),
        command_index: Some(1),
    };
    for adpcm_mode in [AdpcmMode::Resample, AdpcmMode::Lpf] {
        let options = MdxToVgmOptions {
            loop_count: Some(1),
            adpcm_mode,
            max_decoded_pcm_samples: Some(8),
            ..Default::default()
        };
        assert_eq!(to_vgm_document(&package, &options).unwrap_err(), expected);
        assert_eq!(
            to_vgm_document_with_diagnostics(&package, &options).unwrap_err(),
            diagnostic
        );
        assert_eq!(
            check_playback(&package, options, MdxPlaybackCheckLimits::default()).unwrap_err(),
            diagnostic
        );
        let mut generator = to_vgm_stream_generator(package.clone(), options).unwrap();
        let error = loop {
            match generator.next_command() {
                Err(error) => break error,
                Ok(Some(_)) => {}
                Ok(None) => panic!("decoded PCM limit must stop lazy playback"),
            }
        };
        let ParseError::GeneratorError(source) = error else {
            panic!("expected a typed generator error");
        };
        assert_eq!(source.downcast_ref::<MdxConvertError>(), Some(&expected));
        let unlimited = MdxToVgmOptions {
            max_decoded_pcm_samples: None,
            ..options
        };
        let bounded = MdxToVgmOptions {
            max_decoded_pcm_samples: Some(16),
            ..options
        };
        assert_eq!(
            to_vgm_document(&package, &unlimited).unwrap().commands,
            to_vgm_document(&package, &bounded).unwrap().commands
        );
    }
    let raw = MdxToVgmOptions {
        loop_count: Some(1),
        adpcm_mode: AdpcmMode::Through,
        max_decoded_pcm_samples: Some(0),
        ..Default::default()
    };
    assert!(to_vgm_document(&package, &raw).is_ok());
}

#[test]
fn conversion_decoded_pcm_limit_applies_to_all_pcm8a_modes() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            8,
            soundlog::mdx::command::MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(
            8,
            soundlog::mdx::command::MdxNote {
                note: 0x81,
                length: 1,
            },
        )
        .add_mdx_command(15, MdxRest { ticks: 2 });
    let mut pdx = soundlog::mdx::pdx::PdxBuilder::new();
    pdx.set_sample(0, 0, vec![0x12, 0x34, 0x56, 0x78]).unwrap();
    pdx.set_sample(0, 1, vec![0x12, 0x34, 0x56, 0x78]).unwrap();
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: Some(pdx.finalize()),
    };
    assert_eq!(package.mdx.header.track_count(), 16);
    for adpcm_mode in [AdpcmMode::Through, AdpcmMode::Resample, AdpcmMode::Lpf] {
        let options = MdxToVgmOptions {
            loop_count: Some(1),
            adpcm_mode,
            max_decoded_pcm_samples: Some(8),
            ..Default::default()
        };
        assert_eq!(
            to_vgm_document(&package, &options).unwrap_err(),
            MdxConvertError::DecodedPcmSampleLimitExceeded {
                max_decoded_pcm_samples: 8
            }
        );
    }
}

#[test]
fn conversion_output_limit_does_not_apply_to_lazy_playback() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 3 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        max_output_commands: Some(0),
        ..Default::default()
    };
    let mut generator = to_vgm_stream_generator(package.clone(), options).unwrap();
    let mut count = 0;
    while generator.next_command().unwrap().is_some() {
        count += 1;
    }
    assert!(count > 0);
    assert!(check_playback(&package, options, MdxPlaybackCheckLimits::default()).is_ok());
}

#[test]
fn reentering_active_loop_start_is_rejected_after_wait() {
    for end_of_track in [false, true] {
        let jump = MdxRelativeOffset {
            opcode: 0xf1,
            offset: -7,
        };
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(
                0,
                MdxLoopStart {
                    count: 2,
                    reserved: 0,
                },
            )
            .add_mdx_command(0, MdxRest { ticks: 1 })
            .add_mdx_command(
                0,
                if end_of_track {
                    MdxCommand::EndOfTrackLoop(jump)
                } else {
                    MdxCommand::Jump(jump)
                },
            );
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        let options = MdxToVgmOptions {
            loop_count: None,
            max_duration: None,
            work_limits: None,
            ..Default::default()
        };
        let expected = MdxConvertError::InvalidDocument(
            "loop start re-entered before completion (track 0, command 0)".into(),
        );
        assert_eq!(to_vgm_document(&package, &options).unwrap_err(), expected);
        assert_eq!(
            check_playback(
                &package,
                MdxToVgmOptions {
                    loop_count: Some(2),
                    ..options
                },
                MdxPlaybackCheckLimits::default(),
            )
            .unwrap_err(),
            MdxPlaybackCheckError::Conversion {
                error: expected.clone(),
                track: Some(0),
                command_index: Some(0),
            }
        );
        let mut generator = to_vgm_stream_generator(package, options).unwrap();
        let error = (0..100)
            .find_map(|_| generator.next_command().err())
            .expect("re-entering the loop must fail");
        assert_eq!(error.source().unwrap().downcast_ref(), Some(&expected));
    }
}

#[test]
fn completed_loop_starts_can_be_reused_on_independent_tracks() {
    use std::{cell::RefCell, rc::Rc};

    for escape in [false, true] {
        let mut builder = MdxBuilder::new();
        for track in 0..2 {
            builder
                .add_mdx_command(
                    track,
                    MdxLoopStart {
                        count: 1,
                        reserved: 0,
                    },
                )
                .add_mdx_command(track, MdxRest { ticks: 1 });
            if escape {
                builder.add_mdx_command(
                    track,
                    MdxCommand::LoopEscape(MdxRelativeOffset {
                        opcode: 0xf4,
                        offset: 1,
                    }),
                );
            }
            builder
                .add_mdx_command(
                    track,
                    MdxCommand::LoopEnd(MdxRelativeOffset {
                        opcode: 0xf5,
                        offset: -4,
                    }),
                )
                .add_mdx_command(track, MdxRest { ticks: 1 })
                .add_mdx_command(
                    track,
                    MdxCommand::Jump(MdxRelativeOffset {
                        opcode: 0xf1,
                        offset: if escape { -14 } else { -11 },
                    }),
                );
        }
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        let options = MdxToVgmOptions {
            loop_count: Some(2),
            ..Default::default()
        };
        to_vgm_document(&package, &options).unwrap();
        let starts = Rc::new(RefCell::new([0; 2]));
        let observed = Rc::clone(&starts);
        let mut generator = to_vgm_stream_generator_with_observer(package, options, move |event| {
            if event.data.command_index == 0 {
                observed.borrow_mut()[event.data.track] += 1;
            }
        })
        .unwrap();
        while generator.next_command().unwrap().is_some() {}
        assert_eq!(*starts.borrow(), [2, 2]);
    }
}

#[test]
fn conversion_command_limit_stops_finite_nested_repeats() {
    let mut builder = MdxBuilder::new();
    for _level in 0..6 {
        builder.add_mdx_command(
            0,
            soundlog::mdx::command::MdxLoopStart {
                count: 255,
                reserved: 0,
            },
        );
    }
    for _level in 0..6 {
        builder.add_mdx_command(
            0,
            MdxCommand::LoopEnd(soundlog::mdx::command::MdxRelativeOffset {
                opcode: 0xf5,
                offset: -3,
            }),
        );
    }
    let bytes = builder.finalize().unwrap().to_bytes().unwrap();
    let package = MdxPackage::parse(&bytes, None).unwrap();
    let expected = MdxConvertError::StreamWorkLimitExceeded {
        limits: soundlog::stream_budget::StreamWorkLimits {
            max_burst: 10,
            ..Default::default()
        },
    };
    for loop_count in [None, Some(1)] {
        let options = MdxToVgmOptions {
            loop_count,
            max_duration: Some(std::time::Duration::from_micros(1 * 14_336)),
            work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
                max_burst: 10,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(to_vgm_document(&package, &options).unwrap_err(), expected);
        assert_eq!(
            to_vgm_document_with_diagnostics(&package, &options).unwrap_err(),
            MdxPlaybackCheckError::Conversion {
                error: expected.clone(),
                track: Some(0),
                command_index: Some(6),
            }
        );
        let mut generator: Box<dyn VgmCommandGenerator> = (package.clone(), options).into();
        let error = generator.next_command().unwrap_err();
        assert_eq!(
            error.source().unwrap().downcast_ref::<MdxConvertError>(),
            Some(&expected)
        );
    }
}

#[test]
fn conversion_command_limit_stops_lazy_empty_infinite_repeat() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            0,
            soundlog::mdx::command::MdxLoopStart {
                count: 0,
                reserved: 0,
            },
        )
        .add_mdx_command(
            0,
            MdxCommand::LoopEnd(soundlog::mdx::command::MdxRelativeOffset {
                opcode: 0xf5,
                offset: -3,
            }),
        );
    let bytes = builder.finalize().unwrap().to_bytes().unwrap();
    let package = MdxPackage::parse(&bytes, None).unwrap();
    let options = MdxToVgmOptions {
        max_duration: Some(std::time::Duration::from_micros(1 * 14_336)),
        work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
            max_burst: 10,
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut generator: Box<dyn VgmCommandGenerator> = (package, options).into();
    let error = generator.next_command().unwrap_err();
    assert_eq!(
        error.source().unwrap().downcast_ref::<MdxConvertError>(),
        Some(&MdxConvertError::StreamWorkLimitExceeded {
            limits: soundlog::stream_budget::StreamWorkLimits {
                max_burst: 10,
                ..Default::default()
            },
        })
    );
}

#[test]
fn conversion_command_limit_boundaries_reset_and_disable() {
    let mut builder = MdxBuilder::new();
    for _tick in 0..3 {
        for value in [1, 2] {
            builder.add_mdx_command(
                0,
                soundlog::mdx::command::MdxOpmRegisterWrite {
                    register: 0x1a,
                    value,
                },
            );
        }
        builder.add_mdx_command(0, MdxRest { ticks: 1 });
    }
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    for max_commands_per_tick in [Some(3), None] {
        let options = MdxToVgmOptions {
            work_limits: max_commands_per_tick.map(|max_burst| {
                soundlog::stream_budget::StreamWorkLimits {
                    max_burst,
                    ..Default::default()
                }
            }),
            ..Default::default()
        };
        assert!(to_vgm_document(&package, &options).is_ok());
    }
    for max_commands_per_tick in [0, 2] {
        let options = MdxToVgmOptions {
            work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
                max_burst: max_commands_per_tick,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            to_vgm_document(&package, &options).unwrap_err(),
            MdxConvertError::StreamWorkLimitExceeded {
                limits: options.work_limits.unwrap(),
            }
        );
    }
}

#[test]
fn conversion_command_limit_counts_all_tracks() {
    let mut builder = MdxBuilder::new();
    for track in 0..2 {
        builder
            .add_mdx_command(
                track,
                soundlog::mdx::command::MdxOpmRegisterWrite {
                    register: 0x1a,
                    value: 1,
                },
            )
            .add_mdx_command(track, MdxRest { ticks: 1 });
    }
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
            max_burst: 4,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(to_vgm_document(&package, &options).is_ok());
    assert_eq!(
        to_vgm_document_with_diagnostics(
            &package,
            &MdxToVgmOptions {
                work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
                    max_burst: 3,
                    ..Default::default()
                }),
                ..options
            }
        )
        .unwrap_err(),
        MdxPlaybackCheckError::Conversion {
            error: MdxConvertError::StreamWorkLimitExceeded {
                limits: soundlog::stream_budget::StreamWorkLimits {
                    max_burst: 3,
                    ..Default::default()
                },
            },
            track: Some(1),
            command_index: Some(1),
        }
    );
}

#[test]
fn mdx_ticks_replenish_work_instead_of_resetting_it() {
    let mut builder = MdxBuilder::new();
    for _ in 0..3 {
        for value in [1, 2, 3] {
            builder.add_mdx_command(
                0,
                soundlog::mdx::command::MdxOpmRegisterWrite {
                    register: 0x1a,
                    value,
                },
            );
        }
        builder.add_mdx_command(0, MdxRest { ticks: 1 });
    }
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
            max_burst: 4,
            work_per_second: 100,
        }),
        ..Default::default()
    };
    assert!(matches!(
        to_vgm_document(&package, &options),
        Err(MdxConvertError::StreamWorkLimitExceeded { .. })
    ));
}

#[test]
fn conversion_tick_limit_allows_exact_duration() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 3 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    for loop_count in [None, Some(1)] {
        let options = MdxToVgmOptions {
            loop_count,
            max_duration: Some(std::time::Duration::from_micros(3 * 14_336)),
            ..Default::default()
        };
        assert!(to_vgm_document(&package, &options).is_ok());
        assert!(
            to_vgm_document(
                &package,
                &MdxToVgmOptions {
                    max_duration: None,
                    ..options
                }
            )
            .is_ok()
        );
        assert_eq!(
            to_vgm_document(
                &package,
                &MdxToVgmOptions {
                    max_duration: Some(std::time::Duration::from_micros(2 * 14_336)),
                    ..options
                }
            )
            .unwrap_err(),
            MdxConvertError::DurationLimitExceeded {
                max_duration: std::time::Duration::from_micros(2 * 14_336)
            },
        );
    }
}

#[test]
fn duration_limit_accounts_for_tempo_changes() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 1 });
    builder.add_mdx_command(0, MdxTempo { value: 224 });
    builder.add_mdx_command(0, MdxRest { ticks: 1 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let exact = std::time::Duration::from_micros(14_336 + 8_192);
    for (limit, succeeds) in [
        (exact, true),
        (exact - std::time::Duration::from_nanos(1), false),
    ] {
        let options = MdxToVgmOptions {
            loop_count: Some(1),
            max_duration: Some(limit),
            ..Default::default()
        };
        assert_eq!(to_vgm_document(&package, &options).is_ok(), succeeds);
        let mut generator: Box<dyn VgmCommandGenerator> = (package.clone(), options).into();
        let result = loop {
            match generator.next_command() {
                Ok(Some(_)) => {}
                Ok(None) => break true,
                Err(_) => break false,
            }
        };
        assert_eq!(result, succeeds);
    }
}

#[test]
fn step_limit_is_independent_of_duration_and_does_not_reset_at_loops() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 1 });
    builder.add_mdx_command(
        0,
        MdxCommand::EndOfTrackLoop(soundlog::mdx::command::MdxRelativeOffset {
            opcode: 0xf1,
            offset: -4,
        }),
    );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(3),
        max_duration: Some(std::time::Duration::from_micros(14_336)),
        max_steps: Some(2),
        ..Default::default()
    };
    assert_eq!(
        to_vgm_document(&package, &options).unwrap_err(),
        MdxConvertError::StepLimitExceeded { max_steps: 2 }
    );
    let mut generator: Box<dyn VgmCommandGenerator> = (package, options).into();
    let error = loop {
        match generator.next_command() {
            Ok(Some(_)) => {}
            Ok(None) => panic!("expected step limit"),
            Err(error) => break error,
        }
    };
    assert_eq!(
        error.source().unwrap().downcast_ref::<MdxConvertError>(),
        Some(&MdxConvertError::StepLimitExceeded { max_steps: 2 })
    );
}

#[test]
fn default_duration_limit_allows_twenty_minutes() {
    for (final_ticks, exceeds_limit) in [(124, false), (125, true)] {
        let mut builder = MdxBuilder::new();
        builder.add_mdx_command(0, MdxTempo { value: 131 });
        for _ in 0..292 {
            builder.add_mdx_command(0, MdxRest { ticks: 128 });
        }
        builder.add_mdx_command(0, MdxRest { ticks: final_ticks });
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        let options = MdxToVgmOptions {
            loop_count: Some(1),
            ..Default::default()
        };
        let result = to_vgm_document(&package, &options);
        if exceeds_limit {
            assert_eq!(
                result.unwrap_err(),
                MdxConvertError::DurationLimitExceeded {
                    max_duration: std::time::Duration::from_secs(1200)
                }
            );
        } else {
            assert!(result.is_ok());
        }
    }
}

#[test]
fn conversion_tick_limit_reaches_lazy_error_source() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 3 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        max_duration: Some(std::time::Duration::from_micros(2 * 14_336)),
        ..Default::default()
    };
    let mut generator: Box<dyn VgmCommandGenerator> = (package, options).into();
    let error = (0..128)
        .find_map(|_| generator.next_command().err())
        .expect("lazy conversion reaches its tick limit");
    assert_eq!(
        error.source().unwrap().downcast_ref::<MdxConvertError>(),
        Some(&MdxConvertError::DurationLimitExceeded {
            max_duration: std::time::Duration::from_micros(2 * 14_336)
        }),
    );
}

#[test]
fn conversion_tick_limit_resets_for_song_loops() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 1 });
    builder.add_mdx_command(
        0,
        MdxCommand::EndOfTrackLoop(soundlog::mdx::command::MdxRelativeOffset {
            opcode: 0xf1,
            offset: -4,
        }),
    );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    for loop_count in [None, Some(3)] {
        let options = MdxToVgmOptions {
            loop_count,
            max_duration: Some(std::time::Duration::from_micros(1 * 14_336)),
            ..Default::default()
        };
        assert!(to_vgm_document(&package, &options).is_ok());
        let options = MdxToVgmOptions {
            max_duration: Some(std::time::Duration::from_micros(0 * 14_336)),
            ..options
        };
        assert_eq!(
            to_vgm_document(&package, &options).unwrap_err(),
            MdxConvertError::DurationLimitExceeded {
                max_duration: std::time::Duration::from_micros(0 * 14_336)
            },
        );
        let mut generator: Box<dyn VgmCommandGenerator> = (package.clone(), options).into();
        let error = (0..128)
            .find_map(|_| generator.next_command().err())
            .expect("looping lazy playback also stops at its tick limit");
        assert_eq!(
            error.source().unwrap().downcast_ref::<MdxConvertError>(),
            Some(&MdxConvertError::DurationLimitExceeded {
                max_duration: std::time::Duration::from_micros(0 * 14_336)
            }),
        );
    }
}

#[test]
fn conversion_tick_limit_waits_for_all_active_tracks() {
    let mut builder = MdxBuilder::new();
    for (track, ticks) in [(0, 1), (1, 4)] {
        builder
            .add_mdx_command(track, MdxRest { ticks })
            .add_mdx_command(
                track,
                MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                    opcode: 0xf1,
                    offset: -4,
                }),
            );
    }
    builder.add_mdx_command(2, MdxRest { ticks: 6 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    for loop_count in [None, Some(5)] {
        let options = MdxToVgmOptions {
            loop_count,
            max_duration: Some(std::time::Duration::from_micros(5 * 14_336)),
            ..Default::default()
        };
        assert_eq!(
            to_vgm_document(&package, &options).unwrap_err(),
            MdxConvertError::DurationLimitExceeded {
                max_duration: std::time::Duration::from_micros(5 * 14_336)
            }
        );
        let options = MdxToVgmOptions {
            max_duration: Some(std::time::Duration::from_micros(6 * 14_336)),
            ..options
        };
        let limited = to_vgm_document(&package, &options).unwrap();
        let unlimited = to_vgm_document(
            &package,
            &MdxToVgmOptions {
                max_duration: None,
                ..options
            },
        )
        .unwrap();
        assert_eq!(limited.commands, unlimited.commands);
        let mut generator = to_vgm_stream_generator(package.clone(), options).unwrap();
        let mut waits = 0;
        for _ in 0..200 {
            match generator.next_command().unwrap() {
                Some(VgmCommand::WaitSamples(_)) => waits += 1,
                Some(_) => {}
                None => break,
            }
        }
        assert!(
            waits > 6,
            "multiple traversals should exceed the per-loop limit"
        );
    }
}

#[test]
fn conversion_tick_limit_resets_before_eager_f1_restart() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -4,
            }),
        )
        .add_mdx_command(1, MdxRest { ticks: 6 })
        .add_mdx_command(2, MdxEndOfTrack)
        .add_mdx_command(
            2,
            MdxCommand::Jump(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -4,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    assert!(
        to_vgm_document(
            &package,
            &MdxToVgmOptions {
                max_duration: Some(std::time::Duration::from_micros(6 * 14_336)),
                ..Default::default()
            }
        )
        .is_ok()
    );
}

#[test]
fn playback_check_tick_budget_remains_cumulative_across_song_loops() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -4,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    assert!(matches!(
        check_playback(
            &package,
            MdxToVgmOptions {
                loop_count: Some(10),
                max_duration: Some(std::time::Duration::from_micros(1 * 14_336)),
                ..Default::default()
            },
            MdxPlaybackCheckLimits {
                max_ticks: 3,
                max_commands: 100,
            }
        ),
        Err(MdxPlaybackCheckError::LimitExceeded {
            resource: "tick",
            ..
        })
    ));
}

#[test]
fn conversion_tick_limit_does_not_reset_for_finite_repeats() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            0,
            MdxLoopStart {
                count: 3,
                reserved: 0,
            },
        )
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::LoopEnd(MdxRelativeOffset {
                opcode: 0xf5,
                offset: -2,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    assert_eq!(
        to_vgm_document(
            &package,
            &MdxToVgmOptions {
                max_duration: Some(std::time::Duration::from_micros(2 * 14_336)),
                ..Default::default()
            }
        )
        .unwrap_err(),
        MdxConvertError::DurationLimitExceeded {
            max_duration: std::time::Duration::from_micros(2 * 14_336)
        }
    );
}

#[test]
fn conversion_tick_limit_counts_synchronization_waits() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, soundlog::mdx::command::MdxSyncWait);
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        max_duration: Some(std::time::Duration::from_micros(2 * 14_336)),
        ..Default::default()
    };
    assert_eq!(
        to_vgm_document(&package, &options).unwrap_err(),
        MdxConvertError::DurationLimitExceeded {
            max_duration: std::time::Duration::from_micros(2 * 14_336)
        },
    );
}

#[test]
fn tuple_document_conversion_matches_named_conversion() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 2 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    let expected = to_vgm_document(&package, &options).unwrap();
    let document: VgmDocument = (&package, &options).try_into().unwrap();
    assert_eq!(document.commands, expected.commands);
}

#[test]
fn tuple_generator_conversion_matches_named_conversion() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 2 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    let expected = to_vgm_document(&package, &options).unwrap();
    let mut generator: Box<dyn VgmCommandGenerator> = (package, options).into();
    let mut commands = Vec::new();
    while let Some(command) = generator.next_command().unwrap() {
        commands.push(command);
    }
    assert_eq!(commands, expected.commands);
}

#[test]
fn tuple_stream_conversion_matches_named_conversion() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 2 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    let expected = to_vgm_document(&package, &options).unwrap();
    let stream: VgmStream = (package, options).into();
    let named = VgmStream::from_document(expected);
    assert_eq!(
        stream
            .take_while(|result| !matches!(result, Ok(StreamResult::EndOfStream)))
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
        named
            .take_while(|result| !matches!(result, Ok(StreamResult::EndOfStream)))
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
    );
}

#[test]
fn tuple_conversion_preserves_playback_errors() {
    let package = || {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(0, soundlog::mdx::command::MdxVoiceOrPcmBank { value: 42 })
            .add_mdx_command(
                0,
                soundlog::mdx::command::MdxNote {
                    note: 0x80,
                    length: 1,
                },
            );
        MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        }
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    assert_eq!(
        VgmDocument::try_from((&package(), &options)).unwrap_err(),
        MdxConvertError::MissingTone { voice: 42 },
    );
    let mut generator: Box<dyn VgmCommandGenerator> = (package(), options).into();
    let generator_error = loop {
        match generator.next_command() {
            Err(error) => break error,
            Ok(Some(_)) => {}
            Ok(None) => panic!("expected a missing tone error"),
        }
    };
    let mut stream: VgmStream = (package(), options).into();
    let stream_error = stream.find_map(Result::err).unwrap();
    for error in [generator_error, stream_error] {
        let source = std::error::Error::source(&error).unwrap();
        assert_eq!(
            source.downcast_ref::<MdxConvertError>(),
            Some(&MdxConvertError::MissingTone { voice: 42 }),
        );
    }
}

#[test]
fn conversion_out_of_range_pitch_returns_error() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            0,
            MdxCommand::Detune(soundlog::mdx::command::MdxSignedWord {
                opcode: 0xf3,
                offset: 6144,
            }),
        )
        .add_mdx_command(
            0,
            soundlog::mdx::command::MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let bytes = builder.finalize().unwrap().to_bytes().unwrap();
    let package = MdxPackage::parse(&bytes, None).unwrap();
    let expected = MdxConvertError::PitchOutOfRange {
        track: 0,
        pitch: 6149,
    };
    let diagnostic = MdxPlaybackCheckError::Conversion {
        error: expected.clone(),
        track: Some(0),
        command_index: Some(1),
    };
    for loop_count in [None, Some(1)] {
        let options = MdxToVgmOptions {
            loop_count,
            ..Default::default()
        };
        assert_eq!(to_vgm_document(&package, &options).unwrap_err(), expected);
        assert_eq!(
            to_vgm_document_with_diagnostics(&package, &options).unwrap_err(),
            diagnostic
        );
        let mut generator: Box<dyn VgmCommandGenerator> = (package.clone(), options).into();
        let generator_error = generator.next_command().unwrap_err();
        let mut stream: VgmStream = (package.clone(), options).into();
        let stream_error = stream.next().unwrap().unwrap_err();
        for error in [generator_error, stream_error] {
            assert_eq!(
                error.source().unwrap().downcast_ref::<MdxConvertError>(),
                Some(&expected)
            );
        }
    }
    assert_eq!(
        check_playback(
            &package,
            MdxToVgmOptions {
                loop_count: Some(1),
                ..Default::default()
            },
            MdxPlaybackCheckLimits::default(),
        )
        .unwrap_err(),
        diagnostic
    );
}

#[test]
fn conversion_diagnostics_locate_immediate_and_delayed_key_on() {
    for delay in [0, 2] {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(1, soundlog::mdx::command::MdxVoiceOrPcmBank { value: 42 })
            .add_mdx_command(1, soundlog::mdx::command::MdxKeyOnDelay { value: delay })
            .add_mdx_command(
                1,
                soundlog::mdx::command::MdxNote {
                    note: 0x80,
                    length: 8,
                },
            );
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        for loop_count in [None, Some(1), Some(3)] {
            let options = MdxToVgmOptions {
                loop_count,
                ..Default::default()
            };
            assert_eq!(
                to_vgm_document(&package, &options).unwrap_err(),
                MdxConvertError::MissingTone { voice: 42 }
            );
            assert_eq!(
                to_vgm_document_with_diagnostics(&package, &options).unwrap_err(),
                MdxPlaybackCheckError::Conversion {
                    error: MdxConvertError::MissingTone { voice: 42 },
                    track: Some(1),
                    command_index: Some(2),
                }
            );
        }
    }
}

#[test]
fn conversion_diagnostics_preserve_output_and_do_not_apply_check_budgets() {
    let mut builder = MdxBuilder::new();
    for _rest in 0..2 {
        builder.add_mdx_command(0, MdxRest { ticks: u16::MAX });
    }
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        max_duration: None,
        ..Default::default()
    };
    assert!(matches!(
        check_playback(
            &package,
            MdxToVgmOptions {
                max_duration: Some(std::time::Duration::from_micros(1 * 14_336)),
                ..options
            },
            MdxPlaybackCheckLimits::default(),
        ),
        Err(MdxPlaybackCheckError::LimitExceeded {
            resource: "tick",
            ..
        })
    ));
    let original = to_vgm_document(&package, &options).unwrap();
    let diagnosed = to_vgm_document_with_diagnostics(&package, &options).unwrap();
    assert_eq!(original.commands, diagnosed.commands);
}

/// Checks invalid options and successful completion exactly at both budgets.
#[test]
fn playback_check_validates_limits_and_exact_budget_completion() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(8, MdxRest { ticks: 1 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    let limits = MdxPlaybackCheckLimits {
        max_ticks: 2,
        max_commands: 2,
    };
    check_playback(&package, options, limits).unwrap();
    for invalid_limits in [
        MdxPlaybackCheckLimits {
            max_ticks: 0,
            ..limits
        },
        MdxPlaybackCheckLimits {
            max_commands: 0,
            ..limits
        },
    ] {
        assert!(matches!(
            check_playback(&package, options, invalid_limits),
            Err(MdxPlaybackCheckError::Conversion {
                error: MdxConvertError::InvalidOptions(_),
                ..
            })
        ));
    }
    assert!(matches!(
        check_playback(
            &package,
            MdxToVgmOptions {
                loop_count: None,
                ..options
            },
            limits
        ),
        Err(MdxPlaybackCheckError::Conversion {
            error: MdxConvertError::InvalidOptions(_),
            ..
        })
    ));
}

/// Checks that synchronization stalls exhaust ticks rather than hanging.
#[test]
fn playback_check_bounds_synchronization_wait() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(8, soundlog::mdx::command::MdxSyncWait);
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let error = check_playback(
        &package,
        MdxToVgmOptions {
            loop_count: Some(1),
            ..Default::default()
        },
        MdxPlaybackCheckLimits {
            max_ticks: 3,
            max_commands: 10,
        },
    )
    .unwrap_err();
    assert!(matches!(
        error,
        MdxPlaybackCheckError::LimitExceeded {
            resource: "tick",
            track: None,
            command_index: None
        }
    ));
}

/// Checks the command budget inside a tick containing a duration-free repeat.
#[test]
fn playback_check_bounds_commands_within_one_tick() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            8,
            soundlog::mdx::command::MdxLoopStart {
                count: 255,
                reserved: 0,
            },
        )
        .add_mdx_command(
            8,
            MdxCommand::LoopEnd(soundlog::mdx::command::MdxRelativeOffset {
                opcode: 0xf5,
                offset: -3,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let error = check_playback(
        &package,
        MdxToVgmOptions {
            loop_count: Some(1),
            work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
                max_burst: 0,
                ..Default::default()
            }),
            ..Default::default()
        },
        MdxPlaybackCheckLimits {
            max_ticks: 10,
            max_commands: 3,
        },
    )
    .unwrap_err();
    assert!(matches!(
        error,
        MdxPlaybackCheckError::LimitExceeded {
            resource: "MDX command",
            ..
        }
    ));
}

#[test]
fn finite_loop_count_synchronizes_active_tracks_and_ignores_unreached_f1() {
    let mut builder = MdxBuilder::new();
    for (track, rest_ticks) in [(0, 1), (1, 8)] {
        builder
            .add_mdx_command(
                track,
                MdxCommand::OpmRegisterWrite(soundlog::mdx::command::MdxOpmRegisterWrite {
                    register: 0x08,
                    value: 0x78 | track as u8,
                }),
            )
            .add_mdx_command(track, MdxRest { ticks: rest_ticks })
            .add_mdx_command(
                track,
                MdxCommand::EndOfTrackLoop(soundlog::mdx::command::MdxRelativeOffset {
                    opcode: 0xf1,
                    offset: 0,
                }),
            );
    }
    builder
        .add_mdx_command(
            2,
            MdxCommand::EndOfTrack(soundlog::mdx::command::MdxEndOfTrack),
        )
        .add_mdx_command(2, MdxRest { ticks: 1 })
        .add_mdx_command(
            2,
            MdxCommand::EndOfTrackLoop(soundlog::mdx::command::MdxRelativeOffset {
                opcode: 0xf1,
                offset: 0,
            }),
        );
    let mut mdx = builder.finalize().unwrap();
    for track in 0..3 {
        let source_map = mdx.sourcemap().unwrap();
        let target_command = if track == 2 { 1 } else { 0 };
        let target = source_map[track][target_command].0;
        let (loop_offset, loop_length) = source_map[track][2];
        let relative =
            i32::try_from(target).unwrap() - i32::try_from(loop_offset + loop_length).unwrap();
        let MdxCommand::EndOfTrackLoop(command) = &mut mdx.tracks[track][2] else {
            unreachable!("last command is the F1 loop terminator");
        };
        command.offset = i16::try_from(relative).unwrap();
    }
    let package = MdxPackage { mdx, pdx: None };
    let options = MdxToVgmOptions {
        loop_count: Some(2),
        ..MdxToVgmOptions::default()
    };

    let document = to_vgm_document(&package, &options).expect("convert finite loops");
    let key_on_count = |channel: u8| {
        document
            .commands
            .iter()
            .filter(|command| {
                matches!(
                    command,
                    VgmCommand::Ym2151Write(_, spec)
                        if spec.register == 0x08 && spec.value & 0x07 == channel
                )
            })
            .count()
    };

    assert_eq!(key_on_count(1), 2, "long-period track loops twice");
    assert!(
        key_on_count(0) > key_on_count(1),
        "short-period track keeps looping while the long track reaches its boundary"
    );
}

#[test]
fn conversion_output_limit_boundaries_and_disable() {
    assert_eq!(
        MdxToVgmOptions::default().max_output_commands,
        Some(14_000_000)
    );
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 3 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        max_output_commands: None,
        ..Default::default()
    };
    let expected = to_vgm_document(&package, &options).unwrap();
    let count = u32::try_from(expected.commands.len()).unwrap();
    for max_output_commands in [count, count + 1] {
        let document = to_vgm_document(
            &package,
            &MdxToVgmOptions {
                max_output_commands: Some(max_output_commands),
                ..options
            },
        )
        .unwrap();
        assert_eq!(document.commands, expected.commands);
    }
    for max_output_commands in [0, count - 1] {
        assert_eq!(
            to_vgm_document(
                &package,
                &MdxToVgmOptions {
                    max_output_commands: Some(max_output_commands),
                    ..options
                },
            )
            .unwrap_err(),
            MdxConvertError::OutputCommandLimitExceeded {
                max_output_commands,
            }
        );
    }
}

#[test]
fn mdx_document_sourcemap_matches_encoded_commands_across_variants_and_edits() {
    let mut document = MdxBuilder::new().finalize().unwrap();
    for opcode in u8::MIN..=u8::MAX {
        for operand in [0, 1, 2, 6, 0x80, 0xff] {
            let bytes = [opcode, operand, 0, 0xff, 0x80, 1, 0x7f, 0, 0, 0];
            if let Ok((command, _)) = parse_mdx_command(&bytes, 0) {
                let track = usize::from(opcode) % document.tracks.len();
                document.tracks[track].push(command);
            }
        }
    }

    for edited in [false, true] {
        if edited {
            document.header.title = "edited layout with variable-length commands".into();
            document.tracks[0].insert(
                0,
                MdxCommand::Extended(MdxExtendedCommand::Unknown(
                    soundlog::mdx::command::MdxExtendedUnknownCommand {
                        opcode: 0x0a,
                        operand: Some(0xff),
                    },
                )),
            );
            document.tone_bank = soundlog::mdx::tone::MdxToneBank::from_bytes(&[0x55; 28]);
        }
        let bytes = document.to_bytes().unwrap();
        let source_map = document.sourcemap().unwrap();
        assert_eq!(document.sourcemap().unwrap(), source_map);
        for (track, ranges) in document.tracks.iter().zip(&source_map) {
            assert_eq!(track.len(), ranges.len());
            for (command, &(offset, length)) in track.iter().zip(ranges) {
                let encoded = command.to_mdx_bytes().unwrap();
                assert_eq!(length, encoded.len(), "{command:?}, edited: {edited}");
                assert_eq!(&bytes[offset..offset + length], encoded);
            }
            for adjacent in ranges.windows(2) {
                assert_eq!(adjacent[0].0 + adjacent[0].1, adjacent[1].0);
            }
        }
        assert!(bytes.ends_with(&document.tone_bank.to_bytes()));
    }
}

#[test]
fn mdx_checked_serialization_rejects_unrepresentable_commands() {
    use soundlog::mdx::command::{
        MdxExtended2UnknownCommand, MdxExtendedUnknownCommand, MdxSignedWord,
    };

    let invalid = [
        MdxCommand::Rest(MdxRest { ticks: 0 }),
        MdxCommand::Rest(MdxRest { ticks: 129 }),
        MdxCommand::Note(MdxNote {
            note: 0x7f,
            length: 1,
        }),
        MdxCommand::Note(MdxNote {
            note: 0x80,
            length: 0,
        }),
        MdxCommand::Note(MdxNote {
            note: 0xdf,
            length: 257,
        }),
        MdxCommand::PitchLfo(MdxPitchLfo::Configure {
            waveform: MdxLfoWaveform::Unknown(0x80),
            frequency: 0,
            amplitude: 0,
        }),
        MdxCommand::VolumeLfo(MdxVolumeLfo::Configure {
            waveform: MdxLfoWaveform::Unknown(0x80),
            frequency: 0,
            amplitude: 0,
        }),
        MdxCommand::OpmLfo(MdxOpmLfo::Configure {
            control: 0x80,
            lfrq: 0,
            pmd: 0,
            amd: 0,
            pms_ams: 0,
        }),
        MdxCommand::LoopEnd(MdxRelativeOffset {
            opcode: 0xf4,
            offset: -1,
        }),
        MdxCommand::Jump(MdxRelativeOffset {
            opcode: 0xf1,
            offset: 1,
        }),
        MdxCommand::Detune(MdxSignedWord {
            opcode: 0xf2,
            offset: 0,
        }),
        MdxCommand::Extended(MdxExtendedCommand::Unknown(MdxExtendedUnknownCommand {
            opcode: 7,
            operand: Some(1),
        })),
        MdxCommand::Extended(MdxExtendedCommand::Unknown(MdxExtendedUnknownCommand {
            opcode: 0x0a,
            operand: None,
        })),
        MdxCommand::Extended2(MdxExtended2Command::Unknown(MdxExtended2UnknownCommand {
            opcode: 0,
        })),
        MdxCommand::Raw(MdxRawCommand { opcode: 0xff }),
    ];
    let mut document = MdxBuilder::new().finalize().unwrap();
    for command in invalid {
        assert!(command.try_to_mdx_bytes().is_err(), "{command:?}");
        document.tracks[0] = vec![command];
        let error = document.to_bytes().unwrap_err().to_string();
        assert!(error.contains("track 0 command 0"), "{error}");
    }

    let valid = [
        MdxCommand::Rest(MdxRest { ticks: 1 }),
        MdxCommand::Rest(MdxRest { ticks: 128 }),
        MdxCommand::Note(MdxNote {
            note: 0xdf,
            length: 256,
        }),
        MdxCommand::Jump(MdxRelativeOffset {
            opcode: 0xf1,
            offset: -1,
        }),
        MdxCommand::Extended(MdxExtendedCommand::Unknown(MdxExtendedUnknownCommand {
            opcode: 0x0a,
            operand: Some(0xff),
        })),
        MdxCommand::Extended(MdxExtendedCommand::Unknown(MdxExtendedUnknownCommand {
            opcode: 7,
            operand: None,
        })),
        MdxCommand::Raw(MdxRawCommand { opcode: 0xe0 }),
    ];
    for command in valid {
        assert_eq!(
            command.try_to_mdx_bytes().unwrap(),
            command.to_mdx_bytes().unwrap()
        );
    }
}

#[test]
fn mdx_rest_uses_one_based_tick_length() {
    let rest = MdxRest::new(1).expect("one tick rest should be valid");
    assert_eq!(rest.opcode(), 0x00);

    let rest = MdxRest::new(0x80).expect("maximum encoded rest should be valid");
    assert_eq!(rest.opcode(), 0x7f);
    assert!(MdxRest::new(0).is_none());
    assert!(MdxRest::new(0x81).is_none());
}

#[test]
fn mdx_note_preserves_note_and_encodes_length() {
    let note = MdxNote::new(0x80, 1).expect("minimum note should be valid");
    assert_eq!(note.note, 0x80);
    assert_eq!(note.length_byte(), 0);

    let note = MdxNote::new(0xdf, 0x100).expect("maximum note should be valid");
    assert_eq!(note.length_byte(), 0xff);
    assert!(MdxNote::new(0x7f, 1).is_none());
    assert!(MdxNote::new(0xe0, 1).is_none());
}

#[test]
fn mdx_lfo_waveform_preserves_known_and_unknown_values() {
    let waveform = MdxLfoWaveform::from_raw(0x04);
    assert_eq!(waveform.raw(), 0x04);
    assert_eq!(waveform.base(), 0x00);
    assert!(waveform.has_extended_amplitude());
    assert_eq!(waveform, MdxLfoWaveform::Unknown(0x04));
    assert_eq!(
        MdxLfoWaveform::from_raw(0x7f),
        MdxLfoWaveform::Unknown(0x7f)
    );
}

#[test]
fn mdx_raw_command_rejects_note_and_rest_ranges() {
    assert!(MdxRawCommand::new(0xdf).is_none());
    assert!(MdxRawCommand::new(0xe0).is_some());
}

#[test]
fn mdx_command_round_trips_opm_register_write() {
    let bytes = [0xfe, 0x08, 0x7f];
    let (command, length) = parse_mdx_command(&bytes, 0).expect("parse command");

    assert_eq!(length, bytes.len());
    assert_eq!(
        command,
        MdxCommand::OpmRegisterWrite(MdxOpmRegisterWrite {
            register: 0x08,
            value: 0x7f,
        })
    );
    assert_eq!(command.to_mdx_bytes().unwrap(), bytes);
}

#[test]
fn mdx_f1_zero_is_end_of_track() {
    let (command, length) = parse_mdx_command(&[0xf1, 0x00], 0).expect("parse end command");

    assert_eq!(command, MdxCommand::EndOfTrack(MdxEndOfTrack));
    assert_eq!(command.to_mdx_bytes().unwrap(), [0xf1, 0x00]);
    assert_eq!(length, 2);
}

#[test]
fn mdx_pitch_lfo_configuration_uses_big_endian_words() {
    let bytes = [0xec, 0x02, 0x12, 0x34, 0xff, 0xfe];
    let (command, length) = parse_mdx_command(&bytes, 0).expect("parse pitch LFO");

    assert_eq!(length, bytes.len());
    assert_eq!(
        command,
        MdxCommand::PitchLfo(MdxPitchLfo::Configure {
            waveform: MdxLfoWaveform::Triangle,
            frequency: 0x1234,
            amplitude: -2,
        })
    );
    assert_eq!(command.to_mdx_bytes().unwrap(), bytes);
}

#[test]
fn mdx_lfo_enable_forms_are_two_bytes() {
    let cases = [
        (
            [0xea, 0x81],
            MdxCommand::OpmLfo(MdxOpmLfo::SetEnabled { enabled: true }),
        ),
        (
            [0xeb, 0x80],
            MdxCommand::VolumeLfo(MdxVolumeLfo::SetEnabled { enabled: false }),
        ),
        (
            [0xec, 0x81],
            MdxCommand::PitchLfo(MdxPitchLfo::SetEnabled { enabled: true }),
        ),
    ];

    for (bytes, expected) in cases {
        let (command, length) = parse_mdx_command(&bytes, 0).expect("parse LFO state");
        assert_eq!(length, 2);
        assert_eq!(command, expected);
        assert_eq!(command.to_mdx_bytes().unwrap(), bytes);
    }
}

#[test]
fn mdx_opm_lfo_configuration_preserves_all_operands() {
    let bytes = [0xea, 0x40, 0x12, 0x34, 0x56, 0x78];
    let (command, length) = parse_mdx_command(&bytes, 0).expect("parse OPM LFO");

    assert_eq!(length, bytes.len());
    assert_eq!(
        command,
        MdxCommand::OpmLfo(MdxOpmLfo::Configure {
            control: 0x40,
            lfrq: 0x12,
            pmd: 0x34,
            amd: 0x56,
            pms_ams: 0x78,
        })
    );
    assert_eq!(command.to_mdx_bytes().unwrap(), bytes);
}

#[test]
fn mdx_extended_commands_parse_known_subcommands() {
    let e6 = [0xe6, 0x01, 0x12, 0x34];
    let (command, length) = parse_mdx_command(&e6, 0).expect("parse extended2 command");
    assert_eq!(length, e6.len());
    assert_eq!(
        command,
        MdxCommand::Extended2(MdxExtended2Command::RelativeDetune { value: 0x1234 })
    );
    assert_eq!(command.to_mdx_bytes().unwrap(), e6);

    let e7 = [0xe7, 0x02, 1, 2, 3, 4, 5, 6];
    let (command, length) = parse_mdx_command(&e7, 0).expect("parse extended command");
    assert_eq!(length, e7.len());
    assert_eq!(
        command,
        MdxCommand::Extended(MdxExtendedCommand::Pcm8DirectDrive {
            data: [1, 2, 3, 4, 5, 6],
        })
    );
    assert_eq!(command.to_mdx_bytes().unwrap(), e7);
}

#[test]
fn mdx_known_commands_round_trip_as_a_stream() {
    let source = [
        0x00, // rest
        0x80, 0x01, // note
        0xe8, // PCM mode
        0xe9, 0x12, // LFO delay
        0xea, 0x40, 0x12, 0x34, 0x56, 0x78, // OPM LFO
        0xeb, 0x01, 0x00, 0x02, 0x00, // volume LFO
        0xec, 0x02, 0x00, 0x10, 0xff, 0xfe, // pitch LFO
        0xed, 0x03, // ADPCM/noise frequency
        0xee, // sync wait
        0xef, 0x01, // sync send
        0xf0, 0x02, // key-on delay
        0xf1, 0x00, // end of track
        0xf2, 0xff, 0xfe, // portamento
        0xf3, 0x00, 0x02, // detune
        0xf4, 0x00, 0x04, // loop escape
        0xf5, 0xff, 0xfc, // loop end
        0xf6, 0x03, 0x00, // loop start
        0xf7, // key-off disable
        0xf8, 0x7f, // gate
        0xf9, // volume up
        0xfa, // volume down
        0xfb, 0x20, // volume
        0xfc, 0x01, // pan
        0xfd, 0x02, // voice/PCM bank
        0xfe, 0x08, 0x7f, // OPM register write
        0xff, 0x06, // tempo
        0xe6, 0x00, // extended2 error
        0xe6, 0x01, 0x12, 0x34, // relative detune
        0xe6, 0x02, 0xfe, // transpose
        0xe6, 0x03, 0x02, // relative transpose
        0xe7, 0x00, // extended error
        0xe7, 0x01, 0x10, // fadeout
        0xe7, 0x02, 1, 2, 3, 4, 5, 6, // PCM8 direct drive
        0xe7, 0x03, 0x01, // key-off
        0xe7, 0x04, 0x02, // channel control
        0xe7, 0x05, 0x03, // add note length
        0xe7, 0x06, 0x04, // set flag
        0xe7, 0x0a, 0x05, // known one-byte payload
        0xf1, 0x00,
    ];

    let mut offset = 0;
    let mut rebuilt = Vec::new();
    while offset < source.len() {
        let (command, length) = parse_mdx_command(&source, offset).expect("parse MDX command");
        assert!(length > 0);
        rebuilt.extend(command.to_mdx_bytes().expect("serialize MDX command"));
        offset += length;
    }

    assert_eq!(offset, source.len());
    assert_eq!(rebuilt, source);
}

#[test]
fn mdx_header_round_trips_a_nine_track_file() {
    let mut bytes = b"TITLE\r\n\x1aexample.pdx\0".to_vec();
    bytes.extend_from_slice(&0x0024u16.to_be_bytes());
    bytes.extend_from_slice(&0x0040u16.to_be_bytes());
    bytes.extend_from_slice(&0xffffu16.to_be_bytes());
    bytes.extend_from_slice(&[0x00, 0x10, 0x00, 0x20, 0x00, 0x30, 0x00, 0x40]);
    bytes.extend_from_slice(&[0x00, 0x50, 0x00, 0x60, 0x00, 0x70]);

    let (header, base_offset) = parse_mdx_header(&bytes).expect("parse MDX header");

    assert_eq!(base_offset, 20);
    assert_eq!(header.title, "TITLE");
    assert_eq!(header.pdx_name.as_deref(), Some("example.pdx"));
    assert_eq!(header.tone_data_offset, 0x0024);
    assert_eq!(header.track_count(), 9);
    assert_eq!(header.track_offsets[0], Some(0x0040));
    assert_eq!(header.track_offsets[1], None);
    assert_eq!(header.tone_data_position(), Some(0x0038));
    assert_eq!(header.track_position(0), Some(0x0054));
    assert_eq!(header.to_bytes(), bytes);
}

#[test]
fn mdx_header_detects_sixteen_tracks_from_pcm_mode_marker() {
    let mut bytes = b"TITLE\r\n\x1a\0".to_vec();
    bytes.extend_from_slice(&0x0024u16.to_be_bytes());
    bytes.extend_from_slice(&0x0040u16.to_be_bytes());
    bytes.extend(iter::repeat_n(0x00, 30));
    bytes.resize(9 + 0x0040 + 1, 0);
    bytes[9 + 0x0040] = 0xe8;

    let (header, _) = parse_mdx_header(&bytes).expect("parse MDX header");

    assert_eq!(header.track_count(), 16);
    assert_eq!(header.track_offsets.len(), 16);
}

#[test]
fn mdx_header_rejects_missing_delimiters() {
    assert!(parse_mdx_header(b"TITLE").is_err());
    assert!(parse_mdx_header(b"TITLE\r\n\x1aPDX").is_err());
}

#[test]
fn mdx_document_parses_tracks_and_builds_absolute_sourcemap() {
    let mut bytes = b"TITLE\r\n\x1a\0".to_vec();
    bytes.extend_from_slice(&0u16.to_be_bytes());
    bytes.extend_from_slice(&0x0014u16.to_be_bytes());
    bytes.extend(iter::repeat_n(0xffffu16, 8).flat_map(u16::to_be_bytes));
    bytes.extend_from_slice(&[0x00, 0xf1, 0x00]);

    let document = MdxDocument::parse(&bytes).expect("parse MDX document");

    assert_eq!(document.tracks.len(), 9);
    assert_eq!(document.tracks[0].len(), 2);
    assert!(document.tracks[1].is_empty());
    assert_eq!(document.sourcemap().unwrap()[0], vec![(29, 1), (30, 2)]);
}

#[test]
fn mdx_document_sourcemap_matches_serialized_layout_after_edits() {
    let mut builder = MdxBuilder::new();
    builder
        .set_title("TITLE")
        .add_mdx_command(0, MdxRest { ticks: 1 });
    let mut document = builder.finalize().expect("finalize MDX document");

    document.header.title = "A longer title".to_string();
    document.tracks[0].insert(1, MdxCommand::Rest(MdxRest { ticks: 2 }));

    let source_map = document.sourcemap().unwrap();
    let reparsed =
        MdxDocument::parse(&document.to_bytes().unwrap()).expect("parse serialized edits");

    assert_eq!(reparsed.sourcemap().unwrap(), source_map);
}

#[test]
fn mdx_track_ends_at_next_track_offset_without_end_command() {
    let mut bytes = b"TITLE\r\n\x1a\0".to_vec();
    bytes.extend_from_slice(&0u16.to_be_bytes());
    bytes.extend_from_slice(&0x0014u16.to_be_bytes());
    bytes.extend_from_slice(&0x0015u16.to_be_bytes());
    bytes.extend(iter::repeat_n(0xffffu16, 7).flat_map(u16::to_be_bytes));
    bytes.extend_from_slice(&[0x00, 0xf1, 0x00]);

    let document = MdxDocument::parse(&bytes).expect("parse boundary-terminated tracks");

    assert_eq!(
        document.tracks[0],
        vec![MdxCommand::Rest(MdxRest { ticks: 1 })]
    );
    assert_eq!(
        document.tracks[1],
        vec![MdxCommand::EndOfTrack(MdxEndOfTrack)]
    );
    assert_eq!(document.to_bytes().unwrap(), bytes);
}

#[test]
fn mdx_builder_finalizes_tracks_and_serializes_them() {
    let mut builder = MdxBuilder::new();
    builder
        .set_title_bytes(b"BUILT".to_vec())
        .set_pdx_name_bytes(Some(b"example.pdx".to_vec()))
        .add_mdx_command(0, MdxCommand::Rest(MdxRest { ticks: 1 }))
        .add_mdx_command(1, MdxCommand::VolumeUp(MdxVolumeUp));

    let document = builder.finalize().unwrap();
    assert!(matches!(
        document.tracks[0].last(),
        Some(MdxCommand::EndOfTrack(_))
    ));
    assert!(matches!(
        document.tracks[1].last(),
        Some(MdxCommand::EndOfTrack(_))
    ));

    let bytes = document.to_bytes().unwrap();
    let reparsed = MdxDocument::parse(&bytes).expect("parse serialized MDX document");
    assert_eq!(reparsed.tracks, document.tracks);
    assert_eq!(reparsed.header.title, "BUILT");
    assert_eq!(reparsed.header.pdx_name.as_deref(), Some("example.pdx"));
}

#[test]
fn mdx_document_rejects_commands_crossing_track_boundaries() {
    for command_bytes in [vec![0xf1], vec![0xf1, 0xff], vec![0x80], vec![0xfe, 0x08]] {
        let mut bytes = b"TITLE\r\n\x1a\0".to_vec();
        bytes.extend_from_slice(&0u16.to_be_bytes());
        bytes.extend_from_slice(&0x0014u16.to_be_bytes());
        bytes.extend_from_slice(&(0x0014 + command_bytes.len() as u16).to_be_bytes());
        bytes.extend(iter::repeat_n(0xffffu16, 7).flat_map(u16::to_be_bytes));
        bytes.extend_from_slice(&command_bytes);
        bytes.extend_from_slice(&[0x00, 0xf1, 0x00]);

        assert!(
            MdxDocument::parse(&bytes).is_err(),
            "accepted a command crossing a track boundary: {command_bytes:?}"
        );
    }
}

#[test]
fn mdx_document_rejects_end_commands_crossing_tone_boundaries() {
    for command_bytes in [vec![0xf1], vec![0xf1, 0xff]] {
        let mut bytes = b"TITLE\r\n\x1a\0".to_vec();
        bytes.extend_from_slice(&(0x0014 + command_bytes.len() as u16).to_be_bytes());
        bytes.extend_from_slice(&0x0014u16.to_be_bytes());
        bytes.extend(iter::repeat_n(0xffffu16, 8).flat_map(u16::to_be_bytes));
        bytes.extend_from_slice(&command_bytes);
        bytes.extend_from_slice(&[0; MdxTone::BYTE_LENGTH]);

        assert!(MdxDocument::parse(&bytes).is_err());
    }
}

#[test]
fn mdx_document_rejects_track_end_outside_file() {
    let mut bytes = b"TITLE\r\n\x1a\0".to_vec();
    bytes.extend_from_slice(&0u16.to_be_bytes());
    bytes.extend_from_slice(&0x0014u16.to_be_bytes());
    bytes.extend_from_slice(&0x0100u16.to_be_bytes());
    bytes.extend(iter::repeat_n(0xffffu16, 7).flat_map(u16::to_be_bytes));
    bytes.extend_from_slice(&[0x00, 0xf1, 0x00]);

    assert!(MdxDocument::parse(&bytes).is_err());
}

#[test]
fn mdx_builder_accepts_last_representable_track_offset() {
    let mut builder = MdxBuilder::new();
    builder
        .set_track(0, vec![MdxCommand::Rest(MdxRest { ticks: 1 }); 65_512])
        .add_mdx_command(1, MdxRest { ticks: 1 });

    let document = builder.finalize().expect("offset 0xfffe is representable");
    assert_eq!(document.header.track_offsets[1], Some(0xfffe));
    let reparsed =
        MdxDocument::parse(&document.to_bytes().unwrap()).expect("parse boundary offset");
    assert_eq!(reparsed.tracks, document.tracks);
}

#[test]
fn mdx_builder_rejects_reserved_and_overflowing_track_offsets() {
    for rest_count in [65_513, 65_514] {
        let mut builder = MdxBuilder::new();
        builder
            .set_track(0, vec![MdxCommand::Rest(MdxRest { ticks: 1 }); rest_count])
            .add_mdx_command(1, MdxRest { ticks: 1 });

        assert!(
            matches!(
                builder.finalize(),
                Err(soundlog::ParseError::DataInconsistency(_))
            ),
            "accepted an unrepresentable track offset after {rest_count} rests"
        );
    }
}

#[test]
fn mdx_builder_checks_tone_offset_limit() {
    let tone = MdxTone::from_bytes(&[0; MdxTone::BYTE_LENGTH]).unwrap();
    for rest_count in [65_486, 65_487] {
        let mut builder = MdxBuilder::new();
        builder
            .append_tone(tone.clone())
            .set_track(0, vec![MdxCommand::Rest(MdxRest { ticks: 1 }); rest_count]);

        let result = builder.finalize();
        if rest_count == 65_486 {
            let document = result.expect("tone offset 0xffff is representable");
            assert_eq!(document.header.tone_data_offset, 0xffff);
            let bytes = document.to_bytes().expect("serialize boundary offset");
            assert!(bytes.len() > usize::from(u16::MAX));
            let reparsed = MdxDocument::parse(&bytes).expect("parse boundary tone offset");
            assert_eq!(reparsed.tracks, document.tracks);
            assert_eq!(reparsed.tone_bank, document.tone_bank);
        } else {
            assert!(matches!(
                result,
                Err(soundlog::ParseError::DataInconsistency(_))
            ));
        }
    }
}

#[test]
fn mdx_header_reports_missing_terminators() {
    assert!(matches!(
        soundlog::mdx::header::parse_mdx_header(b"title"),
        Err(soundlog::ParseError::MissingTerminator { field: "MDX title" })
    ));
    assert!(matches!(
        soundlog::mdx::header::parse_mdx_header(b"title\r\n\x1apdx"),
        Err(soundlog::ParseError::MissingTerminator {
            field: "MDX PDX filename"
        })
    ));
}

#[test]
fn mdx_conversion_propagates_jump_layout_errors() {
    let mut mdx = MdxBuilder::new().finalize().unwrap();
    mdx.tracks[0] = vec![MdxCommand::Rest(MdxRest { ticks: 1 }); 65_536];
    mdx.tracks[8] = vec![
        MdxCommand::Jump(MdxRelativeOffset {
            opcode: 0xf1,
            offset: 0,
        }),
        MdxCommand::EndOfTrack(MdxEndOfTrack),
    ];
    let package = MdxPackage { mdx, pdx: None };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    assert!(matches!(
        to_vgm_document(&package, &options),
        Err(MdxConvertError::InvalidDocument(_))
    ));
    let diagnostic = soundlog::mdx::convert::to_vgm_document_with_diagnostics(&package, &options);
    assert!(matches!(
        diagnostic,
        Err(soundlog::mdx::convert::MdxPlaybackCheckError::Conversion {
            error: MdxConvertError::InvalidDocument(_),
            track: Some(8),
            command_index: Some(0),
        })
    ));
    let generator = to_vgm_stream_generator(package, options).unwrap();
    let mut stream = VgmStream::from_generator(generator);
    let error = stream.find_map(Result::err).expect("MDX conversion error");
    assert!(matches!(
        &error,
        soundlog::ParseError::GeneratorError(source)
            if matches!(source.downcast_ref::<MdxConvertError>(), Some(MdxConvertError::InvalidDocument(_)))
    ));
    let source = std::error::Error::source(&error).expect("MDX source error");
    assert!(source.downcast_ref::<MdxConvertError>().is_some());
}

#[test]
fn mdx_document_rejects_unrepresentable_track_offsets_after_edits() {
    for compressed in [false, true] {
        for rest_count in [65_513, 65_514] {
            let mut builder = MdxBuilder::new();
            builder.set_lz_compressed(compressed);
            let mut document = builder.finalize().unwrap();
            document.tracks[0] = vec![MdxCommand::Rest(MdxRest { ticks: 1 }); rest_count];
            document.tracks[0].push(MdxCommand::EndOfTrack(MdxEndOfTrack));
            document.tracks[1] = vec![MdxCommand::EndOfTrack(MdxEndOfTrack)];

            assert!(matches!(
                document.to_bytes(),
                Err(soundlog::ParseError::DataInconsistency(_))
            ));
            assert!(matches!(
                document.sourcemap(),
                Err(soundlog::ParseError::DataInconsistency(_))
            ));
        }
    }
}

#[test]
fn mdx_document_checks_tone_offset_limit_after_track_edits() {
    let tone = MdxTone::from_bytes(&[0; MdxTone::BYTE_LENGTH]).unwrap();
    for rest_count in [65_513, 65_514] {
        let mut builder = MdxBuilder::new();
        builder
            .append_tone(tone.clone())
            .add_mdx_command(0, MdxRest { ticks: 1 });
        let mut document = builder.finalize().unwrap();
        document.tracks[0] = vec![MdxCommand::Rest(MdxRest { ticks: 1 }); rest_count];
        document.tracks[0].push(MdxCommand::EndOfTrack(MdxEndOfTrack));

        let result = document.to_bytes();
        if rest_count == 65_513 {
            let bytes = result.expect("tone offset 0xffff is representable after edits");
            let reparsed = MdxDocument::parse(&bytes).expect("parse edited boundary layout");
            assert_eq!(reparsed.header.tone_data_offset, 0xffff);
            assert_eq!(reparsed.tracks, document.tracks);
            assert_eq!(reparsed.tone_bank, document.tone_bank);
        } else {
            assert!(matches!(
                result,
                Err(soundlog::ParseError::DataInconsistency(_))
            ));
        }
    }
}

#[test]
fn mdx_document_serializes_direct_header_field_edits() {
    let mut builder = MdxBuilder::new();
    builder
        .set_title("ORIGINAL")
        .set_pdx_name(Some("original.pdx"));
    let mut document = MdxDocument::parse(&builder.finalize().unwrap().to_bytes().unwrap())
        .expect("parse built MDX document");

    document.header.title = "EDITED".to_string();
    document.header.pdx_name = Some("edited.pdx".to_string());

    let reparsed =
        MdxDocument::parse(&document.to_bytes().unwrap()).expect("parse edited MDX document");
    assert_eq!(reparsed.header.title, "EDITED");
    assert_eq!(reparsed.header.pdx_name.as_deref(), Some("edited.pdx"));
}

#[test]
fn mdx_builder_round_trips_extended_tracks() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(9, MdxRest { ticks: 1 });

    let document = builder.finalize().unwrap();
    assert_eq!(document.tracks.len(), 16);
    assert!(matches!(
        document.tracks[0].first(),
        Some(MdxCommand::PcmMode(_))
    ));

    let reparsed =
        MdxDocument::parse(&document.to_bytes().unwrap()).expect("parse extended MDX document");
    assert_eq!(reparsed.tracks.len(), 16);
    assert_eq!(reparsed.tracks[9], document.tracks[9]);
}

#[test]
fn mdx_builder_keeps_empty_tracks_absent() {
    let mut builder = MdxBuilder::new();
    builder.set_track(9, Vec::new());

    let document = builder.finalize().unwrap();
    assert!(document.tracks[1].is_empty());
    assert!(document.header.track_offsets[1].is_none());
    assert!(document.header.track_offsets[9].is_none());

    let reparsed =
        MdxDocument::parse(&document.to_bytes().unwrap()).expect("parse extended MDX document");
    assert!(reparsed.tracks[1].is_empty());
    assert!(reparsed.tracks[9].is_empty());
}

#[test]
fn mdx_builder_rejects_track_indices_above_extended_layout() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(16, MdxRest { ticks: 1 });

    let error = builder.finalize().expect_err("track 16 should be rejected");
    assert!(matches!(error, soundlog::ParseError::DataInconsistency(_)));
}

#[test]
fn mdx_builder_serializes_lfo_waveform_enums() {
    let pitch_lfo = MdxPitchLfo::Configure {
        waveform: MdxLfoWaveform::Triangle,
        frequency: 0x1234,
        amplitude: -2,
    };
    let volume_lfo = MdxVolumeLfo::Configure {
        waveform: MdxLfoWaveform::RandomNoise,
        frequency: 0x0040,
        amplitude: 0x0020,
    };

    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, pitch_lfo)
        .add_mdx_command(0, volume_lfo);

    let document = builder.finalize().unwrap();
    assert_eq!(
        document.tracks[0],
        vec![
            MdxCommand::PitchLfo(pitch_lfo),
            MdxCommand::VolumeLfo(volume_lfo),
            MdxCommand::EndOfTrack(MdxEndOfTrack),
        ]
    );

    let reparsed =
        MdxDocument::parse(&document.to_bytes().unwrap()).expect("parse serialized LFO commands");
    assert_eq!(reparsed.tracks, document.tracks);
}

#[test]
fn mdx_builder_encodes_string_metadata_as_shift_jis() {
    let mut builder = MdxBuilder::new();
    builder.set_title("テスト").set_pdx_name(Some("音色.pdx"));

    let document = builder.finalize().unwrap();
    let reparsed =
        MdxDocument::parse(&document.to_bytes().unwrap()).expect("parse serialized metadata");

    assert_eq!(reparsed.header.title, "テスト");
    assert_eq!(reparsed.header.pdx_name.as_deref(), Some("音色.pdx"));
}

#[test]
fn mdx_builder_serializes_tone_bank_after_tracks() {
    let tone = MdxTone {
        voice_number: 3,
        con: 1,
        fl: 4,
        op: 0x0f,
        operators: [MdxOperator {
            ar: 0,
            dr: 0,
            sr: 0,
            rr: 0,
            sl: 0,
            ol: 0x10,
            ks: 0,
            ml: 0,
            dt1: 1,
            dt2: 0,
            ame: 0,
        }; 4],
    };
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(tone.clone())
        .add_mdx_command(0, MdxVolumeUp);

    let document = builder.finalize().unwrap();
    let bytes = document.to_bytes().unwrap();
    let tone_position = document.header.tone_data_position().unwrap();
    let track_position = document.header.track_position(0).unwrap();
    let track_length = document.tracks[0]
        .iter()
        .map(|command| command.to_mdx_bytes().unwrap().len())
        .sum::<usize>();
    assert_eq!(tone_position, track_position + track_length);
    let reparsed = MdxDocument::parse(&bytes).expect("parse built tone bank");

    assert_eq!(reparsed.tone_bank.tones, vec![tone]);
    assert_eq!(reparsed.tracks, document.tracks);
}

#[test]
fn mdx_tone_definition_matches_mml_parameter_order() {
    let tone = MdxTone {
        voice_number: 1,
        con: 2,
        fl: 7,
        op: 15,
        operators: [
            MdxOperator {
                ar: 28,
                dr: 4,
                sr: 0,
                rr: 5,
                sl: 1,
                ol: 37,
                ks: 2,
                ml: 1,
                dt1: 7,
                dt2: 0,
                ame: 0,
            },
            MdxOperator {
                ar: 22,
                dr: 9,
                sr: 1,
                rr: 2,
                sl: 1,
                ol: 47,
                ks: 2,
                ml: 12,
                dt1: 0,
                dt2: 0,
                ame: 0,
            },
            MdxOperator {
                ar: 29,
                dr: 4,
                sr: 3,
                rr: 6,
                sl: 1,
                ol: 37,
                ks: 1,
                ml: 3,
                dt1: 3,
                dt2: 0,
                ame: 0,
            },
            MdxOperator {
                ar: 15,
                dr: 7,
                sr: 0,
                rr: 5,
                sl: 10,
                ol: 0,
                ks: 2,
                ml: 1,
                dt1: 0,
                dt2: 0,
                ame: 1,
            },
        ],
    };

    let expected = [
        0x01, 0x3a, 0x0f, // voice, CON/FL, OP
        0x71, 0x0c, 0x33, 0x01, // DT1/ML
        0x25, 0x2f, 0x25, 0x00, // OL
        0x9c, 0x96, 0x5d, 0x8f, // KS/AR
        0x04, 0x09, 0x04, 0x87, // AME/DR
        0x00, 0x01, 0x03, 0x00, // DT2/SR
        0x15, 0x12, 0x16, 0xa5, // SL/RR
    ];

    assert_eq!(tone.to_bytes(), expected);
    assert_eq!(MdxTone::from_bytes(&expected), Some(tone));
}

#[test]
fn mdx_document_parses_lz_compressed_body() {
    let mut builder = MdxBuilder::new();
    builder
        .set_title_bytes(b"COMPRESSED".to_vec())
        .add_mdx_command(0, MdxCommand::VolumeUp(MdxVolumeUp));
    let original = builder.finalize().unwrap().to_bytes().unwrap();
    let (_, body_start) = parse_mdx_header(&original).expect("parse original header");

    let mut compressed = original[..body_start].to_vec();
    compressed.extend_from_slice(&[0x7f, 0xff, 0xff, 0x4c]);
    compressed.extend_from_slice(&encode_lz(&original[body_start..]));

    let document = MdxDocument::parse(&compressed).expect("parse compressed MDX");
    assert_eq!(document.header.title, "COMPRESSED");
    assert_eq!(document.to_bytes().unwrap(), original);
}

#[test]
fn mdx_builder_can_enable_lz_compression() {
    let mut builder = MdxBuilder::new();
    builder
        .set_title_bytes(b"BUILDER LZ".to_vec())
        .set_lz_compressed(true)
        .add_mdx_command(0, MdxCommand::VolumeUp(MdxVolumeUp));
    let document = builder.finalize().unwrap();
    let compressed = document.to_bytes().unwrap();

    assert!(
        compressed
            .windows(4)
            .any(|window| window == [0x7f, 0xff, 0xff, 0x4c])
    );
    let reparsed = MdxDocument::parse(&compressed).expect("parse builder-compressed MDX");
    assert_eq!(reparsed.header.title, "BUILDER LZ");
    assert_eq!(reparsed.tracks, document.tracks);
    assert!(
        !reparsed
            .to_bytes()
            .unwrap()
            .windows(4)
            .any(|window| window == [0x7f, 0xff, 0xff, 0x4c])
    );
}

#[test]
fn pdx_document_parses_and_round_trips_fixtures() {
    let asset_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mdx");
    let mut paths = fs::read_dir(&asset_dir)
        .expect("read PDX asset directory")
        .map(|entry| entry.expect("read PDX asset directory entry").path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pdx"))
        })
        .collect::<Vec<_>>();
    paths.sort();

    assert!(!paths.is_empty(), "PDX fixtures should be present");
    for path in paths {
        let bytes = fs::read(&path).expect("read PDX fixture");
        let document = PdxDocument::parse(&bytes)
            .unwrap_or_else(|error| panic!("parse {}: {error:?}", path.display()));
        assert_eq!(
            document.to_bytes(),
            bytes,
            "round-trip failed for {}",
            path.display()
        );
        let first_sample = document.banks.iter().enumerate().find_map(|(bank, data)| {
            data.entries
                .iter()
                .enumerate()
                .find_map(|(note, sample)| sample.map(|_| (bank, note)))
        });
        let Some((bank, note)) = first_sample else {
            panic!("fixture has no valid samples: {}", path.display());
        };
        assert!(document.sample_bytes(bank, note).is_some());

        let rebuilt = PdxBuilder::from_document(&document)
            .unwrap_or_else(|error| panic!("build {}: {error:?}", path.display()))
            .finalize();
        let reparsed = PdxDocument::parse(&rebuilt.to_bytes())
            .unwrap_or_else(|error| panic!("reparse rebuilt {}: {error:?}", path.display()));
        assert_eq!(reparsed.banks.len(), document.banks.len());
        for bank in 0..document.banks.len() {
            for note in 0..96 {
                assert_eq!(
                    reparsed.sample_bytes(bank, note),
                    document.sample_bytes(bank, note),
                    "sample round-trip failed for {} bank {} note {}",
                    path.display(),
                    bank,
                    note
                );
            }
        }
    }
}

#[test]
fn pdx_document_sourcemap_covers_bank_tables_and_sample_data() {
    let mut builder = PdxBuilder::new();
    builder
        .set_sample(1, 3, b"PCM1".to_vec())
        .expect("set sample in second bank");
    let document = builder.finalize();

    let sourcemap = document.sourcemap();
    assert_eq!(sourcemap.len(), 2);
    assert_eq!(sourcemap[0].table_range, (0x000, 0x300));
    assert_eq!(sourcemap[1].table_range, (0x300, 0x300));
    assert_eq!(sourcemap[1].entries.len(), 96);
    assert_eq!(sourcemap[1].entries[2].table_entry_range, (0x310, 8));
    assert_eq!(sourcemap[1].entries[2].sample_range, None);
    assert_eq!(sourcemap[1].entries[3].table_entry_range, (0x318, 8));
    assert_eq!(sourcemap[1].entries[3].sample_range, Some((0x600, 4)));
}

#[test]
#[ignore = "explicitly regenerates committed MDX fixtures"]
fn regenerate_mdx_fixtures() {
    let asset_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mdx");
    for filename in ["mdx_fm_loop.mdx", "mdx_pcm_reference.mdx"] {
        let path = asset_dir.join(filename);
        let source = fs::read(&path).unwrap_or_else(|error| panic!("read {filename}: {error}"));
        let document = MdxDocument::parse(&source)
            .unwrap_or_else(|error| panic!("parse {filename}: {error:?}"));

        let mut builder = MdxBuilder::new();
        builder
            .set_title(&document.header.title)
            .set_pdx_name(document.header.pdx_name.as_deref());
        for tone in document.tone_bank.tones.iter().cloned() {
            builder.append_tone(tone);
        }
        for (track, commands) in document.tracks.iter().enumerate() {
            let mut commands = commands.clone();
            if matches!(commands.last(), Some(MdxCommand::EndOfTrack(_))) {
                commands.pop();
            }
            if !commands.is_empty() {
                builder.set_track(track, commands);
            }
        }

        let rebuilt = builder
            .finalize()
            .unwrap_or_else(|error| panic!("finalize {filename}: {error:?}"));
        fs::write(&path, rebuilt.to_bytes().unwrap())
            .unwrap_or_else(|error| panic!("write {filename}: {error}"));
    }
}

#[test]
fn pdx_document_round_trips_lz_compressed_data() {
    let mut decoded = vec![0u8; 0x300 + 8 + 4];
    decoded[0..4].copy_from_slice(&0x308u32.to_be_bytes());
    decoded[4..8].copy_from_slice(&4u32.to_be_bytes());
    decoded[0x308..].copy_from_slice(b"PCM1");

    let mut compressed = vec![0x7f, 0xff, 0xff, 0x4c];
    compressed.extend_from_slice(&encode_lz(&decoded));
    let document = PdxDocument::parse(&compressed).expect("parse compressed PDX");

    assert!(document.is_compressed());
    assert_eq!(document.to_bytes(), compressed);
    assert_eq!(document.sample_bytes(0, 0), Some(&b"PCM1"[..]));
    assert_eq!(
        document.sourcemap()[0].entries[0].sample_range,
        Some((0x308, 4))
    );
}

#[test]
fn pdx_document_grows_lz_decode_buffer_past_initial_capacity() {
    let sample_size = 64 * 1024 + 1;
    let mut decoded = vec![0u8; 0x300 + sample_size];
    decoded[0..4].copy_from_slice(&0x300u32.to_be_bytes());
    decoded[4..8].copy_from_slice(&(sample_size as u32).to_be_bytes());
    decoded[0x300 + sample_size - 1] = 0x5a;

    let mut compressed = vec![0x7f, 0xff, 0xff, 0x4c];
    compressed.extend_from_slice(&encode_lz(&decoded));
    let document = PdxDocument::parse(&compressed).expect("parse expanded PDX");

    assert_eq!(document.decoded_bytes(), decoded);
    assert_eq!(document.sample_bytes(0, 0).unwrap().len(), sample_size);
    assert_eq!(document.sample_bytes(0, 0).unwrap().last(), Some(&0x5a));
}

#[test]
fn pdx_document_grows_lz_decode_buffer_past_previous_limit() {
    let sample = vec![0x5a; 300 * 1024];
    let mut builder = PdxBuilder::new();
    builder
        .set_sample(0, 0, sample.clone())
        .expect("set large PDX sample")
        .set_lz_compressed(true);
    let document = builder.finalize();
    let compressed = document.to_bytes();

    let reparsed = PdxDocument::parse(&compressed).expect("parse PDX larger than 256 KiB");

    assert_eq!(reparsed.decoded_bytes(), document.decoded_bytes());
    assert_eq!(reparsed.sample_bytes(0, 0), Some(sample.as_slice()));
}

#[test]
fn pdx_document_owned_parse_round_trips_without_retaining_input() {
    let mut decoded = vec![0u8; 0x300 + 8 + 4];
    decoded[0..4].copy_from_slice(&0x308u32.to_be_bytes());
    decoded[4..8].copy_from_slice(&4u32.to_be_bytes());
    decoded[0x308..].copy_from_slice(b"PCM1");

    let mut compressed = vec![0x7f, 0xff, 0xff, 0x4c];
    compressed.extend_from_slice(&encode_lz(&decoded));
    let document = PdxDocument::parse_owned(compressed.clone()).expect("parse owned PDX");

    assert_eq!(document.to_bytes(), compressed);
    assert_eq!(document.decoded_bytes(), decoded);
    assert_eq!(document.sample_bytes(0, 0), Some(&b"PCM1"[..]));
}

#[test]
fn pdx_document_rejects_sample_ranges_outside_the_file() {
    let mut bytes = vec![0u8; 0x300 + 4];
    bytes[0..4].copy_from_slice(&0x300u32.to_be_bytes());
    bytes[4..8].copy_from_slice(&8u32.to_be_bytes());

    assert!(PdxDocument::parse(&bytes).is_err());
}

#[test]
fn pdx_builder_rebuilds_multi_bank_tables() {
    let mut builder = PdxBuilder::new();
    builder
        .set_sample(0, 2, b"BANK0".to_vec())
        .expect("set bank 0 sample")
        .set_sample(1, 3, b"BANK1".to_vec())
        .expect("set bank 1 sample")
        .set_lz_compressed(true);

    assert!(PdxBuilder::new().set_sample(32, 0, Vec::new()).is_err());
    assert!(PdxBuilder::new().set_sample(0, 96, Vec::new()).is_err());

    let document = builder.finalize();
    assert!(document.is_compressed());
    assert_eq!(document.sample_bytes(0, 2), Some(&b"BANK0"[..]));
    assert_eq!(document.sample_bytes(1, 3), Some(&b"BANK1"[..]));

    let reparsed = PdxDocument::parse(&document.to_bytes()).expect("parse built PDX");
    assert_eq!(reparsed.decoded_bytes(), document.decoded_bytes());
    assert_eq!(reparsed.sample_bytes(0, 2), Some(&b"BANK0"[..]));
    assert_eq!(reparsed.sample_bytes(1, 3), Some(&b"BANK1"[..]));
}

#[test]
fn mdx_package_keeps_mdx_and_optional_pdx_separate() {
    let mdx_bytes = b"TITLE\r\n\x1aexample.pdx\0".to_vec();
    let mut complete_mdx = mdx_bytes;
    complete_mdx.extend_from_slice(&0u16.to_be_bytes());
    complete_mdx.extend_from_slice(&0xffffu16.to_be_bytes());
    complete_mdx.extend(iter::repeat_n(0xffffu16, 8).flat_map(u16::to_be_bytes));

    let pdx_bytes = vec![0; 0x300];
    let package = MdxPackage::parse(&complete_mdx, Some(&pdx_bytes)).expect("parse package");

    assert_eq!(package.pdx_name(), Some("example.pdx"));
    assert_eq!(package.to_mdx_bytes().unwrap(), complete_mdx);
    assert_eq!(package.to_pdx_bytes(), Some(pdx_bytes));

    let without_pdx = MdxPackage::parse(&complete_mdx, None).expect("parse package without PDX");
    assert!(without_pdx.pdx.is_none());
    assert_eq!(without_pdx.to_mdx_bytes().unwrap(), complete_mdx);
}

#[test]
fn mdx_package_resolves_pcm_notes_to_pdx_entries() {
    for (extended, expected_bank, expected_bytes) in
        [(false, 0, &b"BANK0"[..]), (true, 1, &b"BANK1"[..])]
    {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(8, MdxVoiceOrPcmBank { value: 1 })
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x83,
                    length: 1,
                },
            );
        if extended {
            builder.add_mdx_command(15, MdxRest { ticks: 1 });
        }
        let mdx_bytes = builder.finalize().unwrap().to_bytes().unwrap();
        let mut pdx = PdxBuilder::new();
        pdx.set_sample(0, 3, b"BANK0".to_vec()).unwrap();
        pdx.set_sample(1, 3, b"BANK1".to_vec()).unwrap();
        let pdx_bytes = pdx.finalize().to_bytes();

        let package = MdxPackage::parse(&mdx_bytes, Some(&pdx_bytes)).unwrap();
        let references = package.pcm_references();
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].bank, expected_bank);
        assert_eq!(references[0].note, 3);
        assert_eq!(
            package.pcm_sample_bytes(&references[0]),
            Some(expected_bytes)
        );

        let without_pdx = MdxPackage::parse(&mdx_bytes, None).unwrap();
        let references = without_pdx.pcm_references();
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].bank, expected_bank);
        assert_eq!(references[0].note, 3);
        assert_eq!(references[0].sample, None);
    }
}

#[test]
fn mdx_package_decodes_a_resolved_pcm_reference() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(
        8,
        MdxNote {
            note: 0x80,
            length: 1,
        },
    );
    let mdx_bytes = builder.finalize().unwrap().to_bytes().unwrap();

    let mut pdx_builder = PdxBuilder::new();
    pdx_builder.set_sample(0, 0, vec![0x80, 0x7f]).unwrap();
    let package = MdxPackage::parse(&mdx_bytes, Some(&pdx_builder.finalize().to_bytes()))
        .expect("parse PCM package");
    let reference = package.pcm_references().pop().expect("PCM reference");

    assert_eq!(
        package.pcm_sample_bytes(&reference),
        Some(&[0x80, 0x7f][..])
    );
    assert_eq!(
        package.decode_pcm_reference(&reference, Pcm8aFormat::Pcm8),
        Ok(Some(vec![-2048, 2032]))
    );
}

#[test]
fn mdx_converter_emits_fm_initialization_and_rest_duration() {
    let mut builder = MdxBuilder::new();
    builder.add_mdx_command(0, MdxRest { ticks: 1 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert basic MDX to VGM");
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Ym2151Write(_, spec) if spec.register == 0x01 && spec.value == 0
    )));
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::WaitSamples(WaitSamples(value)) if *value > 0
    )));
}

#[test]
fn mdx_converter_treats_zero_loop_count_as_one_for_eager_and_lazy_paths() {
    let package = MdxPackage {
        mdx: MdxBuilder::new().finalize().unwrap(),
        pdx: None,
    };

    let zero_loop_count = MdxToVgmOptions {
        loop_count: Some(0),
        ..MdxToVgmOptions::default()
    };
    let one_loop_count = MdxToVgmOptions {
        loop_count: Some(1),
        ..MdxToVgmOptions::default()
    };
    let zero_document = to_vgm_document(&package, &zero_loop_count).unwrap();
    let one_document = to_vgm_document(&package, &one_loop_count).unwrap();
    assert_eq!(zero_document.commands, one_document.commands);
    assert!(to_vgm_stream_generator(package.clone(), zero_loop_count).is_ok());
    assert!(to_vgm_stream_generator(package, one_loop_count).is_ok());
}

#[test]
fn mdx_converter_reports_missing_fm_tone() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    assert_eq!(
        to_vgm_document(&package, &MdxToVgmOptions::default()),
        Err(MdxConvertError::MissingTone { voice: 0 })
    );
    let mut generator = to_vgm_stream_generator(package, MdxToVgmOptions::default())
        .expect("lazy generator should be created before playback");
    let error = loop {
        match generator.next_command() {
            Ok(Some(_)) => continue,
            Ok(None) => panic!("missing tone should fail before end of stream"),
            Err(error) => break error,
        }
    };
    assert_eq!(error.to_string(), "missing tone for voice 0");
}

#[test]
fn mdx_tone_lookup_uses_first_duplicate_after_document_edits_and_parsing() {
    let first = MdxTone {
        voice_number: 255,
        con: 7,
        fl: 2,
        op: 15,
        operators: [MdxOperator::default(); 4],
    };
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(first.clone())
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 255 })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(0, MdxVolume { value: 8 })
        .add_mdx_command(0, MdxRest { ticks: 1 });
    let reference = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let expected = to_vgm_document(&reference, &MdxToVgmOptions::default()).unwrap();
    let expected_stream = drain_finite_stream(VgmStream::from_document(expected.clone()));
    let mut edited = reference.clone();
    let mut filler = first.clone();
    filler.voice_number = 0;
    edited.mdx.tone_bank.tones.splice(0..0, vec![filler; 2048]);
    let mut duplicate = first;
    duplicate.con = 0;
    duplicate.operators[3].ol = 0x7f;
    edited.mdx.tone_bank.tones.push(duplicate);
    let parsed = MdxPackage::parse(&edited.mdx.to_bytes().unwrap(), None).unwrap();
    for package in [edited, parsed] {
        assert_eq!(
            to_vgm_document(&package, &MdxToVgmOptions::default())
                .unwrap()
                .commands,
            expected.commands
        );
        let generator =
            to_vgm_stream_generator(package.clone(), MdxToVgmOptions::default()).unwrap();
        assert_eq!(
            drain_finite_stream(VgmStream::from_generator(generator)),
            expected_stream
        );
        let mut missing = package;
        missing.mdx.tracks[0][0] = MdxVoiceOrPcmBank { value: 254 }.into();
        missing.mdx.tracks[0].insert(1, MdxVolume { value: 8 }.into());
        assert_eq!(
            to_vgm_document(&missing, &MdxToVgmOptions::default()).unwrap_err(),
            MdxConvertError::MissingTone { voice: 254 }
        );
        let mut generator = to_vgm_stream_generator(missing, MdxToVgmOptions::default()).unwrap();
        let error = loop {
            match generator.next_command() {
                Ok(Some(_)) => {}
                Ok(None) => panic!("missing tone should fail before end of stream"),
                Err(error) => break error,
            }
        };
        assert_eq!(
            error.source().unwrap().downcast_ref::<MdxConvertError>(),
            Some(&MdxConvertError::MissingTone { voice: 254 })
        );
    }
}

#[test]
fn mdx_converter_writes_ym2151_keycode_and_key_fraction() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x8c,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert note to VGM");
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Ym2151Write(_, spec) if spec.register == 0x28 && spec.value == 0x10
    )));
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Ym2151Write(_, spec) if spec.register == 0x30 && spec.value == 0x14
    )));
}

#[test]
fn mdx_converter_writes_raw_noise_control_operand() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxCommand::OpmRegisterWrite(MdxOpmRegisterWrite {
                register: 0x0f,
                value: 0x80,
            }),
        )
        .add_mdx_command(0, MdxAdpcmOrNoiseFrequency { value: 3 })
        .add_mdx_command(0, MdxAdpcmOrNoiseFrequency { value: 0x83 })
        .add_mdx_command(0, MdxAdpcmOrNoiseFrequency { value: 0xe5 })
        .add_mdx_command(0, MdxAdpcmOrNoiseFrequency { value: 0 })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("convert noise frequency update");
    let noise_register_values: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x0f => Some(spec.value),
            _ => None,
        })
        .collect();

    assert!(
        noise_register_values
            .windows(5)
            .any(|values| values == [0x80, 0x03, 0x83, 0xe5, 0x00])
    );
}

#[test]
fn mdx_converter_releases_sync_wait_with_sync_send() {
    let tone = MdxTone {
        voice_number: 0,
        con: 0,
        fl: 0,
        op: 0,
        operators: [MdxOperator::default(); 4],
    };
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(tone)
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(0, MdxCommand::SyncWait(soundlog::mdx::command::MdxSyncWait))
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(1, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            1,
            MdxCommand::SyncSend(soundlog::mdx::command::MdxSyncSend { value: 0 }),
        )
        .add_mdx_command(
            1,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(1, MdxRest { ticks: 1 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("convert synchronized tracks");
    let key_on_values: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x08 => Some(spec.value),
            _ => None,
        })
        .collect();

    assert!(key_on_values.contains(&0x40));
    assert!(key_on_values.contains(&0x41));
}

#[test]
fn mdx_converter_configures_opm_lfo_and_resets_it_on_key_on() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxCommand::OpmLfo(MdxOpmLfo::Configure {
                control: 0x40,
                lfrq: 0x12,
                pmd: 0x34,
                amd: 0x56,
                pms_ams: 0x07,
            }),
        )
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("convert OPM LFO configuration");
    let opm_writes: Vec<(u8, u8)> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) => Some((spec.register, spec.value)),
            _ => None,
        })
        .collect();

    assert!(opm_writes.contains(&(0x1b, 0x00)));
    assert!(opm_writes.contains(&(0x18, 0x12)));
    assert!(opm_writes.contains(&(0x19, 0x34)));
    assert!(opm_writes.contains(&(0x19, 0x56)));
    assert!(opm_writes.contains(&(0x38, 0x07)));
    assert!(
        opm_writes
            .windows(2)
            .any(|writes| writes == [(0x01, 0x02), (0x01, 0x00)])
    );
}

#[test]
fn mdx_converter_resets_volume_lfo_before_key_on() {
    for key_on_delay in [0, 2] {
        let mut builder = MdxBuilder::new();
        builder
            .append_tone(MdxTone {
                voice_number: 0,
                con: 0,
                fl: 0,
                op: 0,
                operators: [MdxOperator::default(); 4],
            })
            .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
            .add_mdx_command(
                0,
                MdxVolumeLfo::Configure {
                    waveform: MdxLfoWaveform::Sawtooth,
                    frequency: 64,
                    amplitude: 0x0100,
                },
            )
            .add_mdx_command(0, soundlog::mdx::command::MdxLfoDelay { value: 32 })
            .add_mdx_command(
                0,
                MdxNote {
                    note: 0x80,
                    length: 42,
                },
            )
            .add_mdx_command(
                0,
                soundlog::mdx::command::MdxKeyOnDelay {
                    value: key_on_delay,
                },
            )
            .add_mdx_command(
                0,
                MdxNote {
                    note: 0x81,
                    length: 40,
                },
            );
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        let document = to_vgm_document(&package, &MdxToVgmOptions::default())
            .expect("convert notes with volume LFO delay");
        let key_on_indices: Vec<_> = document
            .commands
            .iter()
            .enumerate()
            .filter_map(|(index, command)| {
                matches!(command, VgmCommand::Ym2151Write(_, spec)
                    if spec.register == 0x08 && spec.value == 0x40)
                .then_some(index)
            })
            .collect();
        assert_eq!(key_on_indices.len(), 2);
        let levels: Vec<_> = document.commands[key_on_indices[0] + 1..key_on_indices[1]]
            .iter()
            .filter_map(|command| match command {
                VgmCommand::Ym2151Write(_, spec) if spec.register == 0x78 => Some(spec.value),
                _ => None,
            })
            .collect();
        assert!(levels.iter().any(|&level| level > 0x15));
        assert_eq!(levels.last(), Some(&0x15), "key-on delay {key_on_delay}");
    }
}

#[test]
fn mdx_converter_applies_key_on_delay_and_gate_before_key_off() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxCommand::KeyOnDelay(soundlog::mdx::command::MdxKeyOnDelay { value: 2 }),
        )
        .add_mdx_command(
            0,
            MdxCommand::Gate(soundlog::mdx::command::MdxGate { value: 0 }),
        )
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 4,
            },
        )
        .add_mdx_command(0, MdxRest { ticks: 2 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert delayed key-on");
    let key_commands: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x08 => Some(spec.value),
            _ => None,
        })
        .collect();
    let key_on_index = document
        .commands
        .iter()
        .position(|command| {
            matches!(
                command,
                VgmCommand::Ym2151Write(_, spec) if spec.register == 0x08 && spec.value == 0x40
            )
        })
        .expect("delayed key-on should eventually be emitted");
    let waits_before_key_on = document.commands[..key_on_index]
        .iter()
        .filter(|command| matches!(command, VgmCommand::WaitSamples(_)))
        .count();

    assert!(waits_before_key_on >= 2);
    assert_eq!(key_commands, vec![0x40, 0x00]);
}

#[test]
fn mdx_converter_applies_transpose_and_detune_to_pitch_registers() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxCommand::Extended2(MdxExtended2Command::Transpose { value: 12 }),
        )
        .add_mdx_command(
            0,
            MdxCommand::Detune(soundlog::mdx::command::MdxSignedWord {
                opcode: 0xf3,
                offset: 1,
            }),
        )
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("convert transposed and detuned note");
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Ym2151Write(_, spec) if spec.register == 0x28 && spec.value == 0x10
    )));
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Ym2151Write(_, spec) if spec.register == 0x30 && spec.value == 0x18
    )));
}

#[test]
fn mdx_converter_reapplies_pan_register_when_voice_changes_algorithm() {
    // Register 0x20 combines pan with CON/FL, so switching to a voice with a
    // different algorithm must rewrite it even without a new Pan command.
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 3,
            fl: 0,
            op: 0x0f,
            operators: [MdxOperator::default(); 4],
        })
        .append_tone(MdxTone {
            voice_number: 1,
            con: 5,
            fl: 0,
            op: 0x0f,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxCommand::Pan(soundlog::mdx::command::MdxPan::Center))
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 1 })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert notes to VGM");
    let register_0x20_writes: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x20 => Some(spec.value),
            _ => None,
        })
        .collect();

    assert_eq!(
        register_0x20_writes,
        vec![0xc3, 0xc5],
        "register 0x20 must be rewritten with the new CON/FL on each voice change"
    );
}

#[test]
fn mdx_converter_applies_fm_volume_commands_to_carrier_level() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(0, MdxCommand::Volume(MdxVolume { value: 0 }))
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(0, MdxCommand::VolumeUp(MdxVolumeUp))
        .add_mdx_command(0, MdxCommand::VolumeDown(MdxVolumeDown));
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert FM volume commands");
    let carrier_levels: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x78 => Some(spec.value),
            _ => None,
        })
        .collect();

    assert!(
        carrier_levels
            .windows(3)
            .any(|levels| levels == [0x2a, 0x28, 0x2a])
    );
}

#[test]
fn mdx_converter_honors_key_off_disable_for_an_fm_note() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxCommand::KeyOffDisable(soundlog::mdx::command::MdxKeyOffDisable),
        )
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert tied FM note");
    let key_commands: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x08 => Some(spec.value),
            _ => None,
        })
        .collect();

    assert_eq!(key_commands, vec![0x40]);
}

#[test]
fn mdx_converter_updates_pitch_during_portamento() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxCommand::Portamento(soundlog::mdx::command::MdxSignedWord {
                opcode: 0xf2,
                offset: 0x100,
            }),
        )
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 4,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert portamento");
    let key_fractions: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x30 => Some(spec.value),
            _ => None,
        })
        .collect();

    assert!(key_fractions.len() >= 2);
    assert!(key_fractions.windows(2).all(|values| values[0] < values[1]));
}

#[test]
fn mdx_converter_applies_relative_transpose_after_absolute_transpose() {
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            0,
            MdxCommand::Extended2(MdxExtended2Command::Transpose { value: 12 }),
        )
        .add_mdx_command(
            0,
            MdxCommand::Extended2(MdxExtended2Command::RelativeTranspose { value: -2 }),
        )
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert relative transpose");
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Ym2151Write(_, spec) if spec.register == 0x28 && spec.value == 0x0d
    )));
}

#[test]
fn mdx_converter_pcm_notes_do_not_emit_fm_register_writes() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(8, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 4 })
        .add_mdx_command(8, MdxPan::Right)
        .add_mdx_command(8, MdxVolume { value: 8 })
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 4,
            },
        )
        .add_mdx_command(8, MdxVolumeUp)
        .add_mdx_command(8, MdxVolumeDown)
        .add_mdx_command(8, MdxRest { ticks: 4 });
    let mut pdx_builder = PdxBuilder::new();
    pdx_builder.set_sample(0, 0, vec![0x11, 0x22]).unwrap();
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: Some(pdx_builder.finalize()),
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("a PCM-only track should convert without hanging or erroring");

    let ym2151_writes: Vec<_> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Ym2151Write(_, spec) => Some((spec.register, spec.value)),
            _ => None,
        })
        .collect();
    // Only the fixed FM initialization sequence should appear; the PCM
    // track's bank/rate/pan/volume/note commands must not leak into OPM
    // registers.
    assert_eq!(
        ym2151_writes,
        vec![
            (0x38, 0),
            (0x39, 0),
            (0x3a, 0),
            (0x3b, 0),
            (0x3c, 0),
            (0x3d, 0),
            (0x3e, 0),
            (0x3f, 0),
            (0x01, 0),
            (0x0f, 0),
            (0x19, 0),
            (0x19, 0x80),
        ]
    );

    let pcm_pan_writes: Vec<_> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Okim6258Write(_, spec) if spec.register == 0x02 => Some(spec.value),
            _ => None,
        })
        .collect();
    assert_eq!(pcm_pan_writes, vec![1]);
}

#[test]
fn mdx_converter_tied_rests_preserve_fm_until_normal_rest_ends() {
    let convert = |tied_rests: bool| {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(0, MdxKeyOffDisable)
            .add_mdx_command(
                0,
                MdxNote {
                    note: 0x80,
                    length: if tied_rests { 2 } else { 6 },
                },
            );
        if tied_rests {
            for _ in 0..2 {
                builder
                    .add_mdx_command(0, MdxKeyOffDisable)
                    .add_mdx_command(0, MdxRest { ticks: 2 });
            }
        }
        builder
            .add_mdx_command(0, MdxRest { ticks: 2 })
            .add_mdx_command(
                0,
                MdxNote {
                    note: 0x81,
                    length: 2,
                },
            )
            .add_mdx_command(0, MdxRest { ticks: 2 });
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        let document = to_vgm_document(&package, &MdxToVgmOptions::default()).unwrap();
        let mut sample = 0u32;
        let mut writes = Vec::new();
        for command in document.commands {
            match command {
                VgmCommand::WaitSamples(WaitSamples(ticks)) => sample += u32::from(ticks),
                VgmCommand::Ym2151Write(_, spec) if spec.register == 0x08 => {
                    writes.push((sample, spec.value));
                }
                _ => {}
            }
        }
        writes
    };
    let expected = convert(false);
    assert_eq!(expected, [(0, 0x40), (5057, 0), (5057, 0x40), (6322, 0)]);
    assert_eq!(convert(true), expected);
}

#[test]
fn mdx_converter_tied_rests_preserve_pcm_until_normal_rest() {
    fn convert(extended: bool, mode: AdpcmMode, tied_rests: bool) -> Vec<Vec<u8>> {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 4 })
            .add_mdx_command(8, MdxVolume { value: 15 })
            .add_mdx_command(8, MdxKeyOffDisable)
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x80,
                    length: if tied_rests { 2 } else { 8 },
                },
            );
        if tied_rests {
            for _ in 0..2 {
                builder
                    .add_mdx_command(8, MdxKeyOffDisable)
                    .add_mdx_command(8, MdxRest { ticks: 2 });
            }
            builder
                .add_mdx_command(8, MdxKeyOffDisable)
                .add_mdx_command(
                    8,
                    MdxNote {
                        note: 0x80,
                        length: 2,
                    },
                );
        }
        builder.add_mdx_command(8, MdxRest { ticks: 4 });
        if extended {
            builder.add_mdx_command(15, MdxRest { ticks: 12 });
        }
        for marker in 0..5 {
            builder
                .add_mdx_command(
                    0,
                    MdxOpmRegisterWrite {
                        register: 0x1a,
                        value: marker,
                    },
                )
                .add_mdx_command(0, MdxRest { ticks: 2 });
        }
        builder.add_mdx_command(
            0,
            MdxOpmRegisterWrite {
                register: 0x1a,
                value: 5,
            },
        );
        let mut pdx = PdxBuilder::new();
        pdx.set_sample(
            0,
            0,
            (0..65_536)
                .map(|index| if index % 16 < 8 { 0x77 } else { 0xff })
                .collect(),
        )
        .unwrap();
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: Some(pdx.finalize()),
        };
        let options = MdxToVgmOptions {
            adpcm_mode: mode,
            ..Default::default()
        };
        let document = to_vgm_document(&package, &options).unwrap();
        if tied_rests {
            let eager = drain_finite_stream(VgmStream::from_document(document.clone()));
            let generator = to_vgm_stream_generator(package, options).unwrap();
            assert_eq!(
                drain_finite_stream(VgmStream::from_generator(generator)),
                eager
            );
        }
        let mut segments = vec![Vec::new(); 6];
        let mut segment = 0;
        for command in document.commands {
            match command {
                VgmCommand::Ym2151Write(_, spec) if spec.register == 0x1a => {
                    segment = usize::from(spec.value);
                }
                VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => {
                    segments[segment].push(spec.value);
                }
                _ => {}
            }
        }
        segments
    }

    for extended in [false, true] {
        for mode in [AdpcmMode::Through, AdpcmMode::Resample, AdpcmMode::Lpf] {
            let expected = convert(extended, mode, false);
            assert!(
                expected[1..4].iter().all(|segment| {
                    !segment.is_empty() && segment.iter().any(|byte| *byte != 0x80)
                }),
                "extended={extended}, mode={mode:?}, segment lengths and first bytes: {:?}",
                expected
                    .iter()
                    .map(|segment| (segment.len(), segment.first()))
                    .collect::<Vec<_>>()
            );
            assert!(
                convert(extended, mode, true) == expected,
                "PCM mismatch: extended={extended}, mode={mode:?}"
            );
        }
    }
}

#[test]
fn mdx_converter_tied_rest_does_not_revive_ended_legacy_adpcm_note() {
    let convert = |tied_rest| {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 4 })
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x80,
                    length: 2,
                },
            );
        if tied_rest {
            builder.add_mdx_command(8, MdxKeyOffDisable);
        }
        builder.add_mdx_command(8, MdxRest { ticks: 4 });
        let mut pdx = PdxBuilder::new();
        pdx.set_sample(0, 0, vec![0x11; 4096]).unwrap();
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: Some(pdx.finalize()),
        };
        to_vgm_document(&package, &MdxToVgmOptions::default())
            .unwrap()
            .commands
            .into_iter()
            .filter_map(|command| match command {
                VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => Some(spec.value),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let expected = convert(false);
    assert!(expected.contains(&0x11) && expected.contains(&0x80));
    assert_eq!(convert(true), expected);
}

#[test]
fn mdx_converter_does_not_retrigger_a_held_pcm_block() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(8, MdxTempo { value: 216 })
        .add_mdx_command(8, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 4 })
        .add_mdx_command(8, MdxKeyOffDisable)
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 4,
            },
        )
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 4,
            },
        )
        .add_mdx_command(8, MdxRest { ticks: 4 });
    let mut pdx_builder = PdxBuilder::new();
    pdx_builder
        .set_sample(0, 0, (0..1024).map(|value| value as u8).collect())
        .unwrap();
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: Some(pdx_builder.finalize()),
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("held PCM notes should convert");
    let pcm_bytes: Vec<_> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => Some(spec.value),
            _ => None,
        })
        .collect();
    assert!(pcm_bytes.len() > 120);
    assert_eq!(pcm_bytes[100], 100);
    assert_eq!(pcm_bytes[110], 110);
    assert_eq!(pcm_bytes[350], 94);
}

#[test]
fn mdx_converter_does_not_retrigger_a_naturally_ended_held_pcm8a_block() {
    let convert = |repeat_held_note: bool| {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(8, MdxTempo { value: 216 })
            .add_mdx_command(8, MdxVoiceOrPcmBank { value: 0 })
            .add_mdx_command(8, MdxKeyOffDisable)
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x8a,
                    length: 192,
                },
            );
        if repeat_held_note {
            builder
                .add_mdx_command(8, MdxKeyOffDisable)
                .add_mdx_command(
                    8,
                    MdxNote {
                        note: 0x8a,
                        length: 2,
                    },
                )
                .add_mdx_command(8, MdxRest { ticks: 2 });
        } else {
            builder
                .add_mdx_command(8, MdxRest { ticks: 2 })
                .add_mdx_command(8, MdxRest { ticks: 2 });
        }
        builder.add_mdx_command(9, MdxRest { ticks: 1 });

        let mut pdx_builder = PdxBuilder::new();
        pdx_builder.set_sample(0, 10, vec![0x77; 8]).unwrap();
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: Some(pdx_builder.finalize()),
        };
        let document = to_vgm_document(&package, &MdxToVgmOptions::default())
            .expect("PCM8A package should convert");

        let mut sample_position = 0u32;
        let mut pcm_writes = Vec::new();
        for command in &document.commands {
            match command {
                VgmCommand::WaitSamples(WaitSamples(samples)) => {
                    sample_position += u32::from(*samples);
                }
                VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => {
                    pcm_writes.push((sample_position, spec.value));
                }
                _ => {}
            }
        }
        pcm_writes
    };

    let repeated = convert(true);
    let reference = convert(false);
    assert_eq!(
        repeated
            .iter()
            .zip(&reference)
            .position(|(left, right)| left != right),
        None,
        "held PCM8A note changed the encoded stream"
    );
    assert_eq!(repeated.len(), reference.len());
}

#[test]
fn mdx_converter_pcm_pan_raw_values_map_to_vgm() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(8, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 4 })
        .add_mdx_command(8, MdxPan::from_raw(0))
        .add_mdx_command(8, MdxPan::from_raw(1))
        .add_mdx_command(8, MdxPan::from_raw(2))
        .add_mdx_command(8, MdxPan::from_raw(3))
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 4,
            },
        )
        .add_mdx_command(8, MdxRest { ticks: 4 });
    let mut pdx_builder = PdxBuilder::new();
    pdx_builder.set_sample(0, 0, vec![0x11, 0x22]).unwrap();
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: Some(pdx_builder.finalize()),
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("a PCM track with pan changes should convert");
    let pcm_pan_writes: Vec<_> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Okim6258Write(_, spec) if spec.register == 0x02 => Some(spec.value),
            _ => None,
        })
        .collect();
    assert_eq!(pcm_pan_writes, vec![3, 1, 2, 0]);
}

#[test]
fn mdx_converter_pcm_track_loop_uses_shared_loop_machinery() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            8,
            MdxLoopStart {
                count: 3,
                reserved: 0,
            },
        )
        .add_mdx_command(8, MdxRest { ticks: 2 })
        .add_mdx_command(
            8,
            MdxCommand::LoopEnd(MdxRelativeOffset {
                opcode: 0xf5,
                offset: -2,
            }),
        )
        .add_mdx_command(8, MdxRest { ticks: 1 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("a finite loop on a PCM track should terminate normally");
    assert!(
        document.loop_command_index().is_none(),
        "a finite repeat block must not be mistaken for the song's native loop point"
    );
}

#[test]
fn mdx_converter_resolves_a_whole_song_backward_jump_to_a_native_vgm_loop_point() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::Jump(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -4,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("a whole-song backward jump should not loop forever");

    assert!(
        document.loop_command_index().is_some(),
        "a backward jump should produce a native VGM loop point instead of \
         repeating internally forever"
    );
}

#[test]
fn mdx_converter_restarts_after_independent_track_end_loop() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -3,
            }),
        )
        .add_mdx_command(1, MdxRest { ticks: 3 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("a per-track F1 loop should not keep the whole VGM alive");
    assert!(document.loop_command_index().is_some());
}

#[test]
fn mdx_loop_marker_ignores_forward_jumps_and_continues_backward_repeats() {
    use soundlog::mdx::convert::to_vgm_stream_generator_with_loop_marker;

    let jump = |offset| {
        MdxCommand::Jump(MdxRelativeOffset {
            opcode: 0xf1,
            offset,
        })
    };
    let write = |value| {
        MdxCommand::OpmRegisterWrite(MdxOpmRegisterWrite {
            register: 0x1a,
            value,
        })
    };
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        max_duration: Some(std::time::Duration::from_micros(2 * 14_336)),
        ..Default::default()
    };
    let mut builder = MdxBuilder::new();
    builder.set_track(
        0,
        vec![
            jump(3),
            write(0x11),
            write(0x22),
            MdxCommand::Rest(MdxRest { ticks: 2 }),
        ],
    );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let (mut generator, marker) =
        to_vgm_stream_generator_with_loop_marker(package, options).unwrap();
    let mut values = Vec::new();
    while let Some(command) = generator.next_command().unwrap() {
        if let VgmCommand::Ym2151Write(_, spec) = command
            && spec.register == 0x1a
        {
            values.push(spec.value);
        }
    }
    assert_eq!(values, [0x22]);
    assert!(!marker.reached());

    let mut builder = MdxBuilder::new();
    builder.set_track(
        0,
        vec![
            write(0x33),
            MdxCommand::Rest(MdxRest { ticks: 2 }),
            jump(-7),
        ],
    );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let (mut generator, marker) =
        to_vgm_stream_generator_with_loop_marker(package, options).unwrap();
    let mut repeated_after_marker = false;
    for _ in 0..1000 {
        let command = generator.next_command().unwrap().expect("repeat continues");
        if marker.reached()
            && matches!(command, VgmCommand::Ym2151Write(_, spec) if spec.register == 0x1a && spec.value == 0x33)
        {
            repeated_after_marker = true;
            break;
        }
    }
    assert!(repeated_after_marker);
    let mut waits = 0;
    for _ in 0..1000 {
        if matches!(
            generator.next_command().unwrap(),
            Some(VgmCommand::WaitSamples(_))
        ) {
            waits += 1;
            if waits == 8 {
                break;
            }
        }
    }
    assert_eq!(waits, 8);
}

#[test]
fn mdx_loop_marker_uses_synchronized_f1_boundary_and_continues() {
    use soundlog::mdx::convert::to_vgm_stream_generator_with_loop_marker;
    let mut builder = MdxBuilder::new();
    for (track, ticks) in [(0, 2), (1, 3)] {
        builder
            .add_mdx_command(track, MdxRest { ticks })
            .add_mdx_command(
                track,
                MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                    opcode: 0xf1,
                    offset: -4,
                }),
            );
    }
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(2),
        max_duration: Some(std::time::Duration::from_micros(3 * 14_336)),
        ..Default::default()
    };
    let finite = to_vgm_stream_generator(package.clone(), options).unwrap();
    let finite_samples: u32 = drain_finite_stream(VgmStream::from_generator(finite))
        .iter()
        .map(|command| match command {
            VgmCommand::WaitSamples(wait) => u32::from(wait.0),
            _ => 0,
        })
        .sum();
    let (mut generator, marker) =
        to_vgm_stream_generator_with_loop_marker(package, options).unwrap();
    let mut samples_before_marker = 0;
    for _ in 0..10_000 {
        let command = generator.next_command().unwrap().expect("loop continues");
        if marker.reached() {
            break;
        }
        if let VgmCommand::WaitSamples(wait) = command {
            samples_before_marker += u32::from(wait.0);
        }
    }
    assert!(marker.reached());
    assert_eq!(samples_before_marker, finite_samples);
    let mut waits = 0;
    for _ in 0..1000 {
        if matches!(generator.next_command().unwrap(), Some(VgmCommand::WaitSamples(wait)) if wait.0 > 0)
        {
            waits += 1;
            if waits == 8 {
                break;
            }
        }
    }
    assert_eq!(waits, 8);
}

#[test]
fn mdx_loop_marker_handles_count_zero_repeat() {
    use soundlog::mdx::convert::to_vgm_stream_generator_with_loop_marker;
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            0,
            MdxLoopStart {
                count: 0,
                reserved: 0,
            },
        )
        .add_mdx_command(0, MdxRest { ticks: 2 })
        .add_mdx_command(
            0,
            MdxCommand::LoopEnd(MdxRelativeOffset {
                opcode: 0xf5,
                offset: -2,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    let options = MdxToVgmOptions {
        loop_count: Some(2),
        max_duration: Some(std::time::Duration::from_micros(2 * 14_336)),
        ..Default::default()
    };
    let (mut generator, marker) =
        to_vgm_stream_generator_with_loop_marker(package, options).unwrap();
    for _ in 0..10_000 {
        generator.next_command().unwrap().expect("loop continues");
        if marker.reached() {
            break;
        }
    }
    assert!(marker.reached());
    let mut waits = 0;
    for _ in 0..1000 {
        if matches!(generator.next_command().unwrap(), Some(VgmCommand::WaitSamples(wait)) if wait.0 > 0)
        {
            waits += 1;
            if waits == 8 {
                break;
            }
        }
    }
    assert_eq!(waits, 8);
}

#[test]
fn mdx_converter_jump_paths_preserve_expected_writes_for_eager_and_lazy_output() {
    let write = |value| {
        MdxCommand::OpmRegisterWrite(MdxOpmRegisterWrite {
            register: 0x1a,
            value,
        })
    };
    let jump = |offset| {
        MdxCommand::Jump(MdxRelativeOffset {
            opcode: 0xf1,
            offset,
        })
    };
    let rest = MdxCommand::Rest(MdxRest { ticks: 1 });
    let cases = [
        (
            "forward",
            vec![jump(3), write(0x11), write(0x22), rest.clone()],
            vec![0x22],
        ),
        (
            "backward",
            vec![write(0x11), rest.clone(), jump(-7)],
            vec![0x11; 3],
        ),
        (
            "operand",
            vec![jump(1), write(0x11), rest.clone()],
            vec![0x11],
        ),
        (
            "past end",
            vec![jump(i16::MAX), write(0x11), rest.clone()],
            vec![0x11],
        ),
        (
            "before start",
            vec![jump(i16::MIN), write(0x11), rest.clone()],
            vec![0x11],
        ),
        (
            "repeat escape",
            vec![
                MdxCommand::LoopStart(MdxLoopStart {
                    count: 2,
                    reserved: 0,
                }),
                write(0x11),
                MdxCommand::LoopEscape(MdxRelativeOffset {
                    opcode: 0xf4,
                    offset: 4,
                }),
                write(0x22),
                MdxCommand::LoopEnd(MdxRelativeOffset {
                    opcode: 0xf5,
                    offset: -12,
                }),
                rest,
            ],
            vec![0x11, 0x22, 0x11],
        ),
    ];
    for (name, commands, expected_writes) in cases {
        for edited in [false, true] {
            let mut builder = MdxBuilder::new();
            builder
                .add_mdx_command(0, MdxRest { ticks: 2 })
                .set_track(1, commands.clone());
            let mut mdx = builder.finalize().unwrap();
            if edited {
                mdx.header.title = "Edited before VGM conversion".to_string();
                mdx.tracks[0].insert(0, MdxCommand::Rest(MdxRest { ticks: 3 }));
            }
            let package = MdxPackage { mdx, pdx: None };
            let options = MdxToVgmOptions {
                loop_count: Some(3),
                ..Default::default()
            };
            let eager = to_vgm_document(&package, &options).expect("convert jump eagerly");
            let eager_commands = drain_finite_stream(VgmStream::from_document(eager));
            let writes = eager_commands
                .iter()
                .filter_map(|command| match command {
                    VgmCommand::Ym2151Write(_, spec) if spec.register == 0x1a => Some(spec.value),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(writes, expected_writes, "{name}, edited={edited}");

            let generator = to_vgm_stream_generator(package, options).expect("convert jump lazily");
            let lazy_commands = drain_finite_stream(VgmStream::from_generator(generator));
            assert_eq!(lazy_commands, eager_commands, "{name}, edited={edited}");
        }
    }
}

#[test]
fn mdx_converter_keeps_short_pcm_f1_track_playing_until_barrier() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(0, MdxTempo { value: 169 })
        .add_mdx_command(
            0,
            MdxOpmRegisterWrite {
                register: 0x1a,
                value: 0x55,
            },
        )
        .add_mdx_command(0, MdxRest { ticks: 16 })
        .add_mdx_command(
            0,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: 0,
            }),
        )
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(8, MdxRest { ticks: 1 })
        .add_mdx_command(
            8,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: 0,
            }),
        );

    let mut mdx = builder.finalize().unwrap();
    for (track, loop_command_index) in [(0, 3), (8, 2)] {
        let source_map = mdx.sourcemap().unwrap();
        let loop_start = source_map[track][0].0;
        let (command_offset, command_length) = source_map[track][loop_command_index];
        let command_end = command_offset + command_length;
        let relative_offset =
            i32::try_from(loop_start).unwrap() - i32::try_from(command_end).unwrap();
        let MdxCommand::EndOfTrackLoop(command) = &mut mdx.tracks[track][loop_command_index] else {
            unreachable!("expected F1 loop marker");
        };
        command.offset = i16::try_from(relative_offset).unwrap();
    }

    let mut pdx_builder = PdxBuilder::new();
    pdx_builder.set_sample(0, 0, vec![0x11, 0x22]).unwrap();
    let package = MdxPackage {
        mdx,
        pdx: Some(pdx_builder.finalize()),
    };
    let options = MdxToVgmOptions {
        loop_count: Some(2),
        ..MdxToVgmOptions::default()
    };

    let document = to_vgm_document(&package, &options).expect("convert short PCM loop");
    let mut sample_position = 0u64;
    let mut loop_marker_positions = Vec::new();
    let first_sample_byte_writes = document
        .commands
        .iter()
        .filter(|command| match command {
            VgmCommand::WaitSamples(WaitSamples(samples)) => {
                sample_position += u64::from(*samples);
                false
            }
            VgmCommand::Ym2151Write(_, spec) if spec.register == 0x1a && spec.value == 0x55 => {
                loop_marker_positions.push(sample_position);
                false
            }
            VgmCommand::Okim6258Write(_, spec) => spec.register == 1 && spec.value == 0x11,
            _ => false,
        })
        .count();

    let expected_loop_samples = u64::from(16u32 * 256 * (256 - 169))
        * u64::from(soundlog::vgm::VGM_SAMPLE_RATE)
        / 1_000_000;
    assert_eq!(loop_marker_positions.len(), 2);
    assert_eq!(
        loop_marker_positions[1] - loop_marker_positions[0],
        expected_loop_samples,
        "the loop body should restart at its F1 barrier without an extra tick"
    );
    assert!(
        first_sample_byte_writes > 1,
        "the shorter PCM track should retrigger while the longer track reaches F1"
    );
}

#[test]
fn mdx_converter_eager_loop_point_excludes_per_track_intros() {
    struct LoopSection {
        register: u8,
        value: u8,
        ticks: u16,
    }

    fn add_looping_track(
        builder: &mut MdxBuilder,
        track: usize,
        intro: LoopSection,
        loop_section: LoopSection,
    ) {
        let loop_commands = [
            MdxCommand::OpmRegisterWrite(MdxOpmRegisterWrite {
                register: loop_section.register,
                value: loop_section.value,
            }),
            MdxCommand::Rest(MdxRest {
                ticks: loop_section.ticks,
            }),
        ];
        let loop_body_bytes = loop_commands
            .iter()
            .map(|command| command.to_mdx_bytes().unwrap().len())
            .sum::<usize>();
        let loop_offset = -i16::try_from(loop_body_bytes + 3).unwrap();

        builder
            .add_mdx_command(
                track,
                MdxOpmRegisterWrite {
                    register: intro.register,
                    value: intro.value,
                },
            )
            .add_mdx_command(track, MdxRest { ticks: intro.ticks });
        for command in loop_commands {
            builder.add_mdx_command(track, command);
        }
        builder.add_mdx_command(
            track,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: loop_offset,
            }),
        );
    }

    let mut builder = MdxBuilder::new();
    add_looping_track(
        &mut builder,
        0,
        LoopSection {
            register: 0x20,
            value: 0x11,
            ticks: 2,
        },
        LoopSection {
            register: 0x20,
            value: 0x22,
            ticks: 1,
        },
    );
    add_looping_track(
        &mut builder,
        1,
        LoopSection {
            register: 0x21,
            value: 0x33,
            ticks: 4,
        },
        LoopSection {
            register: 0x21,
            value: 0x44,
            ticks: 2,
        },
    );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("convert synchronized whole-song loop");
    let loop_index = document
        .loop_command_index()
        .expect("eager conversion should record an L loop point");
    let is_intro_write = |command: &VgmCommand| {
        matches!(
            command,
            VgmCommand::Ym2151Write(_, spec)
                if matches!((spec.register, spec.value), (0x20, 0x11) | (0x21, 0x33))
        )
    };

    assert!(document.commands[..loop_index].iter().any(is_intro_write));
    assert!(
        document.commands[loop_index..]
            .iter()
            .any(|command| matches!(
                command,
                VgmCommand::Ym2151Write(_, spec)
                    if matches!((spec.register, spec.value), (0x20, 0x22) | (0x21, 0x44))
            )),
        "loop section should contain the tracks' L-region commands"
    );
    assert!(
        !document.commands[loop_index..].iter().any(is_intro_write),
        "loop section must not replay commands from before L"
    );
    assert!(document.header.loop_samples > 0);

    let finite_document = to_vgm_document(
        &package,
        &MdxToVgmOptions {
            loop_count: Some(2),
            ..MdxToVgmOptions::default()
        },
    )
    .expect("convert two loop iterations");
    assert!(finite_document.loop_command_index().is_none());
    assert_eq!(
        finite_document
            .commands
            .iter()
            .filter(|command| matches!(
                command,
                VgmCommand::Ym2151Write(_, spec)
                    if (spec.register, spec.value) == (0x20, 0x11)
                        || (spec.register, spec.value) == (0x21, 0x33)
            ))
            .count(),
        2,
        "each track intro should be emitted once per finite conversion"
    );
    let loop_write_count = |register, value| {
        finite_document
            .commands
            .iter()
            .filter(|command| {
                matches!(
                    command,
                    VgmCommand::Ym2151Write(_, spec)
                        if (spec.register, spec.value) == (register, value)
                )
            })
            .count()
    };
    assert_eq!(loop_write_count(0x21, 0x44), 2);
    assert!(
        loop_write_count(0x20, 0x22) > loop_write_count(0x21, 0x44),
        "short-period track should keep traversing its L body while the long track reaches F1"
    );

    let zero_loop_document = to_vgm_document(
        &package,
        &MdxToVgmOptions {
            loop_count: Some(0),
            ..MdxToVgmOptions::default()
        },
    )
    .expect("convert zero loops as one playthrough");
    let one_loop_document = to_vgm_document(
        &package,
        &MdxToVgmOptions {
            loop_count: Some(1),
            ..MdxToVgmOptions::default()
        },
    )
    .expect("convert one playthrough");
    assert_eq!(zero_loop_document.commands, one_loop_document.commands);

    let eager_commands = drain_finite_stream(VgmStream::from_document(finite_document));
    let generator = to_vgm_stream_generator(
        package.clone(),
        MdxToVgmOptions {
            loop_count: Some(2),
            ..MdxToVgmOptions::default()
        },
    )
    .expect("create finite two-loop lazy generator");
    let lazy_commands = drain_finite_stream(VgmStream::from_generator(generator));
    assert_eq!(lazy_commands, eager_commands);

    let zero_generator = to_vgm_stream_generator(
        package.clone(),
        MdxToVgmOptions {
            loop_count: Some(0),
            ..MdxToVgmOptions::default()
        },
    )
    .expect("create zero-count lazy generator");
    let one_generator = to_vgm_stream_generator(
        package,
        MdxToVgmOptions {
            loop_count: Some(1),
            ..MdxToVgmOptions::default()
        },
    )
    .expect("create one-count lazy generator");
    assert_eq!(
        drain_finite_stream(VgmStream::from_generator(zero_generator)),
        drain_finite_stream(VgmStream::from_generator(one_generator))
    );
}

#[test]
fn mdx_converter_waits_for_timed_fadeout_before_ending_the_song() {
    let tone = MdxTone {
        voice_number: 1,
        con: 0,
        fl: 0,
        op: 0x0f,
        operators: [MdxOperator {
            ar: 0,
            dr: 0,
            sr: 0,
            rr: 0,
            sl: 0,
            ol: 0,
            ks: 0,
            ml: 0,
            dt1: 0,
            dt2: 0,
            ame: 0,
        }; 4],
    };
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(tone)
        .add_mdx_command(0, MdxCommand::Tempo(MdxTempo { value: 225 }))
        .add_mdx_command(0, MdxRest { ticks: 30 })
        .add_mdx_command(
            0,
            MdxCommand::VoiceOrPcmBank(MdxVoiceOrPcmBank { value: 1 }),
        )
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(
            0,
            MdxCommand::Extended(MdxExtendedCommand::Fadeout { value: 92 }),
        )
        .add_mdx_command(
            0,
            MdxCommand::OpmRegisterWrite(MdxOpmRegisterWrite {
                register: 0x18,
                value: 0x33,
            }),
        )
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -7,
            }),
        )
        .add_mdx_command(1, MdxRest { ticks: 1 })
        .add_mdx_command(
            1,
            MdxCommand::VoiceOrPcmBank(MdxVoiceOrPcmBank { value: 1 }),
        )
        .add_mdx_command(
            1,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(
            1,
            MdxCommand::OpmRegisterWrite(MdxOpmRegisterWrite {
                register: 0x19,
                value: 0x44,
            }),
        )
        .add_mdx_command(1, MdxRest { ticks: 1 })
        .add_mdx_command(
            1,
            MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                opcode: 0xf1,
                offset: -9,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("a fadeout marker should make the default conversion finite");
    assert!(document.loop_command_index().is_none());
    let looped_register_writes = document
        .commands
        .iter()
        .filter(|command| {
            matches!(
                command,
                VgmCommand::Ym2151Write(_, spec) if spec.register == 0x18 && spec.value == 0x33
            )
        })
        .count();
    assert!(
        looped_register_writes > 100,
        "F1 track loop should continue during the fadeout"
    );
    let second_track_register_writes = document
        .commands
        .iter()
        .filter(|command| {
            matches!(
                command,
                VgmCommand::Ym2151Write(_, spec) if spec.register == 0x19 && spec.value == 0x44
            )
        })
        .count();
    assert!(
        second_track_register_writes > 100,
        "a track reaching F1 before the fadeout should keep looping"
    );
    let second_track_key_ons = document
        .commands
        .iter()
        .filter(|command| {
            matches!(
                command,
                VgmCommand::Ym2151Write(_, spec) if spec.register == 0x08 && spec.value == 0x79
            )
        })
        .count();
    assert!(
        second_track_key_ons > 100,
        "a track reaching F1 before the fadeout should keep triggering notes"
    );
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Ym2151Write(_, spec) if spec.register == 0x79 && spec.value == 0x53
    )));

    let total_samples: u64 = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::WaitSamples(WaitSamples(value)) => Some(u64::from(*value)),
            _ => None,
        })
        .sum();
    let duration_seconds = total_samples as f64 / 44_100.0;
    assert!(
        (20.0..24.0).contains(&duration_seconds),
        "fadeout should run for about 23 seconds, got {duration_seconds:.2}s"
    );

    let generator = to_vgm_stream_generator(package, MdxToVgmOptions::default())
        .expect("create fadeout stream generator");
    let mut stream = VgmStream::from_generator(generator);
    let mut ended = false;
    for _ in 0..16384 {
        match stream.next().expect("stream should produce an end marker") {
            Ok(StreamResult::Command(_)) => {}
            Ok(StreamResult::EndOfStream) => {
                ended = true;
                break;
            }
            Ok(StreamResult::NeedsMoreData) => panic!("generator-backed stream needs no data"),
            Err(error) => panic!("unexpected stream error: {error}"),
        }
    }
    assert!(
        ended,
        "fadeout stream should terminate instead of looping forever"
    );
}

#[test]
fn mdx_converter_loop_count_does_not_override_nested_repeat_blocks() {
    // Track 0 repeats a 1-tick rest 4 times; track 1 repeats a 2-tick rest 2
    // times. Both total 4 ticks, so with each block's own encoded count
    // honored, both tracks finish at the same time regardless of
    // `loop_count`, which must only govern the whole-song repeat.
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            0,
            MdxLoopStart {
                count: 4,
                reserved: 0,
            },
        )
        .add_mdx_command(0, MdxRest { ticks: 1 })
        .add_mdx_command(
            0,
            MdxCommand::LoopEnd(MdxRelativeOffset {
                opcode: 0xf5,
                offset: -4,
            }),
        )
        .add_mdx_command(
            1,
            MdxLoopStart {
                count: 2,
                reserved: 0,
            },
        )
        .add_mdx_command(1, MdxRest { ticks: 2 })
        .add_mdx_command(
            1,
            MdxCommand::LoopEnd(MdxRelativeOffset {
                opcode: 0xf5,
                offset: -4,
            }),
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let default_document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert with defaults");
    let capped_document = to_vgm_document(
        &package,
        &MdxToVgmOptions {
            loop_count: Some(1),
            ..MdxToVgmOptions::default()
        },
    )
    .expect("convert with loop_count capped");

    assert_eq!(
        default_document.header.total_samples, capped_document.header.total_samples,
        "loop_count must not override nested repeat block counts, or tracks \
         with different repeat counts will desync"
    );
}

#[test]
fn mdx_converter_does_not_emit_okim6258_without_pdx() {
    // Mirrors NanoDrive8's real MDX player (`src/mdx.cpp`), which gates all
    // OKIM6258 engagement purely on `pdxLoaded`, regardless of whether any
    // track references a PCM note — so even a track 8 PCM key-on must not
    // drive OKIM6258 when no PDX was supplied.
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x8c,
                length: 1,
            },
        )
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        );
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };
    assert_eq!(package.mdx.tracks.len(), 9);
    assert!(!package.drives_okim6258());

    let document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("convert MDX without a PDX to VGM");
    assert!(
        !document
            .commands
            .iter()
            .any(|command| matches!(command, VgmCommand::Okim6258Write(..))),
        "OKIM6258 must not be driven without a loaded PDX, even if a track \
         references a PCM note"
    );
}

#[test]
fn mdx_converter_emits_pcm_data_and_okim6258_lifecycle() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(8, MdxVoiceOrPcmBank { value: 0 })
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(8, MdxRest { ticks: 128 });
    let mdx = builder.finalize().unwrap();

    let mut pdx_builder = PdxBuilder::new();
    pdx_builder.set_sample(0, 0, vec![0x11, 0x22]).unwrap();
    let package = MdxPackage {
        mdx,
        pdx: Some(pdx_builder.finalize()),
    };
    let options = MdxToVgmOptions {
        okim6258_clock: 8_000_000,
        ..MdxToVgmOptions::default()
    };

    let document = to_vgm_document(&package, &options).expect("convert PCM package");

    assert_eq!(document.header.okim6258_clock, 8_000_000);
    assert_eq!(document.header.okim6258_flags.clock_divider, 2);
    assert!(document.commands.iter().any(|command| matches!(
        command,
        VgmCommand::Okim6258Write(_, spec) if spec.register == 0 && spec.value == 0x02
    )));

    let pcm_bytes: Vec<u8> = document
        .commands
        .iter()
        .filter_map(|command| match command {
            VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => Some(spec.value),
            _ => None,
        })
        .collect();
    assert!(pcm_bytes.starts_with(&[0x11, 0x22]));
    assert!(!pcm_bytes.is_empty());

    let mut sample_position = 0u32;
    let mut pcm_write_positions = Vec::new();
    for command in &document.commands {
        match command {
            VgmCommand::WaitSamples(WaitSamples(value)) => {
                sample_position += u32::from(*value);
            }
            VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => {
                pcm_write_positions.push(sample_position);
            }
            _ => {}
        }
    }
    assert_eq!(&pcm_write_positions[..4], &[0, 5, 11, 16]);
    assert!(
        document
            .commands
            .iter()
            .any(|command| matches!(command, VgmCommand::EndOfData(_)))
    );
    assert!(document.commands.iter().rev().any(|command| matches!(
        command,
        VgmCommand::Okim6258Write(_, spec) if spec.register == 0 && spec.value == 0x01
    )));

    let eager_commands = drain_finite_stream(VgmStream::from_document(document));
    let generator = to_vgm_stream_generator(package, options).expect("convert PCM package lazily");
    let lazy_commands = drain_finite_stream(VgmStream::from_generator(generator));
    assert_eq!(lazy_commands, eager_commands);
}

#[test]
fn mdx_pcm_bank_selection_matches_playback_mode() {
    fn package(extended: bool, selected_bank: u8) -> MdxPackage {
        let mut builder = MdxBuilder::new();
        let track = if extended { 9 } else { 8 };
        builder
            .add_mdx_command(
                track,
                MdxVoiceOrPcmBank {
                    value: selected_bank,
                },
            )
            .add_mdx_command(
                track,
                MdxNote {
                    note: 0x80,
                    length: 2,
                },
            )
            .add_mdx_command(track, MdxRest { ticks: 8 });
        if extended {
            builder.add_mdx_command(15, MdxRest { ticks: 8 });
        }
        let mut pdx = PdxBuilder::new();
        pdx.set_sample(0, 0, vec![0x12, 0x34, 0x56, 0x78]).unwrap();
        pdx.set_sample(1, 0, vec![0xef, 0xcd, 0xab, 0x98]).unwrap();
        MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: Some(pdx.finalize()),
        }
    }

    for extended in [false, true] {
        for adpcm_mode in [AdpcmMode::Through, AdpcmMode::Resample, AdpcmMode::Lpf] {
            let options = MdxToVgmOptions {
                loop_count: Some(1),
                adpcm_mode,
                ..Default::default()
            };
            let bank_zero = to_vgm_document(&package(extended, 0), &options).unwrap();
            let bank_one_package = package(extended, 1);
            let bank_one = to_vgm_document(&bank_one_package, &options).unwrap();
            let pcm_bytes = |document: &VgmDocument| {
                document
                    .commands
                    .iter()
                    .filter_map(|command| match command {
                        VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => {
                            Some(spec.value)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let zero_bytes = pcm_bytes(&bank_zero);
            let one_bytes = pcm_bytes(&bank_one);
            assert!(!zero_bytes.is_empty());
            if extended {
                assert_ne!(one_bytes, zero_bytes, "PCM8 must use the selected bank");
            } else {
                assert_eq!(one_bytes, zero_bytes, "PCM1 must always use bank zero");
                if matches!(adpcm_mode, AdpcmMode::Through) {
                    assert_eq!(&one_bytes[..4], &[0x12, 0x34, 0x56, 0x78]);
                }
            }
            let eager = drain_finite_stream(VgmStream::from_document(bank_one));
            let generator = to_vgm_stream_generator(bank_one_package, options).unwrap();
            assert_eq!(
                drain_finite_stream(VgmStream::from_generator(generator)),
                eager
            );
        }
    }
}

#[test]
fn mdx_converter_selects_pcm8a_sample_formats() {
    fn convert_pcm8a(rate_mode: u8, sample: Vec<u8>) -> Vec<u8> {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: rate_mode })
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x80,
                    length: 1,
                },
            )
            .add_mdx_command(8, MdxRest { ticks: 64 })
            .add_mdx_command(15, MdxRest { ticks: 64 });
        let mut pdx_builder = PdxBuilder::new();
        pdx_builder.set_sample(0, 0, sample).unwrap();
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: Some(pdx_builder.finalize()),
        };
        let document =
            to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert PCM8A package");
        document
            .commands
            .iter()
            .filter_map(|command| match command {
                VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => Some(spec.value),
                _ => None,
            })
            .collect()
    }

    let pcm16_bytes = convert_pcm8a(5, vec![0x00, 0x10, 0x00, 0x20]);
    let pcm8_bytes = convert_pcm8a(6, vec![0x10, 0x20]);

    assert!(!pcm16_bytes.is_empty());
    assert!(!pcm8_bytes.is_empty());
    assert_ne!(
        pcm16_bytes, pcm8_bytes,
        "PCM8A F5 and F6 must decode their sample bytes using different formats"
    );
}

/// Checks shared PCM8 samples, all eight mixer channels, and signed saturation.
#[test]
fn mdx_converter_pcm8a_shared_sample_mix_matches_expected_adpcm() {
    let source = [0x40, 0x40, 0xc0, 0xc0, 0, 0, 8, 8];
    for channel_count in [1, 2, 8] {
        let mut builder = MdxBuilder::new();
        for track in 8..8 + channel_count {
            builder
                .add_mdx_command(track, MdxAdpcmOrNoiseFrequency { value: 6 })
                .add_mdx_command(track, MdxVolume { value: 8 })
                .add_mdx_command(
                    track,
                    MdxNote {
                        note: 0x80,
                        length: 1,
                    },
                )
                .add_mdx_command(track, MdxRest { ticks: 2 });
        }
        builder.add_mdx_command(15, MdxRest { ticks: 3 });
        let mut pdx_builder = PdxBuilder::new();
        pdx_builder.set_sample(0, 0, source.to_vec()).unwrap();
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: Some(pdx_builder.finalize()),
        };
        let expected_samples = source
            .iter()
            .map(|&sample| {
                (i32::from(sample as i8) * 16 * channel_count as i32).clamp(-2048, 2047) as i16
            })
            .collect::<Vec<_>>();
        assert_pcm8a_output(package, &expected_samples);
    }
}

/// Checks mixed PCM output, fixed hardware cadence, and eager/lazy stream equality.
fn assert_pcm8a_output(package: MdxPackage, expected_samples: &[i16]) {
    let options = MdxToVgmOptions {
        loop_count: Some(1),
        ..Default::default()
    };
    let document = to_vgm_document(&package, &options).unwrap();
    let mut position = 0;
    let mut pcm_writes = Vec::new();
    for command in &document.commands {
        match command {
            VgmCommand::WaitSamples(WaitSamples(samples)) => position += u32::from(*samples),
            VgmCommand::Okim6258Write(_, spec) if spec.register == 1 => {
                pcm_writes.push((position, spec.value));
            }
            VgmCommand::Okim6258Write(_, spec) => {
                assert!(
                    !(0x08..=0x0c).contains(&spec.register),
                    "PCM8A must not change the legacy PCM1 clock"
                );
            }
            _ => {}
        }
    }
    let expected = soundlog::mdx::pcm::encode_adpcm(expected_samples);
    assert!(!expected.is_empty());
    assert!(pcm_writes.len() >= expected.len().max(4));
    assert_eq!(
        pcm_writes
            .iter()
            .take(4)
            .map(|&(time, _)| time)
            .collect::<Vec<_>>(),
        [0, 5, 11, 16]
    );
    for (index, (&expected_byte, &(_, actual_byte))) in expected.iter().zip(&pcm_writes).enumerate()
    {
        assert_eq!(actual_byte, expected_byte, "PCM byte {index}");
    }
    assert_eq!(document.header.okim6258_flags.clock_divider, 2);

    let eager_commands = drain_finite_stream(VgmStream::from_document(document));
    let generator = to_vgm_stream_generator(package, options).unwrap();
    let lazy_commands = drain_finite_stream(VgmStream::from_generator(generator));
    assert_eq!(lazy_commands, eager_commands);
}

/// Checks that a shared PDX block is decoded separately for each storage format.
#[test]
fn mdx_converter_pcm8a_shared_sample_cache_distinguishes_formats() {
    let source = [0x04, 0x00, 0xfc, 0x00, 0x02, 0x00, 0xfe, 0x00];
    let decoded = [
        soundlog::mdx::pcm::decode_adpcm(&source),
        soundlog::mdx::pcm::decode_pcm8a_with_pcm16_15khz(Pcm8aFormat::Pcm16, &source, true)
            .unwrap(),
        soundlog::mdx::pcm::decode_pcm8a(Pcm8aFormat::Pcm8, &source).unwrap(),
    ];
    let expected_samples = (0..16)
        .map(|index| {
            decoded
                .iter()
                .map(|samples| i32::from(samples.get(index).copied().unwrap_or(0)))
                .sum::<i32>()
                .clamp(-2048, 2047) as i16
        })
        .collect::<Vec<_>>();
    for modes in [[4, 5, 6], [6, 5, 4]] {
        let mut builder = MdxBuilder::new();
        for (track, mode) in (8..).zip(modes) {
            builder
                .add_mdx_command(track, MdxAdpcmOrNoiseFrequency { value: mode })
                .add_mdx_command(track, MdxVolume { value: 8 })
                .add_mdx_command(
                    track,
                    MdxNote {
                        note: 0x80,
                        length: 1,
                    },
                )
                .add_mdx_command(track, MdxRest { ticks: 2 });
        }
        let mut pdx_builder = PdxBuilder::new();
        pdx_builder.set_sample(0, 0, source.to_vec()).unwrap();
        assert_pcm8a_output(
            MdxPackage {
                mdx: builder.finalize().unwrap(),
                pdx: Some(pdx_builder.finalize()),
            },
            &expected_samples,
        );
    }
}

/// Checks rate-specific PCM16 scaling and the two-sample advance of F11.
#[test]
fn mdx_converter_pcm8a_shared_pcm16_cache_distinguishes_f5_and_f11() {
    let source = [1024i16, 1024, -1024, -1024, 0, 0, 2048, -2048];
    let bytes = source
        .iter()
        .flat_map(|sample| sample.to_be_bytes())
        .collect::<Vec<_>>();
    let expected_samples = [1088, 960, -1024, -896, 0, 0, 2047, -2048];
    for modes in [[5, 11], [11, 5]] {
        let mut builder = MdxBuilder::new();
        for (track, mode) in (8..).zip(modes) {
            builder
                .add_mdx_command(track, MdxAdpcmOrNoiseFrequency { value: mode })
                .add_mdx_command(track, MdxVolume { value: 8 })
                .add_mdx_command(
                    track,
                    MdxNote {
                        note: 0x80,
                        length: 1,
                    },
                )
                .add_mdx_command(track, MdxRest { ticks: 2 });
        }
        let mut pdx_builder = PdxBuilder::new();
        pdx_builder.set_sample(0, 0, bytes.clone()).unwrap();
        assert_pcm8a_output(
            MdxPackage {
                mdx: builder.finalize().unwrap(),
                pdx: Some(pdx_builder.finalize()),
            },
            &expected_samples,
        );
    }
}

/// Checks that empty, missing, and malformed samples leave other PCM8A channels audible.
#[test]
fn mdx_converter_pcm8a_invalid_samples_do_not_disrupt_other_channels() {
    for (sample, bank, note, mode) in [
        (vec![], 0, 0x80, 6),
        (vec![0x04, 0, 0xff], 0, 0x80, 5),
        (vec![0x04, 0], 0, 0x81, 6),
        (vec![0x04, 0], 1, 0x80, 6),
    ] {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(8, MdxVoiceOrPcmBank { value: bank })
            .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: mode })
            .add_mdx_command(8, MdxVolume { value: 8 })
            .add_mdx_command(8, MdxNote { note, length: 1 })
            .add_mdx_command(8, MdxRest { ticks: 2 })
            .add_mdx_command(15, MdxAdpcmOrNoiseFrequency { value: 6 })
            .add_mdx_command(15, MdxVolume { value: 8 })
            .add_mdx_command(
                15,
                MdxNote {
                    note: 0x82,
                    length: 1,
                },
            )
            .add_mdx_command(15, MdxRest { ticks: 2 });
        let mut pdx_builder = PdxBuilder::new();
        if !sample.is_empty() {
            pdx_builder.set_sample(0, 0, sample).unwrap();
        }
        pdx_builder
            .set_sample(0, 2, vec![0x20, 0xe0, 0x40, 0xc0, 0, 0, 0, 0])
            .unwrap();
        assert_pcm8a_output(
            MdxPackage {
                mdx: builder.finalize().unwrap(),
                pdx: Some(pdx_builder.finalize()),
            },
            &[512, -512, 1024, -1024, 0, 0, 0, 0],
        );
    }
}

/// Checks that live volume commands affect held PCM8A output without resetting the encoder.
#[test]
fn mdx_converter_pcm8a_live_volume_updates_held_sample_output() {
    for (volume_command, expected_sample) in [
        (MdxCommand::Volume(MdxVolume { value: 7 }), 192),
        (MdxCommand::VolumeDown(MdxVolumeDown), 192),
        (MdxCommand::VolumeUp(MdxVolumeUp), 320),
        (MdxCommand::Volume(MdxVolume { value: 0x80 }), 1280),
    ] {
        let mut builder = MdxBuilder::new();
        builder
            .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 6 })
            .add_mdx_command(8, MdxVolume { value: 8 })
            .add_mdx_command(8, MdxKeyOffDisable)
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x80,
                    length: 1,
                },
            )
            .add_mdx_command(8, volume_command)
            .add_mdx_command(
                8,
                MdxOpmRegisterWrite {
                    register: 0x1a,
                    value: 0x55,
                },
            )
            .add_mdx_command(8, MdxKeyOffDisable)
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x80,
                    length: 1,
                },
            )
            .add_mdx_command(15, MdxRest { ticks: 3 });
        let mut pdx_builder = PdxBuilder::new();
        pdx_builder.set_sample(0, 0, vec![0x10; 1024]).unwrap();
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: Some(pdx_builder.finalize()),
        };
        let document = to_vgm_document(&package, &MdxToVgmOptions::default()).unwrap();
        let marker = document.commands.iter().position(|command| matches!(
            command, VgmCommand::Ym2151Write(_, spec) if spec.register == 0x1a && spec.value == 0x55
        )).expect("volume-change marker");
        let frames_before_change = document.commands[..marker]
            .iter()
            .filter(|command| {
                matches!(
                    command, VgmCommand::Okim6258Write(_, spec) if spec.register == 1
                )
            })
            .count()
            * 2;
        assert!(frames_before_change > 0);
        let mut expected_samples = vec![256; frames_before_change];
        expected_samples.extend(iter::repeat_n(expected_sample, 16));
        assert_pcm8a_output(package, &expected_samples);
    }
}

#[test]
fn mdx_converter_pcm_eager_and_lazy_paths_match() {
    let mut builder = MdxBuilder::new();
    builder
        .add_mdx_command(
            8,
            MdxNote {
                note: 0x80,
                length: 1,
            },
        )
        .add_mdx_command(8, MdxRest { ticks: 64 });
    let mut pdx_builder = PdxBuilder::new();
    pdx_builder
        .set_sample(0, 0, vec![0x11, 0x22, 0x33])
        .unwrap();
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: Some(pdx_builder.finalize()),
    };

    let eager = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("convert PCM package eagerly");
    let eager_commands = drain_finite_stream(VgmStream::from_document(eager));
    let generator = to_vgm_stream_generator(package, MdxToVgmOptions::default())
        .expect("convert PCM package lazily");
    let lazy_commands = drain_finite_stream(VgmStream::from_generator(generator));

    assert_eq!(lazy_commands, eager_commands);
}

#[test]
fn mdx_package_try_into_vgm_stream_matches_eager_conversion() {
    // The lazy `VgmStream`/`VgmCallbackStream` paths (built from
    // `to_vgm_stream_generator`) must produce the exact same command sequence
    // as the eager `to_vgm_document` path, just generated on demand as the
    // stream is iterated instead of all up front.
    let mut builder = MdxBuilder::new();
    builder
        .append_tone(MdxTone {
            voice_number: 0,
            con: 0,
            fl: 0,
            op: 0,
            operators: [MdxOperator::default(); 4],
        })
        .add_mdx_command(
            0,
            MdxNote {
                note: 0x8c,
                length: 1,
            },
        )
        .add_mdx_command(0, MdxRest { ticks: 4 });
    let package = MdxPackage {
        mdx: builder.finalize().unwrap(),
        pdx: None,
    };

    let expected_document =
        to_vgm_document(&package, &MdxToVgmOptions::default()).expect("convert eagerly");

    let expected_commands = drain_finite_stream(VgmStream::from_document(expected_document));
    let generator = to_vgm_stream_generator(package.clone(), MdxToVgmOptions::default())
        .expect("convert MDX lazily");
    let lazy_stream = VgmStream::from_generator(generator);
    let lazy_commands = drain_finite_stream(lazy_stream);
    assert_eq!(lazy_commands, expected_commands);

    // The same conversion should also work through `VgmCallbackStream`.
    // Its `Iterator::next()` returns `None` on `EndOfStream` (rather than
    // yielding it), so a plain `for` loop terminates on its own.
    let generator =
        to_vgm_stream_generator(package, MdxToVgmOptions::default()).expect("convert MDX lazily");
    let mut callback_stream = VgmCallbackStream::new(VgmStream::from_generator(generator));
    callback_stream.set_loop_count(Some(1));
    let mut callback_commands = Vec::new();
    for result in callback_stream {
        match result.expect("unexpected stream error") {
            StreamResult::Command(cmd) => callback_commands.push(cmd),
            StreamResult::EndOfStream => unreachable!("iterator stops before yielding this"),
            StreamResult::NeedsMoreData => panic!("generator-backed stream needs no data"),
        }
    }
    assert_eq!(callback_commands, expected_commands);
}

/// Drains a stream to completion, capping loop playback at one pass.
///
/// `VgmStream` never yields the trailing `EndOfData` command itself (it
/// consumes it internally to signal end-of-stream/looping), so this is the
/// comparable, filtered baseline to diff lazy vs. eager output against,
/// rather than comparing against a `VgmDocument`'s raw `.commands`.
fn drain_finite_stream(mut stream: VgmStream) -> Vec<VgmCommand> {
    stream.set_loop_count(Some(1));
    let mut commands = Vec::new();
    loop {
        match stream.next().expect("stream should not be empty") {
            Ok(StreamResult::Command(cmd)) => commands.push(cmd),
            Ok(StreamResult::EndOfStream) => break,
            Ok(StreamResult::NeedsMoreData) => panic!("generator-backed stream needs no data"),
            Err(e) => panic!("unexpected stream error: {e}"),
        }
    }
    commands
}

/// PDX sidecar filenames for the real MDX fixtures under `assets/mdx` that
/// need one to fully resolve (see also `real_mdx_and_pdx_fixtures_resolve_pcm_references`).
const REAL_FIXTURE_PDX_PAIRS: &[(&str, &str)] = &[("mdx_fm_loop.mdx", "mdx_fm_loop.pdx")];

#[test]
fn real_mdx_fixtures_lazy_stream_matches_eager_conversion_with_finite_loop_count() {
    // A finite `loop_count` takes the exact same code path in both the
    // eager (`to_vgm_document`) and lazy (`to_vgm_stream_generator`) drivers
    // (see `PlaybackState::take_repeating_jump_to`'s `Some(limit)` branch,
    // which does not consult `mark_native_loop` at all), so the two are
    // logically guaranteed to produce byte-identical command sequences.
    // Verify that guarantee against every real-world fixture, not just the
    // synthetic one above, since real files exercise nested repeat blocks,
    // PCM tracks and other features the synthetic fixture does not.
    let asset_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mdx");
    let mut mdx_paths = fs::read_dir(&asset_dir)
        .expect("read assets/mdx")
        .map(|entry| entry.expect("read assets/mdx entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("mdx"))
        })
        .collect::<Vec<_>>();
    mdx_paths.sort();
    assert!(!mdx_paths.is_empty(), "expected real MDX fixtures to exist");

    let options = MdxToVgmOptions {
        loop_count: Some(2),
        ..MdxToVgmOptions::default()
    };

    for path in mdx_paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let mdx_bytes = fs::read(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));
        let pdx_bytes = REAL_FIXTURE_PDX_PAIRS
            .iter()
            .find(|(mdx, _)| *mdx == name)
            .map(|(_, pdx)| {
                fs::read(asset_dir.join(pdx)).unwrap_or_else(|e| panic!("read {pdx}: {e}"))
            });
        let package = MdxPackage::parse(&mdx_bytes, pdx_bytes.as_deref())
            .unwrap_or_else(|e| panic!("parse {name}: {e:?}"));

        let expected_document = to_vgm_document(&package, &options)
            .unwrap_or_else(|e| panic!("eager convert {name}: {e:?}"));
        let expected_commands = drain_finite_stream(VgmStream::from_document(expected_document));

        let generator = to_vgm_stream_generator(package, options)
            .unwrap_or_else(|e| panic!("lazy convert {name}: {e:?}"));
        let lazy_commands = drain_finite_stream(VgmStream::from_generator(generator));

        assert_eq!(lazy_commands, expected_commands, "mismatch for {name}");
    }
}

#[test]
fn real_mdx_fixture_lazy_stream_prefix_matches_native_loop_document() {
    // Under the default `loop_count: None`, the eager path stops once an
    // unconditional repeat is seen a second time and records that position
    // as a native VGM loop point (`mark_native_loop: true`), while the lazy
    // path just keeps simulating the same repeat forever instead
    // (`mark_native_loop: false`, since it never retains history to loop
    // back to). Both run the identical simulation up to that point, EXCEPT
    // for the shared final tick in which the repeat is detected a second
    // time: the eager side freezes that track in place right there (so its
    // document ends mid-tick), while the lazy side's `process_commands`
    // does not pause and immediately keeps consuming whatever commands
    // follow the jump target, so it does not reproduce that exact partial
    // tick. Verified empirically (see PR discussion) to affect only the
    // trailing command(s) of the eager document, never anything earlier.
    let asset_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mdx");
    let mdx_bytes = fs::read(asset_dir.join("mdx_fm_loop.mdx")).expect("read mdx_fm_loop.mdx");
    let package = MdxPackage::parse(&mdx_bytes, None).expect("parse mdx_fm_loop.mdx");

    let expected_document = to_vgm_document(&package, &MdxToVgmOptions::default())
        .expect("eager convert mdx_fm_loop.mdx");
    assert!(
        expected_document.loop_command_index().is_some(),
        "mdx_fm_loop.mdx is expected to have a native loop point for this test to be meaningful"
    );
    let expected_commands = drain_finite_stream(VgmStream::from_document(expected_document));

    let generator = to_vgm_stream_generator(package, MdxToVgmOptions::default())
        .expect("lazy convert mdx_fm_loop.mdx");
    let mut lazy_stream = VgmStream::from_generator(generator);
    let mut lazy_commands = Vec::with_capacity(expected_commands.len());
    while lazy_commands.len() < expected_commands.len() {
        match lazy_stream
            .next()
            .expect("infinite-loop generator stream should not be empty")
        {
            Ok(StreamResult::Command(cmd)) => lazy_commands.push(cmd),
            other => panic!("unexpected result while draining lazy stream: {other:?}"),
        }
    }

    // Allow only the last handful of commands (the boundary tick described
    // above) to disagree; everything before that must match exactly.
    const MAX_TRAILING_DIVERGENCE: usize = 8;
    let common_prefix_len = expected_commands
        .iter()
        .zip(lazy_commands.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let diverging = expected_commands.len() - common_prefix_len;
    assert!(
        diverging <= MAX_TRAILING_DIVERGENCE,
        "expected only the final boundary tick to diverge (<= {MAX_TRAILING_DIVERGENCE} \
         commands), but {diverging} of {} trailing commands differ: eager={:?} lazy={:?}",
        expected_commands.len(),
        &expected_commands[common_prefix_len..],
        &lazy_commands[common_prefix_len..expected_commands.len()],
    );
}

#[test]
fn real_mdx_and_pdx_fixtures_resolve_pcm_references() {
    let asset_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mdx");
    let pdx_bytes = fs::read(asset_dir.join("mdx_fm_loop.pdx")).expect("read mdx_fm_loop.pdx");
    let mut paths = fs::read_dir(&asset_dir)
        .expect("read GR fixture directory")
        .map(|entry| entry.expect("read GR fixture entry").path())
        .filter(|path| {
            path.is_file()
                && path.file_name().is_some_and(|name| {
                    name.to_string_lossy().starts_with("mdx_pcm_")
                        && path
                            .extension()
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("mdx"))
                })
        })
        .collect::<Vec<_>>();
    paths.sort();

    for path in paths {
        let mdx_bytes = fs::read(&path).expect("read GR MDX fixture");
        let package = MdxPackage::parse(&mdx_bytes, Some(&pdx_bytes))
            .unwrap_or_else(|error| panic!("parse {}: {error:?}", path.display()));
        assert_eq!(package.pdx_name(), Some("mdx_fm_loop.pdx"));
        let references = package.pcm_references();
        assert!(
            !references.is_empty(),
            "{} should contain PCM notes",
            path.display()
        );
        assert!(
            references
                .iter()
                .all(|reference| reference.sample.is_some())
        );
    }
}

#[test]
fn parses_mdx_fixtures_and_round_trips_them() {
    let asset_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mdx");
    let entries = match fs::read_dir(&asset_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return,
        Err(error) => panic!("read {}: {error}", asset_dir.display()),
    };
    let mut paths = entries
        .map(|entry| entry.expect("read MDX asset directory entry").path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("mdx"))
        })
        .collect::<Vec<_>>();
    paths.sort();
    if paths.is_empty() {
        return;
    }

    for path in &paths {
        let bytes = fs::read(path).expect("read MDX fixture");
        let document = MdxDocument::parse(&bytes)
            .unwrap_or_else(|error| panic!("parse {}: {error:?}", path.display()));
        let serialized = document.to_bytes().unwrap();
        assert_eq!(
            serialized,
            bytes,
            "round-trip failed for {}",
            path.display()
        );
        let reparsed = MdxDocument::parse(&serialized)
            .unwrap_or_else(|error| panic!("reparse {}: {error:?}", path.display()));
        assert_eq!(
            reparsed.to_bytes().unwrap(),
            serialized,
            "round-trip failed for {}",
            path.display()
        );
    }
}
