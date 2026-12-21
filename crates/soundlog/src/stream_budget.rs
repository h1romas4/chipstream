//! Work limits based on progress along the 44.1 kHz playback timeline.

const SAMPLE_RATE: u128 = 44_100;

/// Burst and sustained work limits for a command stream.
///
/// By default, the burst is 150,000 units and the replenishment rate is
/// 1,000,000 units per second of source playback time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamWorkLimits {
    /// Maximum work units available after initialization or a long wait.
    pub max_burst: u32,
    /// Work units replenished per second of source playback time.
    pub work_per_second: u32,
}

impl Default for StreamWorkLimits {
    fn default() -> Self {
        Self {
            max_burst: 150_000,
            work_per_second: 1_000_000,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StreamWorkBudget {
    limits: Option<StreamWorkLimits>,
    credit: u128,
}

impl StreamWorkBudget {
    pub(crate) fn new(limits: Option<StreamWorkLimits>) -> Self {
        Self {
            limits,
            credit: limits.map_or(0, |limits| u128::from(limits.max_burst) * SAMPLE_RATE),
        }
    }

    pub(crate) fn limits(&self) -> Option<StreamWorkLimits> {
        self.limits
    }

    pub(crate) fn reset(&mut self, limits: Option<StreamWorkLimits>) {
        *self = Self::new(limits);
    }

    pub(crate) fn charge(&mut self) -> bool {
        if self.limits.is_none() {
            return true;
        }
        if self.credit < SAMPLE_RATE {
            return false;
        }
        self.credit -= SAMPLE_RATE;
        true
    }

    pub(crate) fn advance(&mut self, samples: usize) {
        if let Some(limits) = self.limits {
            let capacity = u128::from(limits.max_burst) * SAMPLE_RATE;
            self.credit = self
                .credit
                .saturating_add((samples as u128) * u128::from(limits.work_per_second))
                .min(capacity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_credit_tracks_elapsed_samples_and_has_a_burst_cap() {
        let limits = StreamWorkLimits {
            max_burst: 2,
            work_per_second: 22_050,
        };
        let mut budget = StreamWorkBudget::new(Some(limits));
        assert!(budget.charge());
        assert!(budget.charge());
        assert!(!budget.charge());
        budget.advance(1);
        assert!(!budget.charge());
        budget.advance(1);
        assert!(budget.charge());
        budget.advance(usize::MAX);
        assert!(budget.charge());
        assert!(budget.charge());
        assert!(!budget.charge());
        budget.reset(None);
        assert_eq!(budget.limits(), None);
        assert!(budget.charge());
    }
}
