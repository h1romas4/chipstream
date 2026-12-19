//! Yamaha chip emulation backed by `ymfm-sys` and its external callbacks.
//!
//! [`YmfmChip`] wraps supported Yamaha backends and provides an optional
//! AY-compatible YM2149 approximation. External memory and other callbacks
//! can be supplied through [`YmfmChip::with_handler`].

use soundlog::chip::Chip;
use ymfm_sys::ffi::{self, ChipType};
use ymfm_sys::{ChipPtr, InterfaceCallbacks, InterfaceHandler};

use super::{ChipError, ChipRegisterWrite, SoundChip};

/// A native-rate Yamaha chip backed by ymfm-sys.
///
/// Default callbacks do not implement external memory, timers, busy state, or
/// IRQ handling. Use [`Self::with_handler`] when those features are required.
/// Sample-based chips need an external-read callback to play external data.
/// Callbacks and thread safety follow ymfm-sys; real-time safety and `Send`
/// are not guaranteed.
///
/// Supported chips are YM2151, YM2203, YM2413, YM2608, YM2610B, YM2612,
/// YM3526, Y8950, YM3812, YMF262, and YMF278B. Reset does not reset external
/// callback state and is not necessarily equivalent to creating a new chip;
/// for example, ymfm's YM2612 reset does not clear DAC state.
/// [`Self::new_ym2149`] additionally provides an AY8910-compatible YM2149.
pub struct YmfmChip {
    chip_type: Chip,
    clock: u32,
    native_clock: u32,
    native_kind: ChipType,
    banks: u8,
    inner: ChipPtr,
}

struct YmfmStateSnapshot {
    chip_type: Chip,
    clock: u32,
    native_clock: u32,
    native_kind: ChipType,
    banks: u8,
    native: Vec<u8>,
}

impl YmfmChip {
    /// Create a chip using ymfm-sys's default callbacks.
    pub fn new(chip: Chip, clock: u32) -> Result<Self, ChipError> {
        Self::with_handler(chip, clock, InterfaceHandler::default())
    }

    /// Approximate an AY8910-compatible source with YMFM's YM2149.
    ///
    /// `divide_clock` models the YM2149 clock-divider pin. The reported input
    /// clock remains the original clock, as required by sequencer factories.
    pub fn new_ym2149(clock: u32, divide_clock: bool) -> Result<Self, ChipError> {
        let native_clock = Self::ym2149_native_clock(clock, divide_clock)?;
        let mut chip = Self::create(
            Chip::Ay8910,
            native_clock,
            InterfaceHandler::default(),
            ChipType::Ym2149,
            64,
            1,
        )?;
        chip.clock = clock;
        Ok(chip)
    }

    /// Validate the input clock for [`Self::new_ym2149`] without creating a chip.
    pub fn validate_ym2149_clock(clock: u32, divide_clock: bool) -> Result<(), ChipError> {
        Self::ym2149_native_clock(clock, divide_clock).map(|_| ())
    }

    /// Convert a YM2149 input clock to ymfm's required native clock.
    fn ym2149_native_clock(clock: u32, divide_clock: bool) -> Result<u32, ChipError> {
        let minimum = if divide_clock { 16 } else { 8 };
        if clock < minimum {
            return Err(ChipError::InvalidClock { clock, minimum });
        }
        // ymfm's standalone YM2149 clocks the SSG once per generated sample,
        // but reports input_clock / 64; the SSG must run at clock / 8.
        clock
            .checked_mul(if divide_clock { 4 } else { 8 })
            .ok_or(ChipError::InvalidConfiguration {
                chip: Chip::Ay8910,
                reason: "YM2149 clock exceeds the supported range",
            })
    }

