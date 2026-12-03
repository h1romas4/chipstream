use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use bevy::audio::{ChannelCount, SampleRate, Source};
use chipstream::audio::StereoBlock;

pub const RATE: u32 = 48_000;
pub type RenderResult = Result<StereoBlock, String>;

pub struct StreamingDecoder {
    receiver: Receiver<RenderResult>,
    block: Option<StereoBlock>,
    frame: usize,
    right: Option<f32>,
    finished: bool,
}

impl StreamingDecoder {
    pub fn new(receiver: Receiver<RenderResult>) -> Self {
        Self {
            receiver,
            block: None,
            frame: 0,
            right: None,
            finished: false,
        }
    }
}

impl Iterator for StreamingDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(right) = self.right.take() {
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
                self.right = Some(right);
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
                    self.right = Some(0.0);
                    return Some(0.0);
                }
            }
        }
    }
}

impl Source for StreamingDecoder {
    fn current_span_len(&self) -> Option<usize> {
        None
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
