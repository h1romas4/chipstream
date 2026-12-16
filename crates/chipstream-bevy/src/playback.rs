use bevy::prelude::{Message, Resource};
use chipstream::audio::{MixerChannelId, StereoBlock, TimelineMixer};
use chipstream::chip::{ChipRegisterWrite, SampleRate};
#[cfg(feature = "s98")]
use chipstream::sequencer::S98Sequencer;
#[cfg(feature = "xgm")]
use chipstream::sequencer::XgmSequencer;
use chipstream::sequencer::{
    ChipFactoryRegistry, MdxSequencer, VgmSequencer, VgmSequencerCheckpoint,
};
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError};
use soundlog::chip::Chip;
use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::fmt;
use std::sync::Arc;
#[cfg(any(test, target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::mpsc;

use crate::effect::{EffectVoice, MAX_PENDING_EFFECT_WRITES};
use crate::output::StreamMetrics;
use crate::sequencer::{SequencerAccess, SequencerOperationResult};
use crate::song::{ChipSong, SongData};
use crate::{CHUNK, RATE};

const MAX_COMMANDS_PER_BLOCK: usize = 32;

/// Identifies a song instance for the lifetime of a [`Chipstream`] resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SongChannel(u32);

/// A song's state on the render worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SongPlaybackState {
    /// The song is prepared but its scheduled start has not been rendered.
    Scheduled,
    /// The song is rendering or ready to render.
    Playing,
    /// Rendering is paused.
    Paused,
}

/// Identifies an independent effect chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct EffectChannel(u32);

/// Identifies a queued sequencer operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SequencerOperationId(u32);

/// A song command that can fail asynchronously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SongOperation {
    /// Start a song, including any initial configuration.
    Play,
    /// Prepare a song for a scheduled start.
    Schedule,
    /// Change a song's gain.
    SetGain,
    /// Pause a song.
    Pause,
    /// Resume a song.
    Resume,
    /// Request a position snapshot.
    RequestPosition,
    /// Stop a song.
    Stop,
    /// Crossfade from the event's song channel to another song.
    Crossfade {
        /// Channel fading in.
        incoming: SongChannel,
        /// Whether the outgoing song should stop after the fade.
        stop_outgoing: bool,
    },
}

/// An independent effect command that can fail asynchronously.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectOperation {
    /// Create an effect chip.
    Create,
    /// Append effect writes.
    Write,
    /// Replace pending effect writes.
    ReplaceWrites,
    /// Change an effect's gain.
    SetGain,
    /// Stop an effect.
    Stop,
}

/// An immediate control error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlError {
    /// Gain must be finite and nonnegative.
    InvalidGain,
    /// A crossfade requires two different channels.
    SameChannel,
    /// The bounded command queue is full; retry later.
    QueueFull,
    /// An effect write batch exceeds [`MAX_PENDING_EFFECT_WRITES`].
    TooManyEffectWrites,
    /// The render worker has stopped.
    WorkerDisconnected,
    /// All channel identifiers have been used.
    ChannelIdsExhausted,
    /// All sequencer operation identifiers have been used.
    OperationIdsExhausted,
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl Error for ControlError {}

/// An asynchronous result from the render worker.
///
/// Events describe rendering, not the time at which audio reaches a device.
/// Error operation kinds distinguish commands, not individual invocations;
/// repeated commands of the same kind do not have unique identifiers.
#[derive(Debug, Message)]
pub enum PlaybackEvent {
    /// An immediate song was initialized, or a scheduled song began rendering.
    Started {
        /// Affected song.
        channel: SongChannel,
        /// First frame on the wrapping mixer output timeline, not device time.
        frame: u32,
    },
    /// A repeating song began another iteration.
    Repeated {
        /// Repeating song instance.
        channel: SongChannel,
        /// First frame of the new iteration on the mixer output timeline.
        frame: u32,
        /// Total song frames rendered before this iteration, excluding gaps.
        position: u64,
    },
    /// A song was initialized and is waiting for its scheduled output frame.
    Scheduled(SongChannel),
    /// A song reached its end.
    Finished(SongChannel),
    /// A requested stop was applied.
    Stopped(SongChannel),
    /// A song was paused at a mixer frame and song-relative position.
    Paused {
        /// Affected song.
        channel: SongChannel,
        /// Mixer output frame at which the pause takes effect.
        frame: u32,
        /// Song frames rendered before the pause.
        position: u64,
    },
    /// A song was resumed at a mixer frame and song-relative position.
    Resumed {
        /// Affected song.
        channel: SongChannel,
        /// Mixer output frame at which playback resumes.
        frame: u32,
        /// Song frames rendered before resuming.
        position: u64,
    },
    /// A snapshot requested with [`Chipstream::request_position`].
    Position {
        /// Affected song.
        channel: SongChannel,
        /// Mixer output frame at which the snapshot was taken.
        frame: u32,
        /// Song frames rendered into the mixer, including loop repetitions.
        position: u64,
        /// Song state at the snapshot frame.
        state: SongPlaybackState,
    },
    /// A gain transition was accepted.
    GainChanged(SongChannel),
    /// A worker-side sequencer operation finished or failed.
    SequencerOperationFinished {
        /// Affected song.
        channel: SongChannel,
        /// Identifier returned when the operation was queued.
        operation: SequencerOperationId,
        /// An error does not roll back earlier changes made by the operation.
        result: Result<(), String>,
    },
    /// A crossfade was accepted at one shared render position.
    CrossfadeStarted {
        /// Channel fading out.
        outgoing: SongChannel,
        /// Channel fading in.
        incoming: SongChannel,
    },
    /// An independent effect chip was initialized.
    EffectStarted(EffectChannel),
    /// Timed writes were accepted for an effect chip.
    EffectWritesScheduled(EffectChannel),
    /// An effect chip's gain transition was accepted.
    EffectGainChanged(EffectChannel),
    /// An effect chip was stopped and removed.
    EffectStopped(EffectChannel),
    /// An effect command or chip render failed.
    EffectError {
        /// Affected effect chip.
        channel: EffectChannel,
        /// Failed command, or `None` for a chip render failure.
        operation: Option<EffectOperation>,
        /// Description of the underlying error.
        message: String,
    },
    /// A command or render failed; `None` denotes a worker-wide failure.
    Error {
        /// Affected song, when known.
        channel: Option<SongChannel>,
        /// Failed command, or `None` for a render or worker-wide failure.
        operation: Option<SongOperation>,
        /// Description of the underlying error.
        message: String,
    },
}

