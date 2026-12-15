//! Mixing aligned stereo blocks at a common sample rate.
//!
//! [`StereoMixer`] adds an input block to a destination with a fixed or
//! linearly changing gain.
//! Callers must align frame counts and rates; mixing does not clip the result.

use super::buffer::same_rate;
use super::{AudioError, StereoBlock};

/// A linear gain transition on an output-frame timeline.
///
/// Before `start_frame`, the gain is `start_gain`. The gain reaches `end_gain`
/// at `start_frame + duration_frames` and remains there afterwards. A zero
/// duration changes the gain immediately at `start_frame`. Frame positions use
/// a `u32` timeline, and interpolation uses `f32` precision.
#[derive(Debug, Clone, Copy)]
pub struct GainRamp {
    start_frame: u32,
    end_frame: u32,
    start_gain: f32,
    end_gain: f32,
}

impl GainRamp {
    /// Create a ramp with finite, nonnegative gains.
    pub fn new(
        start_frame: u32,
        duration_frames: u32,
        start_gain: f32,
        end_gain: f32,
    ) -> Result<Self, AudioError> {
        if !start_gain.is_finite() || start_gain < 0.0 || !end_gain.is_finite() || end_gain < 0.0 {
            return Err(AudioError::InvalidGain);
        }
        let end_frame = start_frame
            .checked_add(duration_frames)
            .ok_or(AudioError::TimelineOverflow)?;
        Ok(Self {
            start_frame,
            end_frame,
            start_gain,
            end_gain,
        })
    }

    /// Return the gain at an absolute output-frame position.
    pub fn gain_at(&self, frame: u32) -> f32 {
        if frame < self.start_frame {
            return self.start_gain;
        }
        if frame >= self.end_frame {
            return self.end_gain;
        }
        let progress =
            (frame - self.start_frame) as f32 / (self.end_frame - self.start_frame) as f32;
        interpolate_gain(self.start_gain, self.end_gain, progress)
    }

    pub(super) fn rebase(&mut self, origin: u32) {
        if self.end_frame <= origin {
            self.start_frame = 0;
            self.end_frame = 0;
            self.start_gain = self.end_gain;
        } else if self.start_frame < origin {
            self.start_gain = self.gain_at(origin);
            self.start_frame = 0;
            self.end_frame -= origin;
        } else {
            self.start_frame -= origin;
            self.end_frame -= origin;
        }
    }
}

fn interpolate_gain(start: f32, end: f32, progress: f32) -> f32 {
    (end - start).mul_add(progress, start)
}

/// Mixes equal-length stereo blocks at the same sample rate.
///
/// A caller mixing independent sources must queue and align their blocks.
/// [`crate::sequencer::VgmSequencer`] performs this for its own chips.
pub struct StereoMixer;

impl StereoMixer {
    /// Add `input` to `destination` with a finite, nonnegative gain.
    ///
    /// No clipping is applied. On error the destination is unchanged.
    pub fn mix(
        destination: &mut StereoBlock,
        input: &StereoBlock,
        gain: f32,
    ) -> Result<(), AudioError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(AudioError::InvalidGain);
        }
        Self::mix_with(destination, input, |_| gain)
    }

    /// Add `input` with a gain that changes linearly over the block.
    ///
    /// The first frame uses `start_gain`. `end_gain` is reached immediately
    /// after the final frame, so it can be used as the next block's start gain.
    /// Both gains must be finite and nonnegative. Empty blocks are accepted.
    /// No clipping is applied. On error the destination is unchanged.
    pub fn mix_ramp(
        destination: &mut StereoBlock,
        input: &StereoBlock,
        start_gain: f32,
        end_gain: f32,
    ) -> Result<(), AudioError> {
        if !start_gain.is_finite() || start_gain < 0.0 || !end_gain.is_finite() || end_gain < 0.0 {
            return Err(AudioError::InvalidGain);
        }
        let length = input.frames.len();
        Self::mix_with(destination, input, |index| {
            let progress = index as f32 / length as f32;
            interpolate_gain(start_gain, end_gain, progress)
        })
    }

    /// Add `input` using a ramp on the caller's output-frame timeline.
    ///
    /// `block_start` is the frame position of the first frame in the block.
    /// Frame positions must use the same timeline and sample rate as the
    /// destination. The caller owns clock synchronization and block alignment.
    /// No clipping is applied. On error the destination is unchanged.
    pub fn mix_timed(
        destination: &mut StereoBlock,
        input: &StereoBlock,
        block_start: u32,
        ramp: &GainRamp,
    ) -> Result<(), AudioError> {
        let length = u32::try_from(input.frames.len()).map_err(|_| AudioError::TimelineOverflow)?;
        block_start
            .checked_add(length)
            .ok_or(AudioError::TimelineOverflow)?;
        Self::mix_with(destination, input, |index| {
            ramp.gain_at(block_start + index as u32)
        })
    }

    pub(super) fn mix_with(
        destination: &mut StereoBlock,
        input: &StereoBlock,
        gain: impl Fn(usize) -> f32,
    ) -> Result<(), AudioError> {
        if !same_rate(destination.sample_rate, input.sample_rate) {
            return Err(AudioError::RateMismatch {
                expected: destination.sample_rate,
                actual: input.sample_rate,
            });
        }
        if destination.frames.len() != input.frames.len() {
            return Err(AudioError::FrameMismatch {
                expected: destination.frames.len(),
                actual: input.frames.len(),
            });
        }
        for (index, (dst, src)) in destination.frames.iter().zip(&input.frames).enumerate() {
            let gain = gain(index);
            if !(dst[0] + src[0] * gain).is_finite() || !(dst[1] + src[1] * gain).is_finite() {
                return Err(AudioError::NonFiniteSample);
            }
        }
        for (index, (dst, src)) in destination.frames.iter_mut().zip(&input.frames).enumerate() {
            let gain = gain(index);
            dst[0] += src[0] * gain;
            dst[1] += src[1] * gain;
        }
        Ok(())
    }
}
