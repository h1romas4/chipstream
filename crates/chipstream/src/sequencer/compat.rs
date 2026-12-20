//! Compatibility handling for VGM chip initialization.
//!
//! A per-instance state machine detects malformed rips that omit PWM channel
//! initialization. It requests a synthetic control write once when the
//! configured threshold is reached. NES APU playback starts with its four
//! non-DMC channels enabled, unless the first write sets the status register.
//! WonderSwan playback starts with headphone output enabled, unless the first
//! register write sets its output control.

use soundlog::chip::{NesApuSpec, WonderSwanRegSpec};

/// Track whether a chip instance has received its first register write.
#[derive(Clone, Copy, Default)]
pub(super) struct InitialRegisterCompatibility {
    initialized: bool,
}

impl InitialRegisterCompatibility {
    fn needs_initialization(&mut self, register: u8, control_register: u8) -> bool {
        if self.initialized {
            return false;
        }
        self.initialized = true;
        register != control_register
    }

    pub(super) fn nes_apu(&mut self, register: u8) -> Option<NesApuSpec> {
        self.needs_initialization(register, 0x15)
            .then_some(NesApuSpec {
                register: 0x15,
                value: 0x0f,
            })
    }

    pub(super) fn wonderswan(&mut self, register: u8) -> Option<WonderSwanRegSpec> {
        self.needs_initialization(register, 0x11)
            .then_some(WonderSwanRegSpec {
                register: 0x11,
                value: 0x08,
            })
    }
}

/// Non-control writes that trigger the PWM initialization workaround.
const WRITE_THRESHOLD: u8 = 32;

/// Progress of the PWM initialization compatibility check.
#[derive(Clone, Copy, Default)]
pub(super) enum PwmCompatibility {
    /// No relevant writes have been observed.
    #[default]
    Monitoring,
    /// Count of non-control writes observed so far.
    Counting(u8),
    /// Detection has completed or been disabled by a control write.
    Finished,
}

impl PwmCompatibility {
    /// Return true once, before the write that triggers channel initialization.
    pub(super) fn observe(&mut self, register: u8, value: u32) -> bool {
        let count = match *self {
            Self::Monitoring => 0,
            Self::Counting(count) => count,
            Self::Finished => return false,
        };
        if register == 0 {
            // Match the source player's check of the command's low data byte.
            if value & 0xff != 0 {
                *self = Self::Finished;
            }

            return false;
        }
        let count = count + 1;
        if count == WRITE_THRESHOLD {
            *self = Self::Finished;
            true
        } else {
            *self = Self::Counting(count);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PwmCompatibility;

    #[test]
    fn zero_control_preserves_count_and_nonzero_control_ends_detection() {
        let mut state = PwmCompatibility::default();
        for _ in 0..31 {
            assert!(!state.observe(2, 0x123));
        }
        assert!(!state.observe(0, 0));
        assert!(state.observe(4, 0x456));
        assert!(!state.observe(2, 0x789));
        let mut state = PwmCompatibility::default();
        for _ in 0..31 {
            assert!(!state.observe(1, 0x800));
        }
        assert!(!state.observe(0, 0x101));
        assert!(!state.observe(0, 0));
        assert!(!state.observe(4, 0x123));
    }
}
