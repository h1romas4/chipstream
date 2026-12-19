use chipstream::sequencer::{
    Chip, Instance, VgmRenderLimits, VgmRenderResource, VgmSequencer, VgmSequencerError,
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
