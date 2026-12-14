use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
#[cfg(any(test, target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::mpsc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use bevy::prelude::Resource;
use chipstream::audio::{MixerChannelId, StereoBlock, TimelineMixer};
use chipstream::chip::{ChipRegisterWrite, SampleRate};
use chipstream::sequencer::{ChipFactoryRegistry, MdxSequencer, VgmSequencer};
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError};
use soundlog::chip::{Chip, Ym2151Spec};

use crate::effect::EffectVoice;
use crate::output::StreamMetrics;
use crate::sequencer::{SequencerAccess, SequencerOperationResult};
use crate::song::{ChipSong, SongData};
use crate::{CHUNK, RATE};

/// Identifies a song instance for the lifetime of a [`Chipstream`] resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SongChannel(u32);

/// Identifies an independent effect chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct EffectChannel(u32);

/// Identifies a queued sequencer operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SequencerOperationId(u32);

/// An immediate control or event-queue error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlError {
    /// Gain must be finite and nonnegative.
    InvalidGain,
    /// A crossfade requires two different channels.
    SameChannel,
    /// The bounded command queue is full; retry later.
    QueueFull,
    /// The render worker has stopped.
    WorkerDisconnected,
    /// All channel identifiers have been used.
    ChannelIdsExhausted,
    /// All sequencer operation identifiers have been used.
    OperationIdsExhausted,
    /// The event queue lock was poisoned.
    EventQueuePoisoned,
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
#[derive(Debug)]
pub enum PlaybackEvent {
    /// A song was successfully initialized.
    Started(SongChannel),
    /// A song reached its end.
    Finished(SongChannel),
    /// A requested stop was applied.
    Stopped(SongChannel),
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
        /// Description of the underlying error.
        message: String,
    },
    /// A command or render failed; `None` denotes a worker-wide failure.
    Error {
        /// Affected song, when known.
        channel: Option<SongChannel>,
        /// Description of the underlying error.
        message: String,
    },
}

enum Command {
    Start(SongChannel, SongData, f32),
    StartConfigured(SongChannel, SongData, f32, SequencerOperation),
    StartWithFactories(SongChannel, SongData, f32, FactorySetup, SequencerOperation),
    SequencerOperation(SongChannel, SequencerOperationId, SequencerOperation),
    Gain(SongChannel, f32, u32),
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
    Song(SongChannel),
    Effect(EffectChannel),
}

/// Sends non-blocking controls to the audio worker.
///
/// Commands affect the next unrendered block, not PCM already queued for
/// output. Drain [`Self::try_event`] regularly to receive asynchronous errors;
/// the event queue is unbounded. This resource does not measure device time.
#[derive(Resource)]
pub struct Chipstream {
    commands: Sender<Command>,
    events: Mutex<Receiver<PlaybackEvent>>,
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
                events: Mutex::new(event_rx),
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
    /// Currently only YM2151 at 3.072 MHz is supported. Unsupported chips or
    /// clocks and initialization failures arrive as [`PlaybackEvent::EffectError`].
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

    /// Create an independent YM2151 effect chip at the given gain.
    ///
    /// Its clock is fixed at 3.072 MHz, producing 48 kHz native output.
    /// Initialization failures arrive as [`PlaybackEvent::EffectError`].
    pub fn create_ym2151(&mut self, gain: f32) -> Result<EffectChannel, ControlError> {
        self.create_effect(Chip::Ym2151, RATE * 64, gain)
    }

    /// Schedule typed writes relative to the next unrendered output frame.
    ///
    /// Equal offsets preserve insertion order, including across calls handled
    /// in the same block. Queued PCM cannot be changed and each command's
    /// origin is the frame at which the worker processes it, not device time.
    /// A mismatched write rejects the entire batch with an
    /// [`PlaybackEvent::EffectError`].
    pub fn write_effect(
        &self,
        channel: EffectChannel,
        writes: Vec<(u32, ChipRegisterWrite)>,
    ) -> Result<(), ControlError> {
        self.send(Command::EffectWrites(channel, writes))
    }

    /// Atomically replace pending writes without resetting the chip.
    ///
    /// A mismatched write rejects the entire batch and leaves pending writes
    /// unchanged. Offsets have the same origin as [`Self::write_effect`].
    pub fn replace_effect_writes(
        &self,
        channel: EffectChannel,
        writes: Vec<(u32, ChipRegisterWrite)>,
    ) -> Result<(), ControlError> {
        self.send(Command::ReplaceEffectWrites(channel, writes))
    }

    /// Schedule YM2151 register writes relative to the next unrendered frame.
    ///
    /// Equal offsets preserve insertion order, including across calls handled
    /// in the same block. Queued PCM cannot be changed and each command's
    /// origin is the frame at which the worker processes it, not device time.
    /// Pending writes are retained until applied or the effect chip is stopped.
    pub fn write_ym2151(
        &self,
        channel: EffectChannel,
        writes: Vec<(u32, Ym2151Spec)>,
    ) -> Result<(), ControlError> {
        self.write_effect(
            channel,
            writes
                .into_iter()
                .map(|(offset, write)| (offset, ChipRegisterWrite::Ym2151(write)))
                .collect(),
        )
    }