enum Command {
    Start(SongChannel, SongData, f32),
    StartRepeated(SongChannel, SongData, f32, u32),
    StartConfigured(SongChannel, SongData, f32, SequencerOperation),
    StartWithFactories(SongChannel, SongData, f32, FactorySetup, SequencerOperation),
    ScheduleWithFactories(
        SongChannel,
        SongData,
        f32,
        u32,
        FactorySetup,
        SequencerOperation,
    ),
    SequencerOperation(SongChannel, SequencerOperationId, SequencerOperation),
    Gain(SongChannel, f32, u32),
    Pause(SongChannel),
    Resume(SongChannel),
    Position(SongChannel),
    Stop(SongChannel),
    Crossfade(SongChannel, SongChannel, f32, u32, bool),
    StartEffect(EffectChannel, Chip, u32, f32),
    EffectWrites(EffectChannel, Vec<(u32, ChipRegisterWrite)>),
    ReplaceEffectWrites(EffectChannel, Vec<(u32, ChipRegisterWrite)>),
    EffectGain(EffectChannel, f32, u32),
    StopEffect(EffectChannel),
}

type SequencerOperation =
    Box<dyn FnOnce(&mut SequencerAccess<'_>) -> SequencerOperationResult + Send + 'static>;
type FactorySetup = Box<dyn FnOnce(&mut ChipFactoryRegistry) + Send + 'static>;

#[derive(Debug, Clone, Copy)]
enum CommandChannel {
    Song(SongChannel, Option<SongOperation>),
    Effect(EffectChannel, EffectOperation),
}

/// Sends non-blocking controls to the audio worker.
///
/// Commands affect the next unrendered block, not PCM already queued for
/// output. The plugin dispatches asynchronous results as [`PlaybackEvent`]
/// messages in `PreUpdate`. Commands can be processed while output is paused
/// or its queue is full, without advancing the mixer timeline. This resource
/// does not measure device time.
#[derive(Resource)]
pub struct Chipstream {
    commands: Sender<Command>,
    events: Receiver<PlaybackEvent>,
    next_id: u32,
    next_effect_id: u32,
    next_operation_id: u32,
    #[cfg(any(test, target_arch = "wasm32"))]
    shutdown: Arc<AtomicBool>,
}

impl Chipstream {
    pub(crate) fn new() -> (Self, Worker) {
        let (commands, command_rx) = crossbeam_channel::bounded(32);
        let (events, event_rx) = crossbeam_channel::unbounded();
        #[cfg(any(test, target_arch = "wasm32"))]
        let shutdown = Arc::new(AtomicBool::new(false));
        (
            Self {
                commands,
                events: event_rx,
                next_id: 0,
                next_effect_id: 0,
                next_operation_id: 0,
                #[cfg(any(test, target_arch = "wasm32"))]
                shutdown: shutdown.clone(),
            },
            Worker {
                commands: command_rx,
                events,
                metrics: Arc::new(StreamMetrics::default()),
                #[cfg(any(test, target_arch = "wasm32"))]
                shutdown,
            },
        )
    }

    fn send(&self, command: Command) -> Result<(), ControlError> {
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => ControlError::QueueFull,
                TrySendError::Disconnected(_) => ControlError::WorkerDisconnected,
            })
    }

    /// Start another instance of a loaded song at the given gain.
    ///
    /// Initialization failures arrive as [`PlaybackEvent::Error`].
    pub fn play(&mut self, song: &ChipSong, gain: f32) -> Result<SongChannel, ControlError> {
        self.start(song, gain, None)
    }

    /// Play a song repeatedly on one channel, with a gap in output frames.
    ///
    /// Pause and resume preserve both the current iteration and the gap.
    /// When supported, restarts restore the initial sequencer checkpoint.
    /// Otherwise, or after a mutating [`Self::with_sequencer`] operation, the
    /// sequencer is recreated. Both paths run on the shared render worker, may allocate
    /// and can delay other songs or cause an output underrun. Sequencer changes
    /// apply only to the current iteration. Songs that do not end cannot repeat.
    /// A song with no audio frames produces a render error. Restarts emit
    /// [`PlaybackEvent::Repeated`] on the mixer timeline.
    pub fn play_repeating(
        &mut self,
        song: &ChipSong,
        gain: f32,
        gap_frames: u32,
    ) -> Result<SongChannel, ControlError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        let next = self
            .next_id
            .checked_add(1)
            .ok_or(ControlError::ChannelIdsExhausted)?;
        let id = SongChannel(self.next_id);
        self.send(Command::StartRepeated(id, song.0.clone(), gain, gap_frames))?;
        self.next_id = next;
        Ok(id)
    }

    /// Start a song after configuring its sequencer on the render worker.
    ///
    /// Configuration runs before the first render, so it can register state
    /// trackers and callbacks. An error prevents the song from starting and is
    /// reported by [`PlaybackEvent::Error`]. The closure must not block or
    /// panic: it runs on the shared render worker and delays all songs.
    pub fn play_configured<F>(
        &mut self,
        song: &ChipSong,
        gain: f32,
        configure: F,
    ) -> Result<SongChannel, ControlError>
    where
        F: FnOnce(&mut SequencerAccess<'_>) -> SequencerOperationResult + Send + 'static,
    {
        self.start(song, gain, Some(Box::new(configure)))
    }

    /// Start a song with chip factories and sequencer configuration on the worker.
    ///
    /// Factory setup runs before chip construction; configuration runs before
    /// the first render. Neither closure may block or panic. Initialization
    /// errors are reported through [`PlaybackEvent::Error`].
    pub fn play_configured_with_factories<F, G>(
        &mut self,
        song: &ChipSong,
        gain: f32,
        factories: F,
        configure: G,
    ) -> Result<SongChannel, ControlError>
    where
        F: FnOnce(&mut ChipFactoryRegistry) + Send + 'static,
        G: FnOnce(&mut SequencerAccess<'_>) -> SequencerOperationResult + Send + 'static,
    {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        let next = self
            .next_id
            .checked_add(1)
            .ok_or(ControlError::ChannelIdsExhausted)?;
        let id = SongChannel(self.next_id);
        self.send(Command::StartWithFactories(
            id,
            song.0.clone(),
            gain,
            Box::new(factories),
            Box::new(configure),
        ))?;
        self.next_id = next;
        Ok(id)
    }

    /// Prepare a song and start rendering it at an absolute mixer output frame.
    ///
    /// The frame must be in the future when the worker processes the command
    /// and no more than `i32::MAX` frames ahead. Preparation and missed-deadline
    /// errors are reported through [`PlaybackEvent::Error`].
    pub fn schedule(
        &mut self,
        song: &ChipSong,
        gain: f32,
        frame: u32,
    ) -> Result<SongChannel, ControlError> {
        self.schedule_configured_with_factories(song, gain, frame, |_| {}, |_| Ok(()))
    }

    /// Prepare a song and start rendering it at an absolute mixer output frame.
    ///
    /// The frame uses the wrapping timeline returned by
    /// [`SequencerAccess::output_frame`]. It must still be in the future when
    /// the worker processes this command and at most `i32::MAX` frames ahead.
    /// Factory setup and configuration run when the command is processed;
    /// configuration receives the scheduled first frame as its output frame.
    /// A successful preparation emits [`PlaybackEvent::Scheduled`], followed
    /// by [`PlaybackEvent::Started`] when rendering begins. Initialization and
    /// missed-deadline errors arrive as [`PlaybackEvent::Error`].
    pub fn schedule_configured_with_factories<F, G>(
        &mut self,
        song: &ChipSong,
        gain: f32,
        frame: u32,
        factories: F,
        configure: G,
    ) -> Result<SongChannel, ControlError>
    where
        F: FnOnce(&mut ChipFactoryRegistry) + Send + 'static,
        G: FnOnce(&mut SequencerAccess<'_>) -> SequencerOperationResult + Send + 'static,
    {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        let next = self
            .next_id
            .checked_add(1)
            .ok_or(ControlError::ChannelIdsExhausted)?;
        let id = SongChannel(self.next_id);
        self.send(Command::ScheduleWithFactories(
            id,
            song.0.clone(),
            gain,
            frame,
            Box::new(factories),
            Box::new(configure),
        ))?;
        self.next_id = next;
        Ok(id)
    }

    fn start(
        &mut self,
        song: &ChipSong,
        gain: f32,
        configure: Option<SequencerOperation>,
    ) -> Result<SongChannel, ControlError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        let next = self
            .next_id
            .checked_add(1)
            .ok_or(ControlError::ChannelIdsExhausted)?;
        let id = SongChannel(self.next_id);
        let command = match configure {
            Some(configure) => Command::StartConfigured(id, song.0.clone(), gain, configure),
            None => Command::Start(id, song.0.clone(), gain),
        };
        self.send(command)?;
        self.next_id = next;
        Ok(id)
    }

    /// Queue a sequencer operation for the next unrendered block.
    ///
    /// Completion, including a missing song or operation error, arrives as
    /// [`PlaybackEvent::SequencerOperationFinished`]. Operations execute in
    /// queue order and cannot change queued PCM. Changes made before an error
    /// are not rolled back. The closure must not block or panic; it runs on
    /// the shared render worker. State callbacks must be configured using
    /// [`Self::play_configured`] before rendering starts.
    pub fn with_sequencer<F>(
        &mut self,
        channel: SongChannel,
        operation: F,
    ) -> Result<SequencerOperationId, ControlError>
    where
        F: FnOnce(&mut SequencerAccess<'_>) -> SequencerOperationResult + Send + 'static,
    {
        let next = self
            .next_operation_id
            .checked_add(1)
            .ok_or(ControlError::OperationIdsExhausted)?;
        let id = SequencerOperationId(self.next_operation_id);
        self.send(Command::SequencerOperation(
            channel,
            id,
            Box::new(operation),
        ))?;
        self.next_operation_id = next;
        Ok(id)
    }

    /// Fade to `gain` over `duration_frames` on the output timeline.
    pub fn set_gain(
        &self,
        channel: SongChannel,
        gain: f32,
        duration_frames: u32,
    ) -> Result<(), ControlError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        self.send(Command::Gain(channel, gain, duration_frames))
    }

    /// Pause a song at the next unrendered block.
    ///
    /// Previously rendered PCM remains queued. Scheduled songs cannot be
    /// paused until they start; failures are reported through playback events.
    pub fn pause(&self, channel: SongChannel) -> Result<(), ControlError> {
        self.send(Command::Pause(channel))
    }

    /// Resume a paused song at the next unrendered block.
    pub fn resume(&self, channel: SongChannel) -> Result<(), ControlError> {
        self.send(Command::Resume(channel))
    }

    /// Request a song's rendered position and state from the worker.
    ///
    /// The result arrives as [`PlaybackEvent::Position`], or as an error if
    /// the song is no longer active. The position is measured at the mixer,
    /// not the decoder or audio device; queued audio can still be playing.
    pub fn request_position(&self, channel: SongChannel) -> Result<(), ControlError> {
        self.send(Command::Position(channel))
    }

    /// Stop rendering a song; previously rendered PCM remains queued.
    pub fn stop(&self, channel: SongChannel) -> Result<(), ControlError> {
        self.send(Command::Stop(channel))
    }

    /// Fade one channel out and another in at the same render position.
    ///
    /// The caller can start the incoming channel at gain zero before this
    /// command. The outgoing channel is not automatically stopped.
    pub fn crossfade(
        &self,
        outgoing: SongChannel,
        incoming: SongChannel,
        incoming_gain: f32,
        duration_frames: u32,
    ) -> Result<(), ControlError> {
        self.crossfade_command(outgoing, incoming, incoming_gain, duration_frames, false)
    }

    /// Crossfade and stop the outgoing song after the fade's render block.
    ///
    /// The stop is rounded up to the end of a render block and remains
    /// scheduled even if a later gain command changes the fade.
    pub fn crossfade_and_stop(
        &self,
        outgoing: SongChannel,
        incoming: SongChannel,
        incoming_gain: f32,
        duration_frames: u32,
    ) -> Result<(), ControlError> {
        self.crossfade_command(outgoing, incoming, incoming_gain, duration_frames, true)
    }

    fn crossfade_command(
        &self,
        outgoing: SongChannel,
        incoming: SongChannel,
        incoming_gain: f32,
        duration_frames: u32,
        stop_outgoing: bool,
    ) -> Result<(), ControlError> {
        if outgoing == incoming {
            return Err(ControlError::SameChannel);
        }
        if !incoming_gain.is_finite() || incoming_gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        self.send(Command::Crossfade(
            outgoing,
            incoming,
            incoming_gain,
            duration_frames,
            stop_outgoing,
        ))
    }

    /// Create an independent effect chip with a clock in Hz and the given gain.
    ///
    /// YMFM FM chips are available by default; other supported chips require
    /// their corresponding `chipstream-bevy` features. External ROM/RAM
    /// transfers and PCM-only chips are not supported by the effect API.
    /// Unsupported chips, invalid clocks and initialization failures arrive as
    /// [`PlaybackEvent::EffectError`]. Sample-rate conversion favors low
    /// latency over high-quality filtering.
    pub fn create_effect(
        &mut self,
        chip: Chip,
        clock: u32,
        gain: f32,
    ) -> Result<EffectChannel, ControlError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        let next = self
            .next_effect_id
            .checked_add(1)
            .ok_or(ControlError::ChannelIdsExhausted)?;
        let id = EffectChannel(self.next_effect_id);
        self.send(Command::StartEffect(id, chip, clock, gain))?;
        self.next_effect_id = next;
        Ok(id)
    }

    /// Schedule typed writes relative to the next unrendered output frame.
    ///
    /// Equal offsets preserve insertion order, including across calls handled
    /// in the same block. Queued PCM cannot be changed and each command's
    /// origin is the frame at which the worker processes it, not device time.
    /// Pending writes are retained until applied or the effect chip is stopped.
    /// A mismatched write rejects the entire batch with an
    /// [`PlaybackEvent::EffectError`]. A batch exceeding
    /// [`MAX_PENDING_EFFECT_WRITES`] is rejected immediately; if the batch
    /// would exceed the channel's pending limit, the worker rejects it through
    /// [`PlaybackEvent::EffectError`] without changing pending writes.
    pub fn write_effect(
        &self,
        channel: EffectChannel,
        writes: Vec<(u32, ChipRegisterWrite)>,
    ) -> Result<(), ControlError> {
        if writes.len() > MAX_PENDING_EFFECT_WRITES {
            return Err(ControlError::TooManyEffectWrites);
        }
        self.send(Command::EffectWrites(channel, writes))
    }

    /// Atomically replace pending writes without resetting the chip.
    ///
    /// A mismatched write rejects the entire batch and leaves pending writes
    /// unchanged. Offsets have the same origin as [`Self::write_effect`].
    /// A batch exceeding [`MAX_PENDING_EFFECT_WRITES`] is rejected immediately.
    pub fn replace_effect_writes(
        &self,
        channel: EffectChannel,
        writes: Vec<(u32, ChipRegisterWrite)>,
    ) -> Result<(), ControlError> {
        if writes.len() > MAX_PENDING_EFFECT_WRITES {
            return Err(ControlError::TooManyEffectWrites);
        }
        self.send(Command::ReplaceEffectWrites(channel, writes))
    }

    /// Fade an effect chip to `gain` over `duration_frames`.
    pub fn set_effect_gain(
        &self,
        channel: EffectChannel,
        gain: f32,
        duration_frames: u32,
    ) -> Result<(), ControlError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        self.send(Command::EffectGain(channel, gain, duration_frames))
    }

    /// Remove an effect chip and discard its pending writes.
    pub fn stop_effect(&self, channel: EffectChannel) -> Result<(), ControlError> {
        self.send(Command::StopEffect(channel))
    }

    /// Receive one worker event without blocking.
    pub(crate) fn try_event(&self) -> Result<Option<PlaybackEvent>, ControlError> {
        match self.events.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(ControlError::WorkerDisconnected),
        }
    }
}

