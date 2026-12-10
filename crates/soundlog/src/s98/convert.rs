//! Lazy S98-to-VGM command generation.

use super::document::{S98Command, S98Device, S98DeviceType, S98Document, S98Port};
use crate::ParseError;
use crate::chip;
use crate::vgm::command::{Instance, VgmCommand, WaitSamples};
use crate::vgm::header::Ay8910ChipType;
use crate::{ExecutionEvent, VgmCommandGenerator, VgmHeader};
use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

/// Resource limits and repetition policy for S98 playback.
#[derive(Debug, Clone, Copy)]
pub struct S98PlaybackOptions {
    /// Number of plays, including the first; `None` repeats without a count limit.
    /// Zero is treated as one play. Only finite playback counts traversals;
    /// exceeding `u32::MAX` while continuing after the limit is an error.
    pub loop_count: Option<u32>,
    /// Maximum elapsed source time per traversal; resets on a loop.
    /// Default: 20 minutes. `None` disables this limit.
    pub max_duration: Option<Duration>,
    /// Maximum source steps without producing a sample wait, including loop
    /// boundaries.
    /// Default: 100,000. `None` disables the limit and can permit an
    /// infinite zero-time loop inside `next_command`.
    pub max_commands_without_wait: Option<u32>,
}

impl Default for S98PlaybackOptions {
    fn default() -> Self {
        Self {
            loop_count: Some(1),
            max_duration: Some(Duration::from_secs(20 * 60)),
            max_commands_without_wait: Some(100_000),
        }
    }
}

/// Error produced while generating S98 playback commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum S98PlaybackError {
    /// The configured source-time limit would be exceeded.
    DurationLimitExceeded {
        /// Configured limit.
        max_duration: Duration,
    },
    /// The configured command budget was exceeded.
    CommandLimitExceeded {
        /// Configured limit.
        max_commands_without_wait: u32,
    },
    /// The finite-playback traversal count cannot be represented.
    LoopCountOverflow,
    /// Elapsed time or a converted wait exceeded the representable sample or tick range.
    TimeOverflow,
}

impl fmt::Display for S98PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DurationLimitExceeded { max_duration } => {
                write!(f, "S98 playback duration limit exceeded ({max_duration:?})")
            }
            Self::CommandLimitExceeded {
                max_commands_without_wait,
            } => write!(
                f,
                "S98 playback command limit exceeded ({max_commands_without_wait})"
            ),
            Self::LoopCountOverflow => write!(f, "S98 playback loop count overflow"),
            Self::TimeOverflow => write!(f, "S98 playback time overflow"),
        }
    }
}

impl std::error::Error for S98PlaybackError {}

impl From<S98PlaybackError> for ParseError {
    fn from(error: S98PlaybackError) -> Self {
        Self::GeneratorError(Box::new(error))
    }
}

/// Notification that the selected finite loop boundary was reached.
#[derive(Debug, Clone, Default)]
pub struct S98LoopMarker(
    /// Sample position at which the selected loop boundary was reached.
    Rc<Cell<Option<u32>>>,
);

impl S98LoopMarker {
    /// Whether playback has reached the configured loop boundary.
    pub fn reached(&self) -> bool {
        self.0.get().is_some()
    }

    /// The boundary on the 44,100 Hz generation timeline.
    pub fn sample(&self) -> Option<u32> {
        self.0.get()
    }
}

struct Observer(
    /// Synchronously observes source command positions during generation.
    Box<dyn FnMut(ExecutionEvent<usize>) -> Result<(), ParseError>>,
);

impl fmt::Debug for Observer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Observer(..)")
    }
}

