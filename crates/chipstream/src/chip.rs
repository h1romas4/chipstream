//! Native sound-chip interfaces and implementations.
//!
//! [`SoundChip`] exposes native-rate sample generation and register writes;
//! [`ChipWrite`] provides typed writes using soundlog specifications.
//! [`YmfmChip`] supports the bundled Yamaha backends, while feature-gated
//! implementations provide additional chips. Use [`ScheduledChip`] for
//! backends that schedule writes instead of producing host PCM immediately.
//!
//! Native samples are interleaved `i32` values in a chip-specific layout and
//! amplitude. [`crate::audio::ChipCapture`] preserves their rate and layout
//! metadata for routing and resampling. For complete song playback, use the
//! [`crate::sequencer`] module instead.

#[cfg(feature = "ay8910")]
mod ay8910;
#[cfg(feature = "c140")]
mod c140;
#[cfg(feature = "c352")]
mod c352;
mod channel_mute;
#[cfg(feature = "es5503")]
mod es5503;
#[cfg(feature = "es550x")]
mod es550x;
#[cfg(feature = "ga20")]
mod ga20;
#[cfg(feature = "gb_dmg")]
mod gb_dmg;
#[cfg(feature = "huc6280")]
mod huc6280;
#[cfg(feature = "k051649")]
mod k051649;
#[cfg(feature = "k053260")]
mod k053260;
#[cfg(feature = "k054539")]
mod k054539;
#[cfg(feature = "mikey")]
mod mikey;
#[cfg(feature = "multipcm")]
mod multipcm;
#[cfg(feature = "nes_apu")]
mod nes_apu;
#[cfg(feature = "nes_fds")]
mod nes_fds;
#[cfg(any(feature = "okim6258", feature = "okim6295"))]
mod oki_adpcm;
#[cfg(feature = "okim6258")]
mod okim6258;
#[cfg(feature = "okim6258")]
mod okim6258_stream;
#[cfg(feature = "okim6295")]
mod okim6295;
#[cfg(feature = "pokey")]
mod pokey;
#[cfg(feature = "pwm")]
mod pwm;
#[cfg(feature = "qsound")]
mod qsound;
#[cfg(feature = "qsound")]
mod qsound_tables;
#[cfg(feature = "rf5c")]
mod rf5c;
#[cfg(feature = "saa1099")]
mod saa1099;
#[cfg(feature = "scsp")]
mod scsp;
#[cfg(any(test, feature = "scsp"))]
mod scsp_dsp;
#[cfg(feature = "segapcm")]
mod segapcm;
#[cfg(feature = "sn76496")]
mod sn76496;
#[cfg(feature = "upd7759")]
mod upd7759;
#[cfg(feature = "vsu")]
mod vsu;
#[cfg(feature = "wonderswan")]
mod wonderswan;
mod write;
#[cfg(feature = "x1010")]
mod x1010;
#[cfg(feature = "ymf271")]
mod ymf271;
mod ymfm;
#[cfg(feature = "ymz280b")]
mod ymz280b;

use std::any::Any;
use std::error::Error;
use std::fmt;
use std::num::NonZeroU32;

use soundlog::chip::Chip;

/// Supported kinds of external chip ROM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExternalRomKind {
    /// YM2608 internal rhythm instrument samples.
    Ym2608Rhythm,
    /// YMF278B PCM sample ROM.
    Ymf278bPcm,
}

