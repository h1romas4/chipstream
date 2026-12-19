use chipstream::sequencer::{
    Chip, ChipFactoryRegistry, Instance, VgmRenderLimits, VgmRenderResource, VgmSequencer,
    VgmSequencerError,
};
use soundlog::vgm::{VgmBuilder, command::WaitSamples};

fn make_player(chips: &[(Chip, u32)], wait: u16) -> VgmSequencer<'static> {
    let mut builder = VgmBuilder::new();
    for (chip, clock) in chips {
        builder.register_chip(chip.clone(), Instance::Primary, *clock);
    }
    builder.add_vgm_command(WaitSamples(wait));
    VgmSequencer::new(builder.finalize(), 48_000, 256, Default::default()).unwrap()
}

#[test]
fn very_low_native_rate_cannot_grow_another_voice_queue_without_limit() {
    let mut player = make_player(&[(Chip::Ym2151, 64), (Chip::Ym2612, 7_670_454)], 44_100);
    player
        .set_render_limits(VgmRenderLimits {
            max_queued_frames_per_voice: 512,
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::VoiceQueuedFrames,
            limit: 512,
            attempted: 513,
            chip: Chip::Ym2612,
            ..
        })
    ));
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::StreamFailed)
    ));
}

#[test]
fn default_queue_limit_rejects_prolonged_lookahead() {
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 64);
    builder.register_chip(Chip::Ym2612, Instance::Primary, 7_670_454);
    for _ in 0..8 {
        builder.add_vgm_command(WaitSamples(44_100));
    }
    let mut player =
        VgmSequencer::new(builder.finalize(), 48_000, 256, Default::default()).unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::VoiceQueuedFrames,
            limit: 262_144,
            attempted: 262_145,
            chip: Chip::Ym2612,
            ..
        })
    ));
}

#[cfg(feature = "huc6280")]
#[test]
fn extreme_native_rate_is_rejected_before_capture_allocation() {
    let mut player = make_player(&[(Chip::Huc6280, 1_073_741_823)], 44_100);
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::NativeSamplesPerCapture,
            limit: 1_048_576,
            chip: Chip::Huc6280,
            ..
        })
    ));
}

#[test]
fn native_work_and_queued_frames_are_limited_across_voices() {
    let chips = [(Chip::Ym2151, 3_579_545), (Chip::Ym2612, 7_670_454)];
    let mut player = make_player(&chips, 1000);
    player
        .set_render_limits(VgmRenderLimits {
            max_native_samples_per_render: 700,
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::NativeSamplesPerRender,
            limit: 700,
            chip: Chip::Ym2151,
            ..
        })
    ));

    let mut player = make_player(&chips, 1000);
    player
        .set_render_limits(VgmRenderLimits {
            max_queued_frames_per_voice: 400,
            max_total_queued_frames: 300,
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::TotalQueuedFrames,
            limit: 300,
            attempted: 301,
            chip: Chip::Ym2151,
            ..
        })
    ));
}

#[test]
fn final_resampler_drain_respects_queue_limits() {
    let mut player = make_player(&[(Chip::Ym2151, 3_579_545)], 64);
    player
        .set_render_limits(VgmRenderLimits {
            max_queued_frames_per_voice: 32,
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::VoiceQueuedFrames,
            limit: 32,
            ..
        })
    ));
}

#[test]
fn limits_cannot_change_after_rendering_starts() {
    let mut player = make_player(&[(Chip::Ym2151, 3_579_545)], 1000);
    assert!(player.render().unwrap().is_some());
    assert!(matches!(
        player.set_render_limits(VgmRenderLimits::default()),
        Err(VgmSequencerError::RenderLimitsAfterPlayback)
    ));
}

#[test]
fn seeking_uses_render_limits_and_fails_the_sequencer() {
    let mut player = make_player(&[(Chip::Ym2151, 3_579_545)], 1000);
    player
        .set_render_limits(VgmRenderLimits {
            max_native_samples_per_render: 0,
            ..Default::default()
        })
        .unwrap();
    let checkpoint = player.checkpoint().unwrap();
    assert!(matches!(
        player.seek_to_frame(&checkpoint, 1),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::NativeSamplesPerRender,
            limit: 0,
            ..
        })
    ));
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::StreamFailed)
    ));
}