    /// Create a chip with callbacks for external data, timers, and I/O.
    ///
    /// Missing callbacks retain ymfm-sys's default behavior. The caller owns
    /// the backing data and timer policy used by the supplied handler.
    pub fn with_handler(
        chip: Chip,
        clock: u32,
        handler: InterfaceHandler,
    ) -> Result<Self, ChipError> {
        // These minima are the default ymfm sample-rate divisors. ymfm-sys
        // divides by the resulting rate while constructing the native chip.
        let (kind, minimum, banks) = match chip {
            Chip::Ym2151 => (ChipType::Ym2151, 64, 1),
            Chip::Ym2203 => (ChipType::Ym2203, 4, 1),
            Chip::Ym2413 => (ChipType::Ym2413, 72, 1),
            Chip::Ym2608 => (ChipType::Ym2608, 8, 2),
            Chip::Ym2610b => (ChipType::Ym2610B, 16, 2),
            Chip::Ym2612 => (ChipType::Ym2612, 144, 2),
            Chip::Ym3526 => (ChipType::Ym3526, 72, 1),
            Chip::Y8950 => (ChipType::Y8950, 72, 1),
            Chip::Ym3812 => (ChipType::Ym3812, 72, 1),
            Chip::Ymf262 => (ChipType::Ymf262, 288, 2),
            Chip::Ymf278b => (ChipType::Ymf278B, 768, 3),
            _ => return Err(ChipError::UnsupportedChip(chip)),
        };
        Self::create(chip, clock, handler, kind, minimum, banks)
    }

    /// Create a YM2610 or YM2610B with external-data callbacks.
    ///
    /// Both revisions are identified as `Chip::Ym2610b` by soundlog.
    pub fn with_ym2610_variant(
        clock: u32,
        is_b: bool,
        handler: InterfaceHandler,
    ) -> Result<Self, ChipError> {
        Self::create(
            Chip::Ym2610b,
            clock,
            handler,
            if is_b {
                ChipType::Ym2610B
            } else {
                ChipType::Ym2610
            },
            16,
            2,
        )
    }

    /// Create a YM2610 or YM2610B with default callbacks.
    pub fn new_ym2610_variant(clock: u32, is_b: bool) -> Result<Self, ChipError> {
        Self::with_ym2610_variant(clock, is_b, InterfaceHandler::default())
    }

    /// Create a YM2413 or DS1001 with external callbacks.
    ///
    /// DS1001 approximates VRC7 using ymfm's built-in substitute instruments.
    pub fn with_ym2413_variant(
        clock: u32,
        is_vrc7: bool,
        handler: InterfaceHandler,
    ) -> Result<Self, ChipError> {
        Self::create(
            Chip::Ym2413,
            clock,
            handler,
            if is_vrc7 {
                ChipType::Ds1001
            } else {
                ChipType::Ym2413
            },
            72,
            1,
        )
    }

    /// Create a YM2413 or DS1001 (VRC7 approximation) with default callbacks.
    pub fn new_ym2413_variant(clock: u32, is_vrc7: bool) -> Result<Self, ChipError> {
        Self::with_ym2413_variant(clock, is_vrc7, InterfaceHandler::default())
    }

    /// Create a YM2612 or YM3438 with external callbacks.
    pub fn with_ym2612_variant(
        clock: u32,
        is_ym3438: bool,
        handler: InterfaceHandler,
    ) -> Result<Self, ChipError> {
        Self::create(
            Chip::Ym2612,
            clock,
            handler,
            if is_ym3438 {
                ChipType::Ym3438
            } else {
                ChipType::Ym2612
            },
            144,
            2,
        )
    }

    /// Create a YM2612 or YM3438 with default callbacks.
    pub fn new_ym2612_variant(clock: u32, is_ym3438: bool) -> Result<Self, ChipError> {
        Self::with_ym2612_variant(clock, is_ym3438, InterfaceHandler::default())
    }

    /// Create a YM2151 or YM2164 with external callbacks.
    pub fn with_ym2151_variant(
        clock: u32,
        is_ym2164: bool,
        handler: InterfaceHandler,
    ) -> Result<Self, ChipError> {
        Self::create(
            Chip::Ym2151,
            clock,
            handler,
            if is_ym2164 {
                ChipType::Ym2164
            } else {
                ChipType::Ym2151
            },
            64,
            1,
        )
    }

    /// Create a YM2151 or YM2164 with default callbacks.
    pub fn new_ym2151_variant(clock: u32, is_ym2164: bool) -> Result<Self, ChipError> {
        Self::with_ym2151_variant(clock, is_ym2164, InterfaceHandler::default())
    }