#[cfg(feature = "ay8910")]
pub use ay8910::Ay8910;
#[cfg(feature = "c140")]
pub use c140::{C140, C140Type};
#[cfg(feature = "c352")]
pub use c352::C352;
pub use channel_mute::{ChannelMuteOutput, MutedChip};
#[cfg(feature = "es550x")]
pub use es550x::Es550x;
#[cfg(feature = "es5503")]
pub use es5503::Es5503;
#[cfg(feature = "ga20")]
pub use ga20::Ga20;
#[cfg(feature = "gb_dmg")]
pub use gb_dmg::GbDmg;
#[cfg(feature = "huc6280")]
pub use huc6280::Huc6280;
#[cfg(feature = "k051649")]
pub use k051649::K051649;
#[cfg(feature = "k053260")]
pub use k053260::K053260;
#[cfg(feature = "k054539")]
pub use k054539::{K054539, K054539Config};
#[cfg(feature = "mikey")]
pub use mikey::Mikey;
#[cfg(feature = "multipcm")]
pub use multipcm::MultiPcm;
#[cfg(feature = "nes_apu")]
pub use nes_apu::NesApu;
#[cfg(feature = "okim6258")]
pub use oki_adpcm::Okim6258Adpcm;
#[cfg(feature = "okim6258")]
pub use okim6258::{ClockDivider, Okim6258, OutputBits};
#[cfg(feature = "okim6258")]
pub use okim6258_stream::Okim6258Stream;
#[cfg(feature = "okim6295")]
pub use okim6295::Okim6295;
#[cfg(feature = "pokey")]
pub use pokey::Pokey;
#[cfg(feature = "pwm")]
pub use pwm::Pwm;
#[cfg(feature = "qsound")]
pub use qsound::Qsound;
#[cfg(feature = "rf5c")]
pub use rf5c::Rf5c;
#[cfg(feature = "saa1099")]
pub use saa1099::Saa1099;
#[cfg(feature = "scsp")]
pub use scsp::Scsp;
#[cfg(feature = "segapcm")]
pub use segapcm::SegaPcm;
#[cfg(feature = "sn76496")]
pub(crate) use sn76496::T6w28Half;
#[cfg(feature = "sn76496")]
pub use sn76496::{Sn76496, Sn76496Config};
#[cfg(feature = "upd7759")]
pub use upd7759::Upd7759;
#[cfg(feature = "vsu")]
pub use vsu::Vsu;
#[cfg(feature = "wonderswan")]
pub use wonderswan::WonderSwan;
pub use write::{ChipRegisterWrite, ChipWrite};
#[cfg(feature = "x1010")]
pub use x1010::X1010;
#[cfg(feature = "ymf271")]
pub use ymf271::Ymf271;
pub use ymfm::YmfmChip;
#[cfg(feature = "ymz280b")]
pub use ymz280b::Ymz280b;

/// Chip-controlled stereo output mutes, separate from user pan or gain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StereoMute {
    /// Mute the left output when `true`.
    pub left: bool,
    /// Mute the right output when `true`.
    pub right: bool,
}

/// Native sample rate as a rational number of frames per second.
///
/// The numerator may be zero when a backend reports invalid metadata; a route
/// rejects such a rate. The denominator is always nonzero.
/// Equality compares the stored numerator and denominator, not the numerical
/// value: for example, `48000/1` and `96000/2` are not equal. Audio components
/// that compare rates for compatibility accept equivalent ratios.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleRate {
    /// Rational rate numerator.
    numerator: u32,
    /// Nonzero rational rate denominator.
    denominator: NonZeroU32,
}

impl SampleRate {
    /// Create an integer rate in frames per second.
    pub fn from_hz(hz: u32) -> Self {
        Self {
            numerator: hz,
            denominator: NonZeroU32::MIN,
        }
    }

    /// Create a rate as `numerator / denominator` frames per second.
    pub fn from_ratio(numerator: u32, denominator: NonZeroU32) -> Self {
        Self {
            numerator,
            denominator,
        }
    }

    /// Numerator in frames per second.
    pub fn numerator(self) -> u32 {
        self.numerator
    }

    /// Nonzero denominator.
    pub fn denominator(self) -> NonZeroU32 {
        self.denominator
    }

    /// Rate rounded down to whole frames per second.
    pub fn floor_hz(self) -> u32 {
        self.numerator / self.denominator.get()
    }
}

/// A sound chip producing native-rate, interleaved samples.
///
/// The output layout and amplitude are backend- and chip-specific. A frame
/// consists of [`channels`](Self::channels) consecutive `i32` samples. The
/// rate, channel count, and stereo mute must remain unchanged during a single
/// [`generate`](Self::generate) call.
pub trait SoundChip {
    /// The soundlog chip type represented by this instance.
    fn chip_type(&self) -> &Chip;