#[test]
fn factory_backend_is_checked_before_generating_samples() {
    use std::cell::Cell;
    use std::rc::Rc;

    use chipstream::chip::{ChipError, ChipRegisterWrite, SoundChip};

    struct FastBackend {
        clock: u32,
        calls: Rc<Cell<usize>>,
    }

    impl SoundChip for FastBackend {
        fn chip_type(&self) -> &Chip {
            &Chip::Ym2151
        }
        fn clock(&self) -> u32 {
            self.clock
        }
        fn sample_rate(&self) -> u32 {
            10_000_000
        }
        fn channels(&self) -> usize {
            2
        }
        fn apply_register_write(&mut self, _: ChipRegisterWrite) -> Result<(), ChipError> {
            Ok(())
        }
        fn generate(&mut self, _: &mut [i32]) -> Result<(), ChipError> {
            self.calls.set(self.calls.get() + 1);
            Ok(())
        }
        fn reset(&mut self) {}
    }

    let calls = Rc::new(Cell::new(0));
    let observed = Rc::clone(&calls);
    let mut factories = ChipFactoryRegistry::new();
    factories.register(Chip::Ym2151, move |config| {
        Ok(Box::new(FastBackend {
            clock: config.clock(),
            calls: Rc::clone(&observed),
        }))
    });
    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 3_579_545);
    builder.add_vgm_command(WaitSamples(1000));
    let mut player = VgmSequencer::new_with_factories(
        builder.finalize(),
        48_000,
        256,
        Default::default(),
        factories,
    )
    .unwrap();
    player
        .set_render_limits(VgmRenderLimits {
            max_native_samples_per_capture: 100,
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        player.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::NativeSamplesPerCapture,
            limit: 100,
            attempted,
            chip: Chip::Ym2151,
            ..
        }) if attempted > 100
    ));
    assert_eq!(calls.get(), 0);
}

#[cfg(all(feature = "gb_dmg", feature = "nes_apu"))]
#[test]
fn fixed_rate_chips_bound_clock_dependent_work() {
    for (chip, normal_clock) in [(Chip::GbDmg, 4_194_304), (Chip::NesApu, 1_789_773)] {
        let mut normal = make_player(&[(chip.clone(), normal_clock * 16)], 1000);
        assert!(normal.render().unwrap().is_some(), "{chip:?}");

        let mut extreme = make_player(&[(chip.clone(), 1_073_741_823)], 1000);
        assert!(
            matches!(
                extreme.render(),
                Err(VgmSequencerError::ResourceLimitExceeded {
                    resource: VgmRenderResource::FixedRateClockTicksPerRender,
                    limit: 4_194_304,
                    chip: actual,
                    ..
                }) if actual == chip
            ),
            "{chip:?}"
        );
    }

    let mut combined = make_player(&[(Chip::GbDmg, 4_194_304), (Chip::NesApu, 1_789_773)], 1000);
    combined
        .set_render_limits(VgmRenderLimits {
            max_fixed_rate_clock_ticks_per_render: 32_000,
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        combined.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::FixedRateClockTicksPerRender,
            limit: 32_000,
            chip: Chip::NesApu,
            ..
        })
    ));
}

#[cfg(feature = "gb_dmg")]
#[test]
fn fixed_rate_clock_tick_limit_is_inclusive() {
    let make = || {
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::GbDmg, Instance::Primary, 4_194_304);
        builder.add_vgm_command(WaitSamples(1000));
        VgmSequencer::new(builder.finalize(), 48_000, 1, Default::default()).unwrap()
    };
    let ticks = (256_usize * 4_194_304).div_ceil(44_100);
    let mut exact = make();
    exact
        .set_render_limits(VgmRenderLimits {
            max_fixed_rate_clock_ticks_per_render: ticks,
            ..Default::default()
        })
        .unwrap();
    assert!(exact.render().unwrap().is_some());

    let mut below = make();
    below
        .set_render_limits(VgmRenderLimits {
            max_fixed_rate_clock_ticks_per_render: ticks - 1,
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        below.render(),
        Err(VgmSequencerError::ResourceLimitExceeded {
            resource: VgmRenderResource::FixedRateClockTicksPerRender,
            attempted,
            ..
        }) if attempted == ticks
    ));
}