/// A bounded, lazy S98-to-VGM generator.
///
/// The generator handles repeats itself. Its [`vgm_header`](Self::vgm_header)
/// must be used to configure the VGM consumer. Device panning, unequal clocks
/// for two instances, and device types not faithfully representable here are
/// rejected rather than silently discarded.
/// The generated 44.1 kHz sample position accumulates across loops; exceeding
/// `u32::MAX` samples returns [`S98PlaybackError::TimeOverflow`] (about 27 hours).
/// A single wait converting to more than `u32::MAX` samples also returns this
/// error before emitting the wait.
#[derive(Debug)]
pub struct S98VgmGenerator {
    /// Source document whose commands are being translated.
    document: S98Document,
    /// VGM header derived from the source device configuration.
    header: VgmHeader,
    /// Effective source device list, in the same order used by commands.
    devices: Vec<S98Device>,
    /// VGM instance assignment for each source device.
    instances: Vec<Option<Instance>>,
    /// Looping and generation-limit settings.
    options: S98PlaybackOptions,
    /// Index of the next source command to execute.
    index: usize,
    /// Traversals started in finite playback, including the first traversal.
    plays: u32,
    /// Source ticks elapsed since playback started or the last loop.
    ticks: u32,
    /// Current position on the generated 44.1 kHz VGM sample timeline.
    sample: u32,
    /// Fractional sample-conversion remainder carried between waits.
    remainder: u32,
    /// VGM samples still due from the most recent S98 wait.
    pending_wait: u32,
    /// Commands executed since the last emitted wait.
    commands_without_wait: u32,
    /// Whether source playback has ended.
    finished: bool,
    /// Whether playback ended at the configured loop boundary.
    finished_at_loop: bool,
    /// Optional notification for continuing past a finite loop boundary.
    loop_marker: Option<S98LoopMarker>,
    /// Optional synchronous observer of source command execution.
    observer: Option<Observer>,
}

/// Wraps an unsupported or unrepresentable S98-to-VGM condition.
fn invalid(message: impl Into<String>) -> ParseError {
    ParseError::DataInconsistency(message.into())
}

impl S98VgmGenerator {
    /// Validate a document and prepare VGM chip configuration.
    pub fn new(document: S98Document, mut options: S98PlaybackOptions) -> Result<Self, ParseError> {
        document.validate()?;
        if options.loop_count == Some(0) {
            options.loop_count = Some(1);
        }
        let mut header = VgmHeader::default();
        let devices = document.header.effective_devices();
        let mut instances = Vec::with_capacity(devices.len());
        let mut kinds: Vec<Option<S98DeviceType>> = Vec::new();
        for device in &devices {
            if device.kind == S98DeviceType::None {
                instances.push(None);
                kinds.push(None);
                continue;
            }
            if device.pan != 0 {
                return Err(invalid(
                    "S98 device panning cannot be represented by this generator",
                ));
            }
            if device.clock == 0 || device.clock >= 0x4000_0000 {
                return Err(invalid("S98 device clock is invalid for VGM"));
            }
            let normalized = match device.kind {
                S98DeviceType::Ym2149 | S98DeviceType::Ay8910 => S98DeviceType::Ay8910,
                S98DeviceType::Sn76489 | S98DeviceType::Unknown(_) => {
                    return Err(invalid(format!("unsupported S98 device {:?}", device.kind)));
                }
                other => other,
            };
            let previous: Vec<usize> = kinds
                .iter()
                .enumerate()
                .filter_map(|(i, k)| (*k == Some(normalized)).then_some(i))
                .collect();
            if previous.len() >= 2 {
                return Err(invalid(
                    "VGM supports at most two instances of an S98 device",
                ));
            }
            let clock = match normalized {
                S98DeviceType::Ay8910 => &mut header.ay8910_clock,
                S98DeviceType::Ym2203 => &mut header.ym2203_clock,
                S98DeviceType::Ym2612 => &mut header.ym2612_clock,
                S98DeviceType::Ym2608 => &mut header.ym2608_clock,
                S98DeviceType::Ym2151 => &mut header.ym2151_clock,
                S98DeviceType::Ym2413 => &mut header.ym2413_clock,
                S98DeviceType::Ym3526 => &mut header.ym3526_clock,
                S98DeviceType::Ym3812 => &mut header.ym3812_clock,
                S98DeviceType::Ymf262 => &mut header.ymf262_clock,
                _ => return Err(invalid("unsupported S98 device")),
            };
            let instance = if let Some(&first) = previous.first() {
                if *clock != device.clock || devices[first].kind != device.kind {
                    return Err(invalid(
                        "S98 dual devices require matching models and clocks",
                    ));
                }
                *clock |= 0x4000_0000;
                Instance::Secondary
            } else {
                *clock = device.clock;
                Instance::Primary
            };
            if device.kind == S98DeviceType::Ym2149 {
                header.ay_chip_type = Ay8910ChipType::Ym2149;
            } else if device.kind == S98DeviceType::Ay8910 {
                header.ay_chip_type = Ay8910ChipType::Ay8910;
            }
            kinds.push(Some(normalized));
            instances.push(Some(instance));
        }
        for command in &document.commands {
            if let S98Command::Write {
                device,
                port: S98Port::Extended,
                ..
            } = command
            {
                let kind = devices[usize::from(*device)].kind;
                if !matches!(
                    kind,
                    S98DeviceType::None
                        | S98DeviceType::Ym2612
                        | S98DeviceType::Ym2608
                        | S98DeviceType::Ymf262
                ) {
                    return Err(invalid(format!("S98 device {kind:?} has no extended port")));
                }
            }
        }
        Ok(Self {
            document,
            header,
            devices,
            instances,
            options,
            index: 0,
            plays: 1,
            ticks: 0,
            sample: 0,
            remainder: 0,
            pending_wait: 0,
            commands_without_wait: 0,
            finished: false,
            finished_at_loop: false,
            loop_marker: None,
            observer: None,
        })
    }

