use std::sync::Mutex;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use bevy::audio::{ChannelCount, SampleRate, Source};
use bevy::prelude::*;
use bevy::reflect::TypePath;
use chipstream::audio::StereoBlock;

use crate::RATE;

pub(crate) type PcmResult = Result<StereoBlock, String>;

#[derive(Resource)]
pub(crate) struct PendingOutput(pub Mutex<Option<Receiver<PcmResult>>>);

#[derive(Asset, TypePath)]
pub(crate) struct MixerSource(Mutex<Option<Receiver<PcmResult>>>);

impl Decodable for MixerSource {
    type Decoder = MixerDecoder;

    fn decoder(&self) -> Self::Decoder {
        let receiver = self
            .0
            .lock()
            .expect("PCM receiver mutex poisoned")
            .take()
            .expect("the mixer source supports only one decoder");
        MixerDecoder {
            receiver,
            block: None,
            frame: 0,
            right: None,
            finished: false,
        }
    }
}

pub(crate) struct MixerDecoder {
    receiver: Receiver<PcmResult>,
    block: Option<StereoBlock>,
    frame: usize,
    right: Option<f32>,
    finished: bool,
}

impl Iterator for MixerDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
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
                    self.right = Some(0.0);
                    return Some(0.0);
                }
            }
        }
    }
}

impl Source for MixerDecoder {
    fn current_span_len(&self) -> Option<usize> {
        if self.finished { Some(0) } else { None }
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
        AudioPlayer(assets.add(MixerSource(Mutex::new(Some(receiver))))),
        PlaybackSettings::DESPAWN,
    ));
}

#[cfg(test)]
#[path = "output_tests.rs"]
mod tests;
