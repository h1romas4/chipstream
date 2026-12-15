use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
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
) -> (SyncSender<PcmResult>, Receiver<PcmResult>) {
    mpsc::sync_channel(config.buffer_blocks.get())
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
mod tests;
