//! Mixing aligned stereo blocks at a common sample rate.
//!
//! [`StereoMixer`] adds an input block to a destination with a fixed or
//! linearly changing gain.
//! Callers must align frame counts and rates; mixing does not clip the result.

use super::buffer::same_rate;
use super::{AudioError, StereoBlock};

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
            let progress = index as f64 / length as f64;
            (f64::from(start_gain) + (f64::from(end_gain) - f64::from(start_gain)) * progress)
                as f32
        })
    }

    fn mix_with(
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
