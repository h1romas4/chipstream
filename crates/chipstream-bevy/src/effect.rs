//! Independent sound-chip effects, timed writes, and sample-rate conversion.

mod config;

#[cfg(feature = "k051649")]
pub use config::K051649EffectConfig;
#[cfg(feature = "nes_apu")]
pub use config::NesApuEffectConfig;
pub use config::{
    Ay8910EffectConfig, Ay8910Variant, EffectChipConfig, Ym2151EffectConfig, Ym2151Variant,
    Ym2413EffectConfig, Ym2413Variant, Ym2610EffectConfig, Ym2610Variant, Ym2612EffectConfig,
    Ym2612Variant,
};
pub(crate) use config::{EffectChip, sealed};
#[cfg(feature = "sn76496")]
pub use config::{Sn76489EffectConfig, Sn76496Config};

use std::collections::VecDeque;
use std::error::Error;

use chipstream::audio::{
    ChipCapture, NativeWorkBudget, NativeWorkLimits, StereoBlock, StereoMatrix,
};
#[cfg(feature = "ay8910")]
use chipstream::chip::Ay8910;
#[cfg(feature = "gb_dmg")]
use chipstream::chip::GbDmg;
#[cfg(feature = "huc6280")]
use chipstream::chip::Huc6280;
#[cfg(feature = "k051649")]
use chipstream::chip::K051649;
#[cfg(feature = "mikey")]
use chipstream::chip::Mikey;
#[cfg(feature = "nes_apu")]
use chipstream::chip::NesApu;
#[cfg(feature = "pokey")]
use chipstream::chip::Pokey;
#[cfg(feature = "saa1099")]
use chipstream::chip::Saa1099;
#[cfg(feature = "sn76496")]
use chipstream::chip::Sn76496;
#[cfg(feature = "vsu")]
use chipstream::chip::Vsu;
#[cfg(feature = "wonderswan")]
use chipstream::chip::WonderSwan;
#[cfg(feature = "ymf271")]
use chipstream::chip::Ymf271;
use chipstream::chip::{ChipRegisterWrite, SampleRate, SoundChip, YmfmChip};
use soundlog::chip::Chip;

use crate::RATE;

/// Maximum pending register writes for one effect channel or one command.
pub const MAX_PENDING_EFFECT_WRITES: usize = 4_096;

/// Result for effect initialization, scheduling, and rendering failures.
type ResultAny<T> = Result<T, Box<dyn Error>>;

/// A chip voice with ordered writes and reusable conversion buffers.
pub struct EffectVoice {
    /// Chip backend and native sample capture.
    capture: ChipCapture<Box<dyn SoundChip>>,
    /// Native-output routing into stereo.
    matrix: StereoMatrix,
    /// Pending register writes ordered by output-frame offset.
    writes: VecDeque<(u32, ChipRegisterWrite)>,
    /// Native chip sample rate at initialization.
    rate: SampleRate,
    /// Fractional native-sample position carried between render spans.
    phase: u64,
    /// Most recent stereo sample, held when no native sample is generated.
    last_frame: [f32; 2],
    /// Native sample counts for each output frame in the current span.
    counts: Vec<usize>,
    /// Reusable interleaved native sample buffer.
    raw: Vec<i32>,
    /// Reusable converted stereo sample buffer.
    stereo: Vec<[f32; 2]>,
}

impl EffectVoice {
    /// Construct an effect chip from a typed configuration.
    pub(crate) fn from_config(config: EffectChip) -> ResultAny<Self> {
        let chip: Box<dyn SoundChip> = match config {
            EffectChip::Ym2413(config) => Box::new(YmfmChip::new_ym2413_variant(
                config.clock,
                config.variant == Ym2413Variant::Vrc7,
            )?),
            EffectChip::Ym2151(config) => Box::new(YmfmChip::new_ym2151_variant(
                config.clock,
                config.variant == Ym2151Variant::Ym2164,
            )?),
            EffectChip::Ym2612(config) => Box::new(YmfmChip::new_ym2612_variant(
                config.clock,
                config.variant == Ym2612Variant::Ym3438,
            )?),
            EffectChip::Ym2610(config) => Box::new(YmfmChip::new_ym2610_variant(
                config.clock,
                config.variant == Ym2610Variant::Ym2610b,
            )?),
            EffectChip::Ay8910(config) => match config.variant {
                Ay8910Variant::Ym2149 { divide_clock } => {
                    Box::new(YmfmChip::new_ym2149(config.clock, divide_clock)?)
                }
                Ay8910Variant::Ay8910 => {
                    #[cfg(feature = "ay8910")]
                    {
                        Box::new(Ay8910::new(config.clock)?)
                    }
                    #[cfg(not(feature = "ay8910"))]
                    {
                        return Err("AY-3-8910 effects require the ay8910 feature".into());
                    }
                }
            },
            #[cfg(feature = "sn76496")]
            EffectChip::Sn76489(config) => {
                Box::new(Sn76496::with_config(config.clock, config.settings)?)
            }
            #[cfg(feature = "k051649")]
            EffectChip::K051649(config) => {
                Box::new(K051649::with_k052539(config.clock, config.is_k052539)?)
            }
            #[cfg(feature = "nes_apu")]
            EffectChip::NesApu(config) => {
                if config.fds {
                    #[cfg(feature = "nes_fds")]
                    {
                        Box::new(NesApu::with_fds(config.clock)?)
                    }
                    #[cfg(not(feature = "nes_fds"))]
                    {
                        return Err("FDS effects require the nes_fds feature".into());
                    }
                } else {
                    Box::new(NesApu::new(config.clock)?)
                }
            }
        };
        Self::from_chip(chip)
    }

