//! Playback controls, worker commands, and block-based song and effect mixing.

use bevy::prelude::{Message, Resource};
use chipstream::audio::{MixerChannelId, StereoBlock, TimelineMixer};
use chipstream::chip::{ChipRegisterWrite, SampleRate};
#[cfg(feature = "mdx")]
use chipstream::sequencer::MdxSequencer;
#[cfg(feature = "s98")]
use chipstream::sequencer::S98Sequencer;
#[cfg(feature = "xgm")]
use chipstream::sequencer::XgmSequencer;
use chipstream::sequencer::{ChipFactoryRegistry, VgmSequencer, VgmSequencerCheckpoint};
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError};
use soundlog::chip::Chip;
use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::fmt;
#[cfg(any(test, target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::mpsc;
use std::sync::{Arc, Mutex, TryLockError, Weak};

use crate::effect::{EffectChip, EffectChipConfig, EffectVoice, MAX_PENDING_EFFECT_WRITES, sealed};
use crate::output::StreamMetrics;
use crate::sequencer::{SequencerAccess, SequencerOperationResult};
use crate::song::{ChipSong, SongData};
use crate::{CHUNK, RATE};

/// Maximum queued commands processed before the next render iteration.
const MAX_COMMANDS_PER_BLOCK: usize = 32;

/// Identifies a song instance for the lifetime of a [`Chipstream`] resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SongChannel(
    /// Identifier allocated by the control resource.
    u32,
);

/// A song's state on the render worker.
#[non_exhaustive]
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
pub struct EffectChannel(
    /// Identifier allocated by the control resource.
    u32,
);

/// Identifies a queued sequencer operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SequencerOperationId(
    /// Identifier allocated for a queued operation.
    u32,
);

/// A song command that can fail asynchronously.
#[non_exhaustive]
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
///
/// Matches must include a wildcard arm for future operation kinds.
///
/// ```compile_fail
/// use chipstream_bevy::EffectOperation;
/// fn describe(operation: EffectOperation) {
///     match operation {
///         EffectOperation::Create | EffectOperation::Write |
///         EffectOperation::ReplaceWrites | EffectOperation::SetGain |
///         EffectOperation::Stop => (),
///     }
/// }
/// ```
#[non_exhaustive]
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
#[non_exhaustive]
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
    /// Shared control state was poisoned by a panic.
    ControlStatePoisoned,
    /// Another thread is currently accessing shared control state; retry later.
    ControlStateBusy,
}

impl fmt::Display for ControlError {
    /// Format an immediate control failure for diagnostics.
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
#[non_exhaustive]
#[derive(Debug, Clone, Message)]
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

/// Request sent from the control resource to the render worker.
enum Command {
    /// Start a song immediately.
    Start(SongChannel, SongData, f32),
    /// Start a repeating song with a gap in output frames.
    StartRepeated(SongChannel, SongData, f32, u32),
    /// Start a song after configuring its sequencer.
    StartConfigured(SongChannel, SongData, f32, SequencerOperation),
    /// Start a song with custom chip factories and sequencer configuration.
    StartWithFactories(SongChannel, SongData, f32, FactorySetup, SequencerOperation),
    /// Prepare a configured song for a future mixer frame.
    ScheduleWithFactories(
        SongChannel,
        SongData,
        f32,
        u32,
        FactorySetup,
        SequencerOperation,
    ),
    /// Apply a queued operation to an existing song sequencer.
    SequencerOperation(SongChannel, SequencerOperationId, SequencerOperation),
    /// Schedule a song gain transition.
    Gain(SongChannel, f32, u32),
    /// Pause a song.
    Pause(SongChannel),
    /// Resume a song.
    Resume(SongChannel),
    /// Request a song position snapshot.
    Position(SongChannel),
    /// Stop a song.
    Stop(SongChannel),
    /// Fade between two songs, optionally stopping the outgoing one.
    Crossfade(SongChannel, SongChannel, f32, u32, bool),
    /// Create an independent effect chip.
    StartEffect(EffectChannel, Chip, u32, f32),
    /// Create an independent effect chip with typed settings.
    StartConfiguredEffect(EffectChannel, EffectChip, f32),
    /// Append timed effect register writes.
    EffectWrites(EffectChannel, Vec<(u32, ChipRegisterWrite)>),
    /// Replace pending effect register writes.
    ReplaceEffectWrites(EffectChannel, Vec<(u32, ChipRegisterWrite)>),
    /// Schedule an effect gain transition.
    EffectGain(EffectChannel, f32, u32),
    /// Remove an effect chip.
    StopEffect(EffectChannel),
}

/// One-shot sequencer operation executed on the render worker.
type SequencerOperation =
    Box<dyn FnOnce(&mut SequencerAccess<'_>) -> SequencerOperationResult + Send + 'static>;
/// One-shot chip factory configuration executed before sequencer construction.
type FactorySetup = Box<dyn FnOnce(&mut ChipFactoryRegistry) + Send + 'static>;

/// Command target and operation used to report worker-side failures.
#[derive(Debug, Clone, Copy)]
enum CommandChannel {
    /// A song command or song render operation.
    Song(SongChannel, Option<SongOperation>),
    /// An independent effect command.
    Effect(EffectChannel, EffectOperation),
}

fn send_command(commands: &Sender<Command>, command: Command) -> Result<(), ControlError> {
    commands.try_send(command).map_err(|error| match error {
        TrySendError::Full(_) => ControlError::QueueFull,
        TrySendError::Disconnected(_) => ControlError::WorkerDisconnected,
    })
}

fn send_song(
    commands: &Sender<Command>,
    next_id: &Mutex<u32>,
    command: impl FnOnce(SongChannel) -> Command,
) -> Result<SongChannel, ControlError> {
    let mut next_id = next_id.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => ControlError::ControlStateBusy,
        TryLockError::Poisoned(_) => ControlError::ControlStatePoisoned,
    })?;
    let next = next_id
        .checked_add(1)
        .ok_or(ControlError::ChannelIdsExhausted)?;
    let id = SongChannel(*next_id);
    send_command(commands, command(id))?;
    *next_id = next;
    Ok(id)
}

/// Thread-safe song controls that do not depend on Bevy's update schedule.
///
/// Clones share channel identifiers and the command queue with [`Chipstream`].
/// Dropping the owning `Chipstream` still shuts down Web output. Control
/// results describe rendering, not audio reaching the device.
#[derive(Clone)]
pub struct SongController {
    commands: Sender<Command>,
    next_id: Arc<Mutex<u32>>,
    subscribers: Weak<Mutex<Vec<Sender<PlaybackEvent>>>>,
}

impl SongController {
    /// Subscribe to worker events independently of Bevy message dispatch.
    ///
    /// Events emitted before this call are not replayed. Each subscriber
    /// receives its own unbounded queue and must drain it or drop the receiver.
    /// Broadcasting clones events on the render worker, so many subscribers
    /// or slow allocation can delay audio rendering.
    pub fn subscribe(&self) -> Result<PlaybackEventReceiver, ControlError> {
        let subscribers = self
            .subscribers
            .upgrade()
            .ok_or(ControlError::WorkerDisconnected)?;
        let mut subscribers = subscribers.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => ControlError::ControlStateBusy,
            TryLockError::Poisoned(_) => ControlError::ControlStatePoisoned,
        })?;
        let (sender, receiver) = crossbeam_channel::unbounded();
        subscribers.push(sender);
        Ok(PlaybackEventReceiver(receiver))
    }

    /// Start a song with custom chip factories and sequencer configuration.
    ///
    /// Both closures execute on the render worker and must not block or panic.
    pub fn play_configured_with_factories<F, G>(
        &self,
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
        send_song(&self.commands, &self.next_id, |id| {
            Command::StartWithFactories(
                id,
                song.0.clone(),
                gain,
                Box::new(factories),
                Box::new(configure),
            )
        })
    }

    /// Prepare a configured song for a future mixer output frame.
    ///
    /// See [`Chipstream::schedule_configured_with_factories`] for timing,
    /// closure, and asynchronous error semantics.
    pub fn schedule_configured_with_factories<F, G>(
        &self,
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
        send_song(&self.commands, &self.next_id, |id| {
            Command::ScheduleWithFactories(
                id,
                song.0.clone(),
                gain,
                frame,
                Box::new(factories),
                Box::new(configure),
            )
        })
    }

    /// Stop an active or scheduled song.
    pub fn stop(&self, channel: SongChannel) -> Result<(), ControlError> {
        send_command(&self.commands, Command::Stop(channel))
    }

    /// Request a song position on the render timeline.
    pub fn request_position(&self, channel: SongChannel) -> Result<(), ControlError> {
        send_command(&self.commands, Command::Position(channel))
    }
}

/// Independent event stream from the render worker.
pub struct PlaybackEventReceiver(Receiver<PlaybackEvent>);

impl PlaybackEventReceiver {
    /// Receive one event without blocking.
    pub fn try_recv(&self) -> Result<Option<PlaybackEvent>, ControlError> {
        match self.0.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(ControlError::WorkerDisconnected),
        }
    }

    /// Wait for an event. Do not call this from an audio callback or UI thread.
    pub fn recv(&self) -> Result<PlaybackEvent, ControlError> {
        self.0.recv().map_err(|_| ControlError::WorkerDisconnected)
    }
}

/// Sends non-blocking controls to the audio worker.
///
/// Commands affect the next unrendered block, not PCM already queued for
/// output. The plugin dispatches asynchronous results as [`PlaybackEvent`]
/// messages in `PreUpdate`.
///
/// Commands can be processed while output is paused or its queue is full,
/// without advancing the mixer timeline. This resource does not measure
/// device time.
#[derive(Resource)]
pub struct Chipstream {
    /// Bounded queue of commands awaiting worker processing.
    commands: Sender<Command>,
    /// Receiver for asynchronous worker events.
    events: Receiver<PlaybackEvent>,
    /// Next song channel identifier.
    next_id: Arc<Mutex<u32>>,
    /// Next effect channel identifier.
    next_effect_id: u32,
    /// Next sequencer operation identifier.
    next_operation_id: u32,
    /// Direct event subscriptions owned by the worker.
    subscribers: Weak<Mutex<Vec<Sender<PlaybackEvent>>>>,
    /// Signals the Web worker to stop when the control resource is dropped.
    #[cfg(any(test, target_arch = "wasm32"))]
    shutdown: Arc<AtomicBool>,
}

impl Chipstream {
    /// Create connected control and render-worker endpoints.
    pub(crate) fn new() -> (Self, Worker) {
        let (commands, command_rx) = crossbeam_channel::bounded(32);
        let (events, event_rx) = crossbeam_channel::unbounded();
        let subscribers = Arc::new(Mutex::new(Vec::new()));
        #[cfg(any(test, target_arch = "wasm32"))]
        let shutdown = Arc::new(AtomicBool::new(false));
        (
            Self {
                commands,
                events: event_rx,
                next_id: Arc::new(Mutex::new(0)),
                next_effect_id: 0,
                next_operation_id: 0,
                subscribers: Arc::downgrade(&subscribers),
                #[cfg(any(test, target_arch = "wasm32"))]
                shutdown: shutdown.clone(),
            },
            Worker {
                commands: command_rx,
                events,
                subscribers,
                metrics: Arc::new(StreamMetrics::default()),
                #[cfg(any(test, target_arch = "wasm32"))]
                shutdown,
            },
        )
    }

    /// Queue a command without blocking and map channel errors to control errors.
    fn send(&self, command: Command) -> Result<(), ControlError> {
        send_command(&self.commands, command)
    }

    /// Obtain a thread-safe song controller independent of Bevy frame updates.
    ///
    /// The controller does not keep the audio worker alive after this resource
    /// is dropped. It shares song identifiers and the bounded command queue
    /// with all other controls.
    pub fn song_controller(&self) -> SongController {
        SongController {
            commands: self.commands.clone(),
            next_id: Arc::clone(&self.next_id),
            subscribers: self.subscribers.clone(),
        }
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
    /// Songs that do not end cannot repeat; a song with no audio frames
    /// produces a render error. Restarts emit [`PlaybackEvent::Repeated`] on
    /// the mixer timeline.
    ///
    /// When supported, restarts restore the initial sequencer checkpoint.
    /// Otherwise, or after a mutating [`Self::with_sequencer`] operation, the
    /// sequencer is recreated. Sequencer changes apply only to the current
    /// iteration.
    ///
    /// Both restart paths run on the shared render worker. They may allocate,
    /// delay other songs, or cause an output underrun.
    pub fn play_repeating(
        &mut self,
        song: &ChipSong,
        gain: f32,
        gap_frames: u32,
    ) -> Result<SongChannel, ControlError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        send_song(&self.commands, &self.next_id, |id| {
            Command::StartRepeated(id, song.0.clone(), gain, gap_frames)
        })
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
        self.song_controller()
            .play_configured_with_factories(song, gain, factories, configure)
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
    ///
    /// Factory setup and configuration run when the command is processed;
    /// configuration receives the scheduled first frame as its output frame.
    ///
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
        self.song_controller()
            .schedule_configured_with_factories(song, gain, frame, factories, configure)
    }

    /// Validate and enqueue a song start, allocating its channel on success.
    fn start(
        &mut self,
        song: &ChipSong,
        gain: f32,
        configure: Option<SequencerOperation>,
    ) -> Result<SongChannel, ControlError> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        send_song(&self.commands, &self.next_id, |id| match configure {
            Some(configure) => Command::StartConfigured(id, song.0.clone(), gain, configure),
            None => Command::Start(id, song.0.clone(), gain),
        })
    }

    /// Queue a sequencer operation for the next unrendered block.
    ///
    /// Completion, including a missing song or operation error, arrives as
    /// [`PlaybackEvent::SequencerOperationFinished`]. Operations execute in
    /// queue order and cannot change queued PCM. Changes made before an error
    /// are not rolled back.
    ///
    /// The closure runs on the shared render worker and must not block or panic.
    /// State callbacks must be configured using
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

    /// Validate and enqueue a crossfade with the requested stop behavior.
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
    ///
    /// Unsupported chips, invalid clocks and initialization failures arrive as
    /// [`PlaybackEvent::EffectError`]. Rendering uses finite native-work
    /// limits; exceeding them removes that effect and reports the same event.
    /// Sample-rate conversion favors low latency over high-quality filtering.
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

    /// Create an independent effect chip with chip-specific settings.
    ///
    /// Invalid clocks, unavailable features, initialization failures, and
    /// rendering limit violations are reported asynchronously as
    /// [`PlaybackEvent::EffectError`]. A rendering failure removes the effect.
    pub fn create_effect_with_config<C: EffectChipConfig>(
        &mut self,
        config: C,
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
        self.send(Command::StartConfiguredEffect(
            id,
            sealed::Sealed::into_effect_chip(config),
            gain,
        ))?;
        self.next_effect_id = next;
        Ok(id)
    }

    /// Schedule typed writes relative to the next unrendered output frame.
    ///
    /// Equal offsets preserve insertion order, including across calls handled
    /// in the same block. Queued PCM cannot be changed and each command's
    /// origin is the frame at which the worker processes it, not device time.
    /// Pending writes are retained until applied or the effect chip is stopped.
    ///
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