    /// Input clock in Hz.
    fn clock(&self) -> u32;

    /// Native output rate in frames per second.
    ///
    /// Rounded down to whole Hz. Some chips can change their rate through
    /// register writes or configuration.
    fn sample_rate(&self) -> u32;

    /// Native output rate without rounding where the backend exposes it.
    ///
    /// Implementations with fractional rates should override this method.
    /// The rounded-down value must agree with [`sample_rate`](Self::sample_rate).
    fn sample_rate_ratio(&self) -> SampleRate {
        SampleRate::from_hz(self.sample_rate())
    }

    /// Number of native output values per frame.
    fn channels(&self) -> usize;

    /// True only for backends that always output silence and whose `generate`
    /// has no side effects. Sequencers may skip their PC audio capture.
    fn has_no_audio_output(&self) -> bool {
        false
    }

    /// External stereo mutes controlled by the chip, if present.
    ///
    /// A chip's internal channel panning may instead already be reflected in
    /// its native output. `None` means no separate mute mask is required.
    fn stereo_mute(&self) -> Option<StereoMute> {
        None
    }

    /// Apply a soundlog register-write specification to a compatible chip.
    ///
    /// Writes take effect immediately. Single-chip concrete types reject
    /// incompatible specs at compile time. [`YmfmChip`], `Rf5c`, and
    /// `Box<dyn SoundChip>` can represent multiple chip types and return
    /// [`ChipError::ChipMismatch`] when the spec does not match the actual chip.
    ///
    /// Specs such as `C140Spec` and `SegaPcmSpec` preserve 16-bit addresses;
    /// `PwmSpec` preserves its full value. For multi-port chips, the spec's
    /// port selects the register bank. Custom chips can implement
    /// [`ChipWrite`] for additional write types.
    ///
    /// ```compile_fail
    /// use chipstream::chip::{SoundChip, YmfmChip};
    /// use soundlog::chip::Chip;
    ///
    /// let mut chip = YmfmChip::new(Chip::Ym2151, 4_000_000).unwrap();
    /// chip.write("not a register write").unwrap();
    /// ```
    fn write<S>(&mut self, spec: S) -> Result<(), ChipError>
    where
        Self: Sized + ChipWrite<S>,
    {
        self.apply_typed_write(spec)
    }

    /// Apply a typed register write through dynamic dispatch.
    ///
    /// Implementations must reject writes for a different chip without
    /// changing state.
    fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError>;

    /// Apply a write generated by a DAC stream.
    ///
    /// By default this is identical to a register write. Stream-aware
    /// adapters can preserve byte order independently of register timing.
    fn apply_dac_stream_write(
        &mut self,
        write: ChipRegisterWrite,
        _stream_id: u8,
    ) -> Result<(), ChipError> {
        self.apply_register_write(write)
    }

    /// Discard pending data for one DAC stream, or all streams when `None`.
    fn stop_dac_stream(&mut self, _stream_id: Option<u8>) -> Result<(), ChipError> {
        Ok(())
    }

    /// Optional timed-output extension for external or scheduled backends.
    fn scheduled(&mut self) -> Option<&mut dyn ScheduledChip> {
        None
    }

    /// Write a contiguous portion of a chip's sample ROM.
    ///
    /// Chips without sample ROM return an error. Existing bytes outside the
    /// written region are preserved.
    fn write_rom(&mut self, _start: usize, _data: &[u8]) -> Result<(), ChipError> {
        Err(ChipError::UnsupportedRom(self.chip_type().clone()))
    }

    /// Replace the complete contents of the specified external ROM.
    ///
    /// Custom sequencer backends must implement this for external ROM options.
    /// The sequencer may call it again when a VGM ROM block changes the ROM.
    /// Implementations supporting checkpoints must include the ROM in their
    /// snapshots. On error, the ROM contents must remain unchanged.
    fn set_external_rom(&mut self, kind: ExternalRomKind, _data: &[u8]) -> Result<(), ChipError> {
        Err(ChipError::UnsupportedExternalRom {
            chip: self.chip_type().clone(),
            kind,
        })
    }

