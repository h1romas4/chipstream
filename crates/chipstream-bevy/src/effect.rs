use std::collections::VecDeque;
use std::error::Error;

use chipstream::audio::{ChipCapture, StereoBlock, StereoMatrix};
#[cfg(feature = "sn76496")]
use chipstream::chip::Sn76496;
use chipstream::chip::{ChipRegisterWrite, SampleRate, SoundChip, YmfmChip};
use soundlog::chip::Chip;

use crate::RATE;

type ResultAny<T> = Result<T, Box<dyn Error>>;

pub struct EffectVoice {
    capture: ChipCapture<Box<dyn SoundChip>>,
    matrix: StereoMatrix,
    writes: VecDeque<(u32, ChipRegisterWrite)>,
    rate: SampleRate,
    phase: u64,
    last_frame: [f32; 2],
}

impl EffectVoice {
    pub fn new(chip: Chip, clock: u32) -> ResultAny<Self> {
        let backend: Box<dyn SoundChip> = match chip {
            Chip::Ym2151 => Box::new(YmfmChip::new(chip, clock)?),
            #[cfg(feature = "sn76496")]
            Chip::Sn76489 => Box::new(Sn76496::new(clock)?),
            _ => return Err(format!("unsupported effect chip: {chip:?}").into()),
        };
        Self::from_chip(backend)
    }

    fn from_chip(chip: Box<dyn SoundChip>) -> ResultAny<Self> {
        let rate = chip.sample_rate_ratio();
        if rate.numerator() == 0 {
            return Err("effect chip reported a zero sample rate".into());
        }
        let matrix = match chip.channels() {
            1 => vec![[1.0 / 32768.0, 1.0 / 32768.0]],
            2 => vec![[1.0 / 32768.0, 0.0], [0.0, 1.0 / 32768.0]],
            channels => return Err(format!("unsupported effect output count: {channels}").into()),
        };
        Ok(Self {
            capture: ChipCapture::new(chip),
            matrix: StereoMatrix::new(matrix)?,
            writes: VecDeque::new(),
            rate,
            phase: 0,
            last_frame: [0.0; 2],
        })
    }

    /// Offsets are relative to the next output frame; equal offsets retain
    /// insertion order, including across successive calls.
    pub fn schedule(
        &mut self,
        writes: Vec<(u32, ChipRegisterWrite)>,
        replace_pending: bool,
    ) -> ResultAny<()> {
        let chip = self.capture.chip().chip_type();
        if let Some((_, write)) = writes.iter().find(|(_, write)| !write.matches_chip(chip)) {
            return Err(format!(
                "effect write for {:?} does not match {chip:?}",
                write.chip()
            )
            .into());
        }
        if replace_pending {
            self.writes.clear();
        }
        self.writes.extend(writes);
        self.writes
            .make_contiguous()
            .sort_by_key(|(offset, _)| *offset);
        Ok(())
    }

    pub fn render(&mut self, frames: usize) -> ResultAny<StereoBlock> {
        let frame_count = u32::try_from(frames)?;
        let mut output = Vec::with_capacity(frames);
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
            self.render_span(usize::try_from(end - cursor)?, &mut output)?;
            cursor = end;
        }
        for (offset, _) in &mut self.writes {
            *offset -= frame_count;
        }
        Ok(StereoBlock::new(SampleRate::from_hz(RATE), output)?)
    }

    fn render_span(&mut self, frames: usize, output: &mut Vec<[f32; 2]>) -> ResultAny<()> {
        let chip = self.capture.chip();
        if chip.sample_rate_ratio() != self.rate {
            return Err("effect chip sample rate changed during playback".into());
        }
        let channels = chip.channels();
        let numerator = u64::from(self.rate.numerator());
        let denominator = u64::from(RATE) * u64::from(self.rate.denominator().get());
        let mut counts = Vec::with_capacity(frames);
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
            counts.push(count);
        }
        let samples = native_frames
            .checked_mul(channels)
            .ok_or("effect block is too large")?;
        let mut raw = vec![0; samples];
        let native = self.capture.capture(&mut raw)?;
        let stereo = self.matrix.convert(&native)?;
        let mut input = stereo.frames().iter();
        for count in counts {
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
        self.phase = phase;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chipstream::chip::ChipError;
    use soundlog::chip::{PsgSpec, Ym2151Spec};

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