/// Format-specific sequencer owned by a song track.
pub(crate) enum Sequencer {
    /// VGM sequencer.
    Vgm(VgmSequencer<'static>),
    /// MDX sequencer.
    #[cfg(feature = "mdx")]
    Mdx(MdxSequencer<'static>),
    /// XGM v1 sequencer.
    #[cfg(feature = "xgm")]
    Xgm(XgmSequencer<'static>),
    /// S98 sequencer.
    #[cfg(feature = "s98")]
    S98(S98Sequencer<'static>),
}

impl Sequencer {
    /// Construct a sequencer with default chip factories for tests.
    #[cfg(test)]
    fn new(data: SongData) -> Result<Self, String> {
        Self::with_factories(data, ChipFactoryRegistry::new())
    }

    /// Construct the appropriate sequencer using the supplied chip factories.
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
            #[cfg(feature = "mdx")]
            SongData::Mdx { mdx, pdx, options } => MdxSequencer::from_mdx_with_factories(
                mdx.to_vec(),
                pdx.map(|bytes| bytes.to_vec()),
                RATE,
                CHUNK,
                options,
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

    /// Render the next song block, or return `None` at the end.
    fn render(&mut self) -> Result<Option<StereoBlock>, String> {
        match self {
            Self::Vgm(player) => player.render().map_err(|error| error.to_string()),
            #[cfg(feature = "mdx")]
            Self::Mdx(player) => player.render().map_err(|error| error.to_string()),
            #[cfg(feature = "xgm")]
            Self::Xgm(player) => player.render().map_err(|error| error.to_string()),
            #[cfg(feature = "s98")]
            Self::S98(player) => player.render().map_err(|error| error.to_string()),
        }
    }

    /// Capture a checkpoint when the sequencer supports it.
    fn checkpoint(&mut self) -> Option<VgmSequencerCheckpoint> {
        match self {
            Self::Vgm(player) => player.checkpoint().ok(),
            #[cfg(feature = "mdx")]
            Self::Mdx(player) => player.checkpoint().ok(),
            #[cfg(feature = "xgm")]
            Self::Xgm(player) => player.checkpoint().ok(),
            #[cfg(feature = "s98")]
            Self::S98(player) => player.checkpoint().ok(),
        }
    }

    /// Restore a compatible checkpoint and report whether it succeeded.
    fn restore(&mut self, checkpoint: &VgmSequencerCheckpoint) -> bool {
        match self {
            Self::Vgm(player) => player.restore_checkpoint(checkpoint).is_ok(),
            #[cfg(feature = "mdx")]
            Self::Mdx(player) => player.restore_checkpoint(checkpoint).is_ok(),
            #[cfg(feature = "xgm")]
            Self::Xgm(player) => player.restore_checkpoint(checkpoint).is_ok(),
            #[cfg(feature = "s98")]
            Self::S98(player) => player.restore_checkpoint(checkpoint).is_ok(),
        }
    }
}

/// Mixer and sequencer state for one active or scheduled song.
struct Track {
    /// Channel used to mix this song.
    channel: MixerChannelId,
    /// Format-specific song renderer.
    sequencer: Sequencer,
    /// Frames remaining before a scheduled crossfade stop.
    stop_after: Option<u32>,
    /// Whether sequencer rendering has begun.
    started: bool,
    /// Future mixer frame at which the song starts, if scheduled.
    scheduled: Option<u32>,
    /// Rendered song frames not yet submitted to the mixer.
    pending: VecDeque<[f32; 2]>,
    /// Whether the sequencer has ended while pending frames remain.
    source_ended: bool,
    /// Whether song rendering is paused.
    paused: bool,
    /// Cumulative song frames submitted to the mixer, excluding gaps.
    position: u64,
    /// Repeat state for a repeating song.
    repeat: Option<RepeatTrack>,
}

/// State required to restart a song and insert gaps between iterations.
struct RepeatTrack {
    /// Original song data used when checkpoint restoration is unavailable.
    song: SongData,
    /// Initial sequencer checkpoint, if available and still valid.
    checkpoint: Option<VgmSequencerCheckpoint>,
    /// Configured silence between iterations in output frames.
    gap_frames: u32,
    /// Silence still to render before the next iteration.
    gap_remaining: u32,
    /// Whether the current iteration has reached its end.
    ended: bool,
    /// Song frames rendered in the current iteration.
    iteration_frames: u64,
}

impl Track {
    /// Render a block across repeat boundaries and report restarts and song frames.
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

/// Mixer channel and chip voice for one independent effect.
struct Effect {
    /// Channel used to mix the effect.
    channel: MixerChannelId,
    /// Effect chip and scheduled register writes.
    voice: EffectVoice,
}

#[cfg(any(test, target_arch = "wasm32"))]
impl Drop for Chipstream {
    /// Signal the Web worker to stop when its control resource is dropped.
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
    }
}

/// Owns song tracks, effect voices, and the shared output timeline.
struct Mixer {
    /// Timeline mixer used for gain automation and summation.
    mixer: TimelineMixer,
    /// Active and scheduled song tracks by public channel.
    tracks: BTreeMap<SongChannel, Track>,
    /// Active effect voices by public channel.
    effects: BTreeMap<EffectChannel, Effect>,
    /// Wrapping frame position of the next output block.
    output_frame: u32,
}

impl Mixer {
    /// Create an empty mixer at the plugin's output sample rate.
    fn new() -> Result<Self, String> {
        Ok(Self {
            mixer: TimelineMixer::new(SampleRate::from_hz(RATE)).map_err(|e| e.to_string())?,
            tracks: BTreeMap::new(),
            effects: BTreeMap::new(),
            output_frame: 0,
        })
    }

    /// Apply a control command and return its event or target-specific failure.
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
            Command::StartEffect(id, ..) | Command::StartConfiguredEffect(id, ..) => {
                CommandChannel::Effect(*id, EffectOperation::Create)
            }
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
                    self.start_effect(id, voice, gain)
                }
                Command::StartConfiguredEffect(id, config, gain) => {
                    if self.effects.contains_key(&id) {
                        return Err("effect channel already exists".into());
                    }
                    let voice = EffectVoice::from_config(config).map_err(|e| e.to_string())?;
                    self.start_effect(id, voice, gain)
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

    fn start_effect(
        &mut self,
        id: EffectChannel,
        voice: EffectVoice,
        gain: f32,
    ) -> Result<PlaybackEvent, String> {
        let channel = self.mixer.add_channel(gain).map_err(|e| e.to_string())?;
        self.effects.insert(id, Effect { channel, voice });
        Ok(PlaybackEvent::EffectStarted(id))
    }

    /// Prepare a song and report its immediate start frame.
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

    /// Construct, configure, and register a song for immediate or scheduled playback.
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

    /// Replace pending gain automation with a transition at the current position.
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

    /// Mix one output block and collect song and effect lifecycle events.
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

/// Processes commands and renders mixed PCM on the dedicated worker thread.
pub(crate) struct Worker {
    /// Incoming control commands.
    commands: Receiver<Command>,
    /// Outgoing asynchronous playback events.
    events: Sender<PlaybackEvent>,
    /// Direct subscribers, independent of Bevy message dispatch.
    subscribers: Arc<Mutex<Vec<Sender<PlaybackEvent>>>>,
    /// Counters shared with output and clock observation.
    metrics: Arc<StreamMetrics>,
    /// Cooperative shutdown flag used by Web output and tests.
    #[cfg(any(test, target_arch = "wasm32"))]
    shutdown: Arc<AtomicBool>,
}

impl Worker {
    /// Return the counters shared with output consumers.
    pub(crate) fn metrics(&self) -> Arc<StreamMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Return the cooperative Web worker shutdown flag.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    /// Render to the native PCM channel while handling output backpressure.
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
            self.emit(PlaybackEvent::Error {
                channel: None,
                operation: None,
                message: message.clone(),
            });
            let _ = output.send(Err(message));
        }
    }

    /// Render to the Web PCM ring while handling output backpressure.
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
            self.emit(PlaybackEvent::Error {
                channel: None,
                operation: None,
                message,
            });
        }
    }

    /// Broadcast a worker event without depending on Bevy's update schedule.
    fn emit(&self, event: PlaybackEvent) -> bool {
        let Ok(mut subscribers) = self.subscribers.lock() else {
            let _ = self.events.send(PlaybackEvent::Error {
                channel: None,
                operation: None,
                message: "Playback event subscriber state was poisoned".into(),
            });
            return false;
        };
        subscribers.retain(|subscriber| subscriber.send(event.clone()).is_ok());
        self.events.send(event).is_ok()
    }

    /// Apply a command and send its success or target-specific error event.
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
        self.emit(event)
    }

    /// Alternate bounded command processing with rendering and output delivery.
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
                if !self.emit(event) {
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
mod tests {
    //! Playback mixer, command handling, and worker tests.

    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    use chipstream::audio::Gain;
    use chipstream::sequencer::{Chip, Instance, PlaybackOptions, VgmSequencerOptions};
    use soundlog::chip::{PsgSpec, Ym2151Spec, state::Ym2151State};

    use crate::effect::tests as beep;

    const VGM: &[u8] = include_bytes!("../assets/vgm/ym2151_a4.vgm");
    #[cfg(feature = "mdx")]
    const MDX: &[u8] = include_bytes!("../assets/mdx/mdx_fm_loop.mdx");
    #[cfg(feature = "mdx")]
    const PDX: &[u8] = include_bytes!("../assets/mdx/mdx_fm_loop.pdx");

    #[test]
    fn song_controller_receives_events_without_bevy_updates() {
        let (mut control, worker) = Chipstream::new();
        let background = control.song_controller();
        let first = background.subscribe().unwrap();
        let second = background.subscribe().unwrap();
        let song = ChipSong::vgm(VGM);
        let immediate = control.play(&song, 0.5).unwrap();
        let scheduled = background
            .schedule_configured_with_factories(&song, 0.5, 37, |_| {}, |_| Ok(()))
            .unwrap();
        assert_ne!(immediate, scheduled);

        let (producer, _consumer) = rtrb::RingBuffer::new(CHUNK * 4);
        let thread = thread::spawn(move || worker.run_web(producer));
        for receiver in [&first, &second] {
            let mut saw_immediate = false;
            let mut saw_scheduled = false;
            let mut saw_start = false;
            while !(saw_immediate && saw_scheduled && saw_start) {
                match receiver.0.recv_timeout(Duration::from_secs(5)).unwrap() {
                    PlaybackEvent::Started { channel, .. } if channel == immediate => {
                        saw_immediate = true;
                    }
                    PlaybackEvent::Scheduled(channel) if channel == scheduled => {
                        saw_scheduled = true;
                    }
                    PlaybackEvent::Started { channel, frame } if channel == scheduled => {
                        assert_eq!(frame, 37);
                        saw_start = true;
                    }
                    PlaybackEvent::Error { message, .. } => panic!("{message}"),
                    _ => {}
                }
            }
        }
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::Started { channel, .. }) if channel == immediate
        ));
        drop(control);
        thread.join().unwrap();
        loop {
            match first.try_recv() {
                Ok(Some(_)) => {}
                Err(ControlError::WorkerDisconnected) => break,
                _ => panic!("worker event stream remained open after shutdown"),
            }
        }
        assert!(matches!(
            background.subscribe(),
            Err(ControlError::WorkerDisconnected)
        ));
    }

