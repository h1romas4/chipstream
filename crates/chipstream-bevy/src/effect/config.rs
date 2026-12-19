//! Typed configuration for independent effect chips.

#[cfg(feature = "sn76496")]
pub use chipstream::chip::Sn76496Config;

/// A supported, typed effect-chip configuration.
///
/// Implementations are provided by this crate; chip creation occurs on the
/// audio worker and initialization failures are reported as effect events.
pub trait EffectChipConfig: sealed::Sealed {}

pub(crate) mod sealed {
    use super::*;

    pub trait Sealed {
        fn into_effect_chip(self) -> EffectChip;
    }
}

pub enum EffectChip {
    Ym2413(Ym2413EffectConfig),
    Ym2151(Ym2151EffectConfig),
    Ym2612(Ym2612EffectConfig),
    Ym2610(Ym2610EffectConfig),
    Ay8910(Ay8910EffectConfig),
    #[cfg(feature = "sn76496")]
    Sn76489(Sn76489EffectConfig),
    #[cfg(feature = "k051649")]
    K051649(K051649EffectConfig),
    #[cfg(feature = "nes_apu")]
    NesApu(NesApuEffectConfig),
}

macro_rules! ym_config {
    ($config:ident, $variant:ident, $field:ident, $doc:literal, $first:ident, $first_doc:literal, $second:ident, $second_doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $variant {
            #[doc = $first_doc]
            $first,
            #[doc = $second_doc]
            $second,
        }

        #[doc = concat!("Effect configuration for ", $doc)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $config {
            /// Input clock in hertz.
            pub clock: u32,
            /// Chip model.
            pub variant: $variant,
        }

        impl sealed::Sealed for $config {
            fn into_effect_chip(self) -> EffectChip {
                EffectChip::$field(self)
            }
        }
        impl EffectChipConfig for $config {}
    };
}

ym_config!(
    Ym2413EffectConfig,
    Ym2413Variant,
    Ym2413,
    "YM2413-family chips.",
    Ym2413,
    "YM2413.",
    Vrc7,
    "DS1001, an approximation of VRC7."
);
ym_config!(
    Ym2151EffectConfig,
    Ym2151Variant,
    Ym2151,
    "YM2151-family chips.",
    Ym2151,
    "YM2151.",
    Ym2164,
    "YM2164."
);
ym_config!(
    Ym2612EffectConfig,
    Ym2612Variant,
    Ym2612,
    "YM2612-family chips.",
    Ym2612,
    "YM2612.",
    Ym3438,
    "YM3438."
);
ym_config!(
    Ym2610EffectConfig,
    Ym2610Variant,
    Ym2610,
    "YM2610-family chips.",
    Ym2610,
    "YM2610.",
    Ym2610b,
    "YM2610B."
);

/// AY-family backend for an effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ay8910Variant {
    /// Native AY-3-8910 backend; requires the `ay8910` feature.
    Ay8910,
    /// YM2149 approximation with its clock-divider pin setting.
    Ym2149 {
        /// Divide the input clock by two.
        divide_clock: bool,
    },
}

/// AY-family effect configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ay8910EffectConfig {
    /// Input clock in hertz.
    pub clock: u32,
    /// Backend and clock-divider selection.
    pub variant: Ay8910Variant,
}

impl sealed::Sealed for Ay8910EffectConfig {
    fn into_effect_chip(self) -> EffectChip {
        EffectChip::Ay8910(self)
    }
}
impl EffectChipConfig for Ay8910EffectConfig {}

/// SN76489-family effect configuration.
#[cfg(feature = "sn76496")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sn76489EffectConfig {
    /// Input clock in hertz.
    pub clock: u32,
    /// Noise, divider, polarity and stereo settings.
    pub settings: Sn76496Config,
}

#[cfg(feature = "sn76496")]
impl sealed::Sealed for Sn76489EffectConfig {
    fn into_effect_chip(self) -> EffectChip {
        EffectChip::Sn76489(self)
    }
}
#[cfg(feature = "sn76496")]
impl EffectChipConfig for Sn76489EffectConfig {}

/// K051649-family effect configuration.
#[cfg(feature = "k051649")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct K051649EffectConfig {
    /// Input clock in hertz.
    pub clock: u32,
    /// Use K052539 (SCC+) waveform behavior for port 0.
    pub is_k052539: bool,
}

#[cfg(feature = "k051649")]
impl sealed::Sealed for K051649EffectConfig {
    fn into_effect_chip(self) -> EffectChip {
        EffectChip::K051649(self)
    }
}
#[cfg(feature = "k051649")]
impl EffectChipConfig for K051649EffectConfig {}

/// NES APU effect configuration.
#[cfg(feature = "nes_apu")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NesApuEffectConfig {
    /// CPU clock in hertz.
    pub clock: u32,
    /// Enable FDS expansion audio; requires the `nes_fds` feature.
    pub fds: bool,
}

#[cfg(feature = "nes_apu")]
impl sealed::Sealed for NesApuEffectConfig {
    fn into_effect_chip(self) -> EffectChip {
        EffectChip::NesApu(self)
    }
}
#[cfg(feature = "nes_apu")]
impl EffectChipConfig for NesApuEffectConfig {}
