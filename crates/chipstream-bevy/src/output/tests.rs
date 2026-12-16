use super::*;
use bevy::audio::Source;
use chipstream::chip::SampleRate as ChipRate;

#[test]
fn configured_queue_can_supply_a_large_decoder_burst() {
    use std::num::NonZeroUsize;

    let config = NativeOutputConfig {
        buffer_blocks: NonZeroUsize::new(16).unwrap(),
    };
    let (sender, receiver) = native_output_channel(config);
    for _ in 0..config.buffer_blocks.get() {
        sender
            .try_send(Ok(StereoBlock::new(
                ChipRate::from_hz(RATE),
                vec![[0.25, 0.5]; crate::CHUNK],
            )
            .unwrap()))
            .unwrap();
    }
    let metrics = Arc::new(StreamMetrics::default());
    let mut decoder = MixerDecoder::new(receiver, Arc::clone(&metrics));
    for _ in 0..(8 * crate::CHUNK) {
        assert_eq!(decoder.next(), Some(0.25));
        assert_eq!(decoder.next(), Some(0.5));
    }
    assert_eq!(metrics.snapshot().underruns, 0);
}

#[test]
fn decoder_keeps_underruns_and_pcm_stereo_aligned() {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let source = MixerSource(
        Mutex::new(Some(receiver)),
        Arc::new(StreamMetrics::default()),
    );
    let mut decoder = source.decoder();
    assert_eq!(decoder.next(), Some(0.0));
    sender
        .send(Ok(StereoBlock::new(
            ChipRate::from_hz(RATE),
            vec![[0.25, 0.5]],
        )
        .unwrap()))
        .unwrap();
    assert_eq!(decoder.next(), Some(0.0));
    assert_eq!(decoder.next(), Some(0.25));
    assert_eq!(decoder.next(), Some(0.5));
    drop(sender);
    assert_eq!(decoder.next(), None);
    assert_eq!(decoder.current_span_len(), Some(0));
}

#[test]
fn finite_decoder_preserves_stereo_frames_with_preinitialized_player() {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let frames = vec![[0.1, 0.2], [0.3, 0.4], [0.5, 0.6]];
    sender
        .send(Ok(StereoBlock::new(
            ChipRate::from_hz(RATE),
            frames.clone(),
        )
        .unwrap()))
        .unwrap();
    drop(sender);
    let (mixer, mut output) = rodio::mixer::mixer(
        bevy::audio::ChannelCount::new(2).unwrap(),
        bevy::audio::SampleRate::new(RATE).unwrap(),
    );
    let (player, source) = rodio::Player::new();
    player.append(MixerDecoder::new(
        receiver,
        Arc::new(StreamMetrics::default()),
    ));
    mixer.add(source);
    for expected in frames.into_iter().flatten() {
        assert_eq!(output.next(), Some(expected));
    }
}

#[test]
fn metrics_count_completed_frames_and_separate_underruns() {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let metrics = Arc::new(StreamMetrics::default());
    let mut decoder = MixerDecoder::new(receiver, Arc::clone(&metrics));
    assert_eq!(decoder.next(), Some(0.0));
    assert_eq!(metrics.snapshot().underruns, 0);
    assert_eq!(decoder.next(), Some(0.0));
    assert_eq!(metrics.snapshot().underruns, 1);
    assert_eq!(metrics.consumed(), 0);
    metrics.generated(1);
    sender
        .send(Ok(StereoBlock::new(
            ChipRate::from_hz(RATE),
            vec![[1.0, 2.0]],
        )
        .unwrap()))
        .unwrap();
    assert_eq!(decoder.next(), Some(1.0));
    assert!(!metrics.snapshot().started);
    assert_eq!(decoder.next(), Some(2.0));
    let snapshot = metrics.snapshot();
    assert!(snapshot.started);
    assert_eq!(metrics.consumed(), 1);
    assert_eq!(
        (snapshot.generated, snapshot.consumed, snapshot.underruns),
        (1, 1, 1)
    );
}

#[test]
fn decoder_reports_worker_error_after_queued_audio() {
    let (sender, receiver) = crossbeam_channel::bounded(2);
    sender
        .send(Ok(StereoBlock::new(
            ChipRate::from_hz(RATE),
            vec![[0.5, 0.25]],
        )
        .unwrap()))
        .unwrap();
    sender.send(Err("test error".into())).unwrap();
    let mut decoder = MixerDecoder::new(receiver, Arc::new(StreamMetrics::default()));
    assert_eq!(decoder.next(), Some(0.5));
    assert_eq!(decoder.next(), Some(0.25));
    assert_eq!(decoder.next(), None);
    assert_eq!(decoder.next(), None);
}