    /// Continue after the selected finite loop boundary and expose a marker.
    pub fn new_with_loop_marker(
        document: S98Document,
        options: S98PlaybackOptions,
    ) -> Result<(Self, S98LoopMarker), ParseError> {
        if options.loop_count.is_none() {
            return Err(invalid("S98 loop marker requires a finite loop count"));
        }
        let mut generator = Self::new(document, options)?;
        let marker = S98LoopMarker::default();
        generator.loop_marker = Some(marker.clone());
        Ok((generator, marker))
    }

    /// VGM header describing the generated chip configuration.
    pub fn vgm_header(&self) -> &VgmHeader {
        &self.header
    }

    /// Whether playback stopped at its configured loop boundary.
    pub fn finished_at_loop(&self) -> bool {
        self.finished_at_loop
    }

    /// Install a synchronous observer called before each source command.
    ///
    /// Events carry the command index and the generation timeline in samples.
    /// The callback can run ahead of device playback and again during replay.
    /// A reported command may subsequently fail during execution.
    /// An observer error is returned to the caller of `next_command`.
    pub fn set_observer(
        &mut self,
        observer: impl FnMut(ExecutionEvent<usize>) -> Result<(), ParseError> + 'static,
    ) {
        self.observer = Some(Observer(Box::new(observer)));
    }

    /// Enforces the consecutive-command limit and records the next command.
    fn budget(&mut self) -> Result<(), ParseError> {
        if let Some(max) = self.options.max_commands_without_wait
            && self.commands_without_wait >= max
        {
            return Err(S98PlaybackError::CommandLimitExceeded {
                max_commands_without_wait: max,
            }
            .into());
        }
        self.commands_without_wait = self.commands_without_wait.saturating_add(1);
        Ok(())
    }

    /// Emits at most one VGM wait command and advances the generation timeline.
    fn emit_wait(&mut self) -> Result<Option<VgmCommand>, ParseError> {
        let count = self.pending_wait.min(u32::from(u16::MAX)) as u16;
        let sample = self
            .sample
            .checked_add(u32::from(count))
            .ok_or(S98PlaybackError::TimeOverflow)?;
        self.pending_wait -= u32::from(count);
        self.sample = sample;
        self.commands_without_wait = 0;
        Ok(Some(VgmCommand::WaitSamples(WaitSamples(count))))
    }
}

