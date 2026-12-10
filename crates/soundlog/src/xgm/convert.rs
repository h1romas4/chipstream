//! Lazy XGM v1 playback as VGM chip writes.

use super::command::XgmCommand;
use super::document::XgmDocument;
use crate::ParseError;
use crate::chip::{PsgSpec, Ym2612Spec};
use crate::vgm::command::{EndOfData, Instance, VgmCommand, WaitSamples};
use crate::vgm::{VgmCommandGenerator, VgmStream};
use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

const PCM_RATE: u64 = 14_000;
const VGM_RATE: u64 = 44_100;

/// Playback options for a single XGM track.
#[derive(Debug, Clone, Copy)]
pub struct XgmPlaybackOptions {
    /// Zero-based track index.
    pub track: usize,
    /// Number of plays, including the first; `None` repeats without counting loops.
    /// Zero is treated as one play. The frame and command limits still apply.
    /// A finite-playback loop count cannot exceed `u32::MAX`.
    pub loop_count: Option<u32>,
    /// Maximum source time per traversal; resets on a loop.
    /// Default: 20 minutes for both NTSC and PAL.
    /// `None` disables the limit, including for infinite playback.
    pub max_duration: Option<Duration>,
    /// Maximum XGM commands between frame waits. Default: 100,000.
    /// `None` disables the limit; zero rejects every command. Disabling it can
    /// make `next_command` run indefinitely on a loop without output or waits.
    pub max_commands_per_frame: Option<u32>,
}

impl Default for XgmPlaybackOptions {
    fn default() -> Self {
        Self {
            track: 0,
            loop_count: Some(1),
            max_duration: Some(Duration::from_secs(20 * 60)),
            max_commands_per_frame: Some(100_000),
        }
    }
}

/// An XGM playback resource limit or counter was exceeded.
///
/// Additional error variants may be added; external matches must include a
/// fallback arm.
///
/// ```compile_fail
/// use soundlog::xgm::XgmPlaybackError;
///
/// fn describe(error: XgmPlaybackError) {
///     match error {
///         XgmPlaybackError::DurationLimitExceeded { .. } => {}
///         XgmPlaybackError::CommandLimitExceeded { .. } => {}
///         XgmPlaybackError::LoopCountOverflow => {}
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum XgmPlaybackError {
    /// Playback would advance beyond the configured source-time limit.
    DurationLimitExceeded {
        /// Configured source-time limit.
        max_duration: Duration,
    },
    /// Too many commands were executed without a frame wait.
    CommandLimitExceeded {
        /// Configured command limit.
        max_commands_per_frame: u32,
    },
    /// The number of completed loop traversals cannot be represented.
    LoopCountOverflow,
}

impl fmt::Display for XgmPlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DurationLimitExceeded { max_duration } => {
                write!(f, "XGM playback duration limit exceeded ({max_duration:?})")
            }
            Self::CommandLimitExceeded {
                max_commands_per_frame,
            } => write!(
                f,
                "XGM playback command limit exceeded (maximum {max_commands_per_frame} commands without a frame wait)"
            ),
            Self::LoopCountOverflow => write!(f, "XGM playback loop count overflow"),
        }
    }
}

impl std::error::Error for XgmPlaybackError {}

impl From<XgmPlaybackError> for ParseError {
    fn from(error: XgmPlaybackError) -> Self {
        Self::GeneratorError(Box::new(error))
    }
}

/// Notification that the selected finite loop boundary has been reached.
#[derive(Debug, Clone, Default)]
pub struct XgmLoopMarker(Rc<Cell<bool>>);

