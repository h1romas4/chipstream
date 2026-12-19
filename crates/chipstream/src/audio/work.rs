//! Accounting for native sample capture and selected clock-dependent work.

use std::error::Error;
use std::fmt;

use soundlog::chip::Chip;

use crate::chip::SoundChip;

/// Per-operation limits on native sample capture and GB/NES clock work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeWorkLimits {
    /// Maximum interleaved samples in one capture.
    pub max_samples_per_capture: usize,
    /// Maximum interleaved samples across one operation.
    pub max_samples_per_operation: usize,
    /// Maximum estimated GB/NES clock ticks across one operation.
    pub max_fixed_rate_clock_ticks_per_operation: usize,
}

impl Default for NativeWorkLimits {
    fn default() -> Self {
        Self {
            max_samples_per_capture: 1_048_576,
            max_samples_per_operation: 4_194_304,
            max_fixed_rate_clock_ticks_per_operation: 4_194_304,
        }
    }
}

/// Resource counted by [`NativeWorkBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NativeWorkResource {
    /// Interleaved samples in one capture.
    SamplesPerCapture,
    /// Interleaved samples across one operation.
    SamplesPerOperation,
    /// Estimated GB/NES clock ticks across one operation.
    FixedRateClockTicksPerOperation,
}

/// Failure to account for a native capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NativeWorkError {
    /// The backend reported a zero native sample rate.
    InvalidSampleRate,
    /// The sample count cannot be represented.
    Overflow,
    /// The capture would exceed a work limit.
    LimitExceeded {
        /// Resource that reached its limit.
        resource: NativeWorkResource,
        /// Configured maximum.
        limit: usize,
        /// Requested amount, saturated at `usize::MAX`.
        attempted: usize,
    },
}

impl fmt::Display for NativeWorkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSampleRate => write!(f, "chip reported a zero native sample rate"),
            Self::Overflow => write!(f, "native work count exceeds the supported range"),
            Self::LimitExceeded {
                resource,
                limit,
                attempted,
            } => write!(
                f,
                "{resource:?} limit {limit} exceeded (requested {attempted})"
            ),
        }
    }
}

impl Error for NativeWorkError {}

/// Accounts for captures in one render operation.
///
/// The clock-work estimate covers GB and NES chips only. This does not bound
/// time spent in external backends, effects, or callbacks.
pub struct NativeWorkBudget {
    limits: NativeWorkLimits,
    samples: usize,
    fixed_rate_clock_ticks: usize,
}

impl NativeWorkBudget {
    /// Start a new operation with the given limits.
    pub fn new(limits: NativeWorkLimits) -> Self {
        Self {
            limits,
            samples: 0,
            fixed_rate_clock_ticks: 0,
        }
    }

    /// Account for a capture before allocating or calling the backend.
    ///
    /// Returns its interleaved sample count. On error, the budget is unchanged.
    pub fn account(
        &mut self,
        chip: &dyn SoundChip,
        frames: usize,
    ) -> Result<usize, NativeWorkError> {
        let samples = frames
            .checked_mul(chip.channels())
            .ok_or(NativeWorkError::Overflow)?;
        if samples > self.limits.max_samples_per_capture {
            return Err(NativeWorkError::LimitExceeded {
                resource: NativeWorkResource::SamplesPerCapture,
                limit: self.limits.max_samples_per_capture,
                attempted: samples,
            });
        }
        let total_samples = self
            .samples
            .checked_add(samples)
            .ok_or(NativeWorkError::Overflow)?;
        if total_samples > self.limits.max_samples_per_operation {
            return Err(NativeWorkError::LimitExceeded {
                resource: NativeWorkResource::SamplesPerOperation,
                limit: self.limits.max_samples_per_operation,
                attempted: total_samples,
            });
        }
        let mut total_ticks = self.fixed_rate_clock_ticks;
        if frames != 0 && matches!(chip.chip_type(), Chip::GbDmg | Chip::NesApu) {
            let rate = chip.sample_rate_ratio();
            if rate.numerator() == 0 {
                return Err(NativeWorkError::InvalidSampleRate);
            }
            let ticks = ((frames as u128)
                * u128::from(chip.clock())
                * u128::from(rate.denominator().get()))
            .div_ceil(u128::from(rate.numerator()));
            let attempted = ticks.saturating_add(total_ticks as u128);
            if attempted > self.limits.max_fixed_rate_clock_ticks_per_operation as u128 {
                return Err(NativeWorkError::LimitExceeded {
                    resource: NativeWorkResource::FixedRateClockTicksPerOperation,
                    limit: self.limits.max_fixed_rate_clock_ticks_per_operation,
                    attempted: usize::try_from(attempted).unwrap_or(usize::MAX),
                });
            }
            total_ticks = attempted as usize;
        }
        self.samples = total_samples;
        self.fixed_rate_clock_ticks = total_ticks;
        Ok(samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chip::{ChipError, ChipRegisterWrite};

    struct TestChip;

    impl SoundChip for TestChip {
        fn chip_type(&self) -> &Chip {
            &Chip::GbDmg
        }
        fn clock(&self) -> u32 {
            44_100
        }
        fn sample_rate(&self) -> u32 {
            44_100
        }
        fn channels(&self) -> usize {
            2
        }
        fn apply_register_write(&mut self, _: ChipRegisterWrite) -> Result<(), ChipError> {
            Ok(())
        }
        fn generate(&mut self, _: &mut [i32]) -> Result<(), ChipError> {
            Ok(())
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn rejected_capture_does_not_consume_either_budget() {
        let mut budget = NativeWorkBudget::new(NativeWorkLimits {
            max_samples_per_capture: 4,
            max_samples_per_operation: 4,
            max_fixed_rate_clock_ticks_per_operation: 1,
        });
        assert!(matches!(
            budget.account(&TestChip, 2),
            Err(NativeWorkError::LimitExceeded {
                resource: NativeWorkResource::FixedRateClockTicksPerOperation,
                attempted: 2,
                ..
            })
        ));
        assert_eq!(budget.account(&TestChip, 1).unwrap(), 2);
        assert!(matches!(
            budget.account(&TestChip, 1),
            Err(NativeWorkError::LimitExceeded {
                resource: NativeWorkResource::FixedRateClockTicksPerOperation,
                attempted: 2,
                ..
            })
        ));
    }
}