    /// Construct a supported effect chip at the given clock rate in hertz.
    pub fn new(chip: Chip, clock: u32) -> ResultAny<Self> {
        let backend: Box<dyn SoundChip> = match chip {
            Chip::Ym2151
            | Chip::Ym2413
            | Chip::Ym2612
            | Chip::Ym2203
            | Chip::Ym2608
            | Chip::Ym2610b
            | Chip::Ym3526
            | Chip::Ym3812
            | Chip::Y8950
            | Chip::Ymf262
            | Chip::Ymf278b => Box::new(YmfmChip::new(chip, clock)?),
            #[cfg(feature = "sn76496")]
            Chip::Sn76489 => Box::new(Sn76496::new(clock)?),
            #[cfg(feature = "ay8910")]
            Chip::Ay8910 => Box::new(Ay8910::new(clock)?),
            #[cfg(feature = "gb_dmg")]
            Chip::GbDmg => Box::new(GbDmg::new(clock)?),
            #[cfg(feature = "huc6280")]
            Chip::Huc6280 => Box::new(Huc6280::new(clock)?),
            #[cfg(feature = "k051649")]
            Chip::K051649 => Box::new(K051649::new(clock)?),
            #[cfg(feature = "mikey")]
            Chip::Mikey => Box::new(Mikey::new(clock)?),
            #[cfg(feature = "nes_apu")]
            Chip::NesApu => Box::new(NesApu::new(clock)?),
            #[cfg(feature = "pokey")]
            Chip::Pokey => Box::new(Pokey::new(clock)?),
            #[cfg(feature = "saa1099")]
            Chip::Saa1099 => Box::new(Saa1099::new(clock)?),
            #[cfg(feature = "vsu")]
            Chip::Vsu => Box::new(Vsu::new(clock)?),
            #[cfg(feature = "wonderswan")]
            Chip::WonderSwan => Box::new(WonderSwan::new(clock)?),
            #[cfg(feature = "ymf271")]
            Chip::Ymf271 => Box::new(Ymf271::new(clock)?),
            _ => return Err(format!("unsupported effect chip: {chip:?}").into()),
        };
        Self::from_chip(backend)
    }

    /// Initialize capture and stereo routing for a chip backend.
    fn from_chip(chip: Box<dyn SoundChip>) -> ResultAny<Self> {
        let rate = chip.sample_rate_ratio();
        if rate.numerator() == 0 {
            return Err("effect chip reported a zero sample rate".into());
        }
        let level = 1.0 / 32768.0;
        let matrix = match (chip.chip_type(), chip.channels()) {
            (Chip::Ym2413, 2) => vec![[level, level]; 2],
            (Chip::Ay8910, 3) => vec![[level / 3.0, level / 3.0]; 3],
            (Chip::Ym2203, 4) => vec![[level, level]; 4],
            (Chip::Ym2608 | Chip::Ym2610b, 3) => {
                vec![[level, 0.0], [0.0, level], [level, level]]
            }
            (Chip::Ymf262, 4) => {
                vec![[level, 0.0], [0.0, level], [level, 0.0], [0.0, level]]
            }
            (Chip::Ymf278b, 6) => vec![
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [level, 0.0],
                [0.0, level],
            ],
            (Chip::Ymf271, 8) => vec![
                [level, 0.0],
                [0.0, level],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
                [0.0, 0.0],
            ],
            (
                Chip::Ym2413
                | Chip::Ay8910
                | Chip::Ym2203
                | Chip::Ym2608
                | Chip::Ym2610b
                | Chip::Ymf262
                | Chip::Ymf278b
                | Chip::Ymf271,
                channels,
            ) => {
                return Err(format!("unexpected effect output count: {channels}").into());
            }
            (_, 1) => vec![[level, level]],
            (_, 2) => vec![[level, 0.0], [0.0, level]],
            (_, channels) => {
                return Err(format!("unsupported effect output count: {channels}").into());
            }
        };
        Ok(Self {
            capture: ChipCapture::new(chip),
            matrix: StereoMatrix::new(matrix)?,
            writes: VecDeque::new(),
            rate,
            phase: 0,
            last_frame: [0.0; 2],
            counts: Vec::new(),
            raw: Vec::new(),
            stereo: Vec::new(),
        })
    }

    /// Append or replace pending register writes after validating the batch.
    ///
    /// Offsets are relative to the next output frame; equal offsets retain
    /// insertion order, including across successive calls.
    pub fn schedule(
        &mut self,
        mut writes: Vec<(u32, ChipRegisterWrite)>,
        replace_pending: bool,
    ) -> ResultAny<()> {
        let pending = if replace_pending {
            0
        } else {
            self.writes.len()
        };
        if writes.len() > MAX_PENDING_EFFECT_WRITES.saturating_sub(pending) {
            return Err(
                format!("effect write limit of {MAX_PENDING_EFFECT_WRITES} exceeded").into(),
            );
        }
        let chip = self.capture.chip().chip_type();
        if let Some((_, write)) = writes.iter().find(|(_, write)| !write.matches_chip(chip)) {
            return Err(format!(
                "effect write for {:?} does not match {chip:?}",
                write.chip()
            )
            .into());
        }
        if writes.is_empty() {
            if replace_pending {
                self.writes.clear();
            }
            return Ok(());
        }
        writes.sort_by_key(|(offset, _)| *offset);
        if replace_pending || self.writes.is_empty() {
            self.writes = writes.into();
        } else if self.writes.back().unwrap().0 <= writes[0].0 {
            self.writes.extend(writes);
        } else {
            let mut existing = std::mem::take(&mut self.writes);
            let mut incoming = writes.into_iter().peekable();
            let mut merged = VecDeque::with_capacity(existing.len() + incoming.len());
            while let (Some(old), Some(new)) = (existing.front(), incoming.peek()) {
                if old.0 <= new.0 {
                    merged.push_back(existing.pop_front().unwrap());
                } else {
                    merged.push_back(incoming.next().unwrap());
                }
            }
            merged.extend(existing);
            merged.extend(incoming);
            self.writes = merged;
        }
        Ok(())
    }

