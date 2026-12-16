#[cfg(not(target_arch = "wasm32"))]
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use bevy::audio::{ChannelCount, SampleRate, Source};
#[cfg(not(target_arch = "wasm32"))]
use bevy::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use bevy::reflect::TypePath;
#[cfg(not(target_arch = "wasm32"))]
use chipstream::audio::StereoBlock;

#[cfg(not(target_arch = "wasm32"))]
use crate::{NativeOutputConfig, RATE};

// Rodio rechecks speed at span boundaries; short spans quantize corrections.
#[cfg(not(target_arch = "wasm32"))]
const SPAN_SAMPLES: usize = 4096;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type PcmResult = Result<StereoBlock, String>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn native_output_channel(
    config: NativeOutputConfig,
) -> (Sender<PcmResult>, Receiver<PcmResult>) {
    crossbeam_channel::bounded(config.buffer_blocks.get())
}

#[derive(Default)]
pub(crate) struct StreamMetrics {
    generated: AtomicU32,
    consumed: AtomicU32,
    underruns: AtomicU32,
    started: AtomicBool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamSnapshot {
    pub generated: u32,
    pub consumed: u32,
    pub underruns: u32,
    pub started: bool,
}

impl StreamMetrics {
    #[cfg(any(test, target_arch = "wasm32"))]
    pub fn record_output(&self, consumed: u32, underruns: u32) {
        self.consumed.fetch_add(consumed, Ordering::Release);
        self.underruns.fetch_add(underruns, Ordering::Relaxed);
        if consumed != 0 {
            self.started.store(true, Ordering::Release);
        }
    }

    pub fn consumed(&self) -> u32 {
        self.consumed.load(Ordering::Acquire)
    }

    pub fn generated(&self, frames: u32) {
        self.generated.fetch_add(frames, Ordering::Release);
    }

    pub fn snapshot(&self) -> StreamSnapshot {
        let started = self.started.load(Ordering::Acquire);
        let consumed = self.consumed.load(Ordering::Acquire);
        let underruns = self.underruns.load(Ordering::Relaxed);
        let generated = self.generated.load(Ordering::Acquire);
        StreamSnapshot {
            generated,
            consumed,
            underruns,
            started,
        }
    }
}

#[derive(Resource)]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PendingOutput(
    pub Mutex<Option<Receiver<PcmResult>>>,
    pub Arc<StreamMetrics>,
);

#[derive(Asset, TypePath)]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct MixerSource(Mutex<Option<Receiver<PcmResult>>>, Arc<StreamMetrics>);

#[derive(Component)]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct OutputStream;

#[cfg(not(target_arch = "wasm32"))]
impl Decodable for MixerSource {
    type Decoder = MixerDecoder;

    fn decoder(&self) -> Self::Decoder {
        let receiver = self
            .0
            .lock()
            .expect("PCM receiver mutex poisoned")
            .take()
            .expect("the mixer source supports only one decoder");
        MixerDecoder::new(receiver, Arc::clone(&self.1))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl MixerDecoder {
    pub(crate) fn new(receiver: Receiver<PcmResult>, metrics: Arc<StreamMetrics>) -> Self {
        Self {
            receiver,
            block: None,
            frame: 0,
            right: None,
            finished: false,
            metrics,
            reported_start: false,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct MixerDecoder {
    receiver: Receiver<PcmResult>,
    block: Option<StereoBlock>,
    frame: usize,
    right: Option<(f32, bool)>,
    finished: bool,
    metrics: Arc<StreamMetrics>,
    reported_start: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Iterator for MixerDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if let Some((right, source)) = self.right.take() {
            if source {
                self.metrics.consumed.fetch_add(1, Ordering::Release);
                if !self.reported_start {
                    self.metrics.started.store(true, Ordering::Release);
                    self.reported_start = true;
                }
            } else {
                self.metrics.underruns.fetch_add(1, Ordering::Relaxed);
            }
            return Some(right);
        }
        if self.finished {
            return None;
        }
        loop {
            if let Some(block) = &self.block
                && let Some(&[left, right]) = block.frames().get(self.frame)
            {
                self.frame += 1;
                self.right = Some((right, true));
                return Some(left);
            }
            self.block = None;
            self.frame = 0;
            match self.receiver.try_recv() {
                Ok(Ok(block)) => self.block = Some(block),
                Ok(Err(message)) => {
                    eprintln!("chipstream PCM stream failed: {message}");
                    self.finished = true;
                    return None;
                }
                Err(TryRecvError::Disconnected) => {
                    eprintln!("chipstream PCM worker disconnected");
                    self.finished = true;
                    return None;
                }
                Err(TryRecvError::Empty) => {
                    self.right = Some((0.0, false));
                    return Some(0.0);
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Source for MixerDecoder {
    fn current_span_len(&self) -> Option<usize> {
        Some(if self.finished { 0 } else { SPAN_SAMPLES })
    }

    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }

    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(RATE).unwrap()
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn setup_output(
    mut commands: Commands,
    mut assets: ResMut<Assets<MixerSource>>,
    pending: Res<PendingOutput>,
) {
    let receiver = pending
        .0
        .lock()
        .expect("PCM receiver mutex poisoned")
        .take()
        .expect("mixer output was already started");
    commands.spawn((
        AudioPlayer(assets.add(MixerSource(
            Mutex::new(Some(receiver)),
            Arc::clone(&pending.1),
        ))),
        PlaybackSettings::DESPAWN,
        OutputStream,
    ));
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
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
}
