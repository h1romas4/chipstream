//! Mixing independently controlled PCM channels on a shared frame timeline.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;

use crate::chip::SampleRate;

use super::{AudioError, GainRamp, StereoBlock, StereoMixer};

/// Identifies a channel within the mixer that created it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MixerChannelId(u32);

/// An error while configuring or rendering a timeline mixer.
#[derive(Debug)]
#[non_exhaustive]
pub enum TimelineMixerError {
    /// Audio data or gain configuration was invalid.
    Audio(AudioError),
    /// The channel does not exist in this mixer.
    UnknownChannel(MixerChannelId),
    /// A channel was supplied more than once in the same render.
    DuplicateChannel(MixerChannelId),
    /// A gain change was scheduled before the current render position.
    PastFrame {
        /// Requested start frame.
        requested: u32,
        /// Current output frame.
        position: u32,
    },
    /// Gain changes for a channel must be scheduled in chronological order.
    OutOfOrder {
        /// Requested start frame.
        requested: u32,
        /// Start frame of the latest scheduled change.
        latest: u32,
    },
    /// No more distinct channel identifiers can be allocated.
    ChannelIdsExhausted,
}

impl fmt::Display for TimelineMixerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Audio(error) => write!(f, "audio mixing failed: {error}"),
            Self::UnknownChannel(id) => write!(f, "unknown mixer channel {id:?}"),
            Self::DuplicateChannel(id) => write!(f, "duplicate mixer channel {id:?}"),
            Self::PastFrame {
                requested,
                position,
            } => write!(
                f,
                "gain change at frame {requested} precedes mixer position {position}"
            ),
            Self::OutOfOrder { requested, latest } => write!(
                f,
                "gain change at frame {requested} precedes scheduled change at {latest}"
            ),
            Self::ChannelIdsExhausted => write!(f, "mixer channel identifiers exhausted"),
        }
    }
}

impl Error for TimelineMixerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Audio(error) => Some(error),
            _ => None,
        }
    }
}

impl From<AudioError> for TimelineMixerError {
    fn from(error: AudioError) -> Self {
        Self::Audio(error)
    }
}

struct Channel {
    changes: Vec<(u32, GainRamp)>,
}

impl Channel {
    fn gain_at(&self, frame: u32) -> f32 {
        let index = self.changes.partition_point(|(start, _)| *start <= frame);
        self.changes[index.saturating_sub(1)].1.gain_at(frame)
    }
}

/// Mixes caller-provided, aligned PCM blocks with per-channel gain automation.
///
/// The mixer owns no sound chips or device. All positions are output frames at
/// the configured rate; the caller must produce and align each source block.
/// Missing channels are silent for that render. Rendering allocates, is not
/// real-time safe, and does not synchronize with device or game clocks.
pub struct TimelineMixer {
    rate: SampleRate,
    position: u32,
    next_id: u32,
    channels: HashMap<MixerChannelId, Channel>,
}

impl TimelineMixer {
    /// Create a mixer at frame zero.
    pub fn new(rate: SampleRate) -> Result<Self, AudioError> {
        StereoBlock::silence(rate, 0)?;
        Ok(Self {
            rate,
            position: 0,
            next_id: 0,
            channels: HashMap::new(),
        })
    }

    /// The first frame that has not yet been rendered.
    pub fn position_frames(&self) -> u32 {
        self.position
    }

    /// Reset the output-frame origin to the current position.
    ///
    /// Returns the old position, which the caller must also subtract from
    /// external timeline positions. Pending gain changes are preserved; an
    /// active ramp is re-anchored at the current gain, with `f32` rounding.
    pub fn rebase(&mut self) -> u32 {
        let origin = self.position;
        for channel in self.channels.values_mut() {
            let active = channel
                .changes
                .partition_point(|(start, _)| *start <= origin)
                .saturating_sub(1);
            channel.changes.drain(..active);
            for (start, ramp) in &mut channel.changes {
                *start = start.saturating_sub(origin);
                ramp.rebase(origin);
            }
        }
        self.position = 0;
        origin
    }

    /// Add a channel with the given finite, nonnegative initial gain.
    pub fn add_channel(&mut self, gain: f32) -> Result<MixerChannelId, TimelineMixerError> {
        let ramp = GainRamp::new(0, 0, gain, gain)?;
        let next_id = self
            .next_id
            .checked_add(1)
            .ok_or(TimelineMixerError::ChannelIdsExhausted)?;
        let id = MixerChannelId(self.next_id);
        self.channels.insert(
            id,
            Channel {
                changes: vec![(0, ramp)],
            },
        );
        self.next_id = next_id;
        Ok(id)
    }

