use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};

use bevy::prelude::Resource;
use chipstream::audio::{MixerChannelId, StereoBlock, TimelineMixer};
use chipstream::chip::SampleRate;
use chipstream::sequencer::{MdxSequencer, VgmSequencer};

use crate::song::{ChipSong, SongData};
use crate::{CHUNK, RATE};

/// Identifies a song instance for the lifetime of a [`Chipstream`] resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SongChannel(u32);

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
    /// A crossfade was accepted at one shared render position.
    CrossfadeStarted {
        /// Channel fading out.
        outgoing: SongChannel,
        /// Channel fading in.
        incoming: SongChannel,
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
    Gain(SongChannel, f32, u32),
    Stop(SongChannel),
    Crossfade(SongChannel, SongChannel, f32, u32),
}

/// Sends non-blocking controls to the audio worker.
///
/// Commands affect the next unrendered block, not PCM already queued for
/// output. Drain [`Self::try_event`] regularly to receive asynchronous errors;
/// the event queue is unbounded. This resource does not measure device time.
#[derive(Resource)]
pub struct Chipstream {
    commands: SyncSender<Command>,
    events: Mutex<Receiver<PlaybackEvent>>,
    next_id: u32,
}

impl Chipstream {
    pub(crate) fn new() -> (Self, Worker) {
        let (commands, command_rx) = mpsc::sync_channel(32);
        let (events, event_rx) = mpsc::channel();
        (
            Self {
                commands,
                events: Mutex::new(event_rx),
                next_id: 0,
            },
            Worker {
                commands: command_rx,
                events,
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
        if !gain.is_finite() || gain < 0.0 {
            return Err(ControlError::InvalidGain);
        }
        let next = self
            .next_id
            .checked_add(1)
            .ok_or(ControlError::ChannelIdsExhausted)?;
        let id = SongChannel(self.next_id);
        self.send(Command::Start(id, song.0.clone(), gain))?;
        self.next_id = next;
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
        ))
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

enum Sequencer {
    Vgm(VgmSequencer<'static>),
    Mdx(MdxSequencer<'static>),
}

impl Sequencer {
    fn new(data: SongData) -> Result<Self, String> {
        match data {
            SongData::Vgm(data) => {
                VgmSequencer::from_vgm(data.to_vec(), RATE, CHUNK, Default::default())
                    .map(Self::Vgm)
                    .map_err(|error| error.to_string())
            }
            SongData::Mdx { mdx, pdx } => MdxSequencer::from_mdx(
                mdx.to_vec(),
                pdx.map(|bytes| bytes.to_vec()),
                RATE,
                CHUNK,
                Default::default(),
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
}

struct Mixer {
    mixer: TimelineMixer,
    tracks: BTreeMap<SongChannel, Track>,
}

impl Mixer {
    fn new() -> Result<Self, String> {
        Ok(Self {
            mixer: TimelineMixer::new(SampleRate::from_hz(RATE)).map_err(|e| e.to_string())?,
            tracks: BTreeMap::new(),
        })
    }

    fn apply(&mut self, command: Command) -> Result<PlaybackEvent, (SongChannel, String)> {
        let id = match &command {
            Command::Start(id, ..)
            | Command::Gain(id, ..)
            | Command::Stop(id)
            | Command::Crossfade(id, ..) => *id,
        };
        let operation = || -> Result<PlaybackEvent, String> {
            match command {
                Command::Start(id, data, gain) => {
                    if self.tracks.contains_key(&id) {
                        return Err("song channel already exists".into());
                    }
                    let sequencer = Sequencer::new(data)?;
                    let channel = self.mixer.add_channel(gain).map_err(|e| e.to_string())?;
                    self.tracks.insert(id, Track { channel, sequencer });
                    Ok(PlaybackEvent::Started(id))
                }
                Command::Gain(id, gain, duration) => {
                    let track = self.tracks.get(&id).ok_or("song channel is not playing")?;
                    if self.mixer.position_frames().checked_add(duration).is_none() {
                        self.mixer.rebase();
                    }
                    self.mixer
                        .cancel_pending_gains(track.channel)
                        .map_err(|e| e.to_string())?;
                    self.mixer
                        .schedule_gain(track.channel, self.mixer.position_frames(), duration, gain)
                        .map_err(|e| e.to_string())?;
                    // Success is reported separately from song lifecycle events.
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
                Command::Crossfade(outgoing, incoming, gain, duration) => {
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
                    Ok(PlaybackEvent::CrossfadeStarted { outgoing, incoming })
                }
            }
        };
        operation().map_err(|error| (id, error))
    }

    fn render(&mut self) -> Result<(StereoBlock, Vec<PlaybackEvent>), String> {
        if self.mixer.position_frames() > u32::MAX - CHUNK as u32 {
            self.mixer.rebase();
        }
        let mut blocks = Vec::new();
        let mut ended = Vec::new();
        for (&id, track) in &mut self.tracks {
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
                Ok(None) => ended.push((id, PlaybackEvent::Finished(id))),
                Err(message) => ended.push((
                    id,
                    PlaybackEvent::Error {
                        channel: Some(id),
                        message,
                    },
                )),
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
        Ok((output, events))
    }
}

pub(crate) struct Worker {
    commands: Receiver<Command>,
    events: mpsc::Sender<PlaybackEvent>,
}

impl Worker {
    pub(crate) fn run(self, output: SyncSender<Result<StereoBlock, String>>) {
        if let Err(message) = self.run_inner(&output) {
            eprintln!("chipstream worker failed: {message}");
            let _ = self.events.send(PlaybackEvent::Error {
                channel: None,
                message: message.clone(),
            });
            let _ = output.send(Err(message));
        }
    }

    fn run_inner(&self, output: &SyncSender<Result<StereoBlock, String>>) -> Result<(), String> {
        let mut mixer = Mixer::new()?;
        loop {
            for command in self.commands.try_iter() {
                let event = match mixer.apply(command) {
                    Ok(event) => event,
                    Err((channel, message)) => PlaybackEvent::Error {
                        channel: Some(channel),
                        message,
                    },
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
            if output.send(Ok(block)).is_err() {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
#[path = "playback_tests.rs"]
mod tests;