    #[test]
    fn song_controller_allocates_unique_ids_and_preserves_ids_on_queue_full() {
        let (control, worker) = Chipstream::new();
        let background = control.song_controller();
        let a = background.clone();
        let b = background.clone();
        let spawn = |controller: SongController| {
            thread::spawn(move || {
                let song = ChipSong::vgm(VGM);
                (0..10)
                    .map(|_| {
                        for _ in 0..10_000 {
                            match controller.play_configured_with_factories(
                                &song,
                                0.5,
                                |_| {},
                                |_| Ok(()),
                            ) {
                                Ok(id) => return id,
                                Err(ControlError::ControlStateBusy) => thread::yield_now(),
                                Err(error) => panic!("{error}"),
                            }
                        }
                        panic!("control remained busy")
                    })
                    .collect::<Vec<_>>()
            })
        };
        let one = spawn(a);
        let two = spawn(b);
        let mut ids = one.join().unwrap();
        ids.extend(two.join().unwrap());
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 20);
        for _ in 0..12 {
            background.stop(ids[0]).unwrap();
        }
        let song = ChipSong::vgm(VGM);
        assert!(matches!(
            background.play_configured_with_factories(&song, 0.5, |_| {}, |_| Ok(())),
            Err(ControlError::QueueFull)
        ));
        worker.commands.try_recv().unwrap();
        let next = background
            .play_configured_with_factories(&song, 0.5, |_| {}, |_| Ok(()))
            .unwrap();
        assert_eq!(next, SongChannel(20));
    }

    #[test]
    fn shared_control_contention_returns_without_blocking() {
        let (mut control, worker) = Chipstream::new();
        let background = control.song_controller();
        let lock = Arc::clone(&control.next_id);
        let guard = lock.lock().unwrap();
        assert!(matches!(
            control.play(&ChipSong::vgm(VGM), 0.5),
            Err(ControlError::ControlStateBusy)
        ));
        drop(guard);
        let subscribers = worker.subscribers.lock().unwrap();
        assert!(matches!(
            background.subscribe(),
            Err(ControlError::ControlStateBusy)
        ));
        drop(subscribers);
        assert!(background.subscribe().is_ok());
    }

    #[test]
    fn song_controller_reports_worker_schedule_errors() {
        let (control, worker) = Chipstream::new();
        let background = control.song_controller();
        let receiver = background.subscribe().unwrap();
        let channel = background
            .schedule_configured_with_factories(&ChipSong::vgm(VGM), 0.5, 0, |_| {}, |_| Ok(()))
            .unwrap();
        let (producer, _consumer) = rtrb::RingBuffer::new(CHUNK * 4);
        let thread = thread::spawn(move || worker.run_web(producer));
        let event = receiver.0.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            event,
            PlaybackEvent::Error {
                channel: Some(id),
                operation: Some(SongOperation::Schedule),
                ..
            } if id == channel
        ));
        assert!(matches!(
            control.try_event(),
            Ok(Some(PlaybackEvent::Error { .. }))
        ));
        drop(control);
        thread.join().unwrap();
    }

    #[test]
    fn worker_events_are_broadcast_to_independent_bevy_readers() {
        use bevy::prelude::*;

        #[derive(Resource, Default)]
        struct Received {
            first: Vec<(SongChannel, u32)>,
            second: Vec<(SongChannel, u32)>,
            errors: usize,
        }

        fn first(mut events: MessageReader<PlaybackEvent>, mut received: ResMut<Received>) {
            for event in events.read() {
                match event {
                    PlaybackEvent::Started { channel, frame } => {
                        received.first.push((*channel, *frame))
                    }
                    PlaybackEvent::Error { channel: None, .. } => received.errors += 1,
                    _ => {}
                }
            }
        }

        fn second(mut events: MessageReader<PlaybackEvent>, mut received: ResMut<Received>) {
            for event in events.read() {
                if let PlaybackEvent::Started { channel, frame } = event {
                    received.second.push((*channel, *frame));
                }
            }
        }

        let (control, worker) = Chipstream::new();
        worker
            .events
            .send(PlaybackEvent::Started {
                channel: SongChannel(3),
                frame: 42,
            })
            .unwrap();
        drop(worker);
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(control)
            .init_resource::<Received>()
            .add_message::<PlaybackEvent>()
            .add_systems(PreUpdate, crate::dispatch_events)
            .add_systems(Update, (first, second));
        app.update();
        app.update();
        let received = app.world().resource::<Received>();
        assert_eq!(received.first, [(SongChannel(3), 42)]);
        assert_eq!(received.second, received.first);
        assert_eq!(received.errors, 1);
    }

    fn effect_writes(writes: Vec<(u32, Ym2151Spec)>) -> Vec<(u32, ChipRegisterWrite)> {
        writes
            .into_iter()
            .map(|(offset, write)| (offset, ChipRegisterWrite::Ym2151(write)))
            .collect()
    }

    #[test]
    fn configured_effect_creation_reports_worker_results() {
        use crate::{Ym2413EffectConfig, Ym2413Variant};

        let (mut control, worker) = Chipstream::new();
        let mut mixer = Mixer::new().unwrap();
        let config = Ym2413EffectConfig {
            clock: 3_579_545,
            variant: Ym2413Variant::Vrc7,
        };
        assert_eq!(
            control.create_effect_with_config(config, f32::NAN),
            Err(ControlError::InvalidGain)
        );
        let valid = control.create_effect_with_config(config, 0.25).unwrap();
        let invalid = control
            .create_effect_with_config(Ym2413EffectConfig { clock: 0, ..config }, 0.25)
            .unwrap();
        for _ in 0..2 {
            let command = worker.commands.try_recv().unwrap();
            assert!(worker.apply_command(&mut mixer, command));
        }
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::EffectStarted(channel)) if channel == valid
        ));
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::EffectError {
                channel,
                operation: Some(EffectOperation::Create),
                ..
            }) if channel == invalid
        ));
        assert!(mixer.effects.contains_key(&valid));
        assert!(!mixer.effects.contains_key(&invalid));
    }

    #[cfg(feature = "gb_dmg")]
    #[test]
    fn effect_render_limit_removes_only_the_failed_channel() {
        let mut mixer = Mixer::new().unwrap();
        let failed = EffectChannel(0);
        let valid = EffectChannel(1);
        mixer
            .apply(Command::StartEffect(failed, Chip::GbDmg, u32::MAX / 2, 1.0))
            .unwrap();
        mixer
            .apply(Command::StartEffect(valid, Chip::Ym2151, 3_579_545, 1.0))
            .unwrap();

        let (_, events) = mixer.render().unwrap();
        assert!(matches!(
            events.as_slice(),
            [PlaybackEvent::EffectError { channel, operation: None, message }]
                if *channel == failed && message.contains("FixedRateClockTicksPerOperation")
        ));
        assert!(!mixer.effects.contains_key(&failed));
        assert!(mixer.effects.contains_key(&valid));
        assert!(mixer.render().unwrap().1.is_empty());
    }

    #[test]
    fn effect_write_limit_is_checked_before_enqueue_and_on_worker() {
        let (control, worker) = Chipstream::new();
        let channel = EffectChannel(0);
        let writes =
            vec![(10_000, ChipRegisterWrite::Psg(PsgSpec { value: 1 })); MAX_PENDING_EFFECT_WRITES];
        let mut excessive = writes.clone();
        excessive.push((0, ChipRegisterWrite::Psg(PsgSpec { value: 2 })));
        assert_eq!(
            control.write_effect(channel, excessive.clone()),
            Err(ControlError::TooManyEffectWrites)
        );
        assert_eq!(
            control.replace_effect_writes(channel, excessive),
            Err(ControlError::TooManyEffectWrites)
        );
        assert!(matches!(
            worker.commands.try_recv(),
            Err(TryRecvError::Empty)
        ));
        control.write_effect(channel, writes.clone()).unwrap();
        assert!(matches!(
            worker.commands.try_recv(),
            Ok(Command::EffectWrites(_, _))
        ));

        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartEffect(channel, Chip::Ym2151, 3_072_000, 1.0))
            .unwrap();
        let writes = vec![
            (
                10_000,
                ChipRegisterWrite::Ym2151(Ym2151Spec {
                    register: 0x08,
                    value: 0
                })
            );
            MAX_PENDING_EFFECT_WRITES - 1
        ];
        mixer.apply(Command::EffectWrites(channel, writes)).unwrap();
        let more = vec![
            (
                10_000,
                ChipRegisterWrite::Ym2151(Ym2151Spec {
                    register: 0x08,
                    value: 0
                })
            );
            2
        ];
        assert!(worker.apply_command(&mut mixer, Command::EffectWrites(channel, more)));
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectError { channel: id, operation: Some(EffectOperation::Write), message }) if id == channel && message.contains("limit"))
        );
        let one = vec![(
            10_000,
            ChipRegisterWrite::Ym2151(Ym2151Spec {
                register: 0x08,
                value: 0,
            }),
        )];
        assert!(
            matches!(mixer.apply(Command::EffectWrites(channel, one)), Ok(PlaybackEvent::EffectWritesScheduled(id)) if id == channel)
        );
    }

    #[test]
    fn command_errors_identify_the_failed_song_operation() {
        let (control, worker) = Chipstream::new();
        let channel = SongChannel(42);
        let incoming = SongChannel(43);
        control.pause(channel).unwrap();
        control.resume(channel).unwrap();
        control.request_position(channel).unwrap();
        control.set_gain(channel, 0.5, 0).unwrap();
        control.stop(channel).unwrap();
        control.crossfade(channel, incoming, 0.5, 0).unwrap();
        control
            .crossfade_and_stop(channel, incoming, 0.5, 0)
            .unwrap();
        let mut mixer = Mixer::new().unwrap();
        for operation in [
            SongOperation::Pause,
            SongOperation::Resume,
            SongOperation::RequestPosition,
            SongOperation::SetGain,
            SongOperation::Stop,
            SongOperation::Crossfade {
                incoming,
                stop_outgoing: false,
            },
            SongOperation::Crossfade {
                incoming,
                stop_outgoing: true,
            },
        ] {
            assert!(worker.apply_command(&mut mixer, worker.commands.try_recv().unwrap()));
            assert!(matches!(
                control.try_event().unwrap(),
                Some(PlaybackEvent::Error {
                    channel: Some(failed),
                    operation: Some(failed_operation),
                    ..
                }) if failed == channel && failed_operation == operation
            ));
        }
    }

    #[test]
    fn command_errors_identify_the_failed_effect_operation() {
        let (control, worker) = Chipstream::new();
        let channel = EffectChannel(42);
        control.write_effect(channel, Vec::new()).unwrap();
        control.replace_effect_writes(channel, Vec::new()).unwrap();
        control.set_effect_gain(channel, 0.5, 0).unwrap();
        control.stop_effect(channel).unwrap();
        let mut mixer = Mixer::new().unwrap();
        for operation in [
            EffectOperation::Write,
            EffectOperation::ReplaceWrites,
            EffectOperation::SetGain,
            EffectOperation::Stop,
        ] {
            assert!(worker.apply_command(&mut mixer, worker.commands.try_recv().unwrap()));
            assert!(matches!(
                control.try_event().unwrap(),
                Some(PlaybackEvent::EffectError {
                    channel: failed,
                    operation: Some(failed_operation),
                    ..
                }) if failed == channel && failed_operation == operation
            ));
        }
    }

    #[test]
    fn scheduled_song_errors_identify_the_schedule_operation() {
        let (mut control, worker) = Chipstream::new();
        let channel = control.schedule(&ChipSong::vgm(VGM), 0.5, 0).unwrap();
        let mut mixer = Mixer::new().unwrap();
        assert!(worker.apply_command(&mut mixer, worker.commands.try_recv().unwrap()));
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::Error {
                channel: Some(failed),
                operation: Some(SongOperation::Schedule),
                ..
            }) if failed == channel
        ));
    }

    #[test]
    fn immediate_song_start_reports_mixer_frame() {
        let mut mixer = Mixer::new().unwrap();
        mixer.output_frame = u32::MAX - 10;
        assert!(matches!(
            mixer.apply(Command::Start(SongChannel(4), ChipSong::vgm(VGM).0, 0.5)),
            Ok(PlaybackEvent::Started { channel: SongChannel(4), frame }) if frame == u32::MAX - 10
        ));
    }

    #[test]
    fn schedule_queues_a_song_for_the_requested_frame() {
        let (mut control, worker) = Chipstream::new();
        let song = ChipSong::vgm(VGM);
        assert!(matches!(
            control.schedule(&song, f32::NAN, 1),
            Err(ControlError::InvalidGain)
        ));
        let channel = control.schedule(&song, 0.5, 37).unwrap();
        let mut mixer = Mixer::new().unwrap();
        assert!(
            matches!(mixer.apply(worker.commands.try_recv().unwrap()), Ok(PlaybackEvent::Scheduled(id)) if id == channel)
        );
        let (_, events) = mixer.render().unwrap();
        assert!(events.iter().any(
            |event| matches!(event, PlaybackEvent::Started { channel: id, frame: 37 } if *id == channel)
        ));
    }

    #[cfg(any(feature = "xgm", feature = "s98"))]
    fn assert_format_song_plays(song: ChipSong, expected_chip: Chip) {
        let mut mixer = Mixer::new().unwrap();
        let channel = SongChannel(0);
        let configured = Arc::new(AtomicUsize::new(0));
        let invoked = configured.clone();
        let writes = Arc::new(AtomicUsize::new(0));
        let observed = writes.clone();
        mixer
            .apply(Command::StartWithFactories(
                channel,
                song.0,
                1.0,
                Box::new(move |_| {
                    invoked.fetch_add(1, Ordering::Relaxed);
                }),
                Box::new(move |sequencer| {
                    assert!(
                        sequencer
                            .chip_instances()
                            .contains(&(expected_chip.clone(), Instance::Primary))
                    );
                    match expected_chip {
                        Chip::Sn76489 => {
                            sequencer.on_write(move |_, _: soundlog::chip::PsgSpec, _, _| {
                                observed.fetch_add(1, Ordering::Relaxed);
                            })?
                        }
                        Chip::Ym2151 => sequencer.on_write(move |_, _: Ym2151Spec, _, _| {
                            observed.fetch_add(1, Ordering::Relaxed);
                        })?,
                        _ => {}
                    }
                    sequencer.set_chip_gain(expected_chip, Instance::Primary, 1.0)?;
                    Ok(())
                }),
            ))
            .unwrap();
        assert_eq!(configured.load(Ordering::Relaxed), 1);
        let mut peak = 0.0_f32;
        for _ in 0..4 {
            for sample in mixer.render().unwrap().0.frames().iter().flatten() {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak > 0.001, "song did not produce audio");
        assert!(writes.load(Ordering::Relaxed) > 0);
        let result = mixer
            .apply(Command::SequencerOperation(
                channel,
                SequencerOperationId(0),
                Box::new(|sequencer| {
                    assert!(sequencer.position_frames() > 0);
                    Ok(())
                }),
            ))
            .unwrap();
        assert!(matches!(
            result,
            PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. }
        ));
    }

    #[cfg(any(feature = "xgm", feature = "s98"))]
    fn assert_format_uses_factories(song: ChipSong, chip: Chip) {
        let mut mixer = Mixer::new().unwrap();
        let called = Arc::new(AtomicUsize::new(0));
        let seen = called.clone();
        let error = mixer.apply(Command::StartWithFactories(
            SongChannel(0),
            song.0,
            1.0,
            Box::new(move |factories| {
                factories.register(chip.clone(), move |_| {
                    seen.fetch_add(1, Ordering::Relaxed);
                    Err(chipstream::chip::ChipError::UnsupportedChip(chip.clone()))
                });
            }),
            Box::new(|_| panic!("configuration must not run after factory failure")),
        ));
        assert!(matches!(
            error,
            Err((
                CommandChannel::Song(SongChannel(0), Some(SongOperation::Play)),
                _
            ))
        ));
        assert_eq!(called.load(Ordering::Relaxed), 1);
    }

    #[cfg(feature = "xgm")]
    #[test]
    fn xgm_pcm_sample_plays() {
        use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.set_sample(1, &[0x40; 512]).unwrap();
        builder.add_track(XgmTrack {
            commands: vec![
                XgmCommand::Pcm {
                    channel: 0,
                    priority: 0,
                    sample_id: 1,
                },
                XgmCommand::Frame,
                XgmCommand::Frame,
                XgmCommand::End,
            ],
            gd3: None,
        });
        let bytes = builder.finalize().unwrap().to_bytes().unwrap();
        let mut sequencer = Sequencer::new(ChipSong::xgm(bytes).0).unwrap();
        let mut peak = 0.0_f32;
        for _ in 0..4 {
            for sample in sequencer
                .render()
                .unwrap()
                .unwrap()
                .frames()
                .iter()
                .flatten()
            {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak > 0.001, "XGM PCM did not produce audio");
    }

    #[cfg(feature = "xgm")]
    #[test]
    fn xgm_song_plays_and_honors_track_option() {
        use chipstream::sequencer::XgmSequencerOptions;

        let bytes = crate::song::tests::xgm_fixture();
        assert_format_song_plays(ChipSong::xgm(bytes.clone()), Chip::Sn76489);
        assert_format_uses_factories(ChipSong::xgm(bytes.clone()), Chip::Sn76489);
        let options = XgmSequencerOptions {
            track: 1,
            ..Default::default()
        };
        assert!(Sequencer::new(ChipSong::xgm_with_options(bytes, options).0).is_err());
    }

    #[cfg(feature = "s98")]
    #[test]
    fn s98_song_plays_and_honors_command_limit() {
        use chipstream::sequencer::S98SequencerOptions;

        let bytes = crate::song::tests::s98_fixture();
        assert_format_song_plays(ChipSong::s98(bytes.clone()), Chip::Ym2151);
        assert_format_uses_factories(ChipSong::s98(bytes.clone()), Chip::Ym2151);
        let options = S98SequencerOptions {
            work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
                max_burst: 0,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut sequencer = Sequencer::new(ChipSong::s98_with_options(bytes, options).0).unwrap();
        assert!(sequencer.render().is_err());
    }

    #[cfg(feature = "s98")]
    #[test]
    fn song_render_errors_have_no_command_operation() {
        use chipstream::sequencer::S98SequencerOptions;

        let song = ChipSong::s98_with_options(
            crate::song::tests::s98_fixture(),
            S98SequencerOptions {
                work_limits: Some(soundlog::stream_budget::StreamWorkLimits {
                    max_burst: 0,
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let channel = SongChannel(0);
        let mut mixer = Mixer::new().unwrap();
        mixer.apply(Command::Start(channel, song.0, 0.5)).unwrap();
        let (_, events) = mixer.render().unwrap();
        assert!(
            matches!(events.as_slice(), [PlaybackEvent::Error { channel: Some(failed), operation: None, .. }] if *failed == channel)
        );
    }

    #[cfg(any(feature = "xgm", feature = "s98"))]
    #[test]
    fn malformed_format_songs_report_worker_errors() {
        let (mut control, worker) = Chipstream::new();
        #[cfg(feature = "xgm")]
        let xgm = control.play(&ChipSong::xgm(&b"bad"[..]), 1.0).unwrap();
        #[cfg(feature = "s98")]
        let s98 = control.play(&ChipSong::s98(&b"bad"[..]), 1.0).unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        #[cfg(feature = "xgm")]
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::Error { channel: Some(id), .. }) if id == xgm
        ));
        #[cfg(feature = "s98")]
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::Error { channel: Some(id), .. }) if id == s98
        ));
        drop(rx);
        handle.join().unwrap();
    }

    #[cfg(feature = "mdx")]
    #[test]
    fn mdx_song_options_control_looping_and_fadeout() {
        use crate::MdxSequencerOptions;

        let options = MdxSequencerOptions {
            playback: PlaybackOptions {
                loop_count: Some(2),
                fadeout: Some(Duration::from_millis(50)),
                ..Default::default()
            },
            ..Default::default()
        };
        let song = ChipSong::mdx_with_options(MDX, None, options);
        let mut actual = Sequencer::new(song.0.clone()).unwrap();
        let mut expected =
            MdxSequencer::from_mdx(MDX.to_vec(), None, RATE, CHUNK, options).unwrap();
        let mut default = Sequencer::new(ChipSong::mdx(MDX, None).0).unwrap();
        let mut frames = 0;
        let mut default_frames = 0;
        loop {
            match (actual.render().unwrap(), expected.render().unwrap()) {
                (Some(actual), Some(expected)) => {
                    assert_eq!(actual.frames(), expected.frames());
                    frames += actual.frames().len();
                    assert!(frames < RATE as usize * 60, "configured song did not end");
                }
                (None, None) => break,
                _ => panic!("configured playback ended at a different time"),
            }
        }
        while let Some(block) = default.render().unwrap() {
            default_frames += block.frames().len();
            assert!(
                default_frames < RATE as usize * 60,
                "default song did not end"
            );
        }
        assert!(frames > default_frames);

        let mut replay = Sequencer::new(song.0).unwrap();
        assert!(replay.render().unwrap().is_some());
    }

    #[test]
    fn vgm_song_options_control_looping_and_fadeout() {
        let mut data = VGM.to_vec();
        let loop_offset = 0x34 + u32::from_le_bytes(data[0x34..0x38].try_into().unwrap()) - 0x1c;
        data[0x1c..0x20].copy_from_slice(&loop_offset.to_le_bytes());
        data[0x7e] = 0xff;
        let options = VgmSequencerOptions {
            playback: PlaybackOptions {
                loop_count: Some(2),
                fadeout: Some(Duration::from_secs(2)),
                ..Default::default()
            },
            loop_base: Some(0),
            ..Default::default()
        };
        let mut actual =
            Sequencer::new(ChipSong::vgm_with_options(data.clone(), options).0).unwrap();
        let mut expected = VgmSequencer::from_vgm(data, RATE, CHUNK, options).unwrap();
        let mut frames = 0;
        loop {
            match (actual.render().unwrap(), expected.render().unwrap()) {
                (Some(actual), Some(expected)) => {
                    assert_eq!(actual.frames(), expected.frames());
                    frames += actual.frames().len();
                }
                (None, None) => break,
                _ => panic!("configured playback ended at a different time"),
            }
        }
        assert!((RATE as usize * 3..RATE as usize * 31 / 10).contains(&frames));
    }

    #[test]
    fn worker_renders_between_continuously_replenished_commands() {
        fn replenishing_command(
            sender: Sender<Command>,
            channel: SongChannel,
            remaining: usize,
            processed: Arc<AtomicUsize>,
        ) -> Command {
            Command::SequencerOperation(
                channel,
                SequencerOperationId(remaining as u32),
                Box::new(move |_| {
                    processed.fetch_add(1, Ordering::SeqCst);
                    if remaining > 1 {
                        sender
                            .try_send(replenishing_command(
                                sender.clone(),
                                channel,
                                remaining - 1,
                                processed,
                            ))
                            .unwrap();
                    }
                    Ok(())
                }),
            )
        }

        let (mut control, worker) = Chipstream::new();
        let channel = control.play(&ChipSong::vgm(VGM), 0.5).unwrap();
        let processed = Arc::new(AtomicUsize::new(0));
        control
            .commands
            .try_send(replenishing_command(
                control.commands.clone(),
                channel,
                64,
                processed.clone(),
            ))
            .unwrap();
        let mut counts = Vec::new();
        worker
            .run_inner(|_, mixer| {
                counts.push((mixer.output_frame, processed.load(Ordering::SeqCst)));
                counts.len() < 3
            })
            .unwrap();
        assert_eq!(
            counts,
            [
                (CHUNK as u32, 31),
                (2 * CHUNK as u32, 63),
                (3 * CHUNK as u32, 64)
            ]
        );
    }

    #[test]
    fn native_worker_processes_commands_while_output_is_blocked() {
        let (mut control, worker) = Chipstream::new();
        let metrics = worker.metrics();
        let channel = control.play(&ChipSong::vgm(VGM), 0.5).unwrap();
        let mut expected = Mixer::new().unwrap();
        expected
            .apply(Command::Start(channel, ChipSong::vgm(VGM).0, 0.5))
            .unwrap();
        let expected_block = expected.render().unwrap().0;
        let (output, receiver) = crossbeam_channel::bounded(0);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            worker.run(output);
            done.send(()).unwrap();
        });

        assert!(matches!(
            control.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Started { channel: started, .. } if started == channel
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while metrics.snapshot().generated < CHUNK as u32 && std::time::Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(metrics.snapshot().generated, CHUNK as u32);
        control.pause(channel).unwrap();
        assert!(matches!(
            control.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Paused { channel: paused, frame, position }
                if paused == channel && frame == CHUNK as u32 && position == CHUNK as u64
        ));
        control.request_position(channel).unwrap();
        assert!(matches!(
            control.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Position { channel: current, frame, position, state: SongPlaybackState::Paused }
                if current == channel && frame == CHUNK as u32 && position == CHUNK as u64
        ));
        assert_eq!(
            receiver
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .frames(),
            expected_block.frames()
        );
        let paused_block = receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(
            paused_block
                .frames()
                .iter()
                .all(|frame| *frame == [0.0, 0.0])
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while metrics.snapshot().generated < (3 * CHUNK) as u32
            && std::time::Instant::now() < deadline
        {
            thread::yield_now();
        }
        assert_eq!(metrics.snapshot().generated, (3 * CHUNK) as u32);
        control.resume(channel).unwrap();
        assert!(matches!(
            control.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Resumed { channel: resumed, frame, position }
                if resumed == channel && frame == (3 * CHUNK) as u32 && position == CHUNK as u64
        ));
        let pending_block = receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(
            pending_block
                .frames()
                .iter()
                .all(|frame| *frame == [0.0, 0.0])
        );
        let resumed_block = receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(
            resumed_block.frames(),
            expected.render().unwrap().0.frames()
        );
        drop(control);
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(receiver);
    }

    #[test]
    fn web_worker_processes_commands_while_output_is_blocked() {
        let (mut control, worker) = Chipstream::new();
        let metrics = worker.metrics();
        let channel = control.play(&ChipSong::vgm(VGM), 0.5).unwrap();
        let mut expected = Mixer::new().unwrap();
        expected
            .apply(Command::Start(channel, ChipSong::vgm(VGM).0, 0.5))
            .unwrap();
        let expected_block = expected.render().unwrap().0;
        let (producer, mut consumer) = rtrb::RingBuffer::new(1);
        let (done, finished) = mpsc::channel();
        thread::spawn(move || {
            worker.run_web(producer);
            done.send(()).unwrap();
        });

        assert!(matches!(
            control.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Started { channel: started, .. } if started == channel
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while (metrics.snapshot().generated < CHUNK as u32 || consumer.slots() == 0)
            && std::time::Instant::now() < deadline
        {
            thread::yield_now();
        }
        assert_eq!(metrics.snapshot().generated, CHUNK as u32);
        assert_eq!(consumer.slots(), 1);
        control.pause(channel).unwrap();
        assert!(matches!(
            control.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Paused { channel: paused, frame, position }
                if paused == channel && frame == CHUNK as u32 && position == CHUNK as u64
        ));
        control.request_position(channel).unwrap();
        assert!(matches!(
            control.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Position { channel: current, frame, position, state: SongPlaybackState::Paused }
                if current == channel && frame == CHUNK as u32 && position == CHUNK as u64
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        for frame in expected_block.frames() {
            loop {
                if let Ok(actual) = consumer.pop() {
                    assert_eq!(actual, *frame);
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                thread::yield_now();
            }
        }
        loop {
            if let Ok(frame) = consumer.pop() {
                assert_eq!(frame, [0.0, 0.0]);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        drop(control);
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn web_worker_delivers_audio_and_exits_when_control_is_dropped() {
        let (mut control, worker) = Chipstream::new();
        control.play(&ChipSong::vgm(VGM), 0.5).unwrap();
        let metrics = worker.metrics();
        let (producer, consumer) = rtrb::RingBuffer::new(CHUNK * 4);
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut decoder = crate::web_output::WebDecoder::new(consumer, metrics.clone(), stopped);
        let (done_tx, done_rx) = mpsc::channel();
        thread::spawn(move || {
            worker.run_web(producer);
            done_tx.send(()).unwrap();
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut peak = 0.0_f32;
        while peak < 0.001 && std::time::Instant::now() < deadline {
            let mut output = [0.0; CHUNK * 2];
            decoder.fill(&mut output);
            for sample in output {
                peak = peak.max(sample.abs());
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(peak >= 0.001, "worker did not produce audible PCM");
        assert!(metrics.consumed() > 0);

        thread::sleep(Duration::from_millis(40));
        drop(control);
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn configured_song_reports_wrapping_mixer_origin() {
        let mut mixer = Mixer::new().unwrap();
        mixer.output_frame = u32::MAX - 127;
        mixer.render().unwrap();

        let (sender, receiver) = mpsc::channel();
        mixer
            .apply(Command::StartConfigured(
                SongChannel(0),
                ChipSong::vgm(VGM).0,
                1.0,
                Box::new(move |sequencer| {
                    sender.send(sequencer.output_frame())?;
                    Ok(())
                }),
            ))
            .unwrap();
        assert_eq!(receiver.recv().unwrap(), 128);

        mixer.render().unwrap();
        let (sender, receiver) = mpsc::channel();
        mixer
            .apply(Command::SequencerOperation(
                SongChannel(0),
                SequencerOperationId(0),
                Box::new(move |sequencer| {
                    sender.send(sequencer.output_frame())?;
                    Ok(())
                }),
            ))
            .unwrap();
        assert_eq!(receiver.recv().unwrap(), 384);
    }

    #[test]
    fn scheduled_song_starts_on_exact_frame_and_retains_its_first_samples() {
        let mut baseline = Mixer::new().unwrap();
        baseline
            .apply(Command::Start(SongChannel(0), ChipSong::vgm(VGM).0, 1.0))
            .unwrap();
        let mut expected = Vec::new();
        for _ in 0..4 {
            expected.extend_from_slice(baseline.render().unwrap().0.frames());
        }

        let mut mixer = Mixer::new().unwrap();
        mixer.output_frame = u32::MAX - 100;
        let frame = mixer.output_frame.wrapping_add(CHUNK as u32 + 37);
        let (sender, receiver) = mpsc::channel();
        let result = mixer
            .apply(Command::ScheduleWithFactories(
                SongChannel(1),
                ChipSong::vgm(VGM).0,
                1.0,
                frame,
                Box::new(|_| {}),
                Box::new(move |sequencer| {
                    sender.send(sequencer.output_frame())?;
                    Ok(())
                }),
            ))
            .unwrap();
        assert!(matches!(result, PlaybackEvent::Scheduled(SongChannel(1))));
        assert_eq!(receiver.recv().unwrap(), frame);
        let mut actual = Vec::new();
        let mut starts = 0;
        for _ in 0..5 {
            let (block, events) = mixer.render().unwrap();
            actual.extend_from_slice(block.frames());
            starts += events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::Started { channel: SongChannel(1), frame: actual } if *actual == frame))
                .count();
        }
        let delay = CHUNK + 37;
        assert!(actual[..delay].iter().all(|frame| *frame == [0.0; 2]));
        assert_eq!(&actual[delay..], &expected[..actual.len() - delay]);
        assert_eq!(starts, 1);
    }

    #[test]
    fn paused_song_preserves_pending_samples_and_resumes_at_same_position() {
        let mut baseline = Mixer::new().unwrap();
        baseline
            .apply(Command::Start(SongChannel(0), ChipSong::vgm(VGM).0, 1.0))
            .unwrap();
        let mut expected = Vec::new();
        for _ in 0..2 {
            expected.extend_from_slice(baseline.render().unwrap().0.frames());
        }

        let mut mixer = Mixer::new().unwrap();
        let channel = SongChannel(1);
        mixer
            .apply(Command::ScheduleWithFactories(
                channel,
                ChipSong::vgm(VGM).0,
                1.0,
                37,
                Box::new(|_| {}),
                Box::new(|_| Ok(())),
            ))
            .unwrap();
        assert!(
            matches!(mixer.apply(Command::Position(channel)), Ok(PlaybackEvent::Position { channel: id, frame: 0, position: 0, state: SongPlaybackState::Scheduled }) if id == channel)
        );
        assert!(mixer.apply(Command::Pause(channel)).is_err());
        let first = mixer.render().unwrap().0;
        assert_eq!(&first.frames()[37..], &expected[..CHUNK - 37]);
        assert!(
            matches!(mixer.apply(Command::Pause(channel)), Ok(PlaybackEvent::Paused { channel: id, frame: 256, position: 219 }) if id == channel)
        );
        for _ in 0..2 {
            assert!(
                mixer
                    .render()
                    .unwrap()
                    .0
                    .frames()
                    .iter()
                    .all(|frame| *frame == [0.0; 2])
            );
        }
        assert!(
            matches!(mixer.apply(Command::Position(channel)), Ok(PlaybackEvent::Position { channel: id, frame: 768, position: 219, state: SongPlaybackState::Paused }) if id == channel)
        );
        assert!(
            matches!(mixer.apply(Command::Resume(channel)), Ok(PlaybackEvent::Resumed { channel: id, frame: 768, position: 219 }) if id == channel)
        );
        let resumed = mixer.render().unwrap().0;
        assert_eq!(resumed.frames(), &expected[CHUNK - 37..CHUNK * 2 - 37]);
        assert!(
            matches!(mixer.apply(Command::Position(channel)), Ok(PlaybackEvent::Position { channel: id, frame: 1024, position: 475, state: SongPlaybackState::Playing }) if id == channel)
        );
        mixer.apply(Command::Stop(channel)).unwrap();
        assert!(mixer.apply(Command::Position(channel)).is_err());
    }

    #[test]
    fn paused_song_does_not_block_other_songs_or_scheduled_crossfade_stop() {
        let (mut control, worker) = Chipstream::new();
        let mut mixer = Mixer::new().unwrap();
        let song = ChipSong::vgm(VGM);
        let paused = control.play(&song, 1.0).unwrap();
        let playing = control.play(&song, 1.0).unwrap();
        for _ in 0..2 {
            mixer.apply(worker.commands.try_recv().unwrap()).unwrap();
        }
        control.pause(paused).unwrap();
        mixer.apply(worker.commands.try_recv().unwrap()).unwrap();
        mixer.render().unwrap();
        control.request_position(paused).unwrap();
        control.request_position(playing).unwrap();
        assert!(
            matches!(mixer.apply(worker.commands.try_recv().unwrap()), Ok(PlaybackEvent::Position { channel, position: 0, state: SongPlaybackState::Paused, .. }) if channel == paused)
        );
        assert!(
            matches!(mixer.apply(worker.commands.try_recv().unwrap()), Ok(PlaybackEvent::Position { channel, position, state: SongPlaybackState::Playing, .. }) if channel == playing && position == CHUNK as u64)
        );
        control
            .crossfade_and_stop(paused, playing, 1.0, CHUNK as u32)
            .unwrap();
        mixer.apply(worker.commands.try_recv().unwrap()).unwrap();
        let (_, events) = mixer.render().unwrap();
        assert!(
            events.iter().any(
                |event| matches!(event, PlaybackEvent::Stopped(channel) if *channel == paused)
            )
        );
    }

    #[test]
    fn scheduled_song_can_be_cancelled_and_rejects_missed_deadline() {
        let mut mixer = Mixer::new().unwrap();
        assert!(
            mixer
                .apply(Command::ScheduleWithFactories(
                    SongChannel(0),
                    ChipSong::vgm(VGM).0,
                    1.0,
                    0,
                    Box::new(|_| {}),
                    Box::new(|_| Ok(())),
                ))
                .is_err()
        );
        mixer
            .apply(Command::ScheduleWithFactories(
                SongChannel(0),
                ChipSong::vgm(VGM).0,
                1.0,
                1000,
                Box::new(|_| {}),
                Box::new(|_| Ok(())),
            ))
            .unwrap();
        assert!(matches!(
            mixer.apply(Command::Stop(SongChannel(0))).unwrap(),
            PlaybackEvent::Stopped(SongChannel(0))
        ));
        assert!(
            mixer
                .render()
                .unwrap()
                .0
                .frames()
                .iter()
                .all(|frame| *frame == [0.0; 2])
        );
    }

    #[test]
    fn repeating_song_preserves_exact_gap_and_channel() {
        let mut baseline = Mixer::new().unwrap();
        baseline
            .apply(Command::Start(SongChannel(0), ChipSong::vgm(VGM).0, 1.0))
            .unwrap();
        let mut expected = Vec::new();
        while baseline.tracks.contains_key(&SongChannel(0)) {
            expected.extend_from_slice(baseline.render().unwrap().0.frames());
        }
        let duration = chipstream::sequencer::measure_vgm_duration_frames(
            VGM,
            RATE,
            VgmSequencerOptions::default(),
        )
        .unwrap()
        .finite_frames()
        .unwrap() as usize;
        let gap = 173;
        let (mut control, worker) = Chipstream::new();
        let channel = control
            .play_repeating(&ChipSong::vgm(VGM), 1.0, gap)
            .unwrap();
        let mut mixer = Mixer::new().unwrap();
        assert!(matches!(
            mixer.apply(worker.commands.try_recv().unwrap()).unwrap(),
            PlaybackEvent::Started { channel: started, frame: 0 } if started == channel
        ));
        let mut actual = Vec::new();
        let mut events = Vec::new();
        while actual.len() < duration * 2 + gap as usize {
            let (block, emitted) = mixer.render().unwrap();
            actual.extend_from_slice(block.frames());
            events.extend(emitted);
        }
        assert_eq!(&actual[..duration], &expected[..duration]);
        assert!(
            actual[duration..duration + gap as usize]
                .iter()
                .all(|frame| *frame == [0.0; 2])
        );
        assert_eq!(
            &actual[duration + gap as usize..duration * 2 + gap as usize],
            &expected[..duration]
        );
        assert!(events.iter().any(|event| matches!(
            event,
            PlaybackEvent::Repeated { channel: repeated, frame, .. }
                if *repeated == channel && *frame == (duration + gap as usize) as u32
        )));
    }

    #[test]
    fn repeating_song_pauses_during_music_and_gap() {
        let song = ChipSong::vgm(VGM);
        let duration = chipstream::sequencer::measure_vgm_duration_frames(
            VGM,
            RATE,
            VgmSequencerOptions::default(),
        )
        .unwrap()
        .finite_frames()
        .unwrap();
        let gap = CHUNK as u32 * 3 + 17;
        let channel = SongChannel(0);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartRepeated(channel, song.0, 1.0, gap))
            .unwrap();
        mixer.render().unwrap();
        assert!(matches!(
            mixer.apply(Command::Pause(channel)).unwrap(),
            PlaybackEvent::Paused { position, .. } if position == CHUNK as u64
        ));
        for _ in 0..2 {
            assert!(
                mixer
                    .render()
                    .unwrap()
                    .0
                    .frames()
                    .iter()
                    .all(|frame| *frame == [0.0; 2])
            );
        }
        assert!(matches!(
            mixer.apply(Command::Resume(channel)).unwrap(),
            PlaybackEvent::Resumed { position, .. } if position == CHUNK as u64
        ));
        let first_pause = (2 * CHUNK) as u32;
        while mixer.output_frame < duration + first_pause {
            mixer.render().unwrap();
        }
        let gap_pause_frame = mixer.output_frame;
        assert!(gap_pause_frame < duration + first_pause + gap);
        assert!(matches!(
            mixer.apply(Command::Pause(channel)).unwrap(),
            PlaybackEvent::Paused { position, .. } if position == duration as u64
        ));
        for _ in 0..2 {
            assert!(
                mixer
                    .render()
                    .unwrap()
                    .0
                    .frames()
                    .iter()
                    .all(|frame| *frame == [0.0; 2])
            );
        }
        assert!(matches!(
            mixer.apply(Command::Resume(channel)).unwrap(),
            PlaybackEvent::Resumed { position, .. } if position == duration as u64
        ));
        let expected_frame = duration + gap + (4 * CHUNK) as u32;
        let mut repeated = None;
        while mixer.output_frame <= expected_frame {
            let (_, events) = mixer.render().unwrap();
            for event in events {
                if let PlaybackEvent::Repeated {
                    channel: repeated_channel,
                    frame,
                    position,
                } = event
                {
                    assert_eq!(repeated_channel, channel);
                    repeated = Some((frame, position));
                }
            }
        }
        assert_eq!(repeated, Some((expected_frame, duration as u64)));
        assert!(
            matches!(mixer.apply(Command::Stop(channel)), Ok(PlaybackEvent::Stopped(stopped)) if stopped == channel)
        );
    }

    #[test]
    #[ignore]
    fn benchmark_repeat_initialization() {
        use std::hint::black_box;
        use std::time::Instant;

        for (name, song) in [
            ("VGM", ChipSong::vgm(VGM)),
            #[cfg(feature = "mdx")]
            ("MDX", ChipSong::mdx(MDX, Some(Arc::from(PDX)))),
        ] {
            let mut sequencer = Sequencer::new(song.0.clone()).unwrap();
            let checkpoint = sequencer.checkpoint().unwrap();
            let start = Instant::now();
            for _ in 0..100 {
                black_box(Sequencer::new(song.0.clone()).unwrap());
            }
            let create = start.elapsed();
            let start = Instant::now();
            for _ in 0..100 {
                assert!(sequencer.restore(&checkpoint));
            }
            eprintln!("{name}: create {create:?}, restore {:?}", start.elapsed());
        }
    }

    #[test]
    fn repeating_read_only_operations_keep_original_sequencer() {
        let channel = SongChannel(0);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartRepeated(
                channel,
                ChipSong::vgm(VGM).0,
                1.0,
                173,
            ))
            .unwrap();
        let original = mixer
            .tracks
            .get_mut(&channel)
            .unwrap()
            .sequencer
            .checkpoint()
            .unwrap();
        assert!(matches!(
            mixer
                .apply(Command::SequencerOperation(
                    channel,
                    SequencerOperationId(99),
                    Box::new(|sequencer| {
                        sequencer.output_layout(Chip::Ym2612, Instance::Primary)?;
                        Ok(())
                    })
                ))
                .unwrap(),
            PlaybackEvent::SequencerOperationFinished { result: Err(_), .. }
        ));
        assert!(
            mixer.tracks[&channel]
                .repeat
                .as_ref()
                .unwrap()
                .checkpoint
                .is_some()
        );
        let mut operation_id = 0;
        let mut repeated = false;
        while !repeated {
            assert!(matches!(
                mixer
                    .apply(Command::SequencerOperation(
                        channel,
                        SequencerOperationId(operation_id),
                        Box::new(|sequencer| {
                            let _ = sequencer.output_frame();
                            let _ = sequencer.position_frames();
                            assert!(
                                sequencer
                                    .chip_instances()
                                    .contains(&(Chip::Ym2151, Instance::Primary))
                            );
                            assert!(
                                !sequencer
                                    .output_layout(Chip::Ym2151, Instance::Primary)?
                                    .is_empty()
                            );
                            Ok(())
                        })
                    ))
                    .unwrap(),
                PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. }
            ));
            assert!(
                mixer.tracks[&channel]
                    .repeat
                    .as_ref()
                    .unwrap()
                    .checkpoint
                    .is_some()
            );
            let (_, events) = mixer.render().unwrap();
            repeated = events
                .iter()
                .any(|event| matches!(event, PlaybackEvent::Repeated { .. }));
            operation_id += 1;
        }
        assert!(
            mixer
                .tracks
                .get_mut(&channel)
                .unwrap()
                .sequencer
                .restore(&original)
        );
    }

    #[test]
    fn repeating_failed_operation_still_invalidates_after_mutation() {
        let channel = SongChannel(0);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartRepeated(
                channel,
                ChipSong::vgm(VGM).0,
                1.0,
                0,
            ))
            .unwrap();
        assert!(matches!(
            mixer
                .apply(Command::SequencerOperation(
                    channel,
                    SequencerOperationId(0),
                    Box::new(|sequencer| {
                        sequencer.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.0)?;
                        Err("failure after mutation".into())
                    })
                ))
                .unwrap(),
            PlaybackEvent::SequencerOperationFinished { result: Err(_), .. }
        ));
        assert!(
            mixer.tracks[&channel]
                .repeat
                .as_ref()
                .unwrap()
                .checkpoint
                .is_none()
        );
    }

    #[test]
    fn repeating_rebuilds_after_sequencer_changes() {
        let channel = SongChannel(0);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartRepeated(
                channel,
                ChipSong::vgm(VGM).0,
                1.0,
                0,
            ))
            .unwrap();
        assert!(
            mixer.tracks[&channel]
                .repeat
                .as_ref()
                .unwrap()
                .checkpoint
                .is_some()
        );
        assert!(matches!(
            mixer
                .apply(Command::SequencerOperation(
                    channel,
                    SequencerOperationId(0),
                    Box::new(|sequencer| {
                        sequencer.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.0)
                    })
                ))
                .unwrap(),
            PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. }
        ));
        assert!(
            mixer.tracks[&channel]
                .repeat
                .as_ref()
                .unwrap()
                .checkpoint
                .is_none()
        );
        let mut audio = Vec::new();
        let mut repeat_frame = None;
        while repeat_frame.is_none() {
            let (block, events) = mixer.render().unwrap();
            audio.extend_from_slice(block.frames());
            repeat_frame = events.into_iter().find_map(|event| match event {
                PlaybackEvent::Repeated { frame, .. } => Some(frame as usize),
                _ => None,
            });
        }
        let frame = repeat_frame.unwrap();
        assert!(audio[..frame].iter().all(|sample| *sample == [0.0; 2]));
        while audio.len() < frame + CHUNK * 2 {
            audio.extend_from_slice(mixer.render().unwrap().0.frames());
        }
        assert!(audio[frame..].iter().any(|sample| *sample != [0.0; 2]));
        assert!(
            mixer.tracks[&channel]
                .repeat
                .as_ref()
                .unwrap()
                .checkpoint
                .is_some()
        );
    }

    #[test]
    fn repeating_falls_back_when_checkpoint_cannot_be_restored() {
        let channel = SongChannel(0);
        let song = ChipSong::vgm(VGM);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartRepeated(channel, song.0.clone(), 1.0, 0))
            .unwrap();
        let unrelated = Sequencer::new(song.0).unwrap().checkpoint().unwrap();
        mixer
            .tracks
            .get_mut(&channel)
            .unwrap()
            .repeat
            .as_mut()
            .unwrap()
            .checkpoint = Some(unrelated);
        loop {
            let (_, events) = mixer.render().unwrap();
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, PlaybackEvent::Error { .. }))
            );
            if events
                .iter()
                .any(|event| matches!(event, PlaybackEvent::Repeated { .. }))
            {
                break;
            }
        }
        let track = mixer.tracks.get_mut(&channel).unwrap();
        assert!(
            track
                .sequencer
                .restore(track.repeat.as_ref().unwrap().checkpoint.as_ref().unwrap())
        );
    }

    #[test]
    fn repeating_empty_song_reports_error_instead_of_spinning() {
        use soundlog::vgm::VgmBuilder;

        let bytes = Vec::<u8>::try_from(VgmBuilder::new().finalize()).unwrap();
        let channel = SongChannel(0);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartRepeated(
                channel,
                ChipSong::vgm(bytes).0,
                1.0,
                0,
            ))
            .unwrap();
        let (_, events) = mixer.render().unwrap();
        assert!(matches!(
            events.as_slice(),
            [PlaybackEvent::Error { channel: Some(failed), operation: None, message }]
                if *failed == channel && message.contains("no audio frames")
        ));
        assert!(!mixer.tracks.contains_key(&channel));
    }

    #[cfg(any(feature = "mdx", feature = "xgm", feature = "s98"))]
    fn assert_repeating_format(song: ChipSong) {
        let mut expected = Vec::new();
        let mut sequencer = Sequencer::new(song.0.clone()).unwrap();
        while let Some(block) = sequencer.render().unwrap() {
            expected.extend_from_slice(block.frames());
            assert!(expected.len() < RATE as usize * 60, "fixture did not end");
        }
        assert!(expected.len() >= CHUNK);
        let channel = SongChannel(0);
        let gap = 37;
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::StartRepeated(channel, song.0, 1.0, gap))
            .unwrap();
        let mut actual = Vec::new();
        let mut repeat = None;
        while actual.len() < expected.len() * 2 + gap as usize {
            let (block, events) = mixer.render().unwrap();
            actual.extend_from_slice(block.frames());
            for event in events {
                if let PlaybackEvent::Repeated {
                    channel: repeated,
                    frame,
                    position,
                } = event
                {
                    assert_eq!(repeated, channel);
                    repeat.get_or_insert((frame, position));
                }
            }
        }
        assert_eq!(&actual[..expected.len()], expected.as_slice());
        assert!(
            actual[expected.len()..expected.len() + gap as usize]
                .iter()
                .all(|frame| *frame == [0.0; 2])
        );
        assert_eq!(
            &actual[expected.len() + gap as usize..expected.len() * 2 + gap as usize],
            expected.as_slice()
        );
        assert_eq!(
            repeat,
            Some((
                (expected.len() + gap as usize) as u32,
                expected.len() as u64
            ))
        );
    }

    #[cfg(feature = "mdx")]
    #[test]
    fn repeating_mdx_restarts_from_the_beginning() {
        assert_repeating_format(ChipSong::mdx(MDX, Some(Arc::from(PDX))));
    }

    #[cfg(feature = "xgm")]
    #[test]
    fn repeating_xgm_restarts_from_the_beginning() {
        assert_repeating_format(ChipSong::xgm(crate::song::tests::xgm_fixture()));
    }

    #[cfg(feature = "s98")]
    #[test]
    fn repeating_s98_restarts_from_the_beginning() {
        assert_repeating_format(ChipSong::s98(crate::song::tests::s98_fixture()));
    }

    #[test]
    fn repeating_short_song_with_no_gap_stays_sample_accurate() {
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        builder.add_vgm_command(WaitSamples(44));
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let duration = chipstream::sequencer::measure_vgm_duration_frames(
            &bytes,
            RATE,
            VgmSequencerOptions::default(),
        )
        .unwrap()
        .finite_frames()
        .unwrap();
        assert!(duration > 0 && duration < CHUNK as u32);
        let channel = SongChannel(0);
        let mut mixer = Mixer::new().unwrap();
        mixer.output_frame = u32::MAX - 20;
        let start = mixer.output_frame;
        mixer
            .apply(Command::StartRepeated(
                channel,
                ChipSong::vgm(bytes).0,
                1.0,
                0,
            ))
            .unwrap();
        let (_, events) = mixer.render().unwrap();
        let frames: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::Repeated {
                    channel: repeated,
                    frame,
                    position,
                } if *repeated == channel => Some((*frame, *position)),
                _ => None,
            })
            .collect();
        let expected: Vec<_> = (1..=(CHUNK as u32 - 1) / duration)
            .map(|iteration| {
                (
                    start.wrapping_add(iteration * duration),
                    u64::from(iteration * duration),
                )
            })
            .collect();
        assert_eq!(frames, expected);
    }

    #[test]
    fn scheduled_song_follows_current_song_after_exact_gap() {
        let mut baseline = Mixer::new().unwrap();
        baseline
            .apply(Command::Start(SongChannel(0), ChipSong::vgm(VGM).0, 1.0))
            .unwrap();
        let mut expected = Vec::new();
        while baseline.tracks.contains_key(&SongChannel(0)) {
            expected.extend_from_slice(baseline.render().unwrap().0.frames());
        }
        let options = chipstream::sequencer::VgmSequencerOptions::default();
        let duration = chipstream::sequencer::measure_vgm_duration_frames(VGM, RATE, options)
            .unwrap()
            .finite_frames()
            .unwrap() as usize;
        let start = duration + RATE as usize;
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::Start(SongChannel(0), ChipSong::vgm(VGM).0, 1.0))
            .unwrap();
        mixer
            .apply(Command::ScheduleWithFactories(
                SongChannel(1),
                ChipSong::vgm(VGM).0,
                1.0,
                start as u32,
                Box::new(|_| {}),
                Box::new(|_| Ok(())),
            ))
            .unwrap();
        let mut actual = Vec::new();
        while actual.len() < start + CHUNK * 2 {
            actual.extend_from_slice(mixer.render().unwrap().0.frames());
        }
        assert_eq!(&actual[..duration], &expected[..duration]);
        assert!(
            actual[duration..start]
                .iter()
                .all(|frame| *frame == [0.0; 2])
        );
        assert_eq!(&actual[start..start + CHUNK * 2], &expected[..CHUNK * 2]);
    }

    #[test]
    fn renders_and_controls_independent_channels() {
        let mut mixer = Mixer::new().unwrap();
        let vgm = SongChannel(0);
        let other = SongChannel(1);
        #[cfg(feature = "mdx")]
        let other_song = ChipSong::mdx(MDX, Some(Arc::from(PDX)));
        #[cfg(not(feature = "mdx"))]
        let other_song = ChipSong::vgm(VGM);
        assert!(matches!(
            mixer.apply(Command::Start(vgm, ChipSong::vgm(VGM).0, 0.25)),
            Ok(PlaybackEvent::Started { channel: id, .. }) if id == vgm
        ));
        assert!(matches!(
            mixer.apply(Command::Start(other, other_song.0, 0.25)),
            Ok(PlaybackEvent::Started { channel: id, .. }) if id == other
        ));
        assert!(mixer.tracks.contains_key(&other));
        assert!(mixer.tracks.contains_key(&vgm));
        let mut peak = 0.0_f32;
        for _ in 0..16 {
            let (block, events) = mixer.render().unwrap();
            assert!(
                events
                    .iter()
                    .all(|event| matches!(event, PlaybackEvent::Finished(_))),
                "unexpected playback event: {events:?}"
            );
            for sample in block.frames().iter().flatten() {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak > 0.001);
        assert!(matches!(
            mixer.apply(Command::Gain(vgm, 0.0, CHUNK as u32)),
            Ok(PlaybackEvent::GainChanged(id)) if id == vgm
        ));
        mixer.render().unwrap();
        assert!(matches!(
            mixer.apply(Command::Stop(vgm)),
            Ok(PlaybackEvent::Stopped(id)) if id == vgm
        ));
        assert!(mixer.apply(Command::Stop(vgm)).is_err());
    }

    #[test]
    fn worker_reports_bad_song_and_continues_playing() {
        let (mut control, worker) = Chipstream::new();
        assert_eq!(
            control.play(&ChipSong::vgm(VGM), f32::NAN),
            Err(ControlError::InvalidGain)
        );
        let bad = control.play(&ChipSong::vgm(&b"bad"[..]), 0.5).unwrap();
        let good = control.play(&ChipSong::vgm(VGM), 0.5).unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::Error { channel: Some(id), .. }) if id == bad
        ));
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::Started { channel: id, .. }) if id == good
        ));
        drop(rx);
        handle.join().unwrap();
    }

    #[cfg(feature = "huc6280")]
    #[test]
    fn default_render_limits_reject_extreme_song_and_preserve_other_playback() {
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Huc6280, Instance::Primary, 1_073_741_823);
        builder.add_vgm_command(WaitSamples(1024));
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();

        let failed = SongChannel(0);
        let good = SongChannel(1);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::Start(failed, ChipSong::vgm(bytes).0, 0.5))
            .unwrap();
        mixer
            .apply(Command::Start(good, ChipSong::vgm(VGM).0, 0.5))
            .unwrap();
        let (_, events) = mixer.render().unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            PlaybackEvent::Error { channel: Some(channel), message, .. }
                if *channel == failed && message.contains("NativeSamplesPerCapture")
        )));
        assert!(!mixer.tracks.contains_key(&failed));
        assert!(mixer.tracks.contains_key(&good));
        assert!(mixer.render().unwrap().1.is_empty());
    }

    #[test]
    fn render_limit_error_removes_only_the_failed_song() {
        use chipstream::sequencer::VgmRenderLimits;

        let failed = SongChannel(0);
        let good = SongChannel(1);
        let mut mixer = Mixer::new().unwrap();
        mixer
            .apply(Command::Start(failed, ChipSong::vgm(VGM).0, 0.5))
            .unwrap();
        mixer
            .apply(Command::Start(good, ChipSong::vgm(VGM).0, 0.5))
            .unwrap();
        let player = match &mut mixer.tracks.get_mut(&failed).unwrap().sequencer {
            Sequencer::Vgm(player) => player,
            #[cfg(any(feature = "mdx", feature = "xgm", feature = "s98"))]
            _ => panic!("expected VGM sequencer"),
        };
        player
            .set_render_limits(VgmRenderLimits {
                max_native_samples_per_render: 0,
                ..Default::default()
            })
            .unwrap();

        let (block, events) = mixer.render().unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            PlaybackEvent::Error {
                channel: Some(channel),
                operation: None,
                message,
            } if *channel == failed && message.contains("NativeSamplesPerRender")
        )));
        assert!(!mixer.tracks.contains_key(&failed));
        assert!(mixer.tracks.contains_key(&good));
        let mut peak = block
            .frames()
            .iter()
            .flatten()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        for _ in 0..8 {
            let (block, _) = mixer.render().unwrap();
            for sample in block.frames().iter().flatten() {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak > 0.001);
    }

    #[test]
    fn command_queue_reports_full_and_disconnect() {
        let (mut control, worker) = Chipstream::new();
        for _ in 0..32 {
            control.play(&ChipSong::vgm(VGM), 1.0).unwrap();
        }
        assert_eq!(
            control.play(&ChipSong::vgm(VGM), 1.0),
            Err(ControlError::QueueFull)
        );
        assert_eq!(
            control.with_sequencer(SongChannel(0), |_| Ok(())),
            Err(ControlError::QueueFull)
        );
        drop(worker);
        assert_eq!(
            control.play(&ChipSong::vgm(VGM), 1.0),
            Err(ControlError::WorkerDisconnected)
        );
    }

    #[test]
    fn runtime_sequencer_operation_changes_chip_gain() {
        let mut mixer = Mixer::new().unwrap();
        let song = SongChannel(0);
        mixer
            .apply(Command::Start(song, ChipSong::vgm(VGM).0, 1.0))
            .unwrap();
        let mut peak = 0.0_f32;
        for _ in 0..8 {
            for sample in mixer.render().unwrap().0.frames().iter().flatten() {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak > 0.001);
        assert!(matches!(
            mixer.apply(Command::SequencerOperation(
                song,
                SequencerOperationId(0),
                Box::new(|sequencer| sequencer.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.0)),
            )),
            Ok(PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. })
        ));
        for _ in 0..8 {
            assert!(
                mixer
                    .render()
                    .unwrap()
                    .0
                    .frames()
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < 0.00001)
            );
        }
    }

    #[test]
    fn factory_setup_runs_before_sequencer_creation_and_reports_errors() {
        let mut mixer = Mixer::new().unwrap();
        let configured = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&configured);
        let result = mixer.apply(Command::StartWithFactories(
            SongChannel(0),
            ChipSong::vgm(VGM).0,
            1.0,
            Box::new(move |factories| {
                factories.register_fallback(Chip::Ym2151, move |_| {
                    seen.fetch_add(1, Ordering::Relaxed);
                    Err(chipstream::chip::ChipError::UnsupportedChip(Chip::Ym2151))
                });
            }),
            Box::new(|_| panic!("configuration must not run after factory failure")),
        ));
        assert!(matches!(
            result,
            Err((
                CommandChannel::Song(SongChannel(0), Some(SongOperation::Play)),
                _
            ))
        ));
        assert_eq!(configured.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn configured_channel_mute_filters_future_key_ons() {
        use chipstream::sequencer::channel_mute::StandardChannelMute;
        let mut mixer = Mixer::new().unwrap();
        let policy = Arc::new(StandardChannelMute::default());
        assert!(policy.set_muted(&Chip::Ym2151, Instance::Primary, 0, true));
        mixer
            .apply(Command::StartConfigured(
                SongChannel(0),
                ChipSong::vgm(VGM).0,
                1.0,
                Box::new(move |sequencer| {
                    sequencer.set_channel_mute(Some(policy));
                    Ok(())
                }),
            ))
            .unwrap();
        for _ in 0..8 {
            assert!(
                mixer
                    .render()
                    .unwrap()
                    .0
                    .frames()
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < 0.00001)
            );
        }
    }

    #[test]
    fn native_output_effects_change_rendered_audio() {
        let mut mixer = Mixer::new().unwrap();
        let song = SongChannel(0);
        let (tx, rx) = mpsc::channel();
        mixer
            .apply(Command::StartConfigured(
                song,
                ChipSong::vgm(VGM).0,
                1.0,
                Box::new(move |s| {
                    let left =
                        s.add_output_effect(Chip::Ym2151, Instance::Primary, 0, Gain::new(0.0)?)?;
                    let right =
                        s.add_output_effect(Chip::Ym2151, Instance::Primary, 1, Gain::new(0.0)?)?;
                    tx.send((left, right))?;
                    Ok(())
                }),
            ))
            .unwrap();
        let (left, right) = rx.try_recv().unwrap();
        assert!(matches!(
            mixer.apply(Command::SequencerOperation(
                song,
                SequencerOperationId(1),
                Box::new(|s| {
                    s.add_output_effect(Chip::Ym2151, Instance::Primary, 2, Gain::new(1.0)?)?;
                    Ok(())
                }),
            )),
            Ok(PlaybackEvent::SequencerOperationFinished { result: Err(message), .. })
                if message.contains("outside")
        ));
        for _ in 0..8 {
            assert!(
                mixer
                    .render()
                    .unwrap()
                    .0
                    .frames()
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < 0.00001)
            );
        }
        assert!(matches!(
            mixer.apply(Command::SequencerOperation(
                song,
                SequencerOperationId(0),
                Box::new(move |s| {
                    s.effect_mut(&left)?.set_gain(1.0)?;
                    s.effect_mut(&right)?.set_gain(1.0)?;
                    Ok(())
                }),
            )),
            Ok(PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. })
        ));
        let mut peak = 0.0_f32;
        for _ in 0..8 {
            for sample in mixer.render().unwrap().0.frames().iter().flatten() {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak > 0.001);
    }

    #[test]
    fn native_output_gain_and_pan_change_rendered_audio() {
        let mut mixer = Mixer::new().unwrap();
        let song = SongChannel(0);
        mixer
            .apply(Command::StartConfigured(
                song,
                ChipSong::vgm(VGM).0,
                1.0,
                Box::new(|s| {
                    s.set_output_gains(Chip::Ym2151, Instance::Primary, &[0.0, 0.0])?;
                    for output in 0..2 {
                        s.set_output_pan(Chip::Ym2151, Instance::Primary, output, Some(-1.0))?;
                    }
                    Ok(())
                }),
            ))
            .unwrap();
        for _ in 0..8 {
            assert!(
                mixer
                    .render()
                    .unwrap()
                    .0
                    .frames()
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < 0.00001)
            );
        }
        assert!(matches!(
            mixer.apply(Command::SequencerOperation(
                song,
                SequencerOperationId(0),
                Box::new(|s| s.set_output_gains(Chip::Ym2151, Instance::Primary, &[1.0, 1.0])),
            )),
            Ok(PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. })
        ));
        let mut peaks = [0.0_f32; 2];
        for _ in 0..8 {
            for frame in mixer.render().unwrap().0.frames() {
                for side in 0..2 {
                    peaks[side] = peaks[side].max(frame[side].abs());
                }
            }
        }
        assert!(peaks[0] > 0.001);
        assert!(peaks[1] < 0.00001);
    }

    #[test]
    fn ym2608_rhythm_rom_is_applied_before_immediate_and_scheduled_playback() {
        use soundlog::chip::Ym2608Spec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        for instance in [Instance::Primary, Instance::Secondary] {
            let mut builder = VgmBuilder::new();
            builder.register_chip(Chip::Ym2608, Instance::Primary, 8_000_000);
            if instance == Instance::Secondary {
                builder.register_chip(Chip::Ym2608, Instance::Secondary, 8_000_000);
            }
            for (register, value) in [(0x11, 0x3f), (0x18, 0xdf), (0x10, 0x01)] {
                builder.add_chip_write(
                    instance,
                    Ym2608Spec {
                        port: 0,
                        register,
                        value,
                    },
                );
            }
            builder.add_vgm_command(WaitSamples(4410));
            let data: Vec<u8> = builder.finalize().try_into().unwrap();
            for scheduled in [false, true] {
                let mut mixer = Mixer::new().unwrap();
                let id = SongChannel(0);
                let data = ChipSong::vgm(data.clone()).0;
                let configure: SequencerOperation =
                    Box::new(move |access| access.set_ym2608_rhythm_rom(instance, &[0x77; 8192]));
                let command = if scheduled {
                    Command::ScheduleWithFactories(
                        id,
                        data,
                        1.0,
                        CHUNK as u32,
                        Box::new(|_| {}),
                        configure,
                    )
                } else {
                    Command::StartConfigured(id, data, 1.0, configure)
                };
                mixer.apply(command).unwrap();
                let mut peak = 0.0_f32;
                for block in 0..24 {
                    for sample in mixer.render().unwrap().0.frames().iter().flatten() {
                        peak = peak.max(sample.abs());
                    }
                    if block == 2 {
                        let result = mixer.apply(Command::SequencerOperation(
                            id,
                            SequencerOperationId(0),
                            Box::new(move |access| {
                                access.set_ym2608_rhythm_rom(instance, &[0x77; 8192])
                            }),
                        ));
                        assert!(
                            matches!(result, Ok(PlaybackEvent::SequencerOperationFinished { result: Err(message), .. }) if message.contains("before rendering"))
                        );
                    }
                }
                assert!(
                    peak > 0.001,
                    "silent for {instance:?}, scheduled={scheduled}"
                );
            }
        }
    }

    #[test]
    fn ym2608_rhythm_rom_rejects_empty_data_and_missing_chip() {
        let mut sequencer = Sequencer::new(ChipSong::vgm(VGM).0).unwrap();
        let mut access = SequencerAccess::new(&mut sequencer, false, 0);
        assert!(
            access
                .set_ym2608_rhythm_rom(Instance::Primary, &[])
                .is_err()
        );
        assert!(
            access
                .set_ym2608_rhythm_rom(Instance::Primary, &[0x77])
                .is_err()
        );
    }

    #[test]
    fn ymf278b_rom_requires_a_chip_and_pre_render_setup() {
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ymf278b, Instance::Primary, 33_868_800);
        builder.add_vgm_command(WaitSamples(128));
        let data: Vec<u8> = builder.finalize().try_into().unwrap();
        let mut sequencer = Sequencer::new(ChipSong::vgm(data).0).unwrap();
        let mut access = SequencerAccess::new(&mut sequencer, false, 0);
        assert!(access.set_ymf278b_rom(Instance::Primary, &[]).is_err());
        assert!(access.set_ymf278b_rom(Instance::Secondary, &[1]).is_err());
        access.set_ymf278b_rom(Instance::Primary, &[1]).unwrap();
        let mut started = SequencerAccess::new(&mut sequencer, true, 0);
        assert!(started.set_ymf278b_rom(Instance::Primary, &[1]).is_err());
    }

    #[cfg(feature = "mdx")]
    #[test]
    fn ym2608_rhythm_rom_rejects_non_vgm_songs() {
        let mut sequencer = Sequencer::new(ChipSong::mdx(MDX, None).0).unwrap();
        let mut access = SequencerAccess::new(&mut sequencer, false, 0);
        assert!(
            access
                .set_ym2608_rhythm_rom(Instance::Primary, &[0x77])
                .unwrap_err()
                .to_string()
                .contains("only for VGM")
        );
    }

    #[cfg(feature = "mdx")]
    #[test]
    fn worker_controls_native_and_group_effects_for_vgm_and_mdx() {
        use soundlog::mdx::command::{MdxNote, MdxPan, MdxVoiceOrPcmBank};
        use soundlog::mdx::document::MdxBuilder;
        use soundlog::mdx::tone::{MdxOperator, MdxTone};

        let mut builder = MdxBuilder::new();
        builder
            .append_tone(MdxTone {
                voice_number: 0,
                con: 7,
                fl: 0,
                op: 0x78,
                operators: [MdxOperator {
                    ar: 31,
                    rr: 15,
                    ml: 1,
                    ..Default::default()
                }; 4],
            })
            .add_mdx_command(0, MdxVoiceOrPcmBank { value: 0 })
            .add_mdx_command(0, MdxPan::Center)
            .add_mdx_command(
                0,
                MdxNote {
                    note: 0x98,
                    length: 200,
                },
            );
        let mdx = builder.finalize().unwrap().to_bytes().unwrap();
        for song in [ChipSong::vgm(VGM), ChipSong::mdx(mdx, None)] {
            let (mut control, worker) = Chipstream::new();
            let (ids_tx, ids_rx) = mpsc::channel();
            let channel = control
                .play_configured(&song, 1.0, move |sequencer| {
                    let chip = Chip::Ym2151;
                    let instance = Instance::Primary;
                    assert_eq!(sequencer.output_layout(chip.clone(), instance)?.len(), 2);
                    sequencer.set_output_gains(chip.clone(), instance, &[1.0, 1.0])?;
                    sequencer.set_output_pan(chip.clone(), instance, 0, None)?;
                    let native =
                        sequencer.add_output_effect(chip.clone(), instance, 0, Gain::new(1.0)?)?;
                    let group = sequencer.create_output_group(chip, instance, &[0, 1])?;
                    let mute = sequencer.add_group_effect(&group, Gain::new(0.0)?)?;
                    let second = sequencer.add_group_effect(&group, Gain::new(1.0)?)?;
                    ids_tx.send((native, group, mute, second))?;
                    Ok(())
                })
                .unwrap();
            let (tx, rx) = crossbeam_channel::bounded(1);
            let handle = thread::spawn(move || worker.run(tx));
            let (native, group, mute, second) =
                ids_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let mut muted_peak = 0.0_f32;
            for _ in 0..4 {
                let block = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
                for sample in block.frames().iter().flatten() {
                    muted_peak = muted_peak.max(sample.abs());
                }
            }
            assert!(muted_peak < 0.00001);
            assert!(
                matches!(control.try_event().unwrap(), Some(PlaybackEvent::Started { channel: id, .. }) if id == channel)
            );
            let native_again = native.clone();
            let group_again = group.clone();
            let mute_again = mute.clone();
            let operation = control
                .with_sequencer(channel, move |s| {
                    s.effect_mut(&mute)?.set_gain(1.0)?;
                    s.move_effect(&second, 0)?;
                    s.remove_effect(&native)?;
                    Ok(())
                })
                .unwrap();
            let invalid = control
                .with_sequencer(channel, move |s| s.remove_effect(&native_again))
                .unwrap();
            let mut results = Vec::new();
            let mut peak = 0.0_f32;
            for _ in 0..32 {
                let block = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
                for sample in block.frames().iter().flatten() {
                    peak = peak.max(sample.abs());
                }
                while let Some(event) = control.try_event().unwrap() {
                    match event {
                        PlaybackEvent::SequencerOperationFinished {
                            channel: id,
                            operation,
                            result,
                        } => {
                            assert_eq!(id, channel);
                            results.push((operation, result));
                        }
                        other => panic!("unexpected event: {other:?}"),
                    }
                }
                if results.len() == 2 && peak > 0.001 {
                    break;
                }
            }
            assert_eq!(results.len(), 2);
            assert_eq!(results[0], (operation, Ok(())));
            assert_eq!(results[1].0, invalid);
            assert!(
                results[1]
                    .1
                    .as_ref()
                    .unwrap_err()
                    .contains("effect not found")
            );
            assert!(peak > 0.001);
            let remove_group = control
                .with_sequencer(channel, move |s| s.remove_output_group(&group))
                .unwrap();
            let removed_effect = control
                .with_sequencer(channel, move |s| {
                    s.effect_mut(&mute_again)?;
                    Ok(())
                })
                .unwrap();
            let removed_group = control
                .with_sequencer(channel, move |s| s.remove_output_group(&group_again))
                .unwrap();
            results.clear();
            for _ in 0..8 {
                rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
                while let Some(event) = control.try_event().unwrap() {
                    match event {
                        PlaybackEvent::SequencerOperationFinished {
                            channel: id,
                            operation,
                            result,
                        } => {
                            assert_eq!(id, channel);
                            results.push((operation, result));
                        }
                        other => panic!("unexpected event: {other:?}"),
                    }
                }
                if results.len() == 3 {
                    break;
                }
            }
            assert_eq!(results.len(), 3);
            assert_eq!(results[0], (remove_group, Ok(())));
            assert_eq!(results[1].0, removed_effect);
            assert!(
                results[1]
                    .1
                    .as_ref()
                    .unwrap_err()
                    .contains("effect not found")
            );
            assert_eq!(results[2].0, removed_group);
            assert!(
                results[2]
                    .1
                    .as_ref()
                    .unwrap_err()
                    .contains("group not found")
            );
            drop(rx);
            handle.join().unwrap();
        }
    }

    #[test]
    fn runtime_operation_replaces_write_filter_for_later_key_ons() {
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        for _ in 0..2 {
            builder.add_chip_write(
                Instance::Primary,
                Ym2151Spec {
                    register: 8,
                    value: 0x78,
                },
            );
            builder.add_vgm_command(WaitSamples(4_410));
        }
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let mut mixer = Mixer::new().unwrap();
        let song = SongChannel(0);
        let (tx, rx) = mpsc::channel();
        let first_tx = tx.clone();
        mixer
            .apply(Command::StartConfigured(
                song,
                ChipSong::vgm(bytes).0,
                1.0,
                Box::new(move |sequencer| {
                    sequencer.filter_write(move |_, write: Ym2151Spec, _| {
                        if write.register == 8 {
                            first_tx.send(write.value).unwrap();
                        }
                        write
                    });
                    Ok(())
                }),
            ))
            .unwrap();
        mixer.render().unwrap();
        assert_eq!(rx.try_recv().unwrap(), 0x78);
        assert!(matches!(
            mixer.apply(Command::SequencerOperation(
                song,
                SequencerOperationId(0),
                Box::new(move |sequencer| {
                    sequencer.filter_write(move |_, mut write: Ym2151Spec, _| {
                        if write.register == 8 {
                            write.value &= 7;
                            tx.send(write.value).unwrap();
                        }
                        write
                    });
                    Ok(())
                }),
            )),
            Ok(PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. })
        ));
        for _ in 0..24 {
            mixer.render().unwrap();
        }
        assert_eq!(rx.try_recv().unwrap(), 0);
    }

    #[test]
    fn configured_sequencers_can_filter_writes_before_first_render() {
        let mut muted = Mixer::new().unwrap();
        let mut baseline = Mixer::new().unwrap();
        let song = SongChannel(0);
        let writes = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&writes);
        muted
            .apply(Command::StartConfigured(
                song,
                ChipSong::vgm(VGM).0,
                1.0,
                Box::new(move |sequencer| {
                    assert!(
                        sequencer
                            .chip_instances()
                            .contains(&(Chip::Ym2151, Instance::Primary))
                    );
                    assert_eq!(sequencer.track_state_with_voice_clocks::<Ym2151State>()?, 1);
                    sequencer.on_write(move |_, _: Ym2151Spec, _, _| {
                        observed.fetch_add(1, Ordering::Relaxed);
                    })?;
                    sequencer.filter_write(|_, mut write: Ym2151Spec, _| {
                        if write.register == 0x08 {
                            write.value &= 7;
                        }
                        write
                    });
                    Ok(())
                }),
            ))
            .unwrap();
        baseline
            .apply(Command::Start(song, ChipSong::vgm(VGM).0, 1.0))
            .unwrap();
        let mut baseline_peak = 0.0_f32;
        let mut muted_peak = 0.0_f32;
        for _ in 0..16 {
            for sample in muted.render().unwrap().0.frames().iter().flatten() {
                muted_peak = muted_peak.max(sample.abs());
            }
            for sample in baseline.render().unwrap().0.frames().iter().flatten() {
                baseline_peak = baseline_peak.max(sample.abs());
            }
        }
        assert!(writes.load(Ordering::Relaxed) > 0);
        assert!(baseline_peak > 0.001);
        assert!(muted_peak < 0.00001);
    }

    #[test]
    fn worker_reports_sequencer_operations_and_keeps_playing_after_errors() {
        let (mut control, worker) = Chipstream::new();
        let invalid = control
            .play_configured(&ChipSong::vgm(VGM), 1.0, |_| Err("setup failed".into()))
            .unwrap();
        let (info_tx, info_rx) = mpsc::channel();
        let writes = Arc::new(AtomicUsize::new(0));
        let filtered = Arc::clone(&writes);
        #[cfg(feature = "mdx")]
        let song = ChipSong::mdx(MDX, Some(Arc::from(PDX)));
        #[cfg(not(feature = "mdx"))]
        let song = ChipSong::vgm(VGM);
        let mdx = control
            .play_configured(&song, 1.0, move |s| {
                info_tx.send(s.chip_instances())?;
                s.filter_write(move |_, write: Ym2151Spec, _| {
                    filtered.fetch_add(1, Ordering::Relaxed);
                    write
                });
                Ok(())
            })
            .unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(matches!(
            control.try_event().unwrap(),
            Some(PlaybackEvent::Error { channel: Some(id), operation: Some(SongOperation::Play), message }) if id == invalid && message == "setup failed"
        ));
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::Started { channel: id, .. }) if id == mdx)
        );
        assert!(
            info_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .contains(&(Chip::Ym2151, Instance::Primary))
        );
        assert!(writes.load(Ordering::Relaxed) > 0);

        let late = control
            .with_sequencer(mdx, |s| {
                s.on_write(|_, _: Ym2151Spec, _, _| {})?;
                Ok(())
            })
            .unwrap();
        let missing = control.with_sequencer(invalid, |_| Ok(())).unwrap();
        let good = control
            .with_sequencer(mdx, |s| {
                s.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.5)
            })
            .unwrap();
        let (position_tx, position_rx) = mpsc::channel();
        let position = control
            .with_sequencer(mdx, move |s| {
                position_tx.send(s.position_frames())?;
                Ok(())
            })
            .unwrap();
        let mut completed = Vec::new();
        for _ in 0..4 {
            rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
            while let Some(event) = control.try_event().unwrap() {
                if let PlaybackEvent::SequencerOperationFinished {
                    channel,
                    operation,
                    result,
                } = event
                {
                    assert!(channel == mdx || channel == invalid);
                    completed.push((operation, result));
                }
            }
            if completed.len() == 4 {
                break;
            }
        }
        assert_eq!(completed.len(), 4);
        assert_eq!(completed[0].0, late);
        assert!(
            completed[0]
                .1
                .as_ref()
                .unwrap_err()
                .contains("before rendering")
        );
        assert_eq!(completed[1].0, missing);
        assert!(completed[1].1.as_ref().unwrap_err().contains("not playing"));
        assert_eq!(completed[2], (good, Ok(())));
        assert_eq!(completed[3], (position, Ok(())));
        assert!(position_rx.recv_timeout(Duration::from_secs(5)).unwrap() > 0);
        drop(rx);
        handle.join().unwrap();
    }

    #[test]
    fn crossfade_changes_both_gains_at_the_same_frame() {
        let mut crossfade = Mixer::new().unwrap();
        let mut baseline = Mixer::new().unwrap();
        let a = SongChannel(0);
        let b = SongChannel(1);
        crossfade
            .apply(Command::Start(a, ChipSong::vgm(VGM).0, 0.25))
            .unwrap();
        crossfade
            .apply(Command::Start(b, ChipSong::vgm(VGM).0, 0.0))
            .unwrap();
        baseline
            .apply(Command::Start(a, ChipSong::vgm(VGM).0, 0.25))
            .unwrap();
        assert!(matches!(
            crossfade.apply(Command::Crossfade(a, b, 0.25, 2 * CHUNK as u32, false)),
            Ok(PlaybackEvent::CrossfadeStarted { outgoing, incoming }) if outgoing == a && incoming == b
        ));
        for _ in 0..3 {
            let actual = crossfade.render().unwrap().0;
            let expected = baseline.render().unwrap().0;
            for (a, b) in actual.frames().iter().zip(expected.frames()) {
                assert!((a[0] - b[0]).abs() < 1e-6);
                assert!((a[1] - b[1]).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn crossfade_can_stop_outgoing_after_rounded_fade_duration() {
        let mut mixer = Mixer::new().unwrap();
        let a = SongChannel(0);
        let b = SongChannel(1);
        mixer
            .apply(Command::Start(a, ChipSong::vgm(VGM).0, 0.25))
            .unwrap();
        mixer
            .apply(Command::Start(b, ChipSong::vgm(VGM).0, 0.0))
            .unwrap();
        mixer
            .apply(Command::Crossfade(a, b, 0.25, 2 * CHUNK as u32 + 1, true))
            .unwrap();
        for _ in 0..2 {
            assert!(mixer.render().unwrap().1.is_empty());
            assert!(mixer.tracks.contains_key(&a));
        }
        let events = mixer.render().unwrap().1;
        assert!(matches!(events.as_slice(), [PlaybackEvent::Stopped(id)] if *id == a));
        assert!(!mixer.tracks.contains_key(&a));
        assert!(mixer.tracks.contains_key(&b));
    }

    #[test]
    fn mixes_music_and_independent_effects_with_timed_writes() {
        let mut all = Mixer::new().unwrap();
        let mut music = Mixer::new().unwrap();
        let mut first = Mixer::new().unwrap();
        let mut second = Mixer::new().unwrap();
        let song = SongChannel(0);
        let a = EffectChannel(0);
        let b = EffectChannel(1);
        for mixer in [&mut all, &mut music] {
            mixer
                .apply(Command::Start(song, ChipSong::vgm(VGM).0, 0.25))
                .unwrap();
        }
        for (id, mixer) in [(a, &mut first), (b, &mut second)] {
            all.apply(Command::StartEffect(id, Chip::Ym2151, RATE * 64, 0.25))
                .unwrap();
            mixer
                .apply(Command::StartEffect(id, Chip::Ym2151, RATE * 64, 0.25))
                .unwrap();
        }
        let delayed: Vec<_> = beep::beep(0x51)
            .into_iter()
            .map(|(offset, write)| (offset + 64, write))
            .collect();
        for mixer in [&mut all, &mut first] {
            mixer
                .apply(Command::EffectWrites(a, effect_writes(beep::beep(0x4a))))
                .unwrap();
        }
        for mixer in [&mut all, &mut second] {
            mixer
                .apply(Command::EffectWrites(b, effect_writes(delayed.clone())))
                .unwrap();
        }
        let mut peaks = [0.0_f32; 2];
        for block_index in 0..12 {
            let mixed = all.render().unwrap().0;
            let music = music.render().unwrap().0;
            let first = first.render().unwrap().0;
            let second = second.render().unwrap().0;
            if block_index == 0 {
                assert!(second.frames()[..64].iter().all(|f| *f == [0.0; 2]));
            }
            for (((mixed, music), a), b) in mixed
                .frames()
                .iter()
                .zip(music.frames())
                .zip(first.frames())
                .zip(second.frames())
            {
                for side in 0..2 {
                    peaks[0] = peaks[0].max(a[side].abs());
                    peaks[1] = peaks[1].max(b[side].abs());
                    assert!((mixed[side] - music[side] - a[side] - b[side]).abs() < 1e-6);
                }
            }
        }
        assert!(peaks.iter().all(|peak| *peak > 0.001));
        assert!(
            matches!(all.apply(Command::EffectGain(a, 0.0, 0)), Ok(PlaybackEvent::EffectGainChanged(id)) if id == a)
        );
        assert!(
            matches!(all.apply(Command::StopEffect(b)), Ok(PlaybackEvent::EffectStopped(id)) if id == b)
        );
        let muted = all.render().unwrap().0;
        let music = music.render().unwrap().0;
        assert_eq!(muted.frames(), music.frames());
        assert!(all.apply(Command::EffectWrites(b, Vec::new())).is_err());
    }

    #[test]
    fn effect_commands_report_results_and_unknown_channels_without_stopping_worker() {
        let (mut control, worker) = Chipstream::new();
        assert_eq!(
            control.create_effect(Chip::Ym2151, RATE * 64, f32::NAN),
            Err(ControlError::InvalidGain)
        );
        let effect = control
            .create_effect(Chip::Ym2151, RATE * 64, 0.25)
            .unwrap();
        control
            .write_effect(effect, effect_writes(beep::beep(0x4a)))
            .unwrap();
        control.stop_effect(effect).unwrap();
        control.write_effect(effect, Vec::new()).unwrap();
        let other = control
            .create_effect(Chip::Ym2151, RATE * 64, 0.25)
            .unwrap();
        control
            .replace_effect_writes(other, effect_writes(beep::beep(0x51)))
            .unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        let block = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(
            block
                .frames()
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.001)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStarted(id)) if id == effect)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectWritesScheduled(id)) if id == effect)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStopped(id)) if id == effect)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectError { channel, .. }) if channel == effect)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStarted(id)) if id == other)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectWritesScheduled(id)) if id == other)
        );
        drop(rx);
        handle.join().unwrap();
    }

    #[test]
    fn generic_effect_api_reports_unsupported_chips_clocks_and_mismatched_writes() {
        use soundlog::chip::PsgSpec;

        let (mut control, worker) = Chipstream::new();
        let unsupported = control
            .create_effect(Chip::SegaPcm, 3_579_545, 0.25)
            .unwrap();
        let bad_clock = control.create_effect(Chip::Ym2151, 0, 0.25).unwrap();
        let effect = control
            .create_effect(Chip::Ym2151, RATE * 64, 0.25)
            .unwrap();
        control
            .write_effect(effect, effect_writes(beep::beep(0x4a)))
            .unwrap();
        control
            .replace_effect_writes(
                effect,
                vec![(0, ChipRegisterWrite::Psg(PsgSpec { value: 0x90 }))],
            )
            .unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        let block = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(
            block
                .frames()
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.001)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectError { channel, operation: Some(EffectOperation::Create), message }) if channel == unsupported && message.contains("unsupported"))
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectError { channel, operation: Some(EffectOperation::Create), message }) if channel == bad_clock && message.contains("clock"))
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStarted(id)) if id == effect)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectWritesScheduled(id)) if id == effect)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectError { channel, operation: Some(EffectOperation::ReplaceWrites), message }) if channel == effect && message.contains("does not match"))
        );
        drop(rx);
        handle.join().unwrap();
    }

    #[cfg(not(feature = "sn76496"))]
    #[test]
    fn psg_effect_requires_its_feature() {
        let mut mixer = Mixer::new().unwrap();
        let error = mixer
            .apply(Command::StartEffect(
                EffectChannel(0),
                Chip::Sn76489,
                3_579_545,
                0.25,
            ))
            .unwrap_err();
        assert!(error.1.contains("unsupported effect chip"));
    }

    #[cfg(not(feature = "ay8910"))]
    #[test]
    fn ay_effect_requires_its_feature() {
        let mut mixer = Mixer::new().unwrap();
        let error = mixer
            .apply(Command::StartEffect(
                EffectChannel(0),
                Chip::Ay8910,
                1_764_000,
                0.25,
            ))
            .unwrap_err();
        assert!(error.1.contains("unsupported effect chip"));
    }

    #[cfg(feature = "sn76496")]
    #[test]
    fn worker_plays_scheduled_psg_effect() {
        use soundlog::chip::PsgSpec;

        let (mut control, worker) = Chipstream::new();
        let channel = control
            .create_effect(Chip::Sn76489, 3_579_545, 0.25)
            .unwrap();
        control
            .write_effect(
                channel,
                vec![
                    (19, ChipRegisterWrite::Psg(PsgSpec { value: 0x80 })),
                    (19, ChipRegisterWrite::Psg(PsgSpec { value: 0x10 })),
                    (19, ChipRegisterWrite::Psg(PsgSpec { value: 0x90 })),
                    (120, ChipRegisterWrite::Psg(PsgSpec { value: 0x9f })),
                ],
            )
            .unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        let block = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(block.frames()[..19].iter().all(|frame| *frame == [0.0; 2]));
        assert!(
            block.frames()[19..120]
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.001)
        );
        assert!(block.frames()[120..].iter().all(|frame| *frame == [0.0; 2]));
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStarted(id)) if id == channel)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectWritesScheduled(id)) if id == channel)
        );
        drop(rx);
        handle.join().unwrap();
    }

    #[test]
    fn rejected_effect_write_batches_do_not_change_pending_writes() {
        use soundlog::chip::PsgSpec;

        let mut actual = Mixer::new().unwrap();
        let mut expected = Mixer::new().unwrap();
        let id = EffectChannel(0);
        for mixer in [&mut actual, &mut expected] {
            mixer
                .apply(Command::StartEffect(id, Chip::Ym2151, RATE * 64, 0.25))
                .unwrap();
            mixer
                .apply(Command::EffectWrites(id, effect_writes(beep::beep(0x4a))))
                .unwrap();
        }
        let mut invalid = effect_writes(beep::beep(0x51));
        invalid.push((0, ChipRegisterWrite::Psg(PsgSpec { value: 0x90 })));
        assert!(
            actual
                .apply(Command::EffectWrites(id, invalid.clone()))
                .is_err()
        );
        assert!(
            actual
                .apply(Command::ReplaceEffectWrites(id, invalid))
                .is_err()
        );
        for _ in 0..20 {
            assert_eq!(
                actual.render().unwrap().0.frames(),
                expected.render().unwrap().0.frames()
            );
        }
    }

    #[test]
    fn worker_populates_metrics_consumed_by_the_output_decoder() {
        use crate::output::MixerDecoder;
        use std::time::Instant;

        let (mut control, worker) = Chipstream::new();
        control.play(&ChipSong::vgm(VGM), 0.25).unwrap();
        let metrics = worker.metrics();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        let mut decoder = MixerDecoder::new(rx, Arc::clone(&metrics));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !metrics.snapshot().started {
            assert!(
                Instant::now() < deadline,
                "decoder did not receive worker PCM"
            );
            assert!(decoder.next().is_some());
            assert!(decoder.next().is_some());
            thread::sleep(Duration::from_millis(1));
        }
        let snapshot = metrics.snapshot();
        assert!(snapshot.consumed > 0);
        assert!(snapshot.generated.wrapping_sub(snapshot.consumed) <= 3 * CHUNK as u32);
        drop(decoder);
        handle.join().unwrap();
    }

    #[test]
    fn crossfade_and_stop_is_queued_and_reports_completion() {
        let (mut control, worker) = Chipstream::new();
        let outgoing = control.play(&ChipSong::vgm(VGM), 0.25).unwrap();
        let incoming = control.play(&ChipSong::vgm(VGM), 0.0).unwrap();
        control
            .crossfade_and_stop(outgoing, incoming, 0.25, CHUNK as u32 + 1)
            .unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let handle = thread::spawn(move || worker.run(tx));
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::Started { channel: id, .. }) if id == outgoing)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::Started { channel: id, .. }) if id == incoming)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::CrossfadeStarted { outgoing: a, incoming: b }) if a == outgoing && b == incoming)
        );
        assert!(
            matches!(control.try_event().unwrap(), Some(PlaybackEvent::Stopped(id)) if id == outgoing)
        );
        drop(rx);
        handle.join().unwrap();
    }

    #[test]
    fn retrigger_replaces_pending_key_off_without_resetting_chip() {
        let mut actual = Mixer::new().unwrap();
        let mut expected = Mixer::new().unwrap();
        let id = EffectChannel(0);
        for mixer in [&mut actual, &mut expected] {
            mixer
                .apply(Command::StartEffect(id, Chip::Ym2151, RATE * 64, 0.25))
                .unwrap();
        }
        let original = beep::beep(0x4a);
        actual
            .apply(Command::EffectWrites(id, effect_writes(original.clone())))
            .unwrap();
        expected
            .apply(Command::EffectWrites(
                id,
                effect_writes(
                    original
                        .into_iter()
                        .filter(|(offset, _)| *offset == 0)
                        .collect(),
                ),
            ))
            .unwrap();
        assert_eq!(
            actual.render().unwrap().0.frames(),
            expected.render().unwrap().0.frames()
        );
        actual
            .apply(Command::ReplaceEffectWrites(
                id,
                effect_writes(beep::beep(0x51)),
            ))
            .unwrap();
        expected
            .apply(Command::EffectWrites(id, effect_writes(beep::beep(0x51))))
            .unwrap();
        for _ in 0..20 {
            assert_eq!(
                actual.render().unwrap().0.frames(),
                expected.render().unwrap().0.frames()
            );
        }
    }
}
