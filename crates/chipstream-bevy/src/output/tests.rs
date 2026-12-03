use super::*;
use bevy::audio::Source;
use chipstream::chip::SampleRate as ChipRate;
use std::sync::mpsc;

#[test]
fn decoder_keeps_underruns_and_pcm_stereo_aligned() {
    let (sender, receiver) = mpsc::sync_channel(1);
    let source = MixerSource(Mutex::new(Some(receiver)));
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