pub(crate) enum Sequencer {
    Vgm(VgmSequencer<'static>),
    Mdx(MdxSequencer<'static>),
    #[cfg(feature = "xgm")]
    Xgm(XgmSequencer<'static>),
    #[cfg(feature = "s98")]
    S98(S98Sequencer<'static>),
}

impl Sequencer {
    #[cfg(test)]
    fn new(data: SongData) -> Result<Self, String> {
        Self::with_factories(data, ChipFactoryRegistry::new())
    }

    fn with_factories(data: SongData, factories: ChipFactoryRegistry) -> Result<Self, String> {
        match data {
            SongData::Vgm { data, options } => VgmSequencer::from_vgm_with_factories(
                data.to_vec(),
                RATE,
                CHUNK,
                options,
                factories,
            )
            .map(Self::Vgm)
            .map_err(|error| error.to_string()),
            SongData::Mdx { mdx, pdx } => MdxSequencer::from_mdx_with_factories(
                mdx.to_vec(),
                pdx.map(|bytes| bytes.to_vec()),
                RATE,
                CHUNK,
                Default::default(),
                factories,
            )
            .map(Self::Mdx)
            .map_err(|error| error.to_string()),
            #[cfg(feature = "xgm")]
            SongData::Xgm { data, options } => XgmSequencer::from_xgm_with_factories(
                data.to_vec(),
                RATE,
                CHUNK,
                options,
                factories,
            )
            .map(Self::Xgm)
            .map_err(|error| error.to_string()),
            #[cfg(feature = "s98")]
            SongData::S98 { data, options } => S98Sequencer::from_s98_with_factories(
                data.to_vec(),
                RATE,
                CHUNK,
                options,
                factories,
            )
            .map(Self::S98)
            .map_err(|error| error.to_string()),
        }
    }

    fn render(&mut self) -> Result<Option<StereoBlock>, String> {
        match self {
            Self::Vgm(player) => player.render().map_err(|error| error.to_string()),
            Self::Mdx(player) => player.render().map_err(|error| error.to_string()),
            #[cfg(feature = "xgm")]
            Self::Xgm(player) => player.render().map_err(|error| error.to_string()),
            #[cfg(feature = "s98")]
            Self::S98(player) => player.render().map_err(|error| error.to_string()),
        }
    }

    fn checkpoint(&mut self) -> Option<VgmSequencerCheckpoint> {
        match self {
            Self::Vgm(player) => player.checkpoint().ok(),
            Self::Mdx(player) => player.checkpoint().ok(),
            #[cfg(feature = "xgm")]
            Self::Xgm(player) => player.checkpoint().ok(),
            #[cfg(feature = "s98")]
            Self::S98(player) => player.checkpoint().ok(),
        }
    }

    fn restore(&mut self, checkpoint: &VgmSequencerCheckpoint) -> bool {
        match self {
            Self::Vgm(player) => player.restore_checkpoint(checkpoint).is_ok(),
            Self::Mdx(player) => player.restore_checkpoint(checkpoint).is_ok(),
            #[cfg(feature = "xgm")]
            Self::Xgm(player) => player.restore_checkpoint(checkpoint).is_ok(),
            #[cfg(feature = "s98")]
            Self::S98(player) => player.restore_checkpoint(checkpoint).is_ok(),
        }
    }
}

struct Track {
    channel: MixerChannelId,
    sequencer: Sequencer,
    stop_after: Option<u32>,
    started: bool,
    scheduled: Option<u32>,
    pending: VecDeque<[f32; 2]>,
    source_ended: bool,
    paused: bool,
    position: u64,
    repeat: Option<RepeatTrack>,
}

struct RepeatTrack {
    song: SongData,
    checkpoint: Option<VgmSequencerCheckpoint>,
    gap_frames: u32,
    gap_remaining: u32,
    ended: bool,
    iteration_frames: u64,
}

impl Track {
    fn render_repeated(
        &mut self,
        channel: SongChannel,
        output_frame: u32,
    ) -> Result<(StereoBlock, u64, Vec<PlaybackEvent>), String> {
        let repeat = self.repeat.as_mut().expect("repeating track");
        let mut frames = Vec::with_capacity(CHUNK);
        let mut rendered = 0_u64;
        let mut events = Vec::new();
        while frames.len() < CHUNK {
            if !self.pending.is_empty() {
                let count = self.pending.len().min(CHUNK - frames.len());
                frames.extend(self.pending.drain(..count));
                rendered += count as u64;
                repeat.iteration_frames = repeat.iteration_frames.saturating_add(count as u64);
                continue;
            }
            if repeat.gap_remaining != 0 {
                let count = (CHUNK - frames.len()).min(repeat.gap_remaining as usize);
                frames.resize(frames.len() + count, [0.0; 2]);
                repeat.gap_remaining -= count as u32;
                continue;
            }
            if repeat.ended {
                if !repeat
                    .checkpoint
                    .as_ref()
                    .is_some_and(|checkpoint| self.sequencer.restore(checkpoint))
                {
                    self.sequencer =
                        Sequencer::with_factories(repeat.song.clone(), ChipFactoryRegistry::new())?;
                    repeat.checkpoint = self.sequencer.checkpoint();
                }
                repeat.ended = false;
                repeat.iteration_frames = 0;
                events.push(PlaybackEvent::Repeated {
                    channel,
                    frame: output_frame.wrapping_add(frames.len() as u32),
                    position: self.position.saturating_add(rendered),
                });
            }
            match self.sequencer.render()? {
                Some(block) if !block.frames().is_empty() && block.frames().len() <= CHUNK => {
                    let count = block.frames().len().min(CHUNK - frames.len());
                    frames.extend_from_slice(&block.frames()[..count]);
                    self.pending.extend(block.frames()[count..].iter().copied());
                    rendered += count as u64;
                    repeat.iteration_frames = repeat.iteration_frames.saturating_add(count as u64);
                }
                Some(_) => return Err("sequencer returned an invalid audio block".into()),
                None if repeat.iteration_frames == 0 => {
                    return Err("cannot repeat a song with no audio frames".into());
                }
                None => {
                    repeat.ended = true;
                    repeat.gap_remaining = repeat.gap_frames;
                }
            }
        }
        let block = StereoBlock::new(SampleRate::from_hz(RATE), frames)
            .map_err(|error| error.to_string())?;
        Ok((block, rendered, events))
    }
}

struct Effect {
    channel: MixerChannelId,
    voice: EffectVoice,
}

#[cfg(any(test, target_arch = "wasm32"))]
impl Drop for Chipstream {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
    }
}

struct Mixer {
    mixer: TimelineMixer,
    tracks: BTreeMap<SongChannel, Track>,
    effects: BTreeMap<EffectChannel, Effect>,
    output_frame: u32,
}

impl Mixer {
    fn new() -> Result<Self, String> {
        Ok(Self {
            mixer: TimelineMixer::new(SampleRate::from_hz(RATE)).map_err(|e| e.to_string())?,
            tracks: BTreeMap::new(),
            effects: BTreeMap::new(),
            output_frame: 0,
        })
    }

    fn apply(&mut self, command: Command) -> Result<PlaybackEvent, (CommandChannel, String)> {
        let id = match &command {
            Command::Start(id, ..)
            | Command::StartRepeated(id, ..)
            | Command::StartConfigured(id, ..)
            | Command::StartWithFactories(id, ..) => {
                CommandChannel::Song(*id, Some(SongOperation::Play))
            }
            Command::ScheduleWithFactories(id, ..) => {
                CommandChannel::Song(*id, Some(SongOperation::Schedule))
            }
            Command::SequencerOperation(id, ..) => CommandChannel::Song(*id, None),
            Command::Gain(id, ..) => CommandChannel::Song(*id, Some(SongOperation::SetGain)),
            Command::Pause(id) => CommandChannel::Song(*id, Some(SongOperation::Pause)),
            Command::Resume(id) => CommandChannel::Song(*id, Some(SongOperation::Resume)),
            Command::Position(id) => {
                CommandChannel::Song(*id, Some(SongOperation::RequestPosition))
            }
            Command::Stop(id) => CommandChannel::Song(*id, Some(SongOperation::Stop)),
            Command::Crossfade(id, incoming, _, _, stop_outgoing) => CommandChannel::Song(
                *id,
                Some(SongOperation::Crossfade {
                    incoming: *incoming,
                    stop_outgoing: *stop_outgoing,
                }),
            ),
            Command::StartEffect(id, ..) => CommandChannel::Effect(*id, EffectOperation::Create),
            Command::EffectWrites(id, ..) => CommandChannel::Effect(*id, EffectOperation::Write),
            Command::ReplaceEffectWrites(id, ..) => {
                CommandChannel::Effect(*id, EffectOperation::ReplaceWrites)
            }
            Command::EffectGain(id, ..) => CommandChannel::Effect(*id, EffectOperation::SetGain),
            Command::StopEffect(id) => CommandChannel::Effect(*id, EffectOperation::Stop),
        };
        let operation = || -> Result<PlaybackEvent, String> {
            match command {
                Command::Start(id, data, gain) => self.start(id, data, gain, None, None),
                Command::StartRepeated(id, data, gain, gap_frames) => {
                    let event = self.start(id, data.clone(), gain, None, None)?;
                    let track = self.tracks.get_mut(&id).expect("started track exists");
                    track.repeat = Some(RepeatTrack {
                        song: data,
                        checkpoint: track.sequencer.checkpoint(),
                        gap_frames,
                        gap_remaining: 0,
                        ended: false,
                        iteration_frames: 0,
                    });
                    Ok(event)
                }
                Command::StartConfigured(id, data, gain, configure) => {
                    self.start(id, data, gain, None, Some(configure))
                }
                Command::StartWithFactories(id, data, gain, factories, configure) => {
                    self.start(id, data, gain, Some(factories), Some(configure))
                }
                Command::ScheduleWithFactories(id, data, gain, frame, factories, configure) => {
                    if frame.wrapping_sub(self.output_frame) as i32 <= 0 {
                        return Err("scheduled start frame has already passed".into());
                    }
                    self.prepare(
                        id,
                        data,
                        gain,
                        Some(factories),
                        Some(configure),
                        Some(frame),
                    )?;
                    Ok(PlaybackEvent::Scheduled(id))
                }
                Command::SequencerOperation(id, operation_id, operation) => {
                    let result = match self.tracks.get_mut(&id) {
                        Some(track) => {
                            let mut access = SequencerAccess::new(
                                &mut track.sequencer,
                                track.started,
                                self.output_frame,
                            );
                            let result = operation(&mut access).map_err(|error| error.to_string());
                            if access.modified()
                                && let Some(repeat) = &mut track.repeat
                            {
                                repeat.checkpoint = None;
                            }
                            result
                        }
                        None => Err("song channel is not playing".into()),
                    };
                    Ok(PlaybackEvent::SequencerOperationFinished {
                        channel: id,
                        operation: operation_id,
                        result,
                    })
                }
                Command::Gain(id, gain, duration) => {
                    let track = self.tracks.get(&id).ok_or("song channel is not playing")?;
                    Self::gain(&mut self.mixer, track.channel, gain, duration)?;
                    Ok(PlaybackEvent::GainChanged(id))
                }
                Command::Pause(id) | Command::Resume(id) => {
                    let paused = matches!(command, Command::Pause(_));
                    let track = self
                        .tracks
                        .get_mut(&id)
                        .ok_or("song channel is not playing")?;
                    if track.scheduled.is_some() {
                        return Err("scheduled song has not started".into());
                    }
                    track.paused = paused;
                    if paused {
                        Ok(PlaybackEvent::Paused {
                            channel: id,
                            frame: self.output_frame,
                            position: track.position,
                        })
                    } else {
                        Ok(PlaybackEvent::Resumed {
                            channel: id,
                            frame: self.output_frame,
                            position: track.position,
                        })
                    }
                }
                Command::Position(id) => {
                    let track = self.tracks.get(&id).ok_or("song channel is not playing")?;
                    let state = if track.scheduled.is_some() {
                        SongPlaybackState::Scheduled
                    } else if track.paused {
                        SongPlaybackState::Paused
                    } else {
                        SongPlaybackState::Playing
                    };
                    Ok(PlaybackEvent::Position {
                        channel: id,
                        frame: self.output_frame,
                        position: track.position,
                        state,
                    })
                }
                Command::Stop(id) => {
                    let track = self
                        .tracks
                        .remove(&id)
                        .ok_or("song channel is not playing")?;
                    self.mixer
                        .remove_channel(track.channel)
                        .map_err(|e| e.to_string())?;
                    Ok(PlaybackEvent::Stopped(id))
                }
                Command::Crossfade(outgoing, incoming, gain, duration, stop_outgoing) => {
                    if outgoing == incoming {
                        return Err("crossfade channels must be distinct".into());
                    }
                    let a = self
                        .tracks
                        .get(&outgoing)
                        .ok_or("outgoing song is not playing")?
                        .channel;
                    let b = self
                        .tracks
                        .get(&incoming)
                        .ok_or("incoming song is not playing")?
                        .channel;
                    if self.mixer.position_frames().checked_add(duration).is_none() {
                        self.mixer.rebase();
                    }
                    let start = self.mixer.position_frames();
                    self.mixer
                        .cancel_pending_gains(a)
                        .map_err(|e| e.to_string())?;
                    self.mixer
                        .cancel_pending_gains(b)
                        .map_err(|e| e.to_string())?;
                    self.mixer
                        .schedule_gain(a, start, duration, 0.0)
                        .map_err(|e| e.to_string())?;
                    self.mixer
                        .schedule_gain(b, start, duration, gain)
                        .map_err(|e| e.to_string())?;
                    if stop_outgoing {
                        self.tracks
                            .get_mut(&outgoing)
                            .expect("outgoing track was checked")
                            .stop_after = Some(duration);
                    }
                    Ok(PlaybackEvent::CrossfadeStarted { outgoing, incoming })
                }
                Command::StartEffect(id, chip, clock, gain) => {
                    if self.effects.contains_key(&id) {
                        return Err("effect channel already exists".into());
                    }
                    let voice = EffectVoice::new(chip, clock).map_err(|e| e.to_string())?;
                    let channel = self.mixer.add_channel(gain).map_err(|e| e.to_string())?;
                    self.effects.insert(id, Effect { channel, voice });
                    Ok(PlaybackEvent::EffectStarted(id))
                }
                Command::EffectWrites(id, writes) => {
                    let effect = self
                        .effects
                        .get_mut(&id)
                        .ok_or("effect channel is not active")?;
                    effect
                        .voice
                        .schedule(writes, false)
                        .map_err(|e| e.to_string())?;
                    Ok(PlaybackEvent::EffectWritesScheduled(id))
                }
                Command::ReplaceEffectWrites(id, writes) => {
                    let effect = self
                        .effects
                        .get_mut(&id)
                        .ok_or("effect channel is not active")?;
                    effect
                        .voice
                        .schedule(writes, true)
                        .map_err(|e| e.to_string())?;
                    Ok(PlaybackEvent::EffectWritesScheduled(id))
                }
                Command::EffectGain(id, gain, duration) => {
                    let effect = self
                        .effects
                        .get(&id)
                        .ok_or("effect channel is not active")?;
                    Self::gain(&mut self.mixer, effect.channel, gain, duration)?;
                    Ok(PlaybackEvent::EffectGainChanged(id))
                }
                Command::StopEffect(id) => {
                    let effect = self
                        .effects
                        .remove(&id)
                        .ok_or("effect channel is not active")?;
                    self.mixer
                        .remove_channel(effect.channel)
                        .map_err(|e| e.to_string())?;
                    Ok(PlaybackEvent::EffectStopped(id))
                }
            }
        };
        operation().map_err(|error| (id, error))
    }

    fn start(
        &mut self,
        id: SongChannel,
        data: SongData,
        gain: f32,
        factories: Option<FactorySetup>,
        configure: Option<SequencerOperation>,
    ) -> Result<PlaybackEvent, String> {
        self.prepare(id, data, gain, factories, configure, None)?;
        Ok(PlaybackEvent::Started {
            channel: id,
            frame: self.output_frame,
        })
    }

    fn prepare(
        &mut self,
        id: SongChannel,
        data: SongData,
        gain: f32,
        factories: Option<FactorySetup>,
        configure: Option<SequencerOperation>,
        scheduled: Option<u32>,
    ) -> Result<(), String> {
        if self.tracks.contains_key(&id) {
            return Err("song channel already exists".into());
        }
        let mut registry = ChipFactoryRegistry::new();
        if let Some(factories) = factories {
            factories(&mut registry);
        }
        let mut sequencer = Sequencer::with_factories(data, registry)?;
        if let Some(configure) = configure {
            configure(&mut SequencerAccess::new(
                &mut sequencer,
                false,
                scheduled.unwrap_or(self.output_frame),
            ))
            .map_err(|error| error.to_string())?;
        }
        let channel = self
            .mixer
            .add_channel(gain)
            .map_err(|error| error.to_string())?;
        self.tracks.insert(
            id,
            Track {
                channel,
                sequencer,
                stop_after: None,
                started: false,
                scheduled,
                pending: VecDeque::new(),
                source_ended: false,
                paused: false,
                position: 0,
                repeat: None,
            },
        );
        Ok(())
    }

    fn gain(
        mixer: &mut TimelineMixer,
        channel: MixerChannelId,
        gain: f32,
        duration: u32,
    ) -> Result<(), String> {
        if mixer.position_frames().checked_add(duration).is_none() {
            mixer.rebase();
        }
        mixer
            .cancel_pending_gains(channel)
            .map_err(|e| e.to_string())?;
        mixer
            .schedule_gain(channel, mixer.position_frames(), duration, gain)
            .map_err(|e| e.to_string())
    }

    fn render(&mut self) -> Result<(StereoBlock, Vec<PlaybackEvent>), String> {
        if self.mixer.position_frames() > u32::MAX - CHUNK as u32 {
            self.mixer.rebase();
        }
        let mut blocks = Vec::new();
        let mut ended = Vec::new();
        let mut started = Vec::new();
        for (&id, track) in &mut self.tracks {
            if track.paused {
                if let Some(remaining) = &mut track.stop_after {
                    *remaining = remaining.saturating_sub(CHUNK as u32);
                    if *remaining == 0 {
                        ended.push((id, PlaybackEvent::Stopped(id)));
                    }
                }
                continue;
            }
            if track.repeat.is_some() {
                track.started = true;
                let succeeded = match track.render_repeated(id, self.output_frame) {
                    Ok((block, rendered_frames, events)) => {
                        track.position = track.position.saturating_add(rendered_frames);
                        blocks.push((track.channel, block));
                        started.extend(events);
                        true
                    }
                    Err(message) => {
                        ended.push((
                            id,
                            PlaybackEvent::Error {
                                channel: Some(id),
                                operation: None,
                                message,
                            },
                        ));
                        false
                    }
                };
                if let Some(remaining) = &mut track.stop_after {
                    *remaining = remaining.saturating_sub(CHUNK as u32);
                    if *remaining == 0 && succeeded {
                        ended.push((id, PlaybackEvent::Stopped(id)));
                    }
                }
                continue;
            }
            let offset = if let Some(frame) = track.scheduled {
                let offset = frame.wrapping_sub(self.output_frame);
                if offset >= CHUNK as u32 {
                    continue;
                }
                track.scheduled = None;
                started.push(PlaybackEvent::Started { channel: id, frame });
                offset as usize
            } else {
                0
            };
            let mut did_end = false;
            let mut rendered_frames = 0;
            track.started = true;
            if offset == 0 && track.pending.is_empty() && !track.source_ended {
                match track.sequencer.render() {
                    Ok(Some(block)) if block.frames().len() == CHUNK => {
                        rendered_frames = CHUNK;
                        blocks.push((track.channel, block));
                    }
                    Ok(Some(block))
                        if !block.frames().is_empty() && block.frames().len() < CHUNK =>
                    {
                        rendered_frames = block.frames().len();
                        let mut frames = block.frames().to_vec();
                        frames.resize(CHUNK, [0.0; 2]);
                        blocks.push((
                            track.channel,
                            StereoBlock::new(SampleRate::from_hz(RATE), frames)
                                .map_err(|e| e.to_string())?,
                        ));
                    }
                    Ok(Some(_)) => {
                        did_end = true;
                        ended.push((
                            id,
                            PlaybackEvent::Error {
                                channel: Some(id),
                                operation: None,
                                message: "sequencer returned an invalid audio block".into(),
                            },
                        ));
                    }
                    Ok(None) => {
                        did_end = true;
                        ended.push((id, PlaybackEvent::Finished(id)));
                    }
                    Err(message) => {
                        did_end = true;
                        ended.push((
                            id,
                            PlaybackEvent::Error {
                                channel: Some(id),
                                operation: None,
                                message,
                            },
                        ));
                    }
                }
            } else {
                let mut frames = vec![[0.0; 2]; CHUNK];
                let mut cursor = offset;
                while cursor < CHUNK {
                    while cursor < CHUNK {
                        let Some(frame) = track.pending.pop_front() else {
                            break;
                        };
                        frames[cursor] = frame;
                        cursor += 1;
                    }
                    if cursor == CHUNK {
                        break;
                    }
                    if track.source_ended {
                        did_end = true;
                        ended.push((id, PlaybackEvent::Finished(id)));
                        break;
                    }
                    match track.sequencer.render() {
                        Ok(Some(block)) if !block.frames().is_empty() => {
                            track.pending.extend(block.frames().iter().copied());
                        }
                        Ok(Some(_)) => {
                            did_end = true;
                            ended.push((
                                id,
                                PlaybackEvent::Error {
                                    channel: Some(id),
                                    operation: None,
                                    message: "sequencer returned an empty audio block".into(),
                                },
                            ));
                            break;
                        }
                        Ok(None) => track.source_ended = true,
                        Err(message) => {
                            did_end = true;
                            ended.push((
                                id,
                                PlaybackEvent::Error {
                                    channel: Some(id),
                                    operation: None,
                                    message,
                                },
                            ));
                            break;
                        }
                    }
                }
                rendered_frames = cursor - offset;
                blocks.push((
                    track.channel,
                    StereoBlock::new(SampleRate::from_hz(RATE), frames)
                        .map_err(|e| e.to_string())?,
                ));
            }
            track.position = track.position.saturating_add(rendered_frames as u64);
            if let Some(remaining) = &mut track.stop_after {
                *remaining = remaining.saturating_sub(CHUNK as u32);
                if *remaining == 0 && !did_end {
                    ended.push((id, PlaybackEvent::Stopped(id)));
                }
            }
        }
        let mut failed_effects = Vec::new();
        for (&id, effect) in &mut self.effects {
            match effect.voice.render(CHUNK) {
                Ok(block) => blocks.push((effect.channel, block)),
                Err(error) => failed_effects.push((id, error.to_string())),
            }
        }
        let inputs: Vec<_> = blocks.iter().map(|(id, block)| (*id, block)).collect();
        let output = self
            .mixer
            .render(CHUNK, &inputs)
            .map_err(|e| e.to_string())?;
        let mut events = started;
        for (id, event) in ended {
            let track = self
                .tracks
                .remove(&id)
                .expect("track was present during rendering");
            self.mixer
                .remove_channel(track.channel)
                .map_err(|e| e.to_string())?;
            events.push(event);
        }
        for (id, message) in failed_effects {
            let effect = self
                .effects
                .remove(&id)
                .expect("effect was present during rendering");
            self.mixer
                .remove_channel(effect.channel)
                .map_err(|e| e.to_string())?;
            events.push(PlaybackEvent::EffectError {
                channel: id,
                operation: None,
                message,
            });
        }
        self.output_frame = self.output_frame.wrapping_add(CHUNK as u32);
        Ok((output, events))
    }
}

pub(crate) struct Worker {
    commands: Receiver<Command>,
    events: Sender<PlaybackEvent>,
    metrics: Arc<StreamMetrics>,
    #[cfg(any(test, target_arch = "wasm32"))]
    shutdown: Arc<AtomicBool>,
}

impl Worker {
    pub(crate) fn metrics(&self) -> Arc<StreamMetrics> {
        Arc::clone(&self.metrics)
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn run(self, output: Sender<Result<StereoBlock, String>>) {
        if let Err(message) = self.run_inner(|block, mixer| {
            let pending = Ok(block);
            loop {
                crossbeam_channel::select! {
                    send(output, pending) -> result => return result.is_ok(),
                    recv(self.commands) -> command => match command {
                        Ok(command) => {
                            if !self.apply_command(mixer, command) {
                                return false;
                            }
                        }
                        Err(_) => return false,
                    },
                }
            }
        }) {
            eprintln!("chipstream worker failed: {message}");
            let _ = self.events.send(PlaybackEvent::Error {
                channel: None,
                operation: None,
                message: message.clone(),
            });
            let _ = output.send(Err(message));
        }
    }

    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) fn run_web(self, mut output: rtrb::Producer<[f32; 2]>) {
        if let Err(message) = self.run_inner(|block, mixer| {
            for frame in block.frames() {
                loop {
                    if output.is_abandoned() || self.shutdown.load(Ordering::Acquire) {
                        return false;
                    }
                    if output.push(*frame).is_ok() {
                        break;
                    }
                    match self.commands.try_recv() {
                        Ok(command) => {
                            if !self.apply_command(mixer, command) {
                                return false;
                            }
                        }
                        Err(TryRecvError::Empty) => {
                            std::thread::sleep(std::time::Duration::from_millis(2));
                        }
                        Err(TryRecvError::Disconnected) => return false,
                    }
                }
            }
            true
        }) {
            let _ = self.events.send(PlaybackEvent::Error {
                channel: None,
                operation: None,
                message,
            });
        }
    }

    fn apply_command(&self, mixer: &mut Mixer, command: Command) -> bool {
        let event = match mixer.apply(command) {
            Ok(event) => event,
            Err((CommandChannel::Song(channel, operation), message)) => PlaybackEvent::Error {
                channel: Some(channel),
                operation,
                message,
            },
            Err((CommandChannel::Effect(channel, operation), message)) => {
                PlaybackEvent::EffectError {
                    channel,
                    operation: Some(operation),
                    message,
                }
            }
        };
        self.events.send(event).is_ok()
    }

    fn run_inner(
        &self,
        mut output: impl FnMut(StereoBlock, &mut Mixer) -> bool,
    ) -> Result<(), String> {
        let mut mixer = Mixer::new()?;
        loop {
            for _ in 0..MAX_COMMANDS_PER_BLOCK {
                let command = match self.commands.try_recv() {
                    Ok(command) => command,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                };
                if !self.apply_command(&mut mixer, command) {
                    return Ok(());
                }
            }

            let (block, events) = mixer.render()?;
            for event in events {
                if self.events.send(event).is_err() {
                    return Ok(());
                }
            }
            self.metrics.generated(CHUNK as u32);
            if !output(block, &mut mixer) {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests;