    /// Write a contiguous portion of a chip's addressable sample RAM.
    ///
    /// Chips without sample RAM return an error. On error, the RAM contents
    /// must remain unchanged.
    fn write_ram(&mut self, _start: usize, _data: &[u8]) -> Result<(), ChipError> {
        Err(ChipError::UnsupportedRam(self.chip_type().clone()))
    }

    /// Overwrite a whole number of native output frames.
    ///
    /// On an error, the buffer and chip state are unchanged.
    fn generate(&mut self, buffer: &mut [i32]) -> Result<(), ChipError>;

    /// Reset the emulated chip using the backend's reset operation.
    ///
    /// This does not necessarily recreate the chip or reset external callback
    /// state; exact reset behavior is backend- and chip-specific.
    fn reset(&mut self);

    /// Capture the complete emulated state for a later restore.
    ///
    /// External chip implementations may leave the default implementation in
    /// place when they do not support snapshots. Built-in backends capture
    /// their internal state and configuration. State held outside a backend
    /// by callbacks must be captured separately by its owner.
    fn save_state(&mut self) -> Result<Box<dyn SoundChipState>, ChipError> {
        Err(ChipError::UnsupportedStateSnapshot(
            self.chip_type().clone(),
        ))
    }

    /// Restore a state captured from the same concrete backend.
    fn restore_state(&mut self, _state: &dyn SoundChipState) -> Result<(), ChipError> {
        Err(ChipError::UnsupportedStateSnapshot(
            self.chip_type().clone(),
        ))
    }
}

/// Timed output and lifecycle operations for scheduled chip backends.
///
/// Frame positions are absolute and use the supplied output rate. Sequencers
/// prepare every voice before flushing any shared transport. Implementations
/// must not claim checkpoint support unless their scheduled state can be
/// restored consistently with [`SoundChip::save_state`].
pub trait ScheduledChip: SoundChip {
    /// Apply a write at an output-frame position.
    fn apply_register_write_at(
        &mut self,
        write: ChipRegisterWrite,
        _frame: usize,
        _rate: u32,
    ) -> Result<(), ChipError> {
        self.apply_register_write(write)
    }

    /// Whether pre-wait VGM writes use the initialization path.
    fn wants_vgm_initialization(&self) -> Result<bool, ChipError> {
        Ok(false)
    }

    /// Apply a VGM write before the first positive wait.
    fn apply_vgm_initial_write(
        &mut self,
        write: ChipRegisterWrite,
        frame: usize,
        rate: u32,
    ) -> Result<(), ChipError> {
        self.apply_register_write_at(write, frame, rate)
    }

    /// Finish the initial VGM writes before advancing time.
    fn finish_vgm_initialization(&mut self) -> Result<(), ChipError> {
        Ok(())
    }

    /// Notify the backend of DAC stream playback state at an output frame.
    fn set_dac_stream_playing_at(
        &mut self,
        _playing: bool,
        _frame: usize,
        _rate: u32,
    ) -> Result<(), ChipError> {
        Ok(())
    }

    /// Whether an applied write stops DAC streams targeting this chip.
    ///
    /// Returning true for an OKIM6258 stop write prevents checkpointing,
    /// because stream reconstruction does not replay this external effect.
    fn stops_dac_stream_on_write(&self, _write: &ChipRegisterWrite) -> bool {
        false
    }

    /// Whether scheduled state can be restored by a sequencer checkpoint.
    ///
    /// Defaults to false; `save_state` and `restore_state` must also support
    /// the backend. A DAC-interrupting backend cannot currently opt in.
    fn supports_checkpoint(&self) -> bool {
        false
    }

    /// Prepare this voice before any shared transport is flushed.
    fn prepare_scheduled(&mut self) -> Result<(), ChipError> {
        Ok(())
    }

    /// Commit scheduled events through an output frame.
    fn flush_scheduled_until(&mut self, _frame: usize, _rate: u32) -> Result<(), ChipError> {
        Ok(())
    }

