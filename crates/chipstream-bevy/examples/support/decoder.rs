use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use bevy::audio::{ChannelCount, SampleRate, Source};
use chipstream::audio::StereoBlock;

pub const RATE: u32 = 48_000;
// Rodio rechecks changed playback speed at span boundaries. Very short spans
// quantize small rate corrections and restart its converter too frequently.
const SPAN_SAMPLES: usize = 4096;
pub type RenderResult = Result<StereoBlock, String>;

#[derive(Default)]
pub struct StreamMetrics {
    generated: AtomicU32,
    consumed: AtomicU32,
    underruns: AtomicU32,
    started: AtomicBool,
}

#[derive(Debug, Clone, Copy)]
pub struct StreamSnapshot {
    pub generated: u32,
    pub consumed: u32,
    pub underruns: u32,
    pub started: bool,
}

impl StreamMetrics {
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

pub struct StreamingDecoder {
    receiver: Receiver<RenderResult>,
    block: Option<StereoBlock>,
    frame: usize,
    right: Option<(f32, bool)>,
    finished: bool,
    metrics: Option<Arc<StreamMetrics>>,
    reported_start: bool,
}

impl StreamingDecoder {
    pub fn new(receiver: Receiver<RenderResult>, metrics: Option<Arc<StreamMetrics>>) -> Self {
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

impl Iterator for StreamingDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some((right, source)) = self.right.take() {
            if let Some(metrics) = &self.metrics {
                if source {
                    metrics.consumed.fetch_add(1, Ordering::Release);
                    if !self.reported_start {
                        metrics.started.store(true, Ordering::Release);
                        self.reported_start = true;
                    }
                } else {
                    metrics.underruns.fetch_add(1, Ordering::Relaxed);
                }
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
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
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

impl Source for StreamingDecoder {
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