    /// Atomically replace pending writes, for example when retriggering a chip.
    ///
    /// This does not reset the chip or change audio already rendered. New
    /// offsets are relative to the next unrendered frame, as in
    /// [`Self::write_ym2151`].
    pub fn replace_ym2151(
        &self,
        channel: EffectChannel,
        writes: Vec<(u32, Ym2151Spec)>,
    ) -> Result<(), ControlError> {
        self.replace_effect_writes(
            channel,
            writes
                .into_iter()
                .map(|(offset, write)| (offset, ChipRegisterWrite::Ym2151(write)))
                .collect(),
        )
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
    pub fn try_event(&self) -> Result<Option<PlaybackEvent>, ControlError> {
        let receiver = self
            .events
            .lock()
            .map_err(|_| ControlError::EventQueuePoisoned)?;
        match receiver.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(ControlError::WorkerDisconnected),
        }
    }
}

pub(crate) enum Sequencer {
    Vgm(VgmSequencer<'static>),
    Mdx(MdxSequencer<'static>),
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
        }
    }

    fn render(&mut self) -> Result<Option<StereoBlock>, String> {
        match self {
            Self::Vgm(player) => player.render().map_err(|error| error.to_string()),
            Self::Mdx(player) => player.render().map_err(|error| error.to_string()),
        }
    }
}

struct Track {
    channel: MixerChannelId,
    sequencer: Sequencer,
    stop_after: Option<u32>,
    started: bool,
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
            | Command::StartConfigured(id, ..)
            | Command::StartWithFactories(id, ..)
            | Command::SequencerOperation(id, ..)
            | Command::Gain(id, ..)
            | Command::Stop(id)
            | Command::Crossfade(id, ..) => CommandChannel::Song(*id),
            Command::StartEffect(id, ..)
            | Command::EffectWrites(id, ..)
            | Command::ReplaceEffectWrites(id, ..)
            | Command::EffectGain(id, ..)
            | Command::StopEffect(id) => CommandChannel::Effect(*id),
        };
        let operation = || -> Result<PlaybackEvent, String> {
            match command {
                Command::Start(id, data, gain) => self.start(id, data, gain, None, None),
                Command::StartConfigured(id, data, gain, configure) => {
                    self.start(id, data, gain, None, Some(configure))
                }
                Command::StartWithFactories(id, data, gain, factories, configure) => {
                    self.start(id, data, gain, Some(factories), Some(configure))
                }
                Command::SequencerOperation(id, operation_id, operation) => {
                    let result = match self.tracks.get_mut(&id) {
                        Some(track) => operation(&mut SequencerAccess {
                            sequencer: &mut track.sequencer,
                            started: track.started,
                            output_frame: self.output_frame,
                        })
                        .map_err(|error| error.to_string()),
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
        if self.tracks.contains_key(&id) {
            return Err("song channel already exists".into());
        }
        let mut registry = ChipFactoryRegistry::new();
        if let Some(factories) = factories {
            factories(&mut registry);
        }
        let mut sequencer = Sequencer::with_factories(data, registry)?;
        if let Some(configure) = configure {
            configure(&mut SequencerAccess {
                sequencer: &mut sequencer,
                started: false,
                output_frame: self.output_frame,
            })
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
            },
        );
        Ok(PlaybackEvent::Started(id))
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
        for (&id, track) in &mut self.tracks {
            let mut did_end = false;
            track.started = true;
            match track.sequencer.render() {
                Ok(Some(block)) => {
                    let block = if block.frames().len() == CHUNK {
                        block
                    } else {
                        let mut frames = block.frames().to_vec();
                        frames.resize(CHUNK, [0.0; 2]);
                        StereoBlock::new(SampleRate::from_hz(RATE), frames)
                            .map_err(|e| e.to_string())?
                    };
                    blocks.push((track.channel, block));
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
                            message,
                        },
                    ));
                }
            }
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
        let mut events = Vec::with_capacity(ended.len());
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
    pub(crate) fn run(self, output: SyncSender<Result<StereoBlock, String>>) {
        if let Err(message) = self.run_inner(|block| output.send(Ok(block)).is_ok()) {
            eprintln!("chipstream worker failed: {message}");
            let _ = self.events.send(PlaybackEvent::Error {
                channel: None,
                message: message.clone(),
            });
            let _ = output.send(Err(message));
        }
    }

    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) fn run_web(self, mut output: rtrb::Producer<[f32; 2]>) {
        if let Err(message) = self.run_inner(|block| {
            for frame in block.frames() {
                loop {
                    if output.is_abandoned() || self.shutdown.load(Ordering::Acquire) {
                        return false;
                    }
                    if output.push(*frame).is_ok() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            true
        }) {
            let _ = self.events.send(PlaybackEvent::Error {
                channel: None,
                message,
            });
        }
    }

    fn run_inner(&self, mut output: impl FnMut(StereoBlock) -> bool) -> Result<(), String> {
        let mut mixer = Mixer::new()?;
        loop {
            loop {
                let command = match self.commands.try_recv() {
                    Ok(command) => command,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                };
                let event = match mixer.apply(command) {
                    Ok(event) => event,
                    Err((CommandChannel::Song(channel), message)) => PlaybackEvent::Error {
                        channel: Some(channel),
                        message,
                    },
                    Err((CommandChannel::Effect(channel), message)) => {
                        PlaybackEvent::EffectError { channel, message }
                    }
                };
                if self.events.send(event).is_err() {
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
            if !output(block) {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests;