    /// Finish scheduled output at an output frame.
    fn finish_scheduled(&mut self, _frame: usize, _rate: u32) -> Result<(), ChipError> {
        Ok(())
    }
}

/// Type-erased state captured from a [`SoundChip`].
pub trait SoundChipState: Any {
    /// Access the concrete state for backend-specific restoration.
    fn as_any(&self) -> &dyn Any;
}

impl<T: Any> SoundChipState for T {
    /// Expose the concrete value for type-checked state restoration.
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(any(
    feature = "ay8910",
    feature = "c140",
    feature = "c352",
    feature = "es5503",
    feature = "es550x",
    feature = "gb_dmg",
    feature = "ga20",
    feature = "huc6280",
    feature = "k051649",
    feature = "k053260",
    feature = "k054539",
    feature = "mikey",
    feature = "multipcm",
    feature = "nes_apu",
    feature = "okim6258",
    feature = "okim6295",
    feature = "pwm",
    feature = "rf5c",
    feature = "pokey",
    feature = "saa1099",
    feature = "scsp",
    feature = "segapcm",
    feature = "sn76496",
    feature = "upd7759",
    feature = "vsu",
    feature = "wonderswan",
    feature = "x1010",
    feature = "ymz280b",
    feature = "ymf271"
))]
/// Capture a cloneable backend as a type-erased state snapshot.
pub(crate) fn save_cloned_state<T: Clone + Any>(state: &T) -> Box<dyn SoundChipState> {
    Box::new(state.clone())
}

#[cfg(any(
    feature = "ay8910",
    feature = "c140",
    feature = "c352",
    feature = "es5503",
    feature = "es550x",
    feature = "gb_dmg",
    feature = "ga20",
    feature = "huc6280",
    feature = "k051649",
    feature = "k053260",
    feature = "k054539",
    feature = "mikey",
    feature = "multipcm",
    feature = "nes_apu",
    feature = "okim6258",
    feature = "okim6295",
    feature = "pwm",
    feature = "pokey",
    feature = "saa1099",
    feature = "scsp",
    feature = "segapcm",
    feature = "sn76496",
    feature = "upd7759",
    feature = "vsu",
    feature = "wonderswan",
    feature = "x1010",
    feature = "ymz280b",
    feature = "ymf271"
))]
/// Restore a cloneable backend after checking the snapshot's concrete type.
pub(crate) fn restore_cloned_state<T: Clone + Any>(
    current: &mut T,
    state: &dyn SoundChipState,
    chip: Chip,
) -> Result<(), ChipError> {
    let Some(state) = state.as_any().downcast_ref::<T>() else {
        return Err(ChipError::InvalidStateSnapshot(chip));
    };
    *current = state.clone();
    Ok(())
}

impl<T: SoundChip + ?Sized> SoundChip for Box<T> {
    /// Forward the chip type query to the boxed backend.
    fn chip_type(&self) -> &Chip {
        (**self).chip_type()
    }

    /// Forward the clock query to the boxed backend.
    fn clock(&self) -> u32 {
        (**self).clock()
    }

    /// Forward the sample-rate query to the boxed backend.
    fn sample_rate(&self) -> u32 {
        (**self).sample_rate()
    }

    /// Forward the exact sample-rate query to the boxed backend.
    fn sample_rate_ratio(&self) -> SampleRate {
        (**self).sample_rate_ratio()
    }

    /// Forward the channel-count query to the boxed backend.
    fn channels(&self) -> usize {
        (**self).channels()
    }

    /// Forward the host-output capability query to the boxed backend.
    fn has_no_audio_output(&self) -> bool {
        (**self).has_no_audio_output()
    }

    /// Forward the stereo mute query to the boxed backend.
    fn stereo_mute(&self) -> Option<StereoMute> {
        (**self).stereo_mute()
    }