    /// Render output frames while applying writes at their scheduled offsets.
    pub fn render(&mut self, frames: usize) -> ResultAny<StereoBlock> {
        let frame_count = u32::try_from(frames)?;
        let mut output = Vec::with_capacity(frames);
        let mut budget = NativeWorkBudget::new(NativeWorkLimits::default());
        let mut cursor = 0_u32;
        while cursor < frame_count {
            while self
                .writes
                .front()
                .is_some_and(|(offset, _)| *offset == cursor)
            {
                let (_, write) = self.writes.pop_front().expect("checked above");
                self.capture.chip_mut().apply_register_write(write)?;
            }
            let end = self
                .writes
                .front()
                .map_or(frame_count, |(offset, _)| (*offset).min(frame_count));
            self.render_span(usize::try_from(end - cursor)?, &mut output, &mut budget)?;
            cursor = end;
        }
        for (offset, _) in &mut self.writes {
            *offset -= frame_count;
        }
        Ok(StereoBlock::new(SampleRate::from_hz(RATE), output)?)
    }

    /// Capture and resample a span with no intervening register writes.
    fn render_span(
        &mut self,
        frames: usize,
        output: &mut Vec<[f32; 2]>,
        budget: &mut NativeWorkBudget,
    ) -> ResultAny<()> {
        let chip = self.capture.chip();
        if chip.sample_rate_ratio() != self.rate {
            return Err("effect chip sample rate changed during playback".into());
        }
        let numerator = u64::from(self.rate.numerator());
        let denominator = u64::from(RATE) * u64::from(self.rate.denominator().get());
        self.counts.clear();
        self.counts.reserve(frames);
        let mut phase = self.phase;
        let mut native_frames = 0_usize;
        for _ in 0..frames {
            // Count native sample instants before the end of this output frame.
            let previous_fraction = u64::from(phase != 0);
            let sum = phase + numerator;
            phase = sum % denominator;
            let count = sum / denominator + u64::from(phase != 0) - previous_fraction;
            let count = usize::try_from(count)?;
            native_frames = native_frames
                .checked_add(count)
                .ok_or("effect block is too large")?;
            self.counts.push(count);
        }
        let samples = budget.account(chip.as_ref(), native_frames)?;
        self.raw.resize(samples, 0);
        let native = self.capture.capture(&mut self.raw)?;
        let stereo = self
            .matrix
            .convert_into(&native, std::mem::take(&mut self.stereo))?;
        let mut input = stereo.frames().iter();
        for &count in &self.counts {
            if count != 0 {
                let mut sum = [0.0; 2];
                for frame in input.by_ref().take(count) {
                    sum[0] += frame[0];
                    sum[1] += frame[1];
                }
                self.last_frame = [sum[0] / count as f32, sum[1] / count as f32];
            }
            output.push(self.last_frame);
        }
        self.stereo = stereo.into_frames();
        self.phase = phase;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    //! Effect chip rendering, routing, and write scheduling tests.

    use super::*;
    use chipstream::chip::ChipError;
    use soundlog::chip::{self as specs, PsgSpec, Ym2151Spec};

    struct TestChip {
        chip: Chip,
        value: i32,
        rate: u32,
        channels: usize,
    }

    impl SoundChip for TestChip {
        fn chip_type(&self) -> &Chip {
            &self.chip
        }

        fn clock(&self) -> u32 {
            RATE
        }

        fn sample_rate(&self) -> u32 {
            self.rate
        }

        fn channels(&self) -> usize {
            self.channels
        }

        fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
            match write {
                ChipRegisterWrite::Psg(spec) => {
                    self.value = i32::from(spec.value);
                    Ok(())
                }
                other => Err(ChipError::ChipMismatch {
                    expected: other.chip(),
                    actual: self.chip.clone(),
                }),
            }
        }

        fn generate(&mut self, buffer: &mut [i32]) -> Result<(), ChipError> {
            buffer.fill(self.value);
            Ok(())
        }

        fn reset(&mut self) {
            self.value = 0;
        }
    }

    struct RoutingChip(TestChip);

    impl SoundChip for RoutingChip {
        fn chip_type(&self) -> &Chip {
            self.0.chip_type()
        }
        fn clock(&self) -> u32 {
            self.0.clock()
        }
        fn sample_rate(&self) -> u32 {
            self.0.sample_rate()
        }
        fn channels(&self) -> usize {
            self.0.channels()
        }
        fn apply_register_write(&mut self, write: ChipRegisterWrite) -> Result<(), ChipError> {
            self.0.apply_register_write(write)
        }
        fn generate(&mut self, buffer: &mut [i32]) -> Result<(), ChipError> {
            for frame in buffer.chunks_exact_mut(self.channels()) {
                for (index, sample) in frame.iter_mut().enumerate() {
                    *sample = 192 * (index as i32 + 1);
                }
            }
            Ok(())
        }
        fn reset(&mut self) {
            self.0.reset();
        }
    }

    fn typed_writes(writes: Vec<(u32, Ym2151Spec)>) -> Vec<(u32, ChipRegisterWrite)> {
        writes
            .into_iter()
            .map(|(offset, spec)| (offset, ChipRegisterWrite::Ym2151(spec)))
            .collect()
    }

    pub(crate) fn beep(key_code: u8) -> Vec<(u32, Ym2151Spec)> {
        let mut writes = Vec::new();
        let mut write =
            |offset, register, value| writes.push((offset, Ym2151Spec { register, value }));
        write(0, 0x08, 0x00);
        write(0, 0x20, 0xc7);
        write(0, 0x28, key_code);
        write(0, 0x30, 0x00);
        for operator in [0x00, 0x08, 0x10, 0x18] {
            write(0, 0x40 + operator, 0x01);
            write(0, 0x60 + operator, 0x18);
            write(0, 0x80 + operator, 0x1f);
            write(0, 0xa0 + operator, 0x00);
            write(0, 0xc0 + operator, 0x00);
            write(0, 0xe0 + operator, 0x0f);
        }
        write(0, 0x08, 0x78);
        write(RATE / 10, 0x08, 0x00);
        writes
    }