impl VgmCommandGenerator for S98VgmGenerator {
    fn next_command(&mut self) -> Result<Option<VgmCommand>, ParseError> {
        if self.finished {
            return Ok(None);
        }
        if self.pending_wait != 0 {
            return self.emit_wait();
        }
        loop {
            if self.index == self.document.commands.len()
                && (self.document.loop_index.is_none()
                    || (self.loop_marker.is_none()
                        && self
                            .options
                            .loop_count
                            .is_some_and(|count| self.plays >= count)))
            {
                self.finished = true;
                self.finished_at_loop = self.document.loop_index.is_some();
                return Ok(None);
            }
            self.budget()?;
            if self.index == self.document.commands.len() {
                if let Some(target) = self.document.loop_index {
                    if self
                        .options
                        .loop_count
                        .is_some_and(|count| self.plays >= count)
                        && let Some(marker) = &self.loop_marker
                        && !marker.reached()
                    {
                        marker.0.set(Some(self.sample));
                    }
                    if self.options.loop_count.is_some() {
                        self.plays = self
                            .plays
                            .checked_add(1)
                            .ok_or(S98PlaybackError::LoopCountOverflow)?;
                    }
                    self.index = target;
                    self.ticks = 0;
                    continue;
                }

                unreachable!("natural termination is handled before the budget check");
            }
            if let Some(observer) = &mut self.observer {
                (observer.0)(ExecutionEvent {
                    sample: self.sample,
                    data: self.index,
                })?;
            }
            let command = self.document.commands[self.index].clone();
            self.index += 1;
            match command {
                S98Command::Wait(ticks) => {
                    let elapsed = self
                        .ticks
                        .checked_add(ticks)
                        .ok_or(S98PlaybackError::TimeOverflow)?;
                    let numerator = if self.document.header.timer_numerator == 0 {
                        10
                    } else {
                        self.document.header.timer_numerator
                    };
                    let denominator = if self.document.header.timer_denominator == 0 {
                        1000
                    } else {
                        self.document.header.timer_denominator
                    };
                    if let Some(max_duration) = self.options.max_duration
                        && max_duration.checked_mul(denominator).is_some_and(|limit| {
                            Duration::from_secs(u64::from(elapsed))
                                .checked_mul(numerator)
                                .is_none_or(|elapsed| elapsed > limit)
                        })
                    {
                        return Err(S98PlaybackError::DurationLimitExceeded { max_duration }.into());
                    }
                    self.ticks = elapsed;
                    let units = u128::from(ticks) * u128::from(numerator) * 44_100
                        + u128::from(self.remainder);
                    self.pending_wait = u32::try_from(units / u128::from(denominator))
                        .map_err(|_| S98PlaybackError::TimeOverflow)?;
                    self.remainder = u32::try_from(units % u128::from(denominator))
                        .map_err(|_| S98PlaybackError::TimeOverflow)?;
                    if self.pending_wait != 0 {
                        return self.emit_wait();
                    }
                }
                S98Command::Write {
                    device,
                    port,
                    register,
                    value,
                } => {
                    let Some(instance) = self.instances[usize::from(device)] else {
                        continue;
                    };
                    let port = u8::from(port == S98Port::Extended);
                    let kind = self.devices[usize::from(device)].kind;
                    let command = match kind {
                        S98DeviceType::Ym2149 | S98DeviceType::Ay8910 => {
                            VgmCommand::Ay8910Write(instance, chip::Ay8910Spec { register, value })
                        }
                        S98DeviceType::Ym2203 => {
                            VgmCommand::Ym2203Write(instance, chip::Ym2203Spec { register, value })
                        }
                        S98DeviceType::Ym2612 => VgmCommand::Ym2612Write(
                            instance,
                            chip::Ym2612Spec {
                                port,
                                register,
                                value,
                            },
                        ),
                        S98DeviceType::Ym2608 => VgmCommand::Ym2608Write(
                            instance,
                            chip::Ym2608Spec {
                                port,
                                register,
                                value,
                            },
                        ),
                        S98DeviceType::Ym2151 => {
                            VgmCommand::Ym2151Write(instance, chip::Ym2151Spec { register, value })
                        }
                        S98DeviceType::Ym2413 => {
                            VgmCommand::Ym2413Write(instance, chip::Ym2413Spec { register, value })
                        }
                        S98DeviceType::Ym3526 => {
                            VgmCommand::Ym3526Write(instance, chip::Ym3526Spec { register, value })
                        }
                        S98DeviceType::Ym3812 => {
                            VgmCommand::Ym3812Write(instance, chip::Ym3812Spec { register, value })
                        }
                        S98DeviceType::Ymf262 => VgmCommand::Ymf262Write(
                            instance,
                            chip::Ymf262Spec {
                                port,
                                register,
                                value,
                            },
                        ),
                        _ => return Err(invalid("unsupported S98 device")),
                    };
                    return Ok(Some(command));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::s98::{S98Builder, S98Header, S98Version};
    use crate::vgm::VgmStream;
    use std::cell::RefCell;

    fn looping_document() -> S98Document {
        let mut builder = S98Builder::new(S98Header::new(S98Version::V3));
        builder.mark_loop().push(S98Command::Wait(1));
        builder.finalize().unwrap()
    }

    #[test]
    fn unlimited_playback_does_not_count_loop_traversals() {
        for initial in [1, u32::MAX] {
            let mut generator = S98VgmGenerator::new(
                looping_document(),
                S98PlaybackOptions {
                    loop_count: None,
                    max_duration: Some(Duration::from_millis(10)),
                    ..Default::default()
                },
            )
            .unwrap();
            generator.plays = initial;
            for _ in 0..4 {
                assert!(matches!(
                    generator.next_command().unwrap(),
                    Some(VgmCommand::WaitSamples(WaitSamples(441)))
                ));
            }
            assert_eq!(generator.plays, initial);
            assert_eq!(generator.sample, 4 * 441);
        }
    }

    #[test]
    fn sample_position_overflow_preserves_loop_marker_and_pending_wait() {
        let mut header = S98Header::new(S98Version::V3);
        header.timer_numerator = 1;
        header.timer_denominator = 44_100;
        let mut builder = S98Builder::new(header);
        builder.mark_loop().push(S98Command::Wait(1));
        let (mut generator, marker) = S98VgmGenerator::new_with_loop_marker(
            builder.finalize().unwrap(),
            S98PlaybackOptions::default(),
        )
        .unwrap();
        generator.sample = u32::MAX - 1;
        let observed = Rc::new(RefCell::new(Vec::new()));
        let captured = Rc::clone(&observed);
        generator.set_observer(move |event| {
            captured.borrow_mut().push(event.sample);
            Ok(())
        });

        assert!(matches!(
            generator.next_command().unwrap(),
            Some(VgmCommand::WaitSamples(WaitSamples(1)))
        ));
        assert_eq!(generator.sample, u32::MAX);
        for _ in 0..2 {
            let ParseError::GeneratorError(error) = generator.next_command().unwrap_err() else {
                panic!("expected an S98 playback error");
            };
            assert_eq!(
                error.downcast_ref::<S98PlaybackError>(),
                Some(&S98PlaybackError::TimeOverflow)
            );
            assert_eq!(generator.sample, u32::MAX);
            assert_eq!(generator.pending_wait, 1);
        }
        assert_eq!(marker.sample(), Some(u32::MAX));
        assert_eq!(*observed.borrow(), [u32::MAX - 1, u32::MAX]);
    }

    #[test]
    fn converted_wait_is_checked_against_u32_sample_limit() {
        let mut header = S98Header::new(S98Version::V3);
        header.timer_denominator = 44_100;
        for (numerator, ticks) in [(u32::MAX, 1), (65_536, 65_536)] {
            header.timer_numerator = numerator;
            let mut builder = S98Builder::new(header.clone());
            builder.push(S98Command::Wait(ticks));
            let mut generator = S98VgmGenerator::new(
                builder.finalize().unwrap(),
                S98PlaybackOptions {
                    max_duration: None,
                    ..Default::default()
                },
            )
            .unwrap();
            if ticks == 1 {
                assert!(matches!(
                    generator.next_command().unwrap(),
                    Some(VgmCommand::WaitSamples(WaitSamples(u16::MAX)))
                ));
                assert_eq!(generator.pending_wait, u32::MAX - u32::from(u16::MAX));
            } else {
                let ParseError::GeneratorError(error) = generator.next_command().unwrap_err()
                else {
                    panic!("expected an S98 playback error");
                };
                assert_eq!(
                    error.downcast_ref::<S98PlaybackError>(),
                    Some(&S98PlaybackError::TimeOverflow)
                );
                assert_eq!(generator.sample, 0);
                assert_eq!(generator.pending_wait, 0);
            }
        }
    }

    #[test]
    fn finite_playback_reports_loop_count_overflow_during_fade() {
        let options = S98PlaybackOptions {
            loop_count: Some(u32::MAX),
            ..Default::default()
        };
        let (mut generator, marker) =
            S98VgmGenerator::new_with_loop_marker(looping_document(), options).unwrap();
        generator.plays = u32::MAX - 1;
        assert!(generator.next_command().unwrap().is_some());
        assert!(generator.next_command().unwrap().is_some());
        assert_eq!(generator.plays, u32::MAX);
        for _ in 0..2 {
            let ParseError::GeneratorError(error) = generator.next_command().unwrap_err() else {
                panic!("expected an S98 playback error");
            };
            assert_eq!(
                error.downcast_ref::<S98PlaybackError>(),
                Some(&S98PlaybackError::LoopCountOverflow)
            );
            assert_eq!(generator.plays, u32::MAX);
        }
        assert_eq!(marker.sample(), Some(882));
        let mut stream = VgmStream::from_generator(Box::new(generator));
        let ParseError::GeneratorError(error) = stream.next().unwrap().unwrap_err() else {
            panic!("expected an S98 playback error from the stream");
        };
        assert_eq!(
            error.downcast_ref::<S98PlaybackError>(),
            Some(&S98PlaybackError::LoopCountOverflow)
        );

        let mut finite = S98VgmGenerator::new(looping_document(), options).unwrap();
        finite.plays = u32::MAX - 1;
        assert!(finite.next_command().unwrap().is_some());
        assert!(finite.next_command().unwrap().is_some());
        assert!(finite.next_command().unwrap().is_none());
        assert!(finite.finished_at_loop());
        assert_eq!(finite.plays, u32::MAX);
    }
}