    /// Forward a typed register write to the boxed backend.
    fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
        (**self).apply_register_write(write)
    }

    fn apply_dac_stream_write(
        &mut self,
        write: ChipRegisterWrite,
        stream_id: u8,
    ) -> Result<(), ChipError> {
        (**self).apply_dac_stream_write(write, stream_id)
    }

    fn stop_dac_stream(&mut self, stream_id: Option<u8>) -> Result<(), ChipError> {
        (**self).stop_dac_stream(stream_id)
    }

    /// Forward access to the scheduled-chip interface.
    fn scheduled(&mut self) -> Option<&mut dyn ScheduledChip> {
        (**self).scheduled()
    }

    /// Forward ROM writes to the boxed backend.
    fn write_rom(&mut self, start: usize, data: &[u8]) -> Result<(), ChipError> {
        (**self).write_rom(start, data)
    }

    fn set_external_rom(&mut self, kind: ExternalRomKind, data: &[u8]) -> Result<(), ChipError> {
        (**self).set_external_rom(kind, data)
    }

    /// Forward RAM writes to the boxed backend.
    fn write_ram(&mut self, start: usize, data: &[u8]) -> Result<(), ChipError> {
        (**self).write_ram(start, data)
    }

    /// Forward sample generation to the boxed backend.
    fn generate(&mut self, buffer: &mut [i32]) -> Result<(), ChipError> {
        (**self).generate(buffer)
    }

    /// Forward reset to the boxed backend.
    fn reset(&mut self) {
        (**self).reset()
    }

    /// Forward state capture to the boxed backend.
    fn save_state(&mut self) -> Result<Box<dyn SoundChipState>, ChipError> {
        (**self).save_state()
    }

    /// Forward state restoration to the boxed backend.
    fn restore_state(&mut self, state: &dyn SoundChipState) -> Result<(), ChipError> {
        (**self).restore_state(state)
    }
}

/// Errors creating or using a sound chip.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChipError {
    /// The backend does not implement this soundlog chip type.
    UnsupportedChip(Chip),
    /// The typed write belongs to a different chip.
    ChipMismatch {
        /// Expected chip type.
        expected: Chip,
        /// Chip type of the backend.
        actual: Chip,
    },
    /// The chip has no writable sample ROM.
    UnsupportedRom(Chip),
    /// The backend does not support the requested external ROM.
    UnsupportedExternalRom {
        /// Target chip.
        chip: Chip,
        /// Requested external ROM.
        kind: ExternalRomKind,
    },
    /// The chip has no writable sample RAM.
    UnsupportedRam(Chip),
    /// The sample RAM write exceeds the chip's addressable memory.
    RamOutOfRange {
        /// Target chip.
        chip: Chip,
        /// Start address of the attempted write.
        start: usize,
        /// Number of bytes in the attempted write.
        length: usize,
    },
    /// The sample ROM write exceeds the supported size.
    RomTooLarge,
    /// The input clock is too low to produce a nonzero native sample rate.
    InvalidClock {
        /// Requested clock in hertz.
        clock: u32,
        /// Minimum supported clock in hertz.
        minimum: u32,
    },
    /// An external factory created a chip at a different clock than requested.
    ClockMismatch {
        /// Chip type of the backend.
        chip: Chip,
        /// Requested clock in hertz.
        expected: u32,
        /// Backend clock in hertz.
        actual: u32,
    },
    /// An external backend failed with a backend-specific error.
    External {
        /// Chip associated with the error.
        chip: Chip,
        /// Backend-provided error message.
        message: String,
    },
    /// A chip-specific configuration is invalid.
    InvalidConfiguration {
        /// Chip with invalid configuration.
        chip: Chip,
        /// Description of the invalid setting.
        reason: &'static str,
    },
    /// The chip backend could not create an instance.
    CreationFailed(Chip),
    /// This chip does not have the requested register bank.
    InvalidRegisterBank {
        /// Target chip.
        chip: Chip,
        /// Unsupported register bank.
        bank: u8,
    },
    /// This chip does not implement the requested register.
    InvalidRegister {
        /// Target chip.
        chip: Chip,
        /// Unsupported register.
        register: u8,
    },
    /// The register cannot accept the requested value.
    InvalidRegisterValue {
        /// Target chip.
        chip: Chip,
        /// Target register.
        register: u8,
        /// Invalid value.
        value: u32,
    },
    /// The output buffer does not contain a whole number of frames.
    InvalidBufferLength {
        /// Number of sample values in the buffer.
        length: usize,
        /// Number of native output values per frame.
        channels: usize,
    },
    /// The buffer is too large for the backend's native interface.
    BufferTooLarge {
        /// Number of sample values in the buffer.
        length: usize,
    },
    /// This chip backend does not support state snapshots.
    UnsupportedStateSnapshot(Chip),
    /// The state snapshot belongs to a different chip backend.
    InvalidStateSnapshot(Chip),
}

