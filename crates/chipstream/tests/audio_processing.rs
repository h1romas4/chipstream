use std::f32::consts::PI;
use std::num::NonZeroU32;

use chipstream::audio::{
    AudioError, Gain, GainRamp, StereoBalance, StereoBlock, StereoEffect, StereoMixer,
    StereoResampler, TimelineMixer, TimelineMixerError,
};
#[cfg(feature = "okim6258")]
use chipstream::audio::{ChipCapture, StereoMatrix};
use chipstream::chip::SampleRate;
#[cfg(feature = "okim6258")]
use chipstream::chip::{ClockDivider, Okim6258, SoundChip};

fn block(rate: u32, frames: Vec<[f32; 2]>) -> StereoBlock {
    StereoBlock::new(SampleRate::from_hz(rate), frames).unwrap()
}

#[test]
fn transform_preserves_block_on_errors_and_reuses_scratch() {
    let mut block = block(48_000, vec![[1.0, 2.0], [3.0, 4.0]]);
    let mut scratch = Vec::new();
    block
        .try_transform(&mut scratch, |frames| {
            for frame in frames {
                frame.swap(0, 1);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(block.frames(), &[[2.0, 1.0], [4.0, 3.0]]);
    let before = block.clone();

    assert!(matches!(
        block.try_transform(&mut scratch, |frames| {
            frames[0] = [9.0, 9.0];
            Err(AudioError::InvalidGain)
        }),
        Err(AudioError::InvalidGain)
    ));
    assert_eq!(block, before);
    assert!(matches!(
        block.try_transform(&mut scratch, |frames| {
            frames[1][0] = f32::NAN;
            Ok(())
        }),
        Err(AudioError::NonFiniteSample)
    ));
    assert_eq!(block, before);
    block
        .try_transform(&mut scratch, |frames| {
            frames[0][0] = 7.0;
            Ok(())
        })
        .unwrap();
    assert_eq!(block.frames(), &[[7.0, 1.0], [4.0, 3.0]]);
    assert_eq!(block.sample_rate(), SampleRate::from_hz(48_000));
}

fn convert_all(src: &StereoBlock, output: u32, chunk: usize) -> Vec<[f32; 2]> {
    let input_rate = src.sample_rate().floor_hz();
    let mut resampler = StereoResampler::new(output, input_rate, input_rate, chunk).unwrap();
    let mut output = resampler.process(src).unwrap().frames().to_vec();
    output.extend_from_slice(resampler.finish().unwrap().frames());
    output
}

#[test]
#[cfg(feature = "okim6258")]
fn matrix_preserves_native_layout_and_applies_oki_pan() {
    let mut route = ChipCapture::new(Okim6258::new(8_000_000).unwrap());
    route.chip_mut().set_divider(ClockDivider::Div512).unwrap();
    route
        .chip_mut()
        .write(soundlog::chip::Okim6258Spec {
            register: 0,
            value: 2,
        })
        .unwrap();
    route
        .chip_mut()
        .write(soundlog::chip::Okim6258Spec {
            register: 1,
            value: 0x21,
        })
        .unwrap();
    route
        .chip_mut()
        .write(soundlog::chip::Okim6258Spec {
            register: 2,
            value: 1,
        })
        .unwrap();
    let mut raw = [0; 2];
    let native = route.capture(&mut raw).unwrap();
    let matrix = StereoMatrix::new(vec![[1.0 / 32768.0; 2]]).unwrap();
    let stereo = matrix.convert(&native).unwrap();
    assert_eq!(
        stereo.frames(),
        &[[0.0, 64.0 / 32768.0], [0.0, 192.0 / 32768.0]]
    );
    assert_eq!(stereo.sample_rate(), native.sample_rate_ratio());
    let mut buffer = Vec::with_capacity(16);
    buffer.push([9.0, 9.0]);
    let pointer = buffer.as_ptr();
    let reused = matrix.convert_into(&native, buffer).unwrap();
    assert_eq!(reused, stereo);
    let buffer = reused.into_frames();
    assert_eq!(buffer.as_ptr(), pointer);
    assert_eq!(buffer.len(), 2);
    let wrong = StereoMatrix::new(vec![[1.0, 0.0], [0.0, 1.0]]).unwrap();
    assert!(matches!(
        wrong.convert(&native),
        Err(AudioError::ChannelMismatch {
            expected: 2,
            actual: 1
        })
    ));
    assert!(matches!(
        StereoMatrix::new(vec![]),
        Err(AudioError::InvalidMatrix)
    ));
    assert!(matches!(
        StereoMatrix::new(vec![[f32::NAN, 1.0]]),
        Err(AudioError::InvalidMatrix)
    ));
}

#[test]
fn mixer_effects_do_not_clip_and_reject_invalid_inputs() {
    let mut bus = block(48_000, vec![[0.8, -0.5], [0.2, 0.1]]);
    let input = block(48_000, vec![[0.8, 0.5], [0.4, -0.1]]);
    StereoMixer::mix(&mut bus, &input, 1.0).unwrap();
    assert_eq!(bus.frames(), &[[1.6, 0.0], [0.6, 0.0]]);
    Gain::new(0.5).unwrap().process(&mut bus).unwrap();
    StereoBalance::new(0.5).unwrap().process(&mut bus).unwrap();
    assert_eq!(bus.frames(), &[[0.4, 0.0], [0.15, 0.0]]);
    let before = bus.clone();
    assert!(matches!(
        StereoMixer::mix(&mut bus, &block(44_100, vec![[0.0; 2]; 2]), 1.0),
        Err(AudioError::RateMismatch { .. })
    ));
    assert!(matches!(
        StereoMixer::mix(&mut bus, &block(48_000, vec![[0.0; 2]; 1]), 1.0),
        Err(AudioError::FrameMismatch { .. })
    ));
    assert!(matches!(
        StereoMixer::mix(&mut bus, &input, f32::NAN),
        Err(AudioError::InvalidGain)
    ));
    assert_eq!(bus, before);
    assert!(matches!(Gain::new(-1.0), Err(AudioError::InvalidGain)));
    assert!(matches!(
        StereoBalance::new(1.1),
        Err(AudioError::InvalidBalance)
    ));
    assert!(matches!(
        StereoBlock::new(SampleRate::from_hz(1), vec![[f32::INFINITY, 0.0]]),
        Err(AudioError::NonFiniteSample)
    ));
}

#[test]
fn mixer_accepts_equivalent_fractional_rates_and_rejects_overflow() {
    let a = SampleRate::from_ratio(96_000, NonZeroU32::new(2).unwrap());
    let mut bus = StereoBlock::new(a, vec![[f32::MAX, 0.0]]).unwrap();
    let input = block(48_000, vec![[f32::MAX, 1.0]]);
    let before = bus.clone();
    assert!(matches!(
        StereoMixer::mix(&mut bus, &input, 1.0),
        Err(AudioError::NonFiniteSample)
    ));
    assert_eq!(bus, before);
    assert!(matches!(
        Gain::new(2.0).unwrap().process(&mut bus),
        Err(AudioError::NonFiniteSample)
    ));
    assert_eq!(bus, before);
    StereoMixer::mix(&mut bus, &input, 0.0).unwrap();
}

#[test]
fn mixer_ramps_crossfade_across_block_boundaries() {
    let input_a = block(48_000, vec![[1.0, 0.0]; 4]);
    let input_b = block(48_000, vec![[0.0, 1.0]; 4]);
    let mut output = block(48_000, vec![[0.0; 2]; 4]);
    StereoMixer::mix_ramp(&mut output, &input_a, 1.0, 0.5).unwrap();
    StereoMixer::mix_ramp(&mut output, &input_b, 0.0, 0.5).unwrap();
    assert_eq!(
        output.frames(),
        &[[1.0, 0.0], [0.875, 0.125], [0.75, 0.25], [0.625, 0.375]]
    );

    let mut next = block(48_000, vec![[0.0; 2]; 1]);
    StereoMixer::mix_ramp(&mut next, &block(48_000, vec![[1.0, 0.0]]), 0.5, 0.0).unwrap();
    StereoMixer::mix_ramp(&mut next, &block(48_000, vec![[0.0, 1.0]]), 0.5, 1.0).unwrap();
    assert_eq!(next.frames(), &[[0.5, 0.5]]);
}

#[test]
fn mixer_ramp_rejects_errors_without_changing_destination() {
    let mut output = block(48_000, vec![[f32::MAX, 0.0]; 2]);
    let input = block(48_000, vec![[f32::MAX, 1.0]; 2]);
    let before = output.clone();
    assert!(matches!(
        StereoMixer::mix_ramp(&mut output, &input, 0.0, f32::NAN),
        Err(AudioError::InvalidGain)
    ));
    assert!(matches!(
        StereoMixer::mix_ramp(&mut output, &input, 0.0, 2.0),
        Err(AudioError::NonFiniteSample)
    ));
    assert_eq!(output, before);
    let mut empty = block(48_000, vec![]);
    StereoMixer::mix_ramp(&mut empty, &block(48_000, vec![]), 0.0, 1.0).unwrap();
}

#[test]
fn timed_mix_crossfades_at_frame_boundaries_independent_of_block_size() {
    let outgoing = GainRamp::new(2, 4, 1.0, 0.0).unwrap();
    let incoming = GainRamp::new(2, 4, 0.0, 1.0).unwrap();
    let render = |chunk: usize| {
        let mut frames = Vec::new();
        for start in (0..8).step_by(chunk) {
            let length = chunk.min(8 - start);
            let mut output = block(48_000, vec![[0.0; 2]; length]);
            let a = block(48_000, vec![[1.0, 0.0]; length]);
            let b = block(48_000, vec![[0.0, 1.0]; length]);
            StereoMixer::mix_timed(&mut output, &a, start as u32, &outgoing).unwrap();
            StereoMixer::mix_timed(&mut output, &b, start as u32, &incoming).unwrap();
            frames.extend_from_slice(output.frames());
        }
        frames
    };
    let expected = vec![
        [1.0, 0.0],
        [1.0, 0.0],
        [1.0, 0.0],
        [0.75, 0.25],
        [0.5, 0.5],
        [0.25, 0.75],
        [0.0, 1.0],
        [0.0, 1.0],
    ];
    for chunk in [1, 3, 8] {
        assert_eq!(render(chunk), expected);
    }
}

#[test]
fn timed_mix_validates_ramps_and_timeline_overflow() {
    let instant = GainRamp::new(10, 0, 0.0, 1.0).unwrap();
    assert_eq!(instant.gain_at(9), 0.0);
    assert_eq!(instant.gain_at(10), 1.0);
    assert!(matches!(
        GainRamp::new(0, 1, -1.0, 0.0),
        Err(AudioError::InvalidGain)
    ));
    assert!(matches!(
        GainRamp::new(u32::MAX, 1, 0.0, 1.0),
        Err(AudioError::TimelineOverflow)
    ));
    let mut output = block(48_000, vec![[0.0; 2]; 2]);
    let before = output.clone();
    assert!(matches!(
        StereoMixer::mix_timed(
            &mut output,
            &block(48_000, vec![[1.0; 2]; 2]),
            u32::MAX - 1,
            &instant
        ),
        Err(AudioError::TimelineOverflow)
    ));
    assert_eq!(output, before);
}

#[test]
fn gain_ramp_handles_long_timelines_and_large_gains_with_f32_precision() {
    let ramp = GainRamp::new(100, 4_000_000_000, 1.0, 0.0).unwrap();
    assert_eq!(ramp.gain_at(100), 1.0);
    assert!((ramp.gain_at(1_000_000_100) - 0.75).abs() < 0.000_001);
    assert!((ramp.gain_at(2_000_000_100) - 0.5).abs() < 0.000_001);
    assert!((ramp.gain_at(3_000_000_100) - 0.25).abs() < 0.000_001);
    assert_eq!(ramp.gain_at(4_000_000_100), 0.0);

    let extreme = GainRamp::new(u32::MAX - 4, 4, 0.0, f32::MAX).unwrap();
    assert_eq!(extreme.gain_at(u32::MAX - 2), f32::MAX * 0.5);
    assert_eq!(extreme.gain_at(u32::MAX), f32::MAX);
    let descending = GainRamp::new(0, 4, f32::MAX, 0.0).unwrap();
    assert_eq!(descending.gain_at(2), f32::MAX * 0.5);
}

#[test]
fn timeline_mixer_keeps_multiple_automations_aligned_across_chunks() {
    let render = |chunk: usize| {
        let mut mixer = TimelineMixer::new(SampleRate::from_hz(48_000)).unwrap();
        let a = mixer.add_channel(1.0).unwrap();
        let b = mixer.add_channel(0.0).unwrap();
        mixer.schedule_gain(a, 2, 4, 0.0).unwrap();
        mixer.schedule_gain(b, 2, 4, 1.0).unwrap();
        mixer.schedule_gain(b, 4, 2, 0.0).unwrap();
        let mut result = Vec::new();
        for start in (0..8).step_by(chunk) {
            let length = chunk.min(8 - start);
            let a_block = block(48_000, vec![[1.0, 0.0]; length]);
            let b_block = block(48_000, vec![[0.0, 1.0]; length]);
            let output = mixer
                .render(length, &[(a, &a_block), (b, &b_block)])
                .unwrap();
            result.extend_from_slice(output.frames());
        }
        assert_eq!(mixer.position_frames(), 8);
        result
    };
    let expected = vec![
        [1.0, 0.0],
        [1.0, 0.0],
        [1.0, 0.0],
        [0.75, 0.25],
        [0.5, 0.5],
        [0.25, 0.25],
        [0.0, 0.0],
        [0.0, 0.0],
    ];
    for chunk in [1, 3, 8] {
        assert_eq!(render(chunk), expected);
    }
}

#[test]
fn timeline_mixer_rejects_bad_inputs_without_advancing() {
    let mut mixer = TimelineMixer::new(SampleRate::from_hz(48_000)).unwrap();
    let a = mixer.add_channel(1.0).unwrap();
    let removed = mixer.add_channel(1.0).unwrap();
    mixer.remove_channel(removed).unwrap();
    let valid = block(48_000, vec![[1.0; 2]; 2]);
    assert!(matches!(
        mixer.render(2, &[(a, &valid), (a, &valid)]),
        Err(TimelineMixerError::DuplicateChannel(_))
    ));
    assert!(matches!(
        mixer.render(2, &[(removed, &valid)]),
        Err(TimelineMixerError::UnknownChannel(_))
    ));
    assert!(matches!(
        mixer.render(2, &[(a, &block(44_100, vec![[1.0; 2]; 2]))]),
        Err(TimelineMixerError::Audio(AudioError::RateMismatch { .. }))
    ));
    assert!(matches!(
        mixer.render(3, &[(a, &valid)]),
        Err(TimelineMixerError::Audio(AudioError::FrameMismatch { .. }))
    ));
    assert_eq!(mixer.position_frames(), 0);
    mixer.schedule_gain(a, 2, 4, 0.0).unwrap();
    assert!(matches!(
        mixer.schedule_gain(a, 1, 0, 1.0),
        Err(TimelineMixerError::OutOfOrder { .. })
    ));
    assert!(matches!(
        mixer.schedule_gain(a, u32::MAX, 1, 0.0),
        Err(TimelineMixerError::Audio(AudioError::TimelineOverflow))
    ));
    assert_eq!(mixer.render(2, &[]).unwrap().frames(), &[[0.0; 2]; 2]);
    assert!(matches!(
        mixer.schedule_gain(a, 1, 0, 1.0),
        Err(TimelineMixerError::PastFrame { .. })
    ));
    assert_eq!(
        mixer.render(2, &[(a, &valid)]).unwrap().frames(),
        &[[1.0; 2], [0.75; 2]]
    );
}

#[test]
fn timeline_mixer_rebases_active_and_future_gain_changes() {
    let mut mixer = TimelineMixer::new(SampleRate::from_hz(48_000)).unwrap();
    let a = mixer.add_channel(1.0).unwrap();
    mixer.schedule_gain(a, 0, 8, 0.0).unwrap();
    mixer.schedule_gain(a, 6, 2, 1.0).unwrap();
    let block4 = block(48_000, vec![[1.0; 2]; 4]);
    assert_eq!(
        mixer.render(4, &[(a, &block4)]).unwrap().frames(),
        &[[1.0; 2], [0.875; 2], [0.75; 2], [0.625; 2]]
    );
    assert_eq!(mixer.rebase(), 4);
    assert_eq!(mixer.position_frames(), 0);
    assert_eq!(
        mixer.render(4, &[(a, &block4)]).unwrap().frames(),
        &[[0.5; 2], [0.375; 2], [0.25; 2], [0.625; 2]]
    );
    assert_eq!(
        mixer
            .render(1, &[(a, &block(48_000, vec![[1.0; 2]]))])
            .unwrap()
            .frames(),
        &[[1.0; 2]]
    );
}

#[test]
fn timeline_mixer_can_cancel_future_changes_and_interrupt_active_gain() {
    let mut mixer = TimelineMixer::new(SampleRate::from_hz(48_000)).unwrap();
    let a = mixer.add_channel(1.0).unwrap();
    mixer.schedule_gain(a, 0, 4, 0.0).unwrap();
    mixer.schedule_gain(a, 8, 2, 1.0).unwrap();
    let input = block(48_000, vec![[1.0; 2]; 2]);
    mixer.render(2, &[(a, &input)]).unwrap();
    assert_eq!(mixer.cancel_pending_gains(a).unwrap(), 1);
    mixer.schedule_gain(a, 2, 2, 1.0).unwrap();
    assert_eq!(
        mixer.render(2, &[(a, &input)]).unwrap().frames(),
        &[[0.5; 2], [0.75; 2]]
    );
    assert_eq!(
        mixer.render(2, &[(a, &input)]).unwrap().frames(),
        &[[1.0; 2], [1.0; 2]]
    );
}

#[test]
fn equivalent_rates_at_u32_limit_work_without_cross_product_overflow() {
    let rate = SampleRate::from_ratio(u32::MAX, NonZeroU32::new(u32::MAX).unwrap());
    let mut bus = StereoBlock::new(rate, vec![[0.0; 2]; 300]).unwrap();
    let input = block(1, vec![[1.0; 2]; 300]);
    StereoMixer::mix(&mut bus, &input, 1.0).unwrap();
    let mut converter = StereoResampler::new(1, 1, 1, 64).unwrap();
    let count = converter.process(&bus).unwrap().frames().len()
        + converter.finish().unwrap().frames().len();
    assert_eq!(count, 300);
}

#[test]
fn sinc_conversion_is_continuous_across_input_chunks() {
    let frames: Vec<_> = (0..4096)
        .map(|i| {
            let value = (2.0 * PI * 1000.0 * i as f32 / 96_000.0).sin();
            [value, -value]
        })
        .collect();
    let input = block(96_000, frames.clone());
    let whole = convert_all(&input, 48_000, 256);
    let mut converter = StereoResampler::new(48_000, 96_000, 96_000, 256).unwrap();
    let mut pieces = Vec::new();
    for slice in frames.chunks(37) {
        pieces.extend_from_slice(
            converter
                .process(&block(96_000, slice.to_vec()))
                .unwrap()
                .frames(),
        );
    }
    pieces.extend_from_slice(converter.finish().unwrap().frames());
    assert_eq!(whole.len(), 2048);
    assert_eq!(whole.len(), pieces.len());
    for (index, (a, b)) in whole.iter().zip(pieces).enumerate() {
        assert!((a[0] - b[0]).abs() < 1e-5, "index {index}: {a:?} {b:?}");
        assert!((a[1] - b[1]).abs() < 1e-5);
    }
    assert!(matches!(
        converter.finish(),
        Err(AudioError::StreamFinished)
    ));
    converter.reset();
    assert!(
        converter
            .process(&block(96_000, vec![[0.0; 2]; 16]))
            .is_ok()
    );
}

fn sine(rate: u32, frequency: f32, frames: usize) -> StereoBlock {
    block(
        rate,
        (0..frames)
            .map(|i| {
                let sample = (2.0 * PI * frequency * i as f32 / rate as f32).sin();
                [sample, sample]
            })
            .collect(),
    )
}

fn rms(frames: &[[f32; 2]]) -> f32 {
    (frames.iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / frames.len() as f32).sqrt()
}

#[test]
fn downsampling_attenuates_out_of_band_signal() {
    let pass = convert_all(&sine(96_000, 1000.0, 16_384), 32_000, 256);
    let reject = convert_all(&sine(96_000, 30_000.0, 16_384), 32_000, 256);
    let pass_rms = rms(&pass[256..pass.len() - 256]);
    let reject_rms = rms(&reject[256..reject.len() - 256]);
    assert!(pass_rms > 0.65 && pass_rms < 0.75, "{pass_rms}");
    assert!(reject_rms < 0.01, "{reject_rms}");
}

#[test]
fn finite_stream_preserves_final_samples_after_filter_drain() {
    let mut frames = vec![[0.0; 2]; 512];
    frames[511] = [1.0; 2];
    let output = convert_all(&block(48_000, frames), 48_000, 64);
    assert_eq!(output.len(), 512);
    assert!(output[480..].iter().any(|frame| frame[0].abs() > 0.1));
}

#[test]
fn fixed_point_duration_at_a_half_frame_boundary_is_within_one_frame() {
    let mut converter = StereoResampler::new(5, 6, 6, 8).unwrap();
    let input = block(6, vec![[1.0; 2]; 3]);
    let count = converter.process(&input).unwrap().frames().len()
        + converter.finish().unwrap().frames().len();
    assert!(count == 2 || count == 3, "{count}");
}

#[test]
fn rate_changes_preserve_history_and_duration() {
    let mut converter = StereoResampler::new(48_000, 24_000, 96_000, 128).unwrap();
    let a = converter
        .process(&block(96_000, vec![[1.0; 2]; 4096]))
        .unwrap();
    let b = converter
        .process(&block(24_000, vec![[1.0; 2]; 1024]))
        .unwrap();
    let tail = converter.finish().unwrap();
    assert_eq!(
        a.frames().len() + b.frames().len() + tail.frames().len(),
        4096
    );
    assert!(b.frames().iter().all(|frame| frame[0].is_finite()));
    assert!(
        b.frames()[300..]
            .iter()
            .all(|frame| (frame[0] - 1.0).abs() < 0.01)
    );
}

#[test]
fn rate_bounds_and_finished_stream_are_explicit_errors() {
    assert!(matches!(
        StereoResampler::new(0, 1, 2, 1),
        Err(AudioError::InvalidSampleRate)
    ));
    assert!(matches!(
        StereoResampler::new(48_000, 0, 2, 1),
        Err(AudioError::InvalidRateRange { .. })
    ));
    assert!(matches!(
        StereoResampler::new(48_000, 1, 2, 0),
        Err(AudioError::InvalidChunkSize)
    ));
    let mut converter = StereoResampler::new(48_000, 44_100, 96_000, 32).unwrap();
    assert!(matches!(
        converter.process(&block(24_000, vec![[0.0; 2]])),
        Err(AudioError::RateOutOfRange { .. })
    ));
    assert!(converter.finish().unwrap().frames().is_empty());
    assert!(matches!(
        converter.process(&block(48_000, vec![])),
        Err(AudioError::StreamFinished)
    ));
}

#[test]
fn short_and_rapidly_changing_streams_finish() {
    for (first, second) in [(96_000, 24_000), (24_000, 96_000)] {
        for length in [1, 16, 128, 512] {
            let mut converter = StereoResampler::new(48_000, 24_000, 96_000, 37).unwrap();
            let mut count = 0;
            for rate in [first, second, first, second] {
                count += converter
                    .process(&block(rate, vec![[0.5; 2]; length]))
                    .unwrap()
                    .frames()
                    .len();
            }

            count += converter.finish().unwrap().frames().len();
            let expected = (2.0 * length as f32 * 48_000.0 / first as f32
                + 2.0 * length as f32 * 48_000.0 / second as f32)
                .round() as usize;
            assert_eq!(count, expected, "{first} {second} {length}");
        }
    }
}

#[test]
fn large_rate_change_near_start_preserves_duration() {
    let mut converter = StereoResampler::new(48_000, 1_000, 192_000, 64).unwrap();
    let mut count = converter
        .process(&block(1_000, vec![[0.5; 2]]))
        .unwrap()
        .frames()
        .len();
    count += converter
        .process(&block(192_000, vec![[0.5; 2]; 1000]))
        .unwrap()
        .frames()
        .len();
    count += converter.finish().unwrap().frames().len();
    assert_eq!(count, 298);
}

#[test]
fn downsampling_to_upsampling_does_not_skip_the_new_rate() {
    let low = block(1_000, vec![[1.0; 2]; 512]);
    let convert = |prefix: bool| {
        let mut converter = StereoResampler::new(48_000, 1_000, 192_000, 64).unwrap();
        let mut output = Vec::new();
        if prefix {
            output.extend_from_slice(
                converter
                    .process(&block(192_000, vec![[0.0; 2]]))
                    .unwrap()
                    .frames(),
            );
        }
        output.extend_from_slice(converter.process(&low).unwrap().frames());
        output.extend_from_slice(converter.finish().unwrap().frames());
        output
    };
    let reference = convert(false);
    let changed = convert(true);
    assert_eq!(reference.len(), changed.len());
    for (index, (a, b)) in reference[1..200].iter().zip(&changed[1..200]).enumerate() {
        assert!((a[0] - b[0]).abs() < 0.02, "{index}: {a:?} {b:?}");
    }
}

#[test]
fn rate_changes_are_independent_of_input_block_partitioning() {
    let segments = [
        (96_000, vec![[0.25, -0.25]; 99]),
        (24_000, vec![[0.75, -0.75]; 201]),
        (72_000, vec![[-0.5, 0.5]; 277]),
    ];
    let convert = |chunk: usize| {
        let mut converter = StereoResampler::new(48_000, 24_000, 96_000, 64).unwrap();
        let mut result = Vec::new();
        for (rate, frames) in &segments {
            for part in frames.chunks(chunk) {
                result.extend_from_slice(
                    converter
                        .process(&block(*rate, part.to_vec()))
                        .unwrap()
                        .frames(),
                );
            }
        }
        result.extend_from_slice(converter.finish().unwrap().frames());
        result
    };
    let whole = convert(1000);
    let small = convert(7);
    assert_eq!(whole.len(), small.len());
    for (index, (a, b)) in whole.iter().zip(&small).enumerate() {
        assert!((a[0] - b[0]).abs() < 1e-5, "{index}: {a:?} {b:?}");
    }
}

#[test]
fn fractional_chip_rate_preserves_duration_and_reset_restarts_stream() {
    let rate = SampleRate::from_ratio(8_000_000, NonZeroU32::new(768).unwrap());
    let input = StereoBlock::new(rate, vec![[0.2; 2]; 4000]).unwrap();
    let mut converter = StereoResampler::new(48_000, 10_000, 11_000, 128).unwrap();
    let convert = |converter: &mut StereoResampler| {
        let mut frames = converter.process(&input).unwrap().frames().to_vec();
        frames.extend_from_slice(converter.finish().unwrap().frames());
        frames
    };
    let first = convert(&mut converter);
    assert_eq!(first.len(), 18_432);
    converter.reset();
    assert_eq!(first, convert(&mut converter));
}