    /// Validate the clock and create a YMFM backend with memory callbacks.
    fn create(
        chip: Chip,
        clock: u32,
        handler: InterfaceHandler,
        kind: ChipType,
        minimum: u32,
        banks: u8,
    ) -> Result<Self, ChipError> {
        if clock < minimum {
            return Err(ChipError::InvalidClock { clock, minimum });
        }
        let inner = ffi::create_chip_with_callbacks(
            kind,
            clock,
            Box::new(InterfaceCallbacks::new(handler)),
        );
        if inner.is_null() {
            return Err(ChipError::CreationFailed(chip));
        }
        Ok(Self {
            chip_type: chip,
            clock,
            native_clock: clock,
            native_kind: kind,
            banks,
            inner,
        })
    }
}

impl SoundChip for YmfmChip {
    /// Report the chip type configured in the YMFM backend.
    fn chip_type(&self) -> &Chip {
        &self.chip_type
    }

    /// Return the configured input clock in hertz.
    fn clock(&self) -> u32 {
        self.clock
    }

    /// Return the backend's native sample rate.
    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    /// Return the backend's output channel count.
    fn channels(&self) -> usize {
        self.inner.channels() as usize
    }

    /// Apply a validated register write to YMFM.
    fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
        let (bank, register, value) = write.byte_parts_for(self.chip_type())?;
        if self.chip_type == Chip::Ay8910 && register > 0x0f {
            return Err(ChipError::InvalidRegister {
                chip: self.chip_type.clone(),
                register,
            });
        }
        if bank >= self.banks {
            return Err(ChipError::InvalidRegisterBank {
                chip: self.chip_type.clone(),
                bank,
            });
        }
        let offset = u32::from(bank) * 2;
        self.inner.pin_mut().write(offset, register);
        self.inner.pin_mut().write(
            offset + if self.chip_type == Chip::Ay8910 { 2 } else { 1 },
            value,
        );
        Ok(())
    }

    /// Generate native samples into the caller's buffer.
    fn generate(&mut self, buffer: &mut [i32]) -> Result<(), ChipError> {
        if !buffer.len().is_multiple_of(self.channels()) {
            return Err(ChipError::InvalidBufferLength {
                length: buffer.len(),
                channels: self.channels(),
            });
        }
        if buffer.len() > u32::MAX as usize {
            return Err(ChipError::BufferTooLarge {
                length: buffer.len(),
            });
        }
        self.inner.pin_mut().generate(buffer);
        Ok(())
    }

    /// Capture the native backend and wrapper configuration.
    fn save_state(&mut self) -> Result<Box<dyn super::SoundChipState>, super::ChipError> {
        let native = self
            .inner
            .as_mut()
            .ok_or_else(|| super::ChipError::InvalidStateSnapshot(self.chip_type.clone()))?
            .save_state();
        Ok(Box::new(YmfmStateSnapshot {
            chip_type: self.chip_type.clone(),
            clock: self.clock,
            native_clock: self.native_clock,
            native_kind: self.native_kind,
            banks: self.banks,
            native,
        }))
    }

    /// Restore the backend after validating snapshot type and configuration.
    fn restore_state(&mut self, state: &dyn super::SoundChipState) -> Result<(), super::ChipError> {
        let Some(state) = state.as_any().downcast_ref::<YmfmStateSnapshot>() else {
            return Err(super::ChipError::InvalidStateSnapshot(
                self.chip_type.clone(),
            ));
        };
        if state.chip_type != self.chip_type
            || state.clock != self.clock
            || state.native_clock != self.native_clock
            || state.native_kind != self.native_kind
        {
            return Err(super::ChipError::InvalidStateSnapshot(
                self.chip_type.clone(),
            ));
        }
        self.inner
            .as_mut()
            .ok_or_else(|| super::ChipError::InvalidStateSnapshot(self.chip_type.clone()))?
            .restore_state(&state.native);
        self.banks = state.banks;
        Ok(())
    }

    /// Reset the YMFM backend.
    fn reset(&mut self) {
        self.inner.pin_mut().reset();
    }
}