impl fmt::Display for ChipError {
    /// Format the chip operation failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedChip(chip) => write!(f, "unsupported chip: {chip:?}"),
            Self::ChipMismatch { expected, actual } => {
                write!(f, "write for {expected:?} cannot be applied to {actual:?}")
            }
            Self::UnsupportedRom(chip) => write!(f, "{chip:?} has no writable sample ROM"),
            Self::UnsupportedExternalRom { chip, kind } => {
                write!(f, "{chip:?} backend does not support external ROM {kind:?}")
            }
            Self::UnsupportedRam(chip) => write!(f, "{chip:?} has no writable sample RAM"),
            Self::RamOutOfRange {
                chip,
                start,
                length,
            } => write!(
                f,
                "{chip:?} RAM write at {start:#x} with length {length} is out of range"
            ),
            Self::RomTooLarge => write!(f, "sample ROM exceeds the supported size"),
            Self::InvalidClock { clock, minimum } => {
                write!(f, "chip clock {clock} Hz is below the minimum {minimum} Hz")
            }
            Self::ClockMismatch {
                chip,
                expected,
                actual,
            } => write!(
                f,
                "{chip:?} backend clock is {actual} Hz, expected {expected} Hz"
            ),
            Self::External { chip, message } => {
                write!(f, "external {chip:?} backend failed: {message}")
            }
            Self::InvalidConfiguration { chip, reason } => {
                write!(f, "invalid {chip:?} configuration: {reason}")
            }
            Self::CreationFailed(chip) => write!(f, "failed to create chip: {chip:?}"),
            Self::InvalidRegisterBank { chip, bank } => {
                write!(f, "invalid register bank {bank} for {chip:?}")
            }
            Self::InvalidRegister { chip, register } => {
                write!(f, "invalid register 0x{register:02x} for {chip:?}")
            }
            Self::InvalidRegisterValue {
                chip,
                register,
                value,
            } => {
                write!(
                    f,
                    "invalid value 0x{value:x} for {chip:?} register 0x{register:02x}"
                )
            }
            Self::InvalidBufferLength { length, channels } => write!(
                f,
                "buffer length {length} is not a multiple of {channels} channels"
            ),
            Self::BufferTooLarge { length } => {
                write!(f, "buffer length {length} exceeds the backend limit")
            }
            Self::UnsupportedStateSnapshot(chip) => {
                write!(f, "{chip:?} does not support state snapshots")
            }
            Self::InvalidStateSnapshot(chip) => {
                write!(f, "state snapshot is incompatible with {chip:?}")
            }
        }
    }
}

impl Error for ChipError {}

#[cfg(any(
    feature = "c140",
    feature = "c352",
    feature = "ga20",
    feature = "k053260",
    feature = "k054539",
    feature = "multipcm",
    feature = "okim6295",
    feature = "segapcm",
    feature = "upd7759",
    feature = "x1010",
    feature = "ymz280b"
))]
/// Copy a ROM segment, extending the backing buffer within the size limit.
fn write_rom_data(rom: &mut Vec<u8>, start: usize, data: &[u8]) -> Result<(), ChipError> {
    const MAX_ROM_BYTES: usize = 64 * 1024 * 1024;
    let end = start
        .checked_add(data.len())
        .filter(|end| *end <= MAX_ROM_BYTES)
        .ok_or(ChipError::RomTooLarge)?;
    if rom.len() < end {
        rom.resize(end, 0);
    }
    rom[start..end].copy_from_slice(data);
    Ok(())
}