    /// Remove a channel and its scheduled gain changes.
    pub fn remove_channel(&mut self, id: MixerChannelId) -> Result<(), TimelineMixerError> {
        self.channels
            .remove(&id)
            .ok_or(TimelineMixerError::UnknownChannel(id))?;
        Ok(())
    }

    /// Schedule a transition from the gain at `start_frame` to `target_gain`.
    ///
    /// Changes must be scheduled in nondecreasing start-frame order per
    /// channel, and cannot start before the current mixer position. A later
    /// transition interrupts an earlier one without a gain discontinuity.
    /// Equal start frames are applied in insertion order. A zero duration
    /// changes the gain immediately.
    pub fn schedule_gain(
        &mut self,
        id: MixerChannelId,
        start_frame: u32,
        duration_frames: u32,
        target_gain: f32,
    ) -> Result<(), TimelineMixerError> {
        let channel = self
            .channels
            .get_mut(&id)
            .ok_or(TimelineMixerError::UnknownChannel(id))?;
        if start_frame < self.position {
            return Err(TimelineMixerError::PastFrame {
                requested: start_frame,
                position: self.position,
            });
        }
        let latest = channel
            .changes
            .last()
            .expect("channel has an initial gain")
            .0;
        if start_frame < latest {
            return Err(TimelineMixerError::OutOfOrder {
                requested: start_frame,
                latest,
            });
        }
        let ramp = GainRamp::new(
            start_frame,
            duration_frames,
            channel.gain_at(start_frame),
            target_gain,
        )?;
        channel.changes.push((start_frame, ramp));
        Ok(())
    }

    /// Cancel gain changes scheduled after the current mixer position.
    ///
    /// A transition already started at or before the current position remains
    /// active. Returns the number of cancelled changes.
    pub fn cancel_pending_gains(
        &mut self,
        id: MixerChannelId,
    ) -> Result<usize, TimelineMixerError> {
        let channel = self
            .channels
            .get_mut(&id)
            .ok_or(TimelineMixerError::UnknownChannel(id))?;
        let keep = channel
            .changes
            .partition_point(|(start, _)| *start <= self.position);
        let removed = channel.changes.len() - keep;
        channel.changes.truncate(keep);
        Ok(removed)
    }

    /// Render `frames` from the supplied channels, advancing the mixer position.
    ///
    /// Each supplied block must have exactly `frames` frames at the mixer's
    /// rate. Each channel may appear at most once. On error no position or
    /// scheduled gains are changed. Output is not clipped.
    pub fn render(
        &mut self,
        frames: usize,
        inputs: &[(MixerChannelId, &StereoBlock)],
    ) -> Result<StereoBlock, TimelineMixerError> {
        let count = u32::try_from(frames).map_err(|_| AudioError::TimelineOverflow)?;
        let end = self
            .position
            .checked_add(count)
            .ok_or(AudioError::TimelineOverflow)?;
        let mut seen = HashSet::with_capacity(inputs.len());
        for &(id, _) in inputs {
            if !self.channels.contains_key(&id) {
                return Err(TimelineMixerError::UnknownChannel(id));
            }
            if !seen.insert(id) {
                return Err(TimelineMixerError::DuplicateChannel(id));
            }
        }
        let mut output = StereoBlock::silence(self.rate, frames)?;
        for &(id, input) in inputs {
            let channel = &self.channels[&id];
            StereoMixer::mix_with(&mut output, input, |index| {
                channel.gain_at(self.position + index as u32)
            })?;
        }
        self.position = end;
        for channel in self.channels.values_mut() {
            let keep = channel.changes.partition_point(|(start, _)| *start <= end);
            if keep > 1 {
                channel.changes.drain(..keep - 1);
            }
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_allows_rendering_after_u32_timeline_boundary() {
        let rate = SampleRate::from_hz(48_000);
        let mut mixer = TimelineMixer::new(rate).unwrap();
        let channel = mixer.add_channel(1.0).unwrap();
        mixer.position = u32::MAX - 2;
        mixer.schedule_gain(channel, u32::MAX - 2, 2, 0.0).unwrap();
        let input = StereoBlock::new(rate, vec![[1.0; 2]; 2]).unwrap();
        assert_eq!(
            mixer.render(2, &[(channel, &input)]).unwrap().frames(),
            &[[1.0; 2], [0.5; 2]]
        );
        assert!(matches!(
            mixer.render(1, &[]),
            Err(TimelineMixerError::Audio(AudioError::TimelineOverflow))
        ));
        assert_eq!(mixer.rebase(), u32::MAX);
        let input = StereoBlock::new(rate, vec![[1.0; 2]]).unwrap();
        assert_eq!(
            mixer.render(1, &[(channel, &input)]).unwrap().frames(),
            &[[0.0; 2]]
        );
    }
}