    fn check_effect(chip: Chip, clock: u32, writes: Vec<ChipRegisterWrite>) {
        let mut single = EffectVoice::new(chip.clone(), clock).unwrap();
        let mut chunks = EffectVoice::new(chip.clone(), clock).unwrap();
        let writes: Vec<_> = writes.into_iter().map(|write| (31, write)).collect();
        single.schedule(writes.clone(), false).unwrap();
        chunks.schedule(writes, false).unwrap();
        let expected = single.render(1_024).unwrap();
        let mut actual = Vec::new();
        for count in [17, 14, 1, 113, 879] {
            actual.extend_from_slice(chunks.render(count).unwrap().frames());
        }
        assert_eq!(actual, expected.frames(), "{chip:?}");
        assert!(
            actual.iter().flatten().all(|sample| sample.is_finite()),
            "{chip:?}"
        );
        assert!(
            actual[31..]
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.0001),
            "{chip:?} produced no audible samples"
        );
    }

    #[test]
    fn multi_output_routing_preserves_chip_layouts() {
        for (chip, channels, expected) in [
            (Chip::Ym2413, 2, [3.0, 3.0]),
            (Chip::Ay8910, 3, [2.0, 2.0]),
            (Chip::Ym2203, 4, [10.0, 10.0]),
            (Chip::Ym2608, 3, [4.0, 5.0]),
            (Chip::Ym2610b, 3, [4.0, 5.0]),
            (Chip::Ymf262, 4, [4.0, 6.0]),
            (Chip::Ymf278b, 6, [5.0, 6.0]),
            (Chip::Ymf271, 8, [1.0, 2.0]),
        ] {
            let mut voice = EffectVoice::from_chip(Box::new(RoutingChip(TestChip {
                chip: chip.clone(),
                value: 192,
                rate: RATE,
                channels,
            })))
            .unwrap();
            let actual = voice.render(1).unwrap();
            assert_eq!(
                actual.frames(),
                &[[192.0 / 32768.0 * expected[0], 192.0 / 32768.0 * expected[1]]],
                "{chip:?}"
            );
        }
    }

    #[test]
    fn configured_ymfm_variants_select_distinct_backends() {
        let variants = [
            (
                EffectChip::Ym2413(Ym2413EffectConfig {
                    clock: 3_579_545,
                    variant: Ym2413Variant::Ym2413,
                }),
                EffectChip::Ym2413(Ym2413EffectConfig {
                    clock: 3_579_545,
                    variant: Ym2413Variant::Vrc7,
                }),
            ),
            (
                EffectChip::Ym2151(Ym2151EffectConfig {
                    clock: 3_579_545,
                    variant: Ym2151Variant::Ym2151,
                }),
                EffectChip::Ym2151(Ym2151EffectConfig {
                    clock: 3_579_545,
                    variant: Ym2151Variant::Ym2164,
                }),
            ),
            (
                EffectChip::Ym2612(Ym2612EffectConfig {
                    clock: 7_670_454,
                    variant: Ym2612Variant::Ym2612,
                }),
                EffectChip::Ym2612(Ym2612EffectConfig {
                    clock: 7_670_454,
                    variant: Ym2612Variant::Ym3438,
                }),
            ),
            (
                EffectChip::Ym2610(Ym2610EffectConfig {
                    clock: 8_000_000,
                    variant: Ym2610Variant::Ym2610,
                }),
                EffectChip::Ym2610(Ym2610EffectConfig {
                    clock: 8_000_000,
                    variant: Ym2610Variant::Ym2610b,
                }),
            ),
        ];
        for (first, second) in variants {
            let mut first = EffectVoice::from_config(first).unwrap();
            let mut second = EffectVoice::from_config(second).unwrap();
            let state = first.capture.chip_mut().save_state().unwrap();
            assert!(second.capture.chip_mut().restore_state(&*state).is_err());
            assert!(first.render(32).is_ok());
            assert!(second.render(32).is_ok());
        }
    }

    #[test]
    fn configured_ym2413_default_matches_existing_effect() {
        let mut existing = EffectVoice::new(Chip::Ym2413, 3_579_545).unwrap();
        let mut configured = EffectVoice::from_config(EffectChip::Ym2413(Ym2413EffectConfig {
            clock: 3_579_545,
            variant: Ym2413Variant::Ym2413,
        }))
        .unwrap();
        let writes = [(0x30, 0x10), (0x10, 0x80), (0x20, 0x15)]
            .into_iter()
            .map(|(register, value)| {
                (
                    0,
                    ChipRegisterWrite::Ym2413(specs::Ym2413Spec { register, value }),
                )
            })
            .collect::<Vec<_>>();
        existing.schedule(writes.clone(), false).unwrap();
        configured.schedule(writes, false).unwrap();
        let expected = existing.render(1024).unwrap();
        assert!(
            expected
                .frames()
                .iter()
                .flatten()
                .any(|sample| *sample != 0.0)
        );
        assert_eq!(configured.render(1024).unwrap().frames(), expected.frames());
    }

    #[test]
    fn configured_ym2149_divider_changes_native_rate() {
        let make = |divide_clock| {
            EffectVoice::from_config(EffectChip::Ay8910(Ay8910EffectConfig {
                clock: 1_792_000,
                variant: Ay8910Variant::Ym2149 { divide_clock },
            }))
            .unwrap()
        };
        assert_eq!(make(false).rate.floor_hz(), 224_000);
        assert_eq!(make(true).rate.floor_hz(), 112_000);
        let mut voice = make(true);
        let writes = [(0, 5), (7, 0x3e), (8, 15)]
            .into_iter()
            .map(|(register, value)| {
                (
                    0,
                    ChipRegisterWrite::Ay8910(specs::Ay8910Spec { register, value }),
                )
            })
            .collect();
        voice.schedule(writes, false).unwrap();
        assert!(
            voice
                .render(256)
                .unwrap()
                .frames()
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.0001)
        );
    }

    #[cfg(not(feature = "ay8910"))]
    #[test]
    fn configured_ay8910_rejects_unavailable_backend() {
        let result = EffectVoice::from_config(EffectChip::Ay8910(Ay8910EffectConfig {
            clock: 1_792_000,
            variant: Ay8910Variant::Ay8910,
        }));
        assert!(result.err().unwrap().to_string().contains("ay8910"));
    }

    #[cfg(feature = "sn76496")]
    #[test]
    fn configured_sn76489_divider_and_stereo_are_applied() {
        let mut settings = Sn76496Config {
            stereo: true,
            ..Default::default()
        };
        let mut divided = EffectVoice::from_config(EffectChip::Sn76489(Sn76489EffectConfig {
            clock: 3_579_545,
            settings,
        }))
        .unwrap();
        settings.divider_8 = false;
        let undivided = EffectVoice::from_config(EffectChip::Sn76489(Sn76489EffectConfig {
            clock: 3_579_545,
            settings,
        }))
        .unwrap();
        assert_eq!(divided.rate.floor_hz(), 3_579_545 / 16);
        assert_eq!(undivided.rate.floor_hz(), 3_579_545 / 2);
        divided
            .schedule(
                vec![
                    (0, ChipRegisterWrite::Psg(specs::PsgSpec { value: 0x90 })),
                    (
                        0,
                        ChipRegisterWrite::GameGearPsg(specs::GameGearPsgSpec { value: 0x10 }),
                    ),
                ],
                false,
            )
            .unwrap();
        let block = divided.render(32).unwrap();
        assert!(block.frames().iter().any(|frame| frame[0] != frame[1]));
    }

    #[cfg(feature = "k051649")]
    #[test]
    fn configured_scc_plus_accepts_independent_waveform_writes() {
        let make = |is_k052539| {
            EffectVoice::from_config(EffectChip::K051649(K051649EffectConfig {
                clock: 3_579_545,
                is_k052539,
            }))
            .unwrap()
        };
        let write = ChipRegisterWrite::Scc1(specs::Scc1Spec {
            port: 0,
            register: 0x80,
            value: 1,
        });
        let mut scc = make(false);
        let mut scc_plus = make(true);
        scc.schedule(vec![(0, write.clone())], false).unwrap();
        scc_plus.schedule(vec![(0, write)], false).unwrap();
        assert!(scc.render(1).is_err());
        assert!(scc_plus.render(1).is_ok());
    }

    #[cfg(feature = "nes_fds")]
    #[test]
    fn configured_nes_apu_enables_fds_registers() {
        let mut voice = EffectVoice::from_config(EffectChip::NesApu(NesApuEffectConfig {
            clock: 1_789_773,
            fds: true,
        }))
        .unwrap();
        voice
            .schedule(
                vec![(
                    0,
                    ChipRegisterWrite::NesApu(specs::NesApuSpec {
                        register: 0x40,
                        value: 1,
                    }),
                )],
                false,
            )
            .unwrap();
        assert!(voice.render(1).is_ok());
    }

    #[cfg(all(feature = "nes_apu", not(feature = "nes_fds")))]
    #[test]
    fn configured_nes_apu_rejects_unavailable_fds() {
        let result = EffectVoice::from_config(EffectChip::NesApu(NesApuEffectConfig {
            clock: 1_789_773,
            fds: true,
        }));
        assert!(result.err().unwrap().to_string().contains("nes_fds"));
    }

    #[test]
    fn ymfm_fm_effects_render_in_chunks() {
        let opn = [
            (0x30, 1),
            (0x34, 1),
            (0x38, 1),
            (0x3c, 1),
            (0x40, 0),
            (0x44, 0),
            (0x48, 0),
            (0x4c, 0),
            (0x50, 0x1f),
            (0x54, 0x1f),
            (0x58, 0x1f),
            (0x5c, 0x1f),
            (0x80, 0x0f),
            (0x84, 0x0f),
            (0x88, 0x0f),
            (0x8c, 0x0f),
            (0xb0, 7),
            (0xb4, 0xc0),
            (0xa4, 0x22),
            (0xa0, 0x69),
            (0x28, 0xf0),
        ];
        for chip in [Chip::Ym2203, Chip::Ym2612, Chip::Ym2608, Chip::Ym2610b] {
            let writes = opn
                .iter()
                .map(|&(register, value)| match chip {
                    Chip::Ym2203 => {
                        ChipRegisterWrite::Ym2203(specs::Ym2203Spec { register, value })
                    }
                    Chip::Ym2612 => ChipRegisterWrite::Ym2612(specs::Ym2612Spec {
                        port: 0,
                        register,
                        value,
                    }),
                    Chip::Ym2608 => ChipRegisterWrite::Ym2608(specs::Ym2608Spec {
                        port: 0,
                        register,
                        value,
                    }),
                    Chip::Ym2610b => ChipRegisterWrite::Ym2610(specs::Ym2610Spec {
                        port: 0,
                        register,
                        value,
                    }),
                    _ => unreachable!(),
                })
                .collect();
            check_effect(chip, 8_000_000, writes);
        }
        let writes = [(0x30, 0x10), (0x10, 0x80), (0x20, 0x15)]
            .into_iter()
            .map(|(register, value)| {
                ChipRegisterWrite::Ym2413(specs::Ym2413Spec { register, value })
            })
            .collect();
        check_effect(Chip::Ym2413, 3_579_545, writes);
        let opl = [
            (0x20, 0x21),
            (0x23, 0x2f),
            (0x40, 0),
            (0x43, 0x3f),
            (0x60, 0xff),
            (0x63, 0xff),
            (0x80, 0x0f),
            (0x83, 0x0f),
            (0xc0, 0xf1),
            (0xa0, 0x80),
            (0xb0, 0x31),
        ];
        for chip in [
            Chip::Ym3526,
            Chip::Ym3812,
            Chip::Y8950,
            Chip::Ymf262,
            Chip::Ymf278b,
        ] {
            let mut writes = Vec::new();
            if matches!(chip, Chip::Ymf262 | Chip::Ymf278b) {
                writes.push(match chip {
                    Chip::Ymf262 => ChipRegisterWrite::Ymf262(specs::Ymf262Spec {
                        port: 1,
                        register: 5,
                        value: 1,
                    }),
                    Chip::Ymf278b => ChipRegisterWrite::Ymf278b(specs::Ymf278bSpec {
                        port: 1,
                        register: 5,
                        value: 1,
                    }),
                    _ => unreachable!(),
                });
            }
            writes.extend(opl.iter().map(|&(register, value)| match chip {
                Chip::Ym3526 => ChipRegisterWrite::Ym3526(specs::Ym3526Spec { register, value }),
                Chip::Ym3812 => ChipRegisterWrite::Ym3812(specs::Ym3812Spec { register, value }),
                Chip::Y8950 => ChipRegisterWrite::Y8950(specs::Y8950Spec { register, value }),
                Chip::Ymf262 => ChipRegisterWrite::Ymf262(specs::Ymf262Spec {
                    port: 0,
                    register,
                    value,
                }),
                Chip::Ymf278b => ChipRegisterWrite::Ymf278b(specs::Ymf278bSpec {
                    port: 0,
                    register,
                    value,
                }),
                _ => unreachable!(),
            }));
            let clock = if chip == Chip::Ymf278b {
                33_868_800
            } else if chip == Chip::Ymf262 {
                14_318_180
            } else {
                3_579_545
            };
            check_effect(chip, clock, writes);
        }
    }

    macro_rules! register_chip_test {
        ($name:ident, $feature:literal, $chip:ident, $clock:expr, $variant:ident, $spec:ident, $writes:expr) => {
            #[cfg(feature = $feature)]
            #[test]
            fn $name() {
                let writes = $writes
                    .into_iter()
                    .map(|(register, value)| {
                        ChipRegisterWrite::$variant(specs::$spec { register, value })
                    })
                    .collect();
                check_effect(Chip::$chip, $clock, writes);
            }
        };
    }

    register_chip_test!(
        ay_effect,
        "ay8910",
        Ay8910,
        1_764_000,
        Ay8910,
        Ay8910Spec,
        [(0, 5), (7, 0x3e), (8, 15)]
    );
    register_chip_test!(
        game_boy_effect,
        "gb_dmg",
        GbDmg,
        4_194_304,
        GbDmg,
        GbDmgSpec,
        [
            (0x16, 0x80),
            (0x14, 0x77),
            (0x15, 0x11),
            (1, 0x80),
            (2, 0xf0),
            (3, 0x41),
            (4, 0x86)
        ]
    );
    register_chip_test!(
        huc_effect,
        "huc6280",
        Huc6280,
        3_579_545,
        Huc6280,
        Huc6280Spec,
        [(0, 0), (1, 0xff), (5, 0xff), (4, 0xdf), (6, 31)]
    );
    register_chip_test!(
        mikey_effect,
        "mikey",
        Mikey,
        16_000_000,
        Mikey,
        MikeySpec,
        [
            (0x20, 0x40),
            (0x21, 0x40),
            (0x24, 2),
            (0x26, 2),
            (0x25, 0x18)
        ]
    );
    register_chip_test!(
        nes_effect,
        "nes_apu",
        NesApu,
        1_789_773,
        NesApu,
        NesApuSpec,
        [(0x15, 1), (0, 0xbf), (2, 0x40), (3, 8)]
    );
    register_chip_test!(
        pokey_effect,
        "pokey",
        Pokey,
        1_789_790,
        Pokey,
        PokeySpec,
        [(0, 5), (1, 0xaf), (8, 0x40), (9, 0), (15, 3)]
    );
    register_chip_test!(
        saa_effect,
        "saa1099",
        Saa1099,
        8_000_000,
        Saa1099,
        Saa1099Spec,
        [(0, 0x8f), (8, 0xff), (0x10, 7), (0x14, 1), (0x1c, 1)]
    );

    #[cfg(feature = "k051649")]
    #[test]
    fn scc_effect() {
        let writes = [(0, 0, 64), (0, 1, 192), (2, 0, 15), (3, 0, 1), (1, 0, 9)]
            .into_iter()
            .map(|(port, register, value)| {
                ChipRegisterWrite::Scc1(specs::Scc1Spec {
                    port,
                    register,
                    value,
                })
            })
            .collect();
        check_effect(Chip::K051649, 3_579_545, writes);
    }

    #[cfg(feature = "vsu")]
    #[test]
    fn vsu_effect() {
        let writes = (0..32)
            .map(|offset| (offset, 63))
            .chain([(0x404 / 4, 0xff), (0x410 / 4, 0xf0), (0x400 / 4, 0x80)])
            .map(|(offset, value)| ChipRegisterWrite::Vsu(specs::VsuSpec { offset, value }))
            .collect();
        check_effect(Chip::Vsu, 5_000_000, writes);
    }

    #[cfg(feature = "wonderswan")]
    #[test]
    fn wonderswan_effect() {
        let mut writes: Vec<_> = (0..16)
            .map(|offset| {
                ChipRegisterWrite::WonderSwan(specs::WonderSwanSpec {
                    offset: 0x100 + offset,
                    value: 0xff,
                })
            })
            .collect();
        writes.extend(
            [
                (0x0f, 4),
                (0, 0x31),
                (1, 6),
                (8, 0xff),
                (0x11, 8),
                (0x10, 1),
            ]
            .into_iter()
            .map(|(register, value)| {
                ChipRegisterWrite::WonderSwanReg(specs::WonderSwanRegSpec { register, value })
            }),
        );
        check_effect(Chip::WonderSwan, 3_072_000, writes);
    }

    #[cfg(feature = "ymf271")]
    #[test]
    fn ymf271_fm_effect() {
        let mut writes = vec![ChipRegisterWrite::Ymf271(specs::Ymf271Spec {
            port: 6,
            register: 0,
            value: 0,
        })];
        for port in 0..4 {
            for (register, value) in [(0x30, 1), (0x50, 31), (0x80, 15)] {
                writes.push(ChipRegisterWrite::Ymf271(specs::Ymf271Spec {
                    port,
                    register,
                    value,
                }));
            }
        }
        writes.extend(
            [(0xc0, 15), (0xa0, 8), (0x90, 0), (0xd0, 0x0f), (0, 1)]
                .into_iter()
                .map(|(register, value)| {
                    ChipRegisterWrite::Ymf271(specs::Ymf271Spec {
                        port: 0,
                        register,
                        value,
                    })
                }),
        );
        check_effect(Chip::Ymf271, 16_934_400, writes);
    }

    #[test]
    fn effect_native_work_limits_apply_across_write_spans() {
        let make_voice = || {
            EffectVoice::from_chip(Box::new(TestChip {
                chip: Chip::Sn76489,
                value: 0,
                rate: 1_000_000_000,
                channels: 1,
            }))
            .unwrap()
        };
        let mut single = make_voice();
        assert!(
            single
                .render(256)
                .unwrap_err()
                .to_string()
                .contains("SamplesPerCapture")
        );

        let mut split = make_voice();
        split
            .schedule(
                (32..256)
                    .step_by(32)
                    .map(|offset| (offset, ChipRegisterWrite::Psg(PsgSpec { value: 1 })))
                    .collect(),
                false,
            )
            .unwrap();
        assert!(
            split
                .render(256)
                .unwrap_err()
                .to_string()
                .contains("SamplesPerOperation")
        );
    }

    #[test]
    fn pending_write_limit_rejects_without_changing_existing_writes() {
        let mut voice = EffectVoice::from_chip(Box::new(TestChip {
            chip: Chip::Sn76489,
            value: 0,
            rate: RATE,
            channels: 1,
        }))
        .unwrap();
        let writes =
            vec![(512, ChipRegisterWrite::Psg(PsgSpec { value: 42 })); MAX_PENDING_EFFECT_WRITES];
        voice.schedule(writes.clone(), false).unwrap();
        assert!(
            voice
                .schedule(
                    vec![(0, ChipRegisterWrite::Psg(PsgSpec { value: 7 }))],
                    false
                )
                .is_err()
        );
        let mut excessive = writes.clone();
        excessive.push((0, ChipRegisterWrite::Psg(PsgSpec { value: 7 })));
        assert!(voice.schedule(excessive, true).is_err());
        assert_eq!(voice.writes.len(), MAX_PENDING_EFFECT_WRITES);
        assert!(voice.writes.iter().all(|(offset, write)| *offset == 512
            && matches!(write, ChipRegisterWrite::Psg(PsgSpec { value: 42 }))));
        voice
            .schedule(
                vec![(0, ChipRegisterWrite::Psg(PsgSpec { value: 9 }))],
                true,
            )
            .unwrap();
        assert_eq!(voice.render(1).unwrap().frames(), &[[9.0 / 32768.0; 2]]);
    }

    #[test]
    fn merging_unsorted_batches_preserves_equal_offset_order() {
        let mut voice = EffectVoice::from_chip(Box::new(TestChip {
            chip: Chip::Sn76489,
            value: 0,
            rate: RATE,
            channels: 1,
        }))
        .unwrap();
        let writes = |items: &[(u32, u8)]| {
            items
                .iter()
                .map(|&(offset, value)| (offset, ChipRegisterWrite::Psg(PsgSpec { value })))
                .collect()
        };
        voice
            .schedule(writes(&[(4, 1), (2, 2), (4, 3)]), false)
            .unwrap();
        voice
            .schedule(writes(&[(4, 4), (1, 5), (4, 6), (2, 7)]), false)
            .unwrap();
        voice.schedule(writes(&[(4, 8)]), false).unwrap();
        let actual: Vec<_> = voice
            .writes
            .iter()
            .map(|(offset, write)| match write {
                ChipRegisterWrite::Psg(spec) => (*offset, spec.value),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            actual,
            [
                (1, 5),
                (2, 2),
                (2, 7),
                (4, 1),
                (4, 3),
                (4, 4),
                (4, 6),
                (4, 8)
            ]
        );
    }

    #[test]
    fn frequent_writes_reuse_scratch_buffers_and_preserve_samples() {
        let mut voice = EffectVoice::from_chip(Box::new(TestChip {
            chip: Chip::Sn76489,
            value: 0,
            rate: RATE,
            channels: 2,
        }))
        .unwrap();
        voice.render(256).unwrap();
        let counts = voice.counts.as_ptr();
        let raw = voice.raw.as_ptr();
        let stereo = voice.stereo.as_ptr();
        for _ in 0..3 {
            let writes = (0..256)
                .map(|offset| {
                    (
                        offset,
                        ChipRegisterWrite::Psg(PsgSpec {
                            value: offset as u8,
                        }),
                    )
                })
                .collect();
            voice.schedule(writes, true).unwrap();
            let output = voice.render(256).unwrap();
            for (offset, frame) in output.frames().iter().enumerate() {
                assert_eq!(*frame, [offset as f32 / 32768.0; 2]);
            }
            assert_eq!(voice.counts.as_ptr(), counts);
            assert_eq!(voice.raw.as_ptr(), raw);
            assert_eq!(voice.stereo.as_ptr(), stereo);
        }
    }

    #[test]
    fn generic_voice_dispatches_chip_writes_at_scheduled_frames() {
        let mut voice = EffectVoice::from_chip(Box::new(TestChip {
            chip: Chip::Sn76489,
            value: 0,
            rate: RATE,
            channels: 2,
        }))
        .unwrap();
        voice
            .schedule(
                vec![
                    (2, ChipRegisterWrite::Psg(PsgSpec { value: 10 })),
                    (4, ChipRegisterWrite::Psg(PsgSpec { value: 20 })),
                ],
                false,
            )
            .unwrap();
        voice
            .schedule(
                vec![(4, ChipRegisterWrite::Psg(PsgSpec { value: 30 }))],
                false,
            )
            .unwrap();
        assert!(
            voice
                .schedule(
                    vec![(
                        0,
                        ChipRegisterWrite::Ym2151(Ym2151Spec {
                            register: 0x08,
                            value: 0,
                        }),
                    )],
                    true,
                )
                .is_err()
        );
        let output = voice.render(6).unwrap();
        assert_eq!(
            output.frames(),
            &[
                [0.0; 2],
                [0.0; 2],
                [10.0 / 32768.0; 2],
                [10.0 / 32768.0; 2],
                [30.0 / 32768.0; 2],
                [30.0 / 32768.0; 2],
            ]
        );
    }

    #[test]
    fn mono_low_rate_writes_apply_on_next_native_sample_without_lookahead() {
        let mut voice = EffectVoice::from_chip(Box::new(TestChip {
            chip: Chip::Sn76489,
            value: 0,
            rate: 32_000,
            channels: 1,
        }))
        .unwrap();
        voice
            .schedule(
                vec![
                    (0, ChipRegisterWrite::Psg(PsgSpec { value: 10 })),
                    (1, ChipRegisterWrite::Psg(PsgSpec { value: 20 })),
                    (2, ChipRegisterWrite::Psg(PsgSpec { value: 30 })),
                ],
                false,
            )
            .unwrap();
        assert_eq!(
            voice.render(4).unwrap().frames(),
            &[
                [10.0 / 32768.0; 2],
                [20.0 / 32768.0; 2],
                [20.0 / 32768.0; 2],
                [30.0 / 32768.0; 2],
            ]
        );
    }

    #[test]
    fn ym2151_non_native_clock_matches_causal_native_sample_average() {
        let clock = 4_000_000;
        let mut voice = EffectVoice::new(Chip::Ym2151, clock).unwrap();
        voice
            .schedule(
                typed_writes(
                    beep(0x4a)
                        .into_iter()
                        .map(|(offset, spec)| (offset + 13, spec))
                        .collect(),
                ),
                false,
            )
            .unwrap();
        let actual = voice.render(1_000).unwrap();
        let mut chip = YmfmChip::new(Chip::Ym2151, clock).unwrap();
        let mut expected = Vec::new();
        let mut previous = 0_u64;
        for frame in 0..1_000_u64 {
            if frame == 13 {
                for (_, write) in beep(0x4a).into_iter().filter(|(offset, _)| *offset == 0) {
                    chip.write(write).unwrap();
                }
            }
            let end = ((frame + 1) * u64::from(chip.sample_rate())).div_ceil(u64::from(RATE));
            let count = end - previous;
            let mut raw = vec![0; usize::try_from(count).unwrap() * 2];
            chip.generate(&mut raw).unwrap();
            let mut sum = [0.0_f32; 2];
            for native in raw.chunks_exact(2) {
                sum[0] += native[0] as f32 / 32768.0;
                sum[1] += native[1] as f32 / 32768.0;
            }
            expected.push([sum[0] / count as f32, sum[1] / count as f32]);
            previous = end;
        }
        assert_eq!(actual.frames(), expected);
    }

    #[cfg(feature = "sn76496")]
    #[test]
    fn psg_fractional_rate_is_chunk_independent_and_does_not_read_ahead() {
        let mut scheduled = EffectVoice::new(Chip::Sn76489, 3_579_545).unwrap();
        let mut live = EffectVoice::new(Chip::Sn76489, 3_579_545).unwrap();
        let writes = [
            ChipRegisterWrite::Psg(PsgSpec { value: 0x80 }),
            ChipRegisterWrite::Psg(PsgSpec { value: 0x10 }),
            ChipRegisterWrite::Psg(PsgSpec { value: 0x90 }),
        ];
        scheduled
            .schedule(
                writes.iter().cloned().map(|write| (257, write)).collect(),
                false,
            )
            .unwrap();
        let expected = scheduled.render(RATE as usize).unwrap();
        let mut actual = live.render(257).unwrap().frames().to_vec();
        live.schedule(writes.into_iter().map(|write| (0, write)).collect(), false)
            .unwrap();
        for count in [1, 255, 17, 7_000, 13_000, 27_470] {
            actual.extend_from_slice(live.render(count).unwrap().frames());
        }
        assert_eq!(actual, expected.frames());
        assert!(actual[..257].iter().all(|frame| *frame == [0.0; 2]));
        assert!(actual[257..].iter().all(|frame| frame[0] == frame[1]));
        let crossings = actual[257..]
            .windows(2)
            .filter(|pair| pair[0][0] > -0.125 && pair[1][0] <= -0.125)
            .count();
        assert!((433..=437).contains(&crossings), "crossings: {crossings}");
    }

    #[test]
    fn timed_writes_are_independent_of_render_chunk_boundaries() {
        let mut single = EffectVoice::new(Chip::Ym2151, RATE * 64).unwrap();
        let mut chunks = EffectVoice::new(Chip::Ym2151, RATE * 64).unwrap();
        let writes: Vec<_> = beep(0x4a)
            .into_iter()
            .map(|(offset, spec)| (offset + 37, spec))
            .collect();
        single
            .schedule(typed_writes(writes.clone()), false)
            .unwrap();
        chunks.schedule(typed_writes(writes), false).unwrap();
        let expected = single.render(6_000).unwrap();
        let mut actual = Vec::new();
        for count in [37, 1, 200, 1_000, 3_562, 1_200] {
            actual.extend_from_slice(chunks.render(count).unwrap().frames());
        }
        assert_eq!(actual, expected.frames());
        assert!(actual[..37].iter().all(|frame| *frame == [0.0; 2]));
        assert!(
            actual[37..4_837]
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.001)
        );

        let mut chip = YmfmChip::new(Chip::Ym2151, RATE * 64).unwrap();
        let mut raw = vec![0; 6_000 * 2];
        chip.generate(&mut raw[..37 * 2]).unwrap();
        for (_, write) in beep(0x4a).into_iter().filter(|(offset, _)| *offset == 0) {
            chip.write(write).unwrap();
        }
        chip.generate(&mut raw[37 * 2..4_837 * 2]).unwrap();
        chip.write(Ym2151Spec {
            register: 0x08,
            value: 0,
        })
        .unwrap();
        chip.generate(&mut raw[4_837 * 2..]).unwrap();
        for (frame, native) in actual.iter().zip(raw.chunks_exact(2)) {
            assert_eq!(frame[0], native[0] as f32 / 32768.0);
            assert_eq!(frame[1], native[1] as f32 / 32768.0);
        }
    }

    #[test]
    fn writes_at_same_offset_preserve_insertion_order() {
        let mut voice = EffectVoice::new(Chip::Ym2151, RATE * 64).unwrap();
        let mut writes = beep(0x4a);
        writes.retain(|(offset, _)| *offset == 0);
        voice.schedule(typed_writes(writes), false).unwrap();
        voice
            .schedule(
                vec![(
                    0,
                    ChipRegisterWrite::Ym2151(Ym2151Spec {
                        register: 0x08,
                        value: 0,
                    }),
                )],
                false,
            )
            .unwrap();
        let output = voice.render(1_024).unwrap();
        assert!(
            output
                .frames()
                .iter()
                .flatten()
                .all(|sample| *sample == 0.0)
        );
    }
}