impl XgmLoopMarker {
    /// Return whether the configured loop boundary has been reached.
    pub fn reached(&self) -> bool {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct PcmChannel {
    /// One-based XGM sample identifier, or `None` when the channel is idle.
    sample: Option<u8>,
    /// Current offset within the active sample.
    position: usize,
    /// Priority of the active sample for XGM channel replacement rules.
    priority: u8,
}

/// A bounded, lazy XGM-to-VGM command generator.
///
/// PCM samples are mixed as signed 8-bit values at the nominal 14 kHz XGM
/// rate and emitted as YM2612 DAC writes on the 44.1 kHz VGM timeline.
/// Looping is handled by the generator, not by [`VgmStream`].
/// The generated sample position accumulates across loops; exceeding
/// `u32::MAX` samples returns [`ParseError::DataInconsistency`] (about 27 hours).
#[derive(Debug)]
pub struct XgmVgmGenerator {
    /// Parsed source data and sample payloads.
    document: XgmDocument,
    /// Track selection, loop behavior, and generation limits.
    options: XgmPlaybackOptions,
    /// Index of the next command in the selected XGM track.
    command_index: usize,
    /// Number of loop traversals started.
    loops: u32,
    /// Number of XGM frames processed.
    frames: u32,
    /// Commands executed since the most recent frame boundary.
    commands_since_frame: u32,
    /// Active sample playback state for the four XGM PCM channels.
    channels: [PcmChannel; 4],
    /// Generated VGM commands waiting to be returned.
    pending: VecDeque<VgmCommand>,
    /// Current position on the 44.1 kHz VGM sample timeline.
    time: u32,
    /// Index of the next PCM sample event on the nominal XGM PCM timeline.
    next_pcm_index: u32,
    /// VGM samples remaining in the current XGM wait.
    wait: u16,
    /// Whether the YM2612 DAC is currently enabled for generated PCM.
    dac_enabled: bool,
    /// Most recently requested value for the YM2612 DAC-enable register.
    dac_requested: u8,
    /// Whether mixed PCM output requires DAC restoration after playback.
    dac_dirty: bool,
    /// Whether the selected track has ended.
    finished: bool,
    /// Whether playback ended at the configured loop boundary.
    finished_at_loop: bool,
    /// Optional notification for continuing past a finite loop boundary.
    loop_marker: Option<XgmLoopMarker>,
}

impl XgmVgmGenerator {
    /// Validate a document and create a generator for the selected track.
    ///
    /// During playback, exceeding a limit or the loop counter's range returns
    /// [`ParseError::GeneratorError`] containing an [`XgmPlaybackError`].
    pub fn new(document: XgmDocument, mut options: XgmPlaybackOptions) -> Result<Self, ParseError> {
        document.validate()?;
        if options.track >= document.tracks.len() {
            return Err(ParseError::DataInconsistency(
                "XGM track index is out of range".into(),
            ));
        }
        if options.loop_count == Some(0) {
            options.loop_count = Some(1);
        }
        Ok(Self {
            document,
            options,
            command_index: 0,
            loops: 0,
            frames: 0,
            commands_since_frame: 0,
            channels: [PcmChannel::default(); 4],
            pending: VecDeque::new(),
            time: 0,
            next_pcm_index: 0,
            wait: 0,
            dac_enabled: false,
            dac_requested: 0,
            dac_dirty: false,
            finished: false,
            finished_at_loop: false,
            loop_marker: None,
        })
    }

    /// Create a generator that continues looping after notifying the selected
    /// finite loop boundary. An `End` command may still end playback first.
    pub fn new_with_loop_marker(
        document: XgmDocument,
        options: XgmPlaybackOptions,
    ) -> Result<(Self, XgmLoopMarker), ParseError> {
        if options.loop_count.is_none() {
            return Err(ParseError::DataInconsistency(
                "XGM loop marker requires a finite loop count".into(),
            ));
        }
        let marker = XgmLoopMarker::default();
        let mut generator = Self::new(document, options)?;
        generator.loop_marker = Some(marker.clone());
        Ok((generator, marker))
    }

    /// Whether playback has ended at the configured loop limit.
    ///
    /// This is false before playback ends and when an `End` command ends it.
    pub fn finished_at_loop(&self) -> bool {
        self.finished_at_loop
    }

    fn ym(register: u8, value: u8, port: u8) -> VgmCommand {
        VgmCommand::Ym2612Write(
            Instance::Primary,
            Ym2612Spec {
                port,
                register,
                value,
            },
        )
    }

    /// Mixes one PCM sample from active channels and queues its DAC write.
    fn pcm_tick(&mut self) {
        let mut mixed = 0i32;
        let mut active = false;
        for channel in &mut self.channels {
            let Some(id) = channel.sample else { continue };
            let sample =
                self.document.header.samples[usize::from(id - 1)].expect("validated sample");
            let index = sample.offset as usize + channel.position;
            mixed = (mixed + i32::from(self.document.sample_data[index] as i8)).clamp(-128, 127);
            active = true;
            channel.position += 1;
            if channel.position == sample.length as usize {
                channel.sample = None;
            }
        }
        if active {
            if !self.dac_enabled {
                self.pending.push_back(Self::ym(0x2b, 0x80, 0));
                self.dac_enabled = true;
            }
            self.pending
                .push_back(Self::ym(0x2a, (mixed.clamp(-128, 127) + 128) as u8, 0));
            self.dac_dirty = true;
        } else if self.dac_dirty {
            self.pending.push_back(Self::ym(0x2a, 0x80, 0));
            let requested_enabled = self.dac_requested & 0x80 != 0;
            if self.dac_enabled != requested_enabled {
                self.pending
                    .push_back(Self::ym(0x2b, self.dac_requested, 0));
                self.dac_enabled = requested_enabled;
            }
            self.dac_dirty = false;
        }
    }

    /// Converts an XGM PCM sample index to the 44.1 kHz VGM timeline.
    fn tick_time(index: u32) -> u64 {
        u64::from(index) * VGM_RATE / PCM_RATE
    }

    /// Advances to the next wait or PCM event without changing event order.
    fn wait_command(&mut self) -> Result<Option<VgmCommand>, ParseError> {
        if !self.channels.iter().any(|channel| channel.sample.is_some()) && !self.dac_dirty {
            let wait = self.wait;
            let time = self.time.checked_add(u32::from(wait)).ok_or_else(|| {
                ParseError::DataInconsistency("XGM playback time overflow".into())
            })?;
            self.wait = 0;
            self.time = time;
            return Ok(Some(VgmCommand::WaitSamples(WaitSamples(wait))));
        }
        let earliest = (u64::from(self.time) * PCM_RATE).div_ceil(VGM_RATE);
        self.next_pcm_index = self.next_pcm_index.max(
            u32::try_from(earliest)
                .map_err(|_| ParseError::DataInconsistency("XGM PCM time overflow".into()))?,
        );
        let tick = Self::tick_time(self.next_pcm_index);
        let distance = tick - u64::from(self.time);
        if distance >= u64::from(self.wait) {
            let wait = self.wait;
            let time = self.time.checked_add(u32::from(wait)).ok_or_else(|| {
                ParseError::DataInconsistency("XGM playback time overflow".into())
            })?;
            self.wait = 0;
            self.time = time;
            return Ok(Some(VgmCommand::WaitSamples(WaitSamples(wait))));
        }
        if distance > 0 {
            let wait = distance as u16;
            let time = self.time.checked_add(u32::from(wait)).ok_or_else(|| {
                ParseError::DataInconsistency("XGM playback time overflow".into())
            })?;
            self.wait -= wait;
            self.time = time;
            return Ok(Some(VgmCommand::WaitSamples(WaitSamples(wait))));
        }
        self.next_pcm_index = self
            .next_pcm_index
            .checked_add(1)
            .ok_or_else(|| ParseError::DataInconsistency("XGM PCM time overflow".into()))?;
        self.pcm_tick();
        Ok(self.pending.pop_front())
    }
}

impl VgmCommandGenerator for XgmVgmGenerator {
    fn next_command(&mut self) -> Result<Option<VgmCommand>, ParseError> {
        loop {
            if let Some(command) = self.pending.pop_front() {
                return Ok(Some(command));
            }
            if self.finished {
                return Ok(None);
            }
            if self.wait != 0 {
                if let Some(command) = self.wait_command()? {
                    return Ok(Some(command));
                }
                continue;
            }
            let track = &self.document.tracks[self.options.track];
            let Some(command) = track.commands.get(self.command_index) else {
                return Err(ParseError::DataInconsistency(
                    "XGM track ended without an end or loop command".into(),
                ));
            };
            if let Some(limit) = self.options.max_commands_per_frame
                && self.commands_since_frame >= limit
            {
                return Err(XgmPlaybackError::CommandLimitExceeded {
                    max_commands_per_frame: limit,
                }
                .into());
            }
            if matches!(command, XgmCommand::Frame) {
                let next_frame = self.frames.checked_add(1).ok_or_else(|| {
                    ParseError::DataInconsistency("XGM frame count overflow".into())
                })?;
                let fps = 44_100 / u32::from(self.document.header.timing.frame_samples());
                if let Some(max_duration) = self.options.max_duration
                    && max_duration
                        .checked_mul(fps)
                        .is_some_and(|limit| Duration::from_secs(u64::from(next_frame)) > limit)
                {
                    return Err(XgmPlaybackError::DurationLimitExceeded { max_duration }.into());
                }
            }
            if self.options.loop_count.is_some() && matches!(command, XgmCommand::Loop(_)) {
                self.loops = self
                    .loops
                    .checked_add(1)
                    .ok_or(XgmPlaybackError::LoopCountOverflow)?;
            }
            self.commands_since_frame = self.commands_since_frame.saturating_add(1);
            self.command_index += 1;
            match command {
                XgmCommand::Frame => {
                    self.frames += 1;
                    self.commands_since_frame = 0;
                    self.wait = self.document.header.timing.frame_samples();
                }
                XgmCommand::Psg(bytes) => {
                    self.pending.extend(bytes.iter().map(|&value| {
                        VgmCommand::Sn76489Write(Instance::Primary, PsgSpec { value })
                    }));
                }
                XgmCommand::Ym2612Port0(writes) | XgmCommand::Ym2612Port1(writes) => {
                    let port = u8::from(matches!(command, XgmCommand::Ym2612Port1(_)));
                    for write in writes {
                        if port == 0 && write.register == 0x2b {
                            self.dac_enabled = write.value & 0x80 != 0;
                            self.dac_requested = write.value;
                        }
                        self.pending
                            .push_back(Self::ym(write.register, write.value, port));
                    }
                }
                XgmCommand::Ym2612Key(values) => {
                    self.pending
                        .extend(values.iter().map(|&value| Self::ym(0x28, value, 0)));
                }
                XgmCommand::Pcm {
                    channel,
                    priority,
                    sample_id,
                } => {
                    let channel = &mut self.channels[usize::from(*channel)];
                    if channel.sample.is_none() || channel.priority <= *priority {
                        channel.sample = (*sample_id != 0).then_some(*sample_id);
                        channel.position = 0;
                        channel.priority = *priority;
                    }
                }
                XgmCommand::Loop(target) => {
                    if self
                        .options
                        .loop_count
                        .is_some_and(|count| self.loops >= count)
                    {
                        if let Some(marker) = &self.loop_marker {
                            marker.0.set(true);
                        } else {
                            self.finished = true;
                            self.finished_at_loop = true;
                            return Ok(Some(VgmCommand::EndOfData(EndOfData)));
                        }
                    }
                    self.command_index = *target;
                    self.frames = 0;
                }
                XgmCommand::End => {
                    self.finished = true;
                    return Ok(Some(VgmCommand::EndOfData(EndOfData)));
                }
            }
        }
    }
}

impl TryFrom<(XgmDocument, XgmPlaybackOptions)> for VgmStream {
    type Error = ParseError;

    fn try_from(
        (document, options): (XgmDocument, XgmPlaybackOptions),
    ) -> Result<Self, Self::Error> {
        Ok(Self::from_generator(Box::new(XgmVgmGenerator::new(
            document, options,
        )?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xgm::{XgmBuilder, XgmTiming, XgmTrack};

    #[test]
    fn sample_position_overflow_preserves_pending_wait_across_loops() {
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.add_track(XgmTrack {
            commands: vec![XgmCommand::Frame, XgmCommand::Loop(0)],
            gd3: None,
        });
        let mut generator = XgmVgmGenerator::new(
            builder.finalize().unwrap(),
            XgmPlaybackOptions {
                loop_count: None,
                max_duration: Some(Duration::from_nanos(16_666_667)),
                ..Default::default()
            },
        )
        .unwrap();
        generator.time = u32::MAX - 735;
        assert!(matches!(
            generator.next_command().unwrap(),
            Some(VgmCommand::WaitSamples(WaitSamples(735)))
        ));
        assert_eq!(generator.time, u32::MAX);
        for _ in 0..2 {
            assert!(matches!(
                generator.next_command(),
                Err(ParseError::DataInconsistency(message))
                    if message == "XGM playback time overflow"
            ));
            assert_eq!(generator.time, u32::MAX);
            assert_eq!(generator.wait, 735);
        }
        let mut stream = VgmStream::from_generator(Box::new(generator));
        assert!(matches!(
            stream.next().unwrap(),
            Err(ParseError::DataInconsistency(message))
                if message == "XGM playback time overflow"
        ));
    }

    #[test]
    fn pcm_timing_preserves_boundary_and_reports_time_overflow() {
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.set_sample(1, &[0x20; 256]).unwrap();
        builder.add_track(XgmTrack {
            commands: vec![XgmCommand::Frame, XgmCommand::End],
            gd3: None,
        });
        let document = builder.finalize().unwrap();
        let mut after_ten_seconds =
            XgmVgmGenerator::new(document.clone(), Default::default()).unwrap();
        after_ten_seconds.channels[0].sample = Some(1);
        after_ten_seconds.time = 10 * 44_100;
        after_ten_seconds.wait = 1;
        assert!(matches!(
            after_ten_seconds.wait_command().unwrap(),
            Some(VgmCommand::Ym2612Write(_, _))
        ));
        assert_eq!(after_ten_seconds.next_pcm_index, 10 * 14_000 + 1);

        let mut generator = XgmVgmGenerator::new(document, Default::default()).unwrap();
        generator.channels[0].sample = Some(1);
        generator.time = u32::MAX - 2;
        generator.wait = 2;
        assert!(matches!(
            generator.wait_command().unwrap(),
            Some(VgmCommand::WaitSamples(WaitSamples(2)))
        ));
        assert_eq!(generator.time, u32::MAX);
        generator.wait = 1;
        assert!(matches!(
            generator.wait_command().unwrap(),
            Some(VgmCommand::Ym2612Write(_, _))
        ));
        assert_eq!(generator.channels[0].position, 1);
        assert!(matches!(
            generator.wait_command(),
            Err(ParseError::DataInconsistency(message))
                if message == "XGM playback time overflow"
        ));
        assert_eq!(generator.time, u32::MAX);
        assert_eq!(generator.wait, 1);
    }

    #[test]
    fn loop_count_overflow_is_reported_for_finite_playback_and_fade() {
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.add_track(XgmTrack {
            commands: vec![XgmCommand::Frame, XgmCommand::Loop(0)],
            gd3: None,
        });
        let document = builder.finalize().unwrap();

        let options = XgmPlaybackOptions {
            loop_count: Some(u32::MAX),
            ..Default::default()
        };
        let (mut generator, marker) =
            XgmVgmGenerator::new_with_loop_marker(document.clone(), options).unwrap();
        generator.loops = u32::MAX - 1;
        assert!(matches!(
            generator.next_command().unwrap(),
            Some(VgmCommand::WaitSamples(_))
        ));
        assert!(matches!(
            generator.next_command().unwrap(),
            Some(VgmCommand::WaitSamples(_))
        ));
        assert_eq!(generator.loops, u32::MAX);
        assert!(marker.reached());

        for _ in 0..2 {
            let ParseError::GeneratorError(error) = generator.next_command().unwrap_err() else {
                panic!("expected an XGM playback error");
            };
            assert_eq!(
                error.downcast_ref::<XgmPlaybackError>(),
                Some(&XgmPlaybackError::LoopCountOverflow)
            );
            assert_eq!(generator.loops, u32::MAX);
        }

        let mut stream = VgmStream::from_generator(Box::new(generator));
        let ParseError::GeneratorError(error) = stream.next().unwrap().unwrap_err() else {
            panic!("expected an XGM playback error from the stream");
        };
        assert_eq!(
            error.downcast_ref::<XgmPlaybackError>(),
            Some(&XgmPlaybackError::LoopCountOverflow)
        );

        let mut finite = XgmVgmGenerator::new(
            document,
            XgmPlaybackOptions {
                loop_count: Some(u32::MAX),
                ..Default::default()
            },
        )
        .unwrap();
        finite.loops = u32::MAX - 1;
        assert!(matches!(
            finite.next_command().unwrap(),
            Some(VgmCommand::WaitSamples(_))
        ));
        assert!(matches!(
            finite.next_command().unwrap(),
            Some(VgmCommand::EndOfData(_))
        ));
        assert!(finite.finished_at_loop());
        assert_eq!(finite.loops, u32::MAX);
    }

    #[test]
    fn unlimited_playback_does_not_count_loop_traversals() {
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.add_track(XgmTrack {
            commands: vec![XgmCommand::Frame, XgmCommand::Loop(0)],
            gd3: None,
        });
        let document = builder.finalize().unwrap();
        for initial in [0, u32::MAX] {
            let mut generator = XgmVgmGenerator::new(
                document.clone(),
                XgmPlaybackOptions {
                    loop_count: None,
                    max_duration: Some(Duration::from_nanos(16_666_667)),
                    ..Default::default()
                },
            )
            .unwrap();
            generator.loops = initial;
            for _ in 0..4 {
                assert!(matches!(
                    generator.next_command().unwrap(),
                    Some(VgmCommand::WaitSamples(WaitSamples(735)))
                ));
            }
            assert_eq!(generator.loops, initial);
            assert_eq!(generator.time, 4 * 735);
        }
    }
}
