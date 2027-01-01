use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chipstream::audio::{NativeEffect, StereoBlock};
use chipstream::sequencer::{
    Chip, ChipFactoryRegistry, ExternalRom, ExternalRomKind, MdxSequencer, MdxSequencerOptions,
    NativeOutput, PlaybackDuration, PlaybackOptions, S98Sequencer, S98SequencerOptions,
    VgmSequencer, VgmSequencerCheckpoint, VgmSequencerOptions, XgmSequencer, XgmSequencerOptions,
    measure_mdx_duration_frames, measure_s98_duration_frames, measure_vgm_duration_frames,
    measure_xgm_duration_frames,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use ndsif_transport::{NdsifHostTimeline, NdsifOutputGain};
use soundlog::chip::event::StateEvent;
use soundlog::mdx::compat::normalize_mdx_for_playback;
use soundlog::mdx::convert::{to_vgm_stream_generator, to_vgm_stream_generator_with_loop_marker};
use soundlog::mdx::document::MdxDocument;
use soundlog::mdx::package::MdxPackage;
use soundlog::s98::{S98Document, S98LoopMarker, S98PlaybackOptions, S98VgmGenerator};
use soundlog::vgm::command::{Instance, VgmCommand};
use soundlog::vgm::{VGM_SAMPLE_RATE, VgmCallbackStream, stream::StreamResult};
use soundlog::xgm::{XgmDocument, XgmLoopMarker, XgmPlaybackOptions, XgmVgmGenerator};

use crate::channel_mute::{ChannelMute, TrackingSnapshot};
use crate::device::{DeviceHandle, DeviceLease};
use crate::library::{
    FOLDER_VOLUME_MAX_DB, FOLDER_VOLUME_MIN_DB, PlaybackSettings, RecordingSettings, VgmSettings,
    extension, folder_volume_gain, read_bounded, read_track, track_format,
};
use crate::routing::{PlaybackPlan, RoutingPlan};
use crate::visualizer::{
    PianoRoll, RollMode, Snapshot, SpectrumMonitor, WINDOW_SECONDS, is_pcm_spectrum_output,
};

const CHUNK_FRAMES: usize = 1024;
const QUEUE_BLOCKS: usize = 16;
const PREBUFFER_BLOCKS: usize = 8;
const SEEK_CHECKPOINT_SECONDS: usize = 10;
const SEEK_CHECKPOINT_COUNT: usize = 3;
#[cfg(test)]
const FADEOUT_SAMPLES: u32 = 2 * 44_100;
const YM2608_RHYTHM_ROM: &str = "ym2608_adpcm_rom.bin";
const YMF278B_ROM: &str = "yrw801.rom";

fn validate_folder_volume_gain(gain: f32) -> Result<()> {
    if !gain.is_finite()
        || !(folder_volume_gain(FOLDER_VOLUME_MIN_DB)..=folder_volume_gain(FOLDER_VOLUME_MAX_DB))
            .contains(&gain)
    {
        bail!("folder volume gain must be between -12 dB and +12 dB");
    }
    Ok(())
}

pub enum Event {
    Finished(u64),
    Error(u64, String),
    RecordingSaved(crate::recording::SavedRecording),
    RecordingError(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VolumeMode {
    Master,
    SoftwareOnly,
    Preparing,
}

pub struct Playback {
    control: Arc<PlaybackControl>,
    settings: PlaybackSettings,
    vgm_settings: VgmSettings,
    ym2608_rhythm_rom: Option<PathBuf>,
    audio_output_device: Option<String>,
    audio_sample_rate: Option<u32>,
    recording: Option<RecordingSettings>,
    volume: Arc<NdsifOutputGain>,
    next_folder_volume_gain: f32,
    gains: Arc<GainState>,
    generation: u64,
    backend: Arc<dyn PlaybackBackend>,
    worker_gate: Arc<Mutex<()>>,
    sender: mpsc::Sender<Event>,
    pub events: mpsc::Receiver<Event>,
}

trait PlaybackBackend: Send + Sync {
    fn play(&self, path: &Path, control: Arc<PlaybackControl>, looped: bool) -> Result<()>;
}

struct EmulationBackend;

fn record_and_play<C>(
    recording: Option<RecordingSettings>,
    control: &PlaybackControl,
    sender: &mpsc::Sender<Event>,
    start: impl FnOnce(&RecordingSettings) -> Result<C>,
    play: impl FnOnce() -> Result<()>,
    finish: impl FnOnce(C) -> Result<Option<crate::recording::SavedRecording>>,
) -> Result<()> {
    if control.cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let capture = recording
        .map(|settings| start(&settings))
        .transpose()
        .context("could not start recording")?;
    let playback = if control.cancel.load(Ordering::Acquire) {
        Ok(())
    } else {
        play()
    };
    match capture.map(finish).transpose() {
        Ok(Some(Some(path))) => {
            let _ = sender.send(Event::RecordingSaved(path));
            playback
        }
        Ok(Some(None)) if !control.cancel.load(Ordering::Acquire) && playback.is_ok() => {
            bail!("audio input produced no recording samples")
        }
        Ok(_) => playback,
        Err(error) if control.cancel.load(Ordering::Acquire) => {
            let _ = sender.send(Event::RecordingError(format!("{error:#}")));
            playback
        }
        Err(error) => Err(error.context("could not save recording")),
    }
}

impl PlaybackBackend for EmulationBackend {
    fn play(&self, path: &Path, control: Arc<PlaybackControl>, looped: bool) -> Result<()> {
        run(path, control, looped)
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum GainPart {
    Chip,
    Fm,
    Ssg,
    Melodic,
    Rhythm,
    MainOutputs,
    AuxOutputs,
}

impl GainPart {
    pub fn controls(chip: &Chip) -> &'static [(Self, &'static str)] {
        match chip {
            Chip::Ym2203 => &[(Self::Chip, "Chip"), (Self::Fm, "FM"), (Self::Ssg, "SSG")],
            Chip::Ym2608 | Chip::Ym2610b => &[
                (Self::Chip, "Chip"),
                (Self::Fm, "FM / ADPCM"),
                (Self::Ssg, "SSG"),
            ],
            Chip::Ym2413 => &[
                (Self::Chip, "Chip"),
                (Self::Melodic, "Melodic"),
                (Self::Rhythm, "Rhythm"),
            ],
            Chip::Ymf262 => &[
                (Self::Chip, "Chip"),
                (Self::MainOutputs, "A / B"),
                (Self::AuxOutputs, "C / D"),
            ],
            _ => &[(Self::Chip, "Chip")],
        }
    }

    fn for_output(chip: &Chip, output: NativeOutput) -> Option<Self> {
        match output {
            NativeOutput::Fm | NativeOutput::FmAdpcmLeft | NativeOutput::FmAdpcmRight => {
                Some(Self::Fm)
            }
            NativeOutput::SsgChannel(_) | NativeOutput::SsgMixed => Some(Self::Ssg),
            NativeOutput::Melodic => Some(Self::Melodic),
            NativeOutput::Rhythm => Some(Self::Rhythm),
            NativeOutput::Left | NativeOutput::Right if *chip == Chip::Ymf262 => {
                Some(Self::MainOutputs)
            }
            NativeOutput::LeftAux | NativeOutput::RightAux if *chip == Chip::Ymf262 => {
                Some(Self::AuxOutputs)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GainSource {
    pub chip: Chip,
    pub instance: Instance,
    pub variant_name: Option<&'static str>,
    pub hardware: bool,
    pub visual_only: bool,
    pub target: Option<crate::routing::Target>,
    pub target_device_name: Option<String>,
}

impl GainSource {
    pub fn display_name(&self) -> &'static str {
        self.variant_name
            .unwrap_or_else(|| crate::library::Track::chip_name(&self.chip))
    }
}

#[derive(Default)]
struct GainState {
    values: Mutex<HashMap<(Chip, GainPart), f32>>,
    revision: AtomicU64,
}

#[derive(Default)]
struct SeekRequest {
    pending: Option<u32>,
    latest: u32,
}

struct PlaybackControl {
    settings: PlaybackSettings,
    vgm_settings: VgmSettings,
    ym2608_rhythm_rom: Option<PathBuf>,
    audio_output_device: Option<String>,
    audio_sample_rate: Option<u32>,
    cancel: AtomicBool,
    recording_failed: Arc<AtomicBool>,
    paused: AtomicBool,
    seek_available: AtomicBool,
    seeking: AtomicBool,
    seek_serial: AtomicU64,
    seek_progress: AtomicU64,
    seek_request: Mutex<SeekRequest>,
    frames: AtomicU64,
    sample_rate: AtomicU32,
    visual_clock: PresentationClock,
    silence_clock: PresentationClock,
    visualizer: Mutex<PianoRoll>,
    spectrum: SpectrumMonitor,
    preview: Mutex<PreviewState>,
    volume: Arc<NdsifOutputGain>,
    folder_volume_gain: AtomicU32,
    gains: Arc<GainState>,
    channel_mute: Arc<ChannelMute>,
    gain_sources: Mutex<Option<Vec<GainSource>>>,
    volume_mode: AtomicU8,
    first_presentation: OnceLock<Instant>,
    hardware_timeline: OnceLock<Arc<NdsifHostTimeline>>,
}

impl PlaybackControl {
    #[cfg(test)]
    fn new(volume: Arc<NdsifOutputGain>) -> Self {
        Self::with_gains(volume, Arc::new(GainState::default()))
    }

    fn with_gains(volume: Arc<NdsifOutputGain>, gains: Arc<GainState>) -> Self {
        Self {
            settings: PlaybackSettings::default(),
            vgm_settings: VgmSettings::default(),
            ym2608_rhythm_rom: None,
            audio_output_device: None,
            audio_sample_rate: None,
            cancel: AtomicBool::new(false),
            recording_failed: Arc::new(AtomicBool::new(false)),
            paused: AtomicBool::new(false),
            seek_available: AtomicBool::new(false),
            seeking: AtomicBool::new(false),
            seek_serial: AtomicU64::new(0),
            seek_progress: AtomicU64::new(0),
            seek_request: Mutex::new(SeekRequest::default()),
            frames: AtomicU64::new(0),
            sample_rate: AtomicU32::new(0),
            visual_clock: PresentationClock::new(),
            silence_clock: PresentationClock::new(),
            visualizer: Mutex::new(PianoRoll::default()),
            spectrum: SpectrumMonitor::default(),
            preview: Mutex::new(PreviewState::default()),
            volume,
            folder_volume_gain: AtomicU32::new(1.0_f32.to_bits()),
            gains,
            channel_mute: Arc::new(ChannelMute::default()),
            gain_sources: Mutex::new(None),
            volume_mode: AtomicU8::new(VolumeMode::Master as u8),
            first_presentation: OnceLock::new(),
            hardware_timeline: OnceLock::new(),
        }
    }

    fn elapsed_seconds(&self) -> u64 {
        let rate = self.sample_rate.load(Ordering::Relaxed);
        if rate == 0 {
            0
        } else {
            self.frames.load(Ordering::Relaxed) / u64::from(rate)
        }
    }

    fn take_seek_request(&self) -> Result<Option<(u32, u64)>> {
        let mut request = self
            .seek_request
            .lock()
            .map_err(|_| anyhow::anyhow!("seek request state is unavailable"))?;
        Ok(request
            .pending
            .take()
            .map(|target| (target, self.seek_serial.load(Ordering::Acquire))))
    }

    fn queue_seek(&self, request: &mut SeekRequest, target: u32) {
        request.pending = Some(target);
        request.latest = target;
        let serial = self
            .seek_serial
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        self.seek_progress
            .store(serial.wrapping_shl(7), Ordering::Release);
        self.seeking.store(true, Ordering::Release);
    }

    fn update_seek_progress(&self, serial: u64, position: usize, target: usize) {
        let percent = if target == 0 {
            100
        } else {
            (position.min(target) as u128 * 100 / target as u128) as u64
        };
        // Keep the request generation alongside the percentage so an old replay
        // cannot overwrite progress after a newer seek has been requested.
        let generation = serial.wrapping_shl(7);
        let mut current = self.seek_progress.load(Ordering::Acquire);
        while current & !0x7f == generation && current & 0x7f < percent {
            match self.seek_progress.compare_exchange_weak(
                current,
                generation | percent,
                Ordering::Release,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(updated) => current = updated,
            }
        }
    }
}

struct PresentationClock {
    epoch: Instant,
    sequence: AtomicU64,
    start_frame: AtomicU64,
    end_frame: AtomicU64,
    start_nanos: AtomicU64,
}

impl PresentationClock {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            sequence: AtomicU64::new(0),
            start_frame: AtomicU64::new(0),
            end_frame: AtomicU64::new(0),
            start_nanos: AtomicU64::new(0),
        }
    }

    fn publish(&self, start: u64, count: u64, presentation: Instant) -> Result<()> {
        let nanos = u64::try_from(
            presentation
                .saturating_duration_since(self.epoch)
                .as_nanos(),
        )
        .context("audio presentation time overflow")?;
        let end = start
            .checked_add(count)
            .context("audio frame count overflow")?;
        self.sequence.fetch_add(1, Ordering::AcqRel);
        self.start_frame.store(start, Ordering::Relaxed);
        self.end_frame.store(end, Ordering::Relaxed);
        self.start_nanos.store(nanos, Ordering::Relaxed);
        self.sequence.fetch_add(1, Ordering::Release);
        Ok(())
    }

    fn position(&self, now: Instant, rate: u32) -> Result<u64> {
        if rate == 0 {
            return Ok(0);
        }
        for _ in 0..8 {
            let before = self.sequence.load(Ordering::Acquire);
            if before == 0 {
                return Ok(0);
            }
            if !before.is_multiple_of(2) {
                std::hint::spin_loop();
                continue;
            }
            let start = self.start_frame.load(Ordering::Relaxed);
            let end = self.end_frame.load(Ordering::Relaxed);
            let at = self.start_nanos.load(Ordering::Relaxed);
            if before != self.sequence.load(Ordering::Acquire) {
                continue;
            }
            let now = now.saturating_duration_since(self.epoch).as_nanos();
            let at = u128::from(at);
            let distance = now.abs_diff(at) * u128::from(rate) / 1_000_000_000;
            let distance = u64::try_from(distance).unwrap_or(u64::MAX);
            return Ok(if now < at {
                start.saturating_sub(distance)
            } else {
                start.saturating_add(distance).min(end)
            });
        }
        bail!("piano roll presentation clock is busy")
    }
}

impl Playback {
    pub fn new() -> Self {
        let (sender, events) = mpsc::channel();
        let volume = Arc::new(NdsifOutputGain::new());
        let gains = Arc::new(GainState::default());
        Self {
            control: Arc::new(PlaybackControl::with_gains(volume.clone(), gains.clone())),
            settings: PlaybackSettings::default(),
            vgm_settings: VgmSettings::default(),
            ym2608_rhythm_rom: None,
            audio_output_device: None,
            audio_sample_rate: None,
            recording: None,
            volume,
            next_folder_volume_gain: 1.0,
            gains,
            generation: 0,
            backend: Arc::new(EmulationBackend),
            worker_gate: Arc::new(Mutex::new(())),
            sender,
            events,
        }
    }

    pub fn play(&mut self, path: PathBuf, looped: bool, preview_mute: Option<&ChannelMute>) {
        self.start(path, looped, None, preview_mute);
    }

    pub fn set_settings(&mut self, settings: PlaybackSettings) {
        self.settings = settings;
    }

    pub fn set_vgm_settings(&mut self, settings: VgmSettings) {
        self.vgm_settings = settings;
    }

    pub fn set_ym2608_rhythm_rom(&mut self, path: Option<PathBuf>) {
        self.ym2608_rhythm_rom = path;
    }

    pub fn active_vgm_settings(&self) -> VgmSettings {
        self.control.vgm_settings
    }

    pub fn set_audio_output_device(&mut self, device_id: Option<String>) {
        self.audio_output_device = device_id;
    }

    pub fn set_audio_sample_rate(&mut self, sample_rate: Option<u32>) {
        self.audio_sample_rate = sample_rate;
    }

    pub fn set_recording(&mut self, recording: Option<RecordingSettings>) {
        self.recording = recording;
    }

    pub fn play_hardware(
        &mut self,
        path: PathBuf,
        looped: bool,
        devices: DeviceHandle<ndsif_transport::NdsifSerialTransport>,
        plan: PlaybackPlan,
        preview_mute: Option<&ChannelMute>,
    ) {
        self.start(path, looped, Some((devices, plan)), preview_mute);
    }

    fn start(
        &mut self,
        path: PathBuf,
        looped: bool,
        hardware: Option<(
            DeviceHandle<ndsif_transport::NdsifSerialTransport>,
            PlaybackPlan,
        )>,
        preview_mute: Option<&ChannelMute>,
    ) {
        self.stop();
        let mut control = PlaybackControl::with_gains(self.volume.clone(), self.gains.clone());
        control
            .folder_volume_gain
            .store(self.next_folder_volume_gain.to_bits(), Ordering::Relaxed);
        control.settings = self.settings;
        control.vgm_settings = self.vgm_settings;
        control.ym2608_rhythm_rom = self.ym2608_rhythm_rom.clone();
        control.audio_output_device = self.audio_output_device.clone();
        control.audio_sample_rate = self.audio_sample_rate;
        self.control = Arc::new(control);
        if let Some(preview_mute) = preview_mute {
            self.control.channel_mute.copy_selections_from(preview_mute);
        }
        if hardware.is_some() {
            self.control
                .volume_mode
                .store(VolumeMode::Preparing as u8, Ordering::Release);
        }
        let control = self.control.clone();
        let sender = self.sender.clone();
        let backend = self.backend.clone();
        let worker_gate = self.worker_gate.clone();
        let generation = self.generation;
        let recording = self.recording.clone();
        thread::spawn(move || {
            let result = match worker_gate.lock() {
                Ok(_guard) if control.cancel.load(Ordering::Acquire) => Ok(()),
                Ok(_guard) => record_and_play(
                    recording,
                    &control,
                    &sender,
                    |settings| {
                        crate::recording::Capture::start(
                            settings,
                            &path,
                            control.recording_failed.clone(),
                        )
                    },
                    || match hardware {
                        Some((devices, plan)) => {
                            run_hardware(&path, control.clone(), looped, devices, plan)
                        }
                        None => backend.play(&path, control.clone(), looped),
                    },
                    crate::recording::Capture::finish,
                ),
                Err(_) => Err(anyhow::anyhow!("previous playback worker failed")),
            };
            if !control.cancel.load(Ordering::Relaxed) {
                let event = match result {
                    Ok(()) => Event::Finished(generation),
                    Err(error) => Event::Error(generation, format!("{error:#}")),
                };
                let _ = sender.send(event);
            }
        });
    }

    pub fn stop(&mut self) {
        self.control.cancel.store(true, Ordering::Release);
        if let Some(timeline) = self.control.hardware_timeline.get() {
            timeline.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn stop_and_wait(&mut self) {
        self.stop();
        let _guard = self.worker_gate.lock();
    }

    pub fn set_paused(&self, paused: bool) {
        self.control.paused.store(paused, Ordering::Relaxed);
    }

    pub fn seek_available(&self) -> bool {
        self.control.seek_available.load(Ordering::Acquire)
            && !self.control.cancel.load(Ordering::Acquire)
            && self
                .control
                .first_presentation
                .get()
                .is_some_and(|presentation| Instant::now() >= *presentation)
    }

    pub fn is_seeking(&self) -> bool {
        self.control.seeking.load(Ordering::Acquire)
    }

    pub fn seek_progress(&self) -> Option<u8> {
        self.is_seeking()
            .then(|| (self.control.seek_progress.load(Ordering::Acquire) & 0x7f) as u8)
    }

    pub fn playback_fraction(&self, total: u32) -> Option<f32> {
        let rate = self.control.sample_rate.load(Ordering::Acquire);
        if rate == 0 || total == 0 {
            return None;
        }
        let elapsed = self.control.frames.load(Ordering::Acquire) as f64 / f64::from(rate);
        Some((elapsed * f64::from(VGM_SAMPLE_RATE) / f64::from(total)).clamp(0.0, 1.0) as f32)
    }

    pub fn request_seek(&self, target: u32) -> Result<()> {
        if !self.seek_available() {
            bail!("seeking is unavailable for this playback");
        }
        let mut request = self
            .control
            .seek_request
            .lock()
            .map_err(|_| anyhow::anyhow!("seek request state is unavailable"))?;
        self.control.queue_seek(&mut request, target);
        Ok(())
    }

    pub fn request_seek_relative(&self, seconds: i32, total: u32) -> Result<u32> {
        if !self.seek_available() {
            bail!("seeking is unavailable for this playback");
        }
        let rate = self.control.sample_rate.load(Ordering::Acquire);
        if total == 0 || rate == 0 {
            bail!("relative seeking requires a finite duration and sample rate");
        }
        let mut request = self
            .control
            .seek_request
            .lock()
            .map_err(|_| anyhow::anyhow!("seek request state is unavailable"))?;
        let current = if self.control.seeking.load(Ordering::Acquire) {
            request.latest.min(total - 1)
        } else {
            let frames = self.control.frames.load(Ordering::Acquire);
            (u128::from(frames) * u128::from(VGM_SAMPLE_RATE) / u128::from(rate))
                .min(u128::from(total - 1)) as u32
        };
        let target = (i64::from(current) + i64::from(seconds) * i64::from(VGM_SAMPLE_RATE))
            .clamp(0, i64::from(total - 1)) as u32;
        if target != current {
            self.control.queue_seek(&mut request, target);
        }
        Ok(target)
    }

    pub fn set_volume(&self, volume: f32) -> Result<()> {
        self.volume.set(volume).map_err(anyhow::Error::msg)
    }

    pub fn set_next_folder_volume_gain(&mut self, gain: f32) -> Result<()> {
        validate_folder_volume_gain(gain)?;
        self.next_folder_volume_gain = gain;
        Ok(())
    }

    pub fn set_folder_volume_gain(&self, gain: f32) -> Result<()> {
        validate_folder_volume_gain(gain)?;
        self.control
            .folder_volume_gain
            .store(gain.to_bits(), Ordering::Release);
        Ok(())
    }

    pub fn set_chip_gain(&self, chip: Chip, part: GainPart, gain: f32) -> Result<()> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            bail!("chip gain must be between 0% and 100%");
        }
        let mut values = self
            .gains
            .values
            .lock()
            .map_err(|_| anyhow::anyhow!("chip gain state is unavailable"))?;
        values.insert((chip, part), gain);
        self.gains.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub fn channel_mute(&self) -> &ChannelMute {
        &self.control.channel_mute
    }

    pub fn gain_sources(&self) -> Result<Option<Vec<GainSource>>> {
        self.control
            .gain_sources
            .lock()
            .map(|sources| sources.clone())
            .map_err(|_| anyhow::anyhow!("chip gain sources are unavailable"))
    }

    pub fn volume_mode(&self) -> VolumeMode {
        match self.control.volume_mode.load(Ordering::Acquire) {
            0 => VolumeMode::Master,
            1 => VolumeMode::SoftwareOnly,
            2 => VolumeMode::Preparing,
            _ => unreachable!("invalid volume mode"),
        }
    }

    pub fn elapsed_seconds(&self) -> u64 {
        self.control.elapsed_seconds()
    }

    pub fn waiting_for_start(&self) -> bool {
        self.waiting_for_start_at(Instant::now())
    }

    fn waiting_for_start_at(&self, now: Instant) -> bool {
        self.control.settings.start_delay_millis > 0
            && self
                .control
                .first_presentation
                .get()
                .is_none_or(|presentation| now < *presentation)
    }

    pub fn visual_snapshot(&self, mode: RollMode) -> Result<Snapshot> {
        self.visual_snapshot_at(Instant::now(), mode)
    }

    pub fn visual_snapshot_with_preview(
        &self,
        mode: RollMode,
        preview: Option<&IdlePreview>,
    ) -> Result<Snapshot> {
        let live = self.visual_snapshot(mode)?;
        if mode == RollMode::Incoming
            && (live.rate == 0 || live.preparing)
            && !self.is_seeking()
            && let Some(preview) = preview
        {
            let mut snapshot = preview.visual_snapshot_for_playback(&live)?;
            snapshot.spectrum = live.spectrum.or(snapshot.spectrum);
            return Ok(snapshot);
        }
        Ok(live)
    }

    fn visual_snapshot_at(&self, now: Instant, mode: RollMode) -> Result<Snapshot> {
        let rate = self.control.sample_rate.load(Ordering::Relaxed);
        let position = self.control.visual_clock.position(now, rate)?;
        if self.is_seeking() {
            return Ok(Snapshot {
                position,
                rate,
                preparing: true,
                scanning: true,
                ..Snapshot::default()
            });
        }
        let started = self
            .control
            .first_presentation
            .get()
            .is_some_and(|presentation| now >= *presentation);
        let (notes, scanned, incomplete, preparing, scanning) = match mode {
            RollMode::Trail => {
                let mut visualizer = self
                    .control
                    .visualizer
                    .lock()
                    .map_err(|_| anyhow::anyhow!("piano roll state is unavailable"))?;
                let incomplete = visualizer.incomplete();
                let mut notes = if started {
                    visualizer.snapshot(position, rate, mode)
                } else {
                    Vec::new()
                };
                drop(visualizer);
                let has_ay = self
                    .control
                    .gain_sources
                    .lock()
                    .map_err(|_| anyhow::anyhow!("chip gain sources are unavailable"))?
                    .as_ref()
                    .is_some_and(|sources| {
                        sources.iter().any(|source| source.chip == Chip::Ay8910)
                    });
                let mut incomplete = incomplete;
                let mut preparing = false;
                if has_ay {
                    let mut preview = self
                        .control
                        .preview
                        .lock()
                        .map_err(|_| anyhow::anyhow!("piano roll preview is unavailable"))?;
                    if let Some(error) = &preview.error {
                        bail!("piano roll preview: {error}");
                    }
                    preparing = !preview.done && preview.scanned < position;
                    if started && !preparing {
                        notes.extend(
                            preview
                                .roll
                                .snapshot(position, rate, mode)
                                .into_iter()
                                .filter(|note| note.chip == crate::visualizer::AY8910_INDEX),
                        );
                    }
                    incomplete |= preview.roll.incomplete();
                }
                (notes, position, incomplete, preparing, preparing)
            }
            RollMode::Incoming => {
                let mut preview = self
                    .control
                    .preview
                    .lock()
                    .map_err(|_| anyhow::anyhow!("piano roll preview is unavailable"))?;
                if let Some(error) = &preview.error {
                    bail!("piano roll preview: {error}");
                }
                let incomplete = preview.roll.incomplete();
                let preparing = !preview.done
                    && (rate == 0 || preview.scanned < position.saturating_add(u64::from(rate)));
                let scanning = !preview.done
                    && (rate == 0
                        || preview.scanned
                            < position.saturating_add(u64::from(rate) * WINDOW_SECONDS));
                (
                    if preview.done || preview.scanned >= position {
                        preview.roll.snapshot(position, rate, mode)
                    } else {
                        Vec::new()
                    },
                    preview.scanned,
                    incomplete,
                    preparing,
                    scanning,
                )
            }
        };
        let leading_silence = if mode == RollMode::Incoming {
            let total = self.control.settings.start_delay_frames(rate);
            total.saturating_sub(self.control.silence_clock.position(now, rate)?)
        } else {
            0
        };
        Ok(Snapshot {
            position,
            rate,
            notes,
            spectrum: self.control.spectrum.spectrum(position, rate)?,
            scanned,
            incomplete,
            started,
            preparing,
            scanning,
            ..Snapshot::default()
        }
        .with_leading_silence(leading_silence))
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Sequencer {
    Vgm(VgmSequencer<'static>),
    Mdx(MdxSequencer<'static>),
    S98(S98Sequencer<'static>),
    Xgm(XgmSequencer<'static>),
}

enum PreviewLoopMarker {
    Mdx(soundlog::mdx::convert::MdxLoopMarker),
    S98(S98LoopMarker),
    Xgm(XgmLoopMarker),
}

impl PreviewLoopMarker {
    fn reached(&self) -> bool {
        match self {
            Self::Mdx(marker) => marker.reached(),
            Self::S98(marker) => marker.reached(),
            Self::Xgm(marker) => marker.reached(),
        }
    }
}

struct RhythmRomPaths<'a> {
    directory: &'a Path,
    configured: Option<&'a Path>,
}

type VisualEvents = Rc<RefCell<Vec<(u8, Instance, usize, Vec<StateEvent>)>>>;

#[derive(Default)]
struct PreviewState {
    roll: PianoRoll,
    scanned: u64,
    done: bool,
    error: Option<String>,
}

pub struct IdlePreview {
    control: Arc<PlaybackControl>,
}

impl IdlePreview {
    #[cfg(test)]
    pub fn start(path: PathBuf, looped: bool, plan: Option<&PlaybackPlan>) -> Result<Self> {
        Self::start_with_settings(
            path,
            looped,
            plan,
            PlaybackSettings::default(),
            VgmSettings::default(),
        )
    }

    pub fn start_with_settings(
        path: PathBuf,
        looped: bool,
        plan: Option<&PlaybackPlan>,
        settings: PlaybackSettings,
        vgm_settings: VgmSettings,
    ) -> Result<Self> {
        let mut control = PlaybackControl::with_gains(
            Arc::new(NdsifOutputGain::new()),
            Arc::new(GainState::default()),
        );
        control.settings = settings;
        control.vgm_settings = vgm_settings;
        let control = Arc::new(control);
        let rate = VGM_SAMPLE_RATE;
        control.sample_rate.store(rate, Ordering::Release);
        let routes = plan.map_or_else(Vec::new, |plan| plan.routes.clone());
        let plan_for_preview = plan.cloned();
        let state = Arc::clone(&control);
        thread::Builder::new()
            .name("piano-roll-idle-preview".into())
            .spawn(move || {
                let _guard = PreviewPanicGuard(Arc::clone(&state));
                let result = (|| {
                    let mut factories = ChipFactoryRegistry::new();
                    let routing = plan_for_preview.as_ref().map_or_else(
                        || RoutingPlan::new(&[], vgm_settings),
                        |plan| plan.routing.clone(),
                    );
                    crate::adapter::register_software_adapters(
                        &mut factories,
                        &routing,
                        crate::adapter::AdapterMode::Preview,
                    );
                    let mut sequencer =
                        Sequencer::create(&path, rate, looped, factories, None, settings)?;
                    if state.cancel.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let mut sources = Sequencer::gain_sources(&sequencer, &routes);
                    sequencer.add_spectrum_taps(&sources, &state.spectrum)?;
                    prepare_visual_sources(&path, &routes, &mut sources)?;
                    set_source_targets(&mut sources, &routing, plan_for_preview.as_ref());
                    run_preview(&path, rate, looped, &state, &state.cancel, Some(sources))
                })();
                if let Err(error) = result
                    && let Ok(mut preview) = state.preview.lock()
                {
                    preview.error = Some(format!("{error:#}"));
                }
            })
            .context("start piano roll preview worker")?;
        Ok(Self { control })
    }
}

#[cfg(test)]
fn register_ay_emulation(factories: &mut ChipFactoryRegistry, settings: VgmSettings) {
    crate::adapter::register_software_adapters(
        factories,
        &RoutingPlan::new(&[], settings),
        crate::adapter::AdapterMode::Playback,
    );
}

impl IdlePreview {
    pub fn gain_sources(&self) -> Result<Option<Vec<GainSource>>> {
        self.control
            .gain_sources
            .lock()
            .map(|sources| sources.clone())
            .map_err(|_| anyhow::anyhow!("chip gain sources are unavailable"))
    }

    pub fn channel_mute(&self) -> &ChannelMute {
        &self.control.channel_mute
    }

    pub fn visual_snapshot(&self, mode: RollMode) -> Result<Snapshot> {
        self.snapshot_at(mode, 0, false).map(|snapshot| {
            let silence = if mode == RollMode::Incoming {
                self.control.settings.start_delay_frames(snapshot.rate)
            } else {
                0
            };
            snapshot.with_leading_silence(silence)
        })
    }

    fn visual_snapshot_for_playback(&self, live: &Snapshot) -> Result<Snapshot> {
        let rate = self.control.sample_rate.load(Ordering::Acquire);
        let position = if live.rate == 0 {
            0
        } else {
            u64::try_from(u128::from(live.position) * u128::from(rate) / u128::from(live.rate))
                .context("piano roll preview position overflow")?
        };
        let leading_silence = if live.rate == 0 {
            self.control.settings.start_delay_frames(rate)
        } else {
            u64::try_from(
                u128::from(live.leading_silence) * u128::from(rate) / u128::from(live.rate),
            )
            .context("piano roll preview delay overflow")?
        };
        self.snapshot_at(RollMode::Incoming, position, live.started)
            .map(|snapshot| snapshot.with_leading_silence(leading_silence))
    }

    fn snapshot_at(&self, mode: RollMode, position: u64, started: bool) -> Result<Snapshot> {
        let mut preview = self
            .control
            .preview
            .lock()
            .map_err(|_| anyhow::anyhow!("piano roll preview is unavailable"))?;
        if let Some(error) = &preview.error {
            bail!("piano roll preview: {error}");
        }
        let rate = self.control.sample_rate.load(Ordering::Acquire);
        let scanning = !preview.done
            && preview.scanned < position.saturating_add(u64::from(rate) * WINDOW_SECONDS);
        let preparing = mode == RollMode::Incoming
            && !preview.done
            && preview.scanned < position.saturating_add(u64::from(rate));
        let scanned = preview.scanned;
        let incomplete = preview.roll.incomplete();
        let notes = if mode == RollMode::Incoming {
            preview.roll.snapshot(position, rate, mode)
        } else {
            Vec::new()
        };
        Ok(Snapshot {
            rate,
            position,
            started,
            notes,
            spectrum: self.control.spectrum.spectrum(position, rate)?,
            scanned,
            incomplete,
            preparing,
            scanning,
            ..Snapshot::default()
        })
    }
}

impl Drop for IdlePreview {
    fn drop(&mut self) {
        self.control.cancel.store(true, Ordering::Release);
    }
}

struct PreviewWorker {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

struct PreviewPanicGuard(Arc<PlaybackControl>);

impl Drop for PreviewPanicGuard {
    fn drop(&mut self) {
        if thread::panicking()
            && let Ok(mut preview) = self.0.preview.lock()
        {
            preview.error = Some("preview worker panicked".into());
        }
    }
}

impl PreviewWorker {
    fn start(path: &Path, rate: u32, looped: bool, control: &Arc<PlaybackControl>) -> Result<Self> {
        let path = path.to_owned();
        let control = Arc::clone(control);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("piano-roll-preview".into())
            .spawn(move || {
                let _panic_guard = PreviewPanicGuard(Arc::clone(&control));
                if let Err(error) = run_preview(&path, rate, looped, &control, &worker_stop, None)
                    && let Ok(mut preview) = control.preview.lock()
                {
                    preview.error = Some(format!("{error:#}"));
                }
            })
            .context("start piano roll preview worker")?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn mdx_package(path: &Path, bytes: Vec<u8>) -> Result<MdxPackage> {
    let normalized = normalize_mdx_for_playback(&bytes).map_err(anyhow::Error::msg)?;
    let mdx = MdxDocument::parse(normalized.as_ref()).context("parse MDX")?;
    let pdx = mdx
        .header
        .pdx_name
        .as_deref()
        .map(|name| resolve_pdx(path, name))
        .transpose()?
        .map(|path| read_track(&path))
        .transpose()?;
    Ok(MdxPackage::parse_owned(normalized.into_owned(), pdx)?)
}

fn mdx_options(looped: bool, settings: PlaybackSettings) -> MdxSequencerOptions {
    MdxSequencerOptions {
        playback: PlaybackOptions {
            loop_count: if looped {
                None
            } else {
                Some(settings.loop_count)
            },
            fadeout: (!looped).then(|| Duration::from_millis(u64::from(settings.fadeout_millis))),
            ..Default::default()
        },
        max_duration: if looped {
            None
        } else {
            MdxSequencerOptions::default().max_duration
        },
        ..MdxSequencerOptions::default()
    }
}

fn s98_options(looped: bool, settings: PlaybackSettings) -> S98SequencerOptions {
    S98SequencerOptions {
        playback: mdx_options(looped, settings).playback,
        max_duration: if looped {
            None
        } else {
            S98SequencerOptions::default().max_duration
        },
        ..Default::default()
    }
}

fn xgm_options(looped: bool, settings: PlaybackSettings) -> XgmSequencerOptions {
    XgmSequencerOptions {
        playback: mdx_options(looped, settings).playback,
        max_duration: if looped {
            None
        } else {
            XgmSequencerOptions::default().max_duration
        },
        ..Default::default()
    }
}

fn vgm_options(looped: bool, settings: PlaybackSettings) -> VgmSequencerOptions {
    VgmSequencerOptions {
        playback: mdx_options(looped, settings).playback,
        loop_base: (!looped).then_some(0),
        loop_modifier: (!looped).then_some(0x10),
        ..Default::default()
    }
}

pub fn measure_duration(
    path: &Path,
    looped: bool,
    settings: PlaybackSettings,
) -> Result<PlaybackDuration> {
    let bytes = read_track(path)?;
    let duration = match track_format(path) {
        "MDX" => measure_mdx_duration_frames(
            mdx_package(path, bytes)?,
            VGM_SAMPLE_RATE,
            mdx_options(looped, settings),
        )?,
        "S98" => measure_s98_duration_frames(
            S98Document::parse(&bytes).context("parse S98")?,
            VGM_SAMPLE_RATE,
            s98_options(looped, settings),
        )?,
        "XGM" => measure_xgm_duration_frames(
            XgmDocument::parse(&bytes).context("parse XGM")?,
            VGM_SAMPLE_RATE,
            xgm_options(looped, settings),
        )?,
        _ => measure_vgm_duration_frames(&bytes, VGM_SAMPLE_RATE, vgm_options(looped, settings))?,
    };
    Ok(duration)
}

fn prepare_visual_sources(
    path: &Path,
    routes: &[chipstream_ndsif::NdsifRoute],
    sources: &mut Vec<GainSource>,
) -> Result<()> {
    if matches!(track_format(path), "MDX" | "XGM") {
        return Ok(());
    }
    let bytes = read_track(path)?;
    let header = if track_format(path) == "S98" {
        s98_header(&bytes)?
    } else {
        soundlog::vgm::VgmHeader::from_bytes(&bytes)?
    };
    if track_format(path) != "S98" {
        let extra = header.extra_header_from_bytes(&bytes)?;
        for source in sources.iter_mut() {
            source.variant_name = crate::library::vgm_variant_name(
                &header,
                extra.as_ref(),
                &source.chip,
                source.instance,
            );
        }
    }
    for (instance, chip, _) in header.chip_instances().iter() {
        if *chip == Chip::Ay8910
            && !sources
                .iter()
                .any(|source| source.chip == *chip && source.instance == *instance)
        {
            let hardware = routes
                .iter()
                .any(|route| route.chip == *chip && route.source == *instance);
            sources.push(GainSource {
                chip: chip.clone(),
                instance: *instance,
                variant_name: None,
                hardware,
                visual_only: !hardware,
                target: None,
                target_device_name: None,
            });
        }
    }
    Ok(())
}

fn s98_header(bytes: &[u8]) -> Result<soundlog::VgmHeader> {
    let document = S98Document::parse(bytes).context("parse S98")?;
    let generator = S98VgmGenerator::new(document, Default::default())?;
    Ok(generator.vgm_header().clone())
}

fn set_source_targets(
    sources: &mut [GainSource],
    routing: &RoutingPlan,
    plan: Option<&PlaybackPlan>,
) {
    for source in sources {
        if source.visual_only {
            source.target = Some(crate::routing::Target::Silent);
            continue;
        }
        let instance = match source.instance {
            Instance::Primary => crate::routing::ChipInstance::Primary,
            Instance::Secondary => crate::routing::ChipInstance::Secondary,
        };
        source.target = routing
            .assignments()
            .iter()
            .find(|assignment| {
                assignment.source.chip == source.chip && assignment.source.instance == instance
            })
            .filter(|assignment| {
                matches!(assignment.target, crate::routing::Target::Hardware { .. })
                    == source.hardware
            })
            .map(|assignment| assignment.target.clone());
        source.target_device_name = match &source.target {
            Some(crate::routing::Target::Hardware { device_id, .. }) => plan
                .and_then(|plan| plan.device_names.get(device_id))
                .filter(|name| !name.is_empty())
                .cloned(),
            _ => None,
        };
    }
}

fn run_preview(
    path: &Path,
    rate: u32,
    looped: bool,
    control: &PlaybackControl,
    stop: &AtomicBool,
    mut initial_sources: Option<Vec<GainSource>>,
) -> Result<()> {
    if rate == 0 {
        bail!("piano roll preview sample rate must be nonzero");
    }
    let bytes = read_track(path)?;
    let (mut stream, marker) = if extension(path) == "mdx" {
        let package = mdx_package(path, bytes)?;
        let options = mdx_options(looped, control.settings);
        let (generator, marker) = if looped {
            (to_vgm_stream_generator(package, options.into())?, None)
        } else {
            let (generator, marker) =
                to_vgm_stream_generator_with_loop_marker(package, options.into())?;
            (generator, Some(PreviewLoopMarker::Mdx(marker)))
        };
        let mut stream = VgmCallbackStream::from_generator(generator);
        stream.track_state::<soundlog::chip::state::Ym2151State>(
            Instance::Primary,
            options.ym2151_clock as f32,
        );
        (stream, marker)
    } else if track_format(path) == "S98" {
        let document = S98Document::parse(&bytes).context("parse S98")?;
        let options: S98PlaybackOptions = s98_options(looped, control.settings).into();
        let (generator, marker) = if !looped && control.settings.fadeout_samples() > 0 {
            let (generator, marker) = S98VgmGenerator::new_with_loop_marker(document, options)?;
            (generator, Some(PreviewLoopMarker::S98(marker)))
        } else {
            (S98VgmGenerator::new(document, options)?, None)
        };
        let header = generator.vgm_header().clone();
        let mut stream = VgmCallbackStream::from_generator(Box::new(generator));
        stream.track_chips(&header.chip_instances());
        (stream, marker)
    } else if track_format(path) == "XGM" {
        let document = XgmDocument::parse(&bytes).context("parse XGM")?;
        let header = document.header.timing.vgm_header();
        let options = XgmPlaybackOptions {
            loop_count: if looped {
                None
            } else {
                Some(control.settings.loop_count)
            },
            max_duration: if looped {
                None
            } else {
                XgmPlaybackOptions::default().max_duration
            },
            ..Default::default()
        };
        let (generator, marker) = if !looped && control.settings.fadeout_samples() > 0 {
            let (generator, marker) = XgmVgmGenerator::new_with_loop_marker(document, options)?;
            (generator, Some(PreviewLoopMarker::Xgm(marker)))
        } else {
            (XgmVgmGenerator::new(document, options)?, None)
        };
        let mut stream = VgmCallbackStream::from_generator(Box::new(generator));
        stream.track_chips(&header.chip_instances());
        (stream, marker)
    } else {
        let header = soundlog::vgm::VgmHeader::from_bytes(&bytes)?;
        let extra = header.extra_header_from_bytes(&bytes)?;
        let mut instances = header.chip_instances();
        if let Some(extra) = extra {
            use soundlog::vgm::header::ChipId;
            for (instance, chip, clock) in &mut instances.0 {
                let id = match chip {
                    Chip::Sn76489 => ChipId::Sn76489,
                    Chip::Ay8910 => ChipId::Ay8910,
                    Chip::Ym2151 => ChipId::Ym2151,
                    Chip::Ym2203 => ChipId::Ym2203,
                    Chip::Ym2413 => ChipId::Ym2413,
                    Chip::Ym2608 => ChipId::Ym2608,
                    Chip::Ym2610b => ChipId::Ym2610,
                    Chip::Ym2612 => ChipId::Ym2612,
                    Chip::Ym3526 => ChipId::Ym3526,
                    Chip::Y8950 => ChipId::Y8950,
                    Chip::Ym3812 => ChipId::Ym3812,
                    Chip::Ymf262 => ChipId::Ymf262,
                    Chip::Ymf278b => ChipId::Ymf278b,
                    Chip::Ymf271 => ChipId::Ymf271,
                    Chip::WonderSwan => ChipId::WonderSwan,
                    Chip::Vsu => ChipId::Vsu,
                    Chip::Saa1099 => ChipId::Saa1099,
                    Chip::K051649 => ChipId::K051649,
                    Chip::Huc6280 => ChipId::Huc6280,
                    Chip::Pokey => ChipId::Pokey,
                    Chip::GbDmg => ChipId::GbDmg,
                    Chip::NesApu => ChipId::NesApu,
                    Chip::Mikey => ChipId::Mikey,
                    _ => continue,
                };
                if let Some(extra_clock) = extra.chip_clock(id, *instance) {
                    *clock = (extra_clock & 0x3fff_ffff) as f32;
                }
            }
        }
        let mut stream = VgmCallbackStream::from_vgm(bytes)?;
        stream.track_chips(&instances);
        for (instance, chip, clock) in &instances.0 {
            if *chip == Chip::Sn76489 {
                stream.track_state_with(
                    *instance,
                    soundlog::chip::state::Sn76489State::with_config(
                        *clock,
                        header.sn76489_flags.clock_divider_8,
                        header.sn76489_flags.frequency_0_is_400,
                    ),
                );
            } else if *chip == Chip::Ay8910 {
                use soundlog::vgm::header::Ay8910ChipType;
                let clock = if header.ay8910_flags.ym_pin26_low
                    && matches!(
                        header.ay_chip_type,
                        Ay8910ChipType::Ym2149
                            | Ay8910ChipType::Ym3439
                            | Ay8910ChipType::Ymz284
                            | Ay8910ChipType::Ymz294
                    ) {
                    *clock / 2.0
                } else {
                    *clock
                };
                stream.track_state_with(*instance, soundlog::chip::state::Ay8910State::new(clock));
            } else if *chip == Chip::NesApu {
                use soundlog::chip::state::{ChipState, NesApuState};
                let mut state = NesApuState::new(*clock);
                // Match the VGM sequencer's initial channel-enable compatibility.
                let _ = state.on_register_write(0x15, 0x0f);
                stream.track_state_with(*instance, state);
            }
        }
        stream.set_loop_count(if looped {
            None
        } else {
            Some(control.settings.loop_count)
        });
        if !looped {
            stream.set_loop_base(0);
            stream.set_loop_modifier(0x10);
            stream.set_fadeout_samples(Some(control.settings.fadeout_samples() as usize));
        }
        (stream, None)
    };
    let initial_modes = initial_sources.is_some();
    let events: VisualEvents = Rc::new(RefCell::new(Vec::new()));
    let frame = Rc::new(Cell::new(0_usize));
    macro_rules! register {
        ($chip:expr, $spec:ty) => {
            register!($chip, $spec, |_, _: &$spec, _| {});
        };
        ($chip:expr, $spec:ty, $observe:expr) => {{
            let observe = $observe;
            let events = Rc::clone(&events);
            let frame = Rc::clone(&frame);
            stream.on_write(move |instance, write: $spec, _, changes| {
                observe(instance, &write, frame.get());
                if let Some(changes) = changes {
                    events
                        .borrow_mut()
                        .push(($chip, instance, frame.get(), changes));
                }
            });
        }};
    }
    use soundlog::chip::{
        Ay8910Spec, GbDmgSpec, Huc6280Spec, NesApuSpec, PokeySpec, PsgSpec, Saa1099Spec, Scc1Spec,
        VsuSpec, WonderSwanRegSpec, Y8950Spec, Ym2151Spec, Ym2203Spec, Ym2413Spec, Ym2608Spec,
        Ym2610Spec, Ym2612Spec, Ym3526Spec, Ym3812Spec, Ymf262Spec, Ymf271Spec, Ymf278bSpec,
    };
    register!(0, Ym2151Spec);
    register!(1, Ym2203Spec);
    {
        let state = Arc::clone(&control.channel_mute);
        register!(2, Ym2413Spec, move |instance, write: &Ym2413Spec, frame| {
            if initial_modes && frame == 0 && write.register == 0x0e {
                state.opll_write(instance, write.register, write.value);
            }
        });
    }
    register!(3, Ym2608Spec);
    register!(4, Ym2610Spec);
    register!(5, Ym2612Spec);
    macro_rules! register_opl {
        ($index:expr, $spec:ty, $chip:expr, $port:expr) => {{
            let state = Arc::clone(&control.channel_mute);
            register!($index, $spec, move |instance, write: &$spec, frame| {
                let port = ($port)(write);
                if initial_modes
                    && frame == 0
                    && ((port == 0 && write.register == 0xbd)
                        || (port == 1 && write.register == 0x04))
                {
                    state.opl_write(&$chip, instance, port, write.register, write.value);
                }
            });
        }};
    }
    register_opl!(6, Ym3526Spec, Chip::Ym3526, |_: &Ym3526Spec| 0);
    register_opl!(7, Y8950Spec, Chip::Y8950, |_: &Y8950Spec| 0);
    register_opl!(8, Ym3812Spec, Chip::Ym3812, |_: &Ym3812Spec| 0);
    register_opl!(9, Ymf262Spec, Chip::Ymf262, |write: &Ymf262Spec| write.port);
    register_opl!(10, Ymf278bSpec, Chip::Ymf278b, |write: &Ymf278bSpec| write
        .port);
    register!(crate::visualizer::SN76489_INDEX, PsgSpec);
    register!(crate::visualizer::AY8910_INDEX, Ay8910Spec);
    register!(crate::visualizer::WONDERSWAN_INDEX, WonderSwanRegSpec);
    register!(crate::visualizer::VSU_INDEX, VsuSpec);
    register!(crate::visualizer::SAA1099_INDEX, Saa1099Spec);
    register!(crate::visualizer::K051649_INDEX, Scc1Spec);
    register!(crate::visualizer::HUC6280_INDEX, Huc6280Spec);
    register!(crate::visualizer::POKEY_INDEX, PokeySpec);
    register!(crate::visualizer::GB_DMG_INDEX, GbDmgSpec);
    register!(crate::visualizer::NES_APU_INDEX, NesApuSpec);
    {
        let state = Arc::clone(&control.channel_mute);
        register!(
            crate::visualizer::YMF271_INDEX,
            Ymf271Spec,
            move |instance, write: &Ymf271Spec, frame| {
                if initial_modes && frame == 0 && write.port == 6 && write.register < 0x10 {
                    state.ymf271_write(instance, write.port, write.register, write.value);
                }
            }
        );
    }

    let mut samples = 0_u64;
    let mut scanned = 0_u64;
    let mut wait = 0_u64;
    let mut fade_end = None;
    while !stop.load(Ordering::Acquire) && !control.cancel.load(Ordering::Acquire) {
        let position = control.visual_clock.position(Instant::now(), rate)?;
        let target = position.saturating_add(u64::from(rate) * WINDOW_SECONDS);
        if scanned >= target {
            if initial_modes {
                break;
            }
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        let mut finished = false;
        for _ in 0..256 {
            if fade_end.is_some_and(|end| samples >= end) {
                finished = true;
                break;
            }
            if wait > 0 {
                let step = wait
                    .min(1024)
                    .min(fade_end.map_or(u64::MAX, |end| end - samples));
                samples = samples
                    .checked_add(step)
                    .context("piano roll preview sample overflow")?;
                wait -= step;
                scanned = u64::try_from(
                    (u128::from(samples) * u128::from(rate) + u128::from(VGM_SAMPLE_RATE / 2))
                        / u128::from(VGM_SAMPLE_RATE),
                )
                .context("piano roll preview frame overflow")?;
                frame.set(usize::try_from(scanned).context("piano roll preview frame overflow")?);
                if scanned >= target {
                    break;
                }
                continue;
            }
            let result = stream.next().transpose()?;
            if fade_end.is_none() && marker.as_ref().is_some_and(|marker| marker.reached()) {
                fade_end = Some(
                    samples
                        .checked_add(u64::from(control.settings.fadeout_samples()))
                        .context("piano roll preview sample overflow")?,
                );
            }
            match result {
                Some(StreamResult::Command(VgmCommand::WaitSamples(duration))) => {
                    wait = u64::from(duration.0)
                }
                Some(StreamResult::Command(_)) => {}
                Some(StreamResult::NeedsMoreData) => bail!("incomplete piano roll preview stream"),
                Some(StreamResult::EndOfStream) | None => {
                    finished = true;
                    break;
                }
            }
        }
        let mut preview = control
            .preview
            .lock()
            .map_err(|_| anyhow::anyhow!("piano roll preview state is unavailable"))?;
        let mut pending = events.borrow_mut();
        for (chip, instance, frame, events) in pending.drain(..) {
            preview.roll.apply(chip, instance, frame, events);
        }
        preview.scanned = scanned;
        if finished {
            preview.roll.finish(scanned);
            preview.done = true;
        } else {
            preview.roll.prune(position, rate);
        }
        drop(pending);
        drop(preview);
        if (scanned > 0 || finished)
            && let Some(sources) = initial_sources.take()
        {
            *control
                .gain_sources
                .lock()
                .map_err(|_| anyhow::anyhow!("chip gain sources are unavailable"))? = Some(sources);
        }
        if finished {
            break;
        }
    }
    Ok(())
}

fn flush_visual_events(
    control: &PlaybackControl,
    pending: &VisualEvents,
    overflow: bool,
) -> Result<()> {
    let mut pending = pending.borrow_mut();
    if pending.is_empty() && !overflow {
        return Ok(());
    }
    let mut visualizer = control
        .visualizer
        .lock()
        .map_err(|_| anyhow::anyhow!("piano roll state is unavailable"))?;
    if overflow {
        pending.clear();
        visualizer.report_overflow();
    } else {
        for (chip, instance, frame, events) in pending.drain(..) {
            visualizer.apply(chip, instance, frame, events);
        }
    }
    Ok(())
}

struct SeekCheckpoint {
    position: usize,
    sequencer: VgmSequencerCheckpoint,
    visualizer: PianoRoll,
    tracking: TrackingSnapshot,
}

struct SeekCheckpoints {
    initial: VgmSequencerCheckpoint,
    recent: VecDeque<SeekCheckpoint>,
    // Render-ahead checkpoints do not replace played checkpoints until reached.
    staged: VecDeque<SeekCheckpoint>,
    interval: usize,
    next: Option<usize>,
    capture_enabled: bool,
}

impl SeekCheckpoints {
    fn new(initial: VgmSequencerCheckpoint, rate: u32) -> Result<Self> {
        let interval = usize::try_from(rate)?
            .checked_mul(SEEK_CHECKPOINT_SECONDS)
            .filter(|interval| *interval > 0)
            .context("invalid seek checkpoint interval")?;
        Ok(Self {
            initial,
            recent: VecDeque::new(),
            staged: VecDeque::new(),
            interval,
            next: Some(interval),
            capture_enabled: true,
        })
    }

    fn reset_next(&mut self, position: usize) {
        self.next = (position / self.interval)
            .checked_add(1)
            .and_then(|next| next.checked_mul(self.interval));
    }

    fn advance(&mut self, played: usize) {
        while self
            .staged
            .front()
            .is_some_and(|saved| saved.position <= played)
        {
            if let Some(saved) = self.staged.pop_front() {
                self.recent.push_back(saved);
                if self.recent.len() > SEEK_CHECKPOINT_COUNT {
                    self.recent.pop_front();
                }
            }
        }
    }

    fn capture_if_due(
        &mut self,
        sequencer: &mut Sequencer,
        control: &PlaybackControl,
        played: usize,
    ) -> Result<()> {
        self.advance(played);
        let position = sequencer.position_frames();
        if !self.capture_enabled || self.next.is_none_or(|next| position < next) {
            return Ok(());
        }
        let sequencer = match sequencer.checkpoint() {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                eprintln!("Additional seek checkpoints are unavailable: {error:#}");
                self.capture_enabled = false;
                return Ok(());
            }
        };
        let mut visualizer = control
            .visualizer
            .lock()
            .map_err(|_| anyhow::anyhow!("piano roll state is unavailable"))?
            .clone();
        visualizer.prune(position as u64, control.sample_rate.load(Ordering::Acquire));
        self.staged.push_back(SeekCheckpoint {
            position,
            sequencer,
            visualizer,
            tracking: control.channel_mute.snapshot_tracking(),
        });
        self.advance(played);
        self.reset_next(position);
        Ok(())
    }

    fn capture_playback(
        &mut self,
        sequencer: &mut Sequencer,
        control: &PlaybackControl,
    ) -> Result<()> {
        let played = usize::try_from(control.frames.load(Ordering::Acquire))
            .context("playback position is too large")?;
        self.capture_if_due(sequencer, control, played)
    }
}

impl Sequencer {
    fn checkpoint(&mut self) -> Result<VgmSequencerCheckpoint> {
        match self {
            Self::Vgm(player) => Ok(player.checkpoint()?),
            Self::Mdx(player) => Ok(player.checkpoint()?),
            Self::S98(player) => Ok(player.checkpoint()?),
            Self::Xgm(player) => Ok(player.checkpoint()?),
        }
    }

    fn restore_checkpoint(&mut self, checkpoint: &VgmSequencerCheckpoint) -> Result<()> {
        match self {
            Self::Vgm(player) => player.restore_checkpoint(checkpoint)?,
            Self::Mdx(player) => player.restore_checkpoint(checkpoint)?,
            Self::S98(player) => player.restore_checkpoint(checkpoint)?,
            Self::Xgm(player) => player.restore_checkpoint(checkpoint)?,
        }
        Ok(())
    }

    fn position_frames(&self) -> usize {
        match self {
            Self::Vgm(player) => player.position_frames(),
            Self::Mdx(player) => player.position_frames(),
            Self::S98(player) => player.position_frames(),
            Self::Xgm(player) => player.position_frames(),
        }
    }

    fn seek_to(
        &mut self,
        checkpoints: &mut SeekCheckpoints,
        target: usize,
        sources: &[GainSource],
        control: &PlaybackControl,
        pending: &VisualEvents,
        mut is_cancelled: impl FnMut(usize) -> bool,
    ) -> Result<Option<Vec<[f32; 2]>>> {
        let current = self.position_frames();
        let played = usize::try_from(control.frames.load(Ordering::Acquire))
            .context("playback position is too large")?
            .min(target);
        let checkpoint_position = (target < current)
            .then(|| {
                checkpoints
                    .recent
                    .iter()
                    .chain(&checkpoints.staged)
                    .rev()
                    .find(|checkpoint| checkpoint.position <= target)
                    .map(|checkpoint| checkpoint.position)
            })
            .flatten();
        let mut position = if target >= current {
            current
        } else {
            checkpoint_position.unwrap_or(0)
        };
        if is_cancelled(position) {
            return Ok(None);
        }
        let _spectrum_pause = control.spectrum.suspend();
        if target < current {
            checkpoints.recent.retain(|saved| saved.position <= target);
            checkpoints.staged.retain(|saved| saved.position <= target);
            checkpoints.advance(target);
            let visualizer = if checkpoint_position.is_some() {
                let saved = checkpoints
                    .recent
                    .back()
                    .context("seek checkpoint is unavailable")?;
                self.restore_checkpoint(&saved.sequencer)?;
                control.channel_mute.restore_tracking(&saved.tracking);
                saved.visualizer.clone()
            } else {
                self.restore_checkpoint(&checkpoints.initial)?;
                control.channel_mute.reset_tracking();
                PianoRoll::default()
            };
            pending.borrow_mut().clear();
            *control
                .visualizer
                .lock()
                .map_err(|_| anyhow::anyhow!("piano roll state is unavailable"))? = visualizer;
            checkpoints.reset_next(position);
        }

        let mut gain_revision = None;
        let mut tail = Vec::new();
        loop {
            if is_cancelled(position) {
                return Ok(None);
            }
            Self::apply_chip_gains(self, sources, &control.gains, &mut gain_revision)?;
            if position == target {
                break;
            }
            let block = self
                .render()?
                .ok_or_else(|| anyhow::anyhow!("seek target is beyond the end of the track"))?;
            if block.frames().is_empty() {
                bail!("sequencer produced an empty block");
            }
            flush_visual_events(control, pending, self.take_visual_overflow())?;
            let count = (target - position).min(block.frames().len());
            position += count;
            tail.extend_from_slice(&block.frames()[count..]);
            if count == block.frames().len() {
                checkpoints.capture_if_due(self, control, played)?;
                // Bound speculative checkpoints without replacing played history.
                while checkpoints.staged.len() > SEEK_CHECKPOINT_COUNT {
                    checkpoints.staged.pop_front();
                }
            }
        }
        checkpoints.advance(target);
        let spectrum_position = target
            .checked_add(tail.len())
            .and_then(|frame| u64::try_from(frame).ok())
            .context("seek spectrum position overflow")?;
        control.spectrum.reset_at(
            spectrum_position,
            control.sample_rate.load(Ordering::Acquire),
        )?;
        Ok(Some(tail))
    }

    fn filter_channel_mutes(&mut self, mute: Arc<ChannelMute>) {
        match self {
            Self::Vgm(player) => player.set_channel_mute(Some(mute)),
            Self::Mdx(player) => player.set_channel_mute(Some(mute)),
            Self::S98(player) => player.set_channel_mute(Some(mute)),
            Self::Xgm(player) => player.set_channel_mute(Some(mute)),
        }
    }

    fn gain_sources(
        sequencer: &Sequencer,
        routes: &[chipstream_ndsif::NdsifRoute],
    ) -> Vec<GainSource> {
        sequencer
            .chip_instances()
            .into_iter()
            .map(|(chip, instance)| GainSource {
                hardware: routes
                    .iter()
                    .any(|route| route.chip == chip && route.source == instance),
                chip,
                instance,
                variant_name: None,
                visual_only: false,
                target: None,
                target_device_name: None,
            })
            .collect()
    }

    fn chip_instances(&self) -> Vec<(Chip, Instance)> {
        match self {
            Self::Vgm(player) => player.chip_instances().collect(),
            Self::Mdx(player) => player.chip_instances().collect(),
            Self::S98(player) => player.chip_instances().collect(),
            Self::Xgm(player) => player.chip_instances().collect(),
        }
    }

    fn set_chip_gain(&mut self, chip: Chip, instance: Instance, gain: f32) -> Result<()> {
        match self {
            Self::Vgm(player) => player.set_chip_gain(chip, instance, gain)?,
            Self::Mdx(player) => player.set_chip_gain(chip, instance, gain)?,
            Self::S98(player) => player.set_chip_gain(chip, instance, gain)?,
            Self::Xgm(player) => player.set_chip_gain(chip, instance, gain)?,
        }
        Ok(())
    }

    fn output_layout(&self, chip: Chip, instance: Instance) -> Result<&'static [NativeOutput]> {
        Ok(match self {
            Self::Vgm(player) => player.output_layout(chip, instance)?,
            Self::Mdx(player) => player.output_layout(chip, instance)?,
            Self::S98(player) => player.output_layout(chip, instance)?,
            Self::Xgm(player) => player.output_layout(chip, instance)?,
        })
    }

    fn add_output_effect<T: NativeEffect + Clone + 'static>(
        &mut self,
        chip: Chip,
        instance: Instance,
        output: usize,
        effect: T,
    ) -> Result<()> {
        match self {
            Self::Vgm(player) => {
                player.add_output_effect(chip, instance, output, effect)?;
            }
            Self::Mdx(player) => {
                player.add_output_effect(chip, instance, output, effect)?;
            }
            Self::S98(player) => {
                player.add_output_effect(chip, instance, output, effect)?;
            }
            Self::Xgm(player) => {
                player.add_output_effect(chip, instance, output, effect)?;
            }
        }
        Ok(())
    }

    fn add_spectrum_taps(
        &mut self,
        sources: &[GainSource],
        monitor: &SpectrumMonitor,
    ) -> Result<()> {
        for source in sources
            .iter()
            .filter(|source| !source.hardware && !source.visual_only)
        {
            let outputs = self.output_layout(source.chip.clone(), source.instance)?;
            let taps: Vec<_> = outputs
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, output)| is_pcm_spectrum_output(&source.chip, *output))
                .map(|(index, _)| index)
                .collect();
            for output in taps {
                self.add_output_effect(
                    source.chip.clone(),
                    source.instance,
                    output,
                    monitor.tap(source.chip.clone(), source.instance, output),
                )?;
            }
        }
        Ok(())
    }

    fn set_output_gains(&mut self, chip: Chip, instance: Instance, gains: &[f32]) -> Result<()> {
        match self {
            Self::Vgm(player) => player.set_output_gains(chip, instance, gains)?,
            Self::Mdx(player) => player.set_output_gains(chip, instance, gains)?,
            Self::S98(player) => player.set_output_gains(chip, instance, gains)?,
            Self::Xgm(player) => player.set_output_gains(chip, instance, gains)?,
        }
        Ok(())
    }

    #[cfg(test)]
    fn new(path: &Path, rate: u32, looped: bool) -> Result<Self> {
        Self::with_factories(path, rate, looped, ChipFactoryRegistry::new())
    }

    fn apply_chip_gains(
        sequencer: &mut Sequencer,
        sources: &[GainSource],
        gains: &GainState,
        applied_revision: &mut Option<u64>,
    ) -> Result<()> {
        let revision = gains.revision.load(Ordering::Acquire);
        if *applied_revision == Some(revision) {
            return Ok(());
        }
        let values = gains
            .values
            .lock()
            .map_err(|_| anyhow::anyhow!("chip gain state is unavailable"))?;
        for source in sources
            .iter()
            .filter(|source| !source.hardware && !source.visual_only)
        {
            let value = |part| {
                values
                    .get(&(source.chip.clone(), part))
                    .copied()
                    .unwrap_or(1.0)
            };
            sequencer.set_chip_gain(source.chip.clone(), source.instance, value(GainPart::Chip))?;
            let output_gains = sequencer
                .output_layout(source.chip.clone(), source.instance)?
                .iter()
                .map(|output| GainPart::for_output(&source.chip, *output).map_or(1.0, &value))
                .collect::<Vec<_>>();
            sequencer.set_output_gains(source.chip.clone(), source.instance, &output_gains)?;
        }
        *applied_revision = Some(revision);
        Ok(())
    }

    #[cfg(test)]
    fn with_factories(
        path: &Path,
        rate: u32,
        looped: bool,
        factories: ChipFactoryRegistry,
    ) -> Result<Self> {
        Self::create(
            path,
            rate,
            looped,
            factories,
            None,
            PlaybackSettings::default(),
        )
    }

    #[cfg(test)]
    fn for_playback(
        path: &Path,
        rate: u32,
        looped: bool,
        factories: ChipFactoryRegistry,
        rom_directory: &Path,
        routes: &[chipstream_ndsif::NdsifRoute],
    ) -> Result<Self> {
        Self::for_playback_with_settings(
            path,
            rate,
            looped,
            factories,
            RhythmRomPaths {
                directory: rom_directory,
                configured: None,
            },
            routes,
            PlaybackSettings::default(),
        )
    }

    fn for_playback_with_settings(
        path: &Path,
        rate: u32,
        looped: bool,
        factories: ChipFactoryRegistry,
        rom_paths: RhythmRomPaths<'_>,
        routes: &[chipstream_ndsif::NdsifRoute],
        settings: PlaybackSettings,
    ) -> Result<Self> {
        Self::create(
            path,
            rate,
            looped,
            factories,
            Some((rom_paths.directory, routes, rom_paths.configured)),
            settings,
        )
    }

    fn create(
        path: &Path,
        rate: u32,
        looped: bool,
        factories: ChipFactoryRegistry,
        rom: Option<(&Path, &[chipstream_ndsif::NdsifRoute], Option<&Path>)>,
        settings: PlaybackSettings,
    ) -> Result<Self> {
        let bytes = read_track(path)?;
        if extension(path) == "mdx" {
            let package = mdx_package(path, bytes)?;
            let options = mdx_options(looped, settings);
            Ok(Self::Mdx(MdxSequencer::new_with_factories(
                package,
                rate,
                CHUNK_FRAMES,
                options,
                factories,
            )?))
        } else if track_format(path) == "S98" {
            let document = S98Document::parse(&bytes).context("parse S98")?;
            let header = S98VgmGenerator::new(document.clone(), Default::default())?
                .vgm_header()
                .clone();
            let mut options = s98_options(looped, settings);
            if let Some((directory, routes, configured_rom)) = rom {
                options.external_roms.extend(Self::load_ym2608_rhythm_rom(
                    header.ym2608_clock,
                    path,
                    directory,
                    routes,
                    configured_rom,
                )?);
                options
                    .external_roms
                    .extend(Self::load_ymf278b_rom(&header, path, directory, routes)?);
            }
            let sequencer =
                S98Sequencer::new_with_factories(document, rate, CHUNK_FRAMES, options, factories)?;
            Ok(Self::S98(sequencer))
        } else if track_format(path) == "XGM" {
            let document = XgmDocument::parse(&bytes).context("parse XGM")?;
            let options = xgm_options(looped, settings);
            Ok(Self::Xgm(XgmSequencer::new_with_factories(
                document,
                rate,
                CHUNK_FRAMES,
                options,
                factories,
            )?))
        } else {
            let mut options = vgm_options(looped, settings);
            if let Some((directory, routes, configured_rom)) = rom {
                let header = soundlog::vgm::VgmHeader::from_bytes(&bytes)?;
                options.external_roms.extend(Self::load_ym2608_rhythm_rom(
                    header.ym2608_clock,
                    path,
                    directory,
                    routes,
                    configured_rom,
                )?);
                options
                    .external_roms
                    .extend(Self::load_ymf278b_rom(&header, path, directory, routes)?);
            }
            let sequencer = VgmSequencer::from_vgm_with_factories(
                bytes,
                rate,
                CHUNK_FRAMES,
                options,
                factories,
            )?;
            Ok(Self::Vgm(sequencer))
        }
    }

    fn load_ym2608_rhythm_rom(
        clock: u32,
        track: &Path,
        directory: &Path,
        routes: &[chipstream_ndsif::NdsifRoute],
        configured_rom: Option<&Path>,
    ) -> Result<Vec<ExternalRom>> {
        if clock & 0x3fff_ffff == 0 {
            return Ok(Vec::new());
        }
        let instances: Vec<_> = [Instance::Primary, Instance::Secondary]
            .into_iter()
            .filter(|instance| {
                (*instance == Instance::Primary || clock & 0x4000_0000 != 0)
                    && !routes
                        .iter()
                        .any(|route| route.chip == Chip::Ym2608 && route.source == *instance)
            })
            .collect();
        if instances.is_empty() {
            return Ok(Vec::new());
        }
        let paths = match configured_rom {
            Some(path) => vec![path.to_path_buf()],
            None => vec![
                track.with_file_name(YM2608_RHYTHM_ROM),
                directory.join(YM2608_RHYTHM_ROM),
            ],
        };
        for path in paths {
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => bail!("YM2608 rhythm ROM is not a file: {}", path.display()),
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound && configured_rom.is_none() =>
                {
                    continue;
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("inspect YM2608 rhythm ROM {}", path.display()));
                }
            }
            let file = std::fs::File::open(&path)
                .with_context(|| format!("open YM2608 rhythm ROM {}", path.display()))?;
            if !file
                .metadata()
                .with_context(|| format!("inspect YM2608 rhythm ROM {}", path.display()))?
                .is_file()
            {
                bail!("YM2608 rhythm ROM is not a file: {}", path.display());
            }
            let data = read_bounded(file)
                .with_context(|| format!("read YM2608 rhythm ROM {}", path.display()))?;
            if data.is_empty() {
                bail!("YM2608 rhythm ROM is empty: {}", path.display());
            }
            let data: Arc<[u8]> = data.into();
            return Ok(instances
                .into_iter()
                .map(|instance| ExternalRom {
                    kind: ExternalRomKind::Ym2608Rhythm,
                    instance,
                    data: Arc::clone(&data),
                })
                .collect());
        }
        Ok(Vec::new())
    }

    fn load_ymf278b_rom(
        header: &soundlog::vgm::VgmHeader,
        track: &Path,
        directory: &Path,
        routes: &[chipstream_ndsif::NdsifRoute],
    ) -> Result<Vec<ExternalRom>> {
        let instances: Vec<_> = header
            .chip_instances()
            .iter()
            .filter_map(|(instance, chip, _)| {
                (*chip == Chip::Ymf278b
                    && !routes
                        .iter()
                        .any(|route| route.chip == *chip && route.source == *instance))
                .then_some(*instance)
            })
            .collect();
        if instances.is_empty() {
            return Ok(Vec::new());
        }
        for path in [
            track.with_file_name(YMF278B_ROM),
            directory.join(YMF278B_ROM),
        ] {
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => bail!("YMF278B ROM is not a file: {}", path.display()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("inspect YMF278B ROM {}", path.display()));
                }
            }
            let file = std::fs::File::open(&path)
                .with_context(|| format!("open YMF278B ROM {}", path.display()))?;
            if !file
                .metadata()
                .with_context(|| format!("inspect YMF278B ROM {}", path.display()))?
                .is_file()
            {
                bail!("YMF278B ROM is not a file: {}", path.display());
            }
            let data = read_bounded(file)
                .with_context(|| format!("read YMF278B ROM {}", path.display()))?;
            if data.is_empty() {
                bail!("YMF278B ROM is empty: {}", path.display());
            }
            let data: Arc<[u8]> = data.into();
            return Ok(instances
                .into_iter()
                .map(|instance| ExternalRom {
                    kind: ExternalRomKind::Ymf278bPcm,
                    instance,
                    data: Arc::clone(&data),
                })
                .collect());
        }
        Ok(Vec::new())
    }

    fn render(&mut self) -> Result<Option<StereoBlock>> {
        match self {
            Self::Vgm(player) => Ok(player.render()?),
            Self::Mdx(player) => Ok(player.render()?),
            Self::S98(player) => Ok(player.render()?),
            Self::Xgm(player) => Ok(player.render()?),
        }
    }

    fn track_visual_events(&mut self, pending: VisualEvents) {
        macro_rules! register {
            ($player:expr, $chip:expr, $spec:ty, $state:ty) => {{
                $player.track_state_with_voice_clocks::<$state>();
                let pending = Rc::clone(&pending);
                $player.on_state_change::<$spec, _>(move |instance, frame, events| {
                    pending.borrow_mut().push(($chip, instance, frame, events));
                });
            }};
        }
        macro_rules! configure {
            ($player:expr) => {{
                use soundlog::chip::state::{
                    GbDmgState, Huc6280State, K051649State, NesApuState, PokeyState, Saa1099State,
                    Sn76489State, VsuState, WonderSwanState, Y8950State, Ym2151State, Ym2203State,
                    Ym2413State, Ym2608State, Ym2610bState, Ym2612State, Ym3526State, Ym3812State,
                    Ymf262State, Ymf271State, Ymf278bState,
                };
                use soundlog::chip::{
                    GbDmgSpec, Huc6280Spec, NesApuSpec, PokeySpec, PsgSpec, Saa1099Spec, Scc1Spec,
                    VsuSpec, WonderSwanRegSpec, Y8950Spec, Ym2151Spec, Ym2203Spec, Ym2413Spec,
                    Ym2608Spec, Ym2610Spec, Ym2612Spec, Ym3526Spec, Ym3812Spec, Ymf262Spec,
                    Ymf271Spec, Ymf278bSpec,
                };
                register!($player, 0, Ym2151Spec, Ym2151State);
                register!($player, 1, Ym2203Spec, Ym2203State);
                register!($player, 2, Ym2413Spec, Ym2413State);
                register!($player, 3, Ym2608Spec, Ym2608State);
                register!($player, 4, Ym2610Spec, Ym2610bState);
                register!($player, 5, Ym2612Spec, Ym2612State);
                register!($player, 6, Ym3526Spec, Ym3526State);
                register!($player, 7, Y8950Spec, Y8950State);
                register!($player, 8, Ym3812Spec, Ym3812State);
                register!($player, 9, Ymf262Spec, Ymf262State);
                register!($player, 10, Ymf278bSpec, Ymf278bState);
                register!(
                    $player,
                    crate::visualizer::SN76489_INDEX,
                    PsgSpec,
                    Sn76489State
                );
                register!(
                    $player,
                    crate::visualizer::WONDERSWAN_INDEX,
                    WonderSwanRegSpec,
                    WonderSwanState
                );
                register!($player, crate::visualizer::VSU_INDEX, VsuSpec, VsuState);
                register!(
                    $player,
                    crate::visualizer::SAA1099_INDEX,
                    Saa1099Spec,
                    Saa1099State
                );
                register!(
                    $player,
                    crate::visualizer::K051649_INDEX,
                    Scc1Spec,
                    K051649State
                );
                register!(
                    $player,
                    crate::visualizer::HUC6280_INDEX,
                    Huc6280Spec,
                    Huc6280State
                );
                register!(
                    $player,
                    crate::visualizer::POKEY_INDEX,
                    PokeySpec,
                    PokeyState
                );
                register!(
                    $player,
                    crate::visualizer::GB_DMG_INDEX,
                    GbDmgSpec,
                    GbDmgState
                );
                register!(
                    $player,
                    crate::visualizer::NES_APU_INDEX,
                    NesApuSpec,
                    NesApuState
                );
                register!(
                    $player,
                    crate::visualizer::YMF271_INDEX,
                    Ymf271Spec,
                    Ymf271State
                );
            }};
        }
        match self {
            Self::Vgm(player) => configure!(player),
            Self::Mdx(player) => configure!(player),
            Self::S98(player) => configure!(player),
            Self::Xgm(player) => configure!(player),
        }
    }

    fn take_visual_overflow(&mut self) -> bool {
        match self {
            Self::Vgm(player) => player.take_state_event_overflow(),
            Self::Mdx(player) => player.take_state_event_overflow(),
            Self::S98(player) => player.take_state_event_overflow(),
            Self::Xgm(player) => player.take_state_event_overflow(),
        }
    }

    fn fade_start_frame(&self) -> Option<usize> {
        match self {
            Self::Vgm(player) => player.fade_start_frame(),
            Self::Mdx(player) => player.fade_start_frame(),
            Self::S98(player) => player.fade_start_frame(),
            Self::Xgm(player) => player.fade_start_frame(),
        }
    }

    fn schedule_hardware_fade(
        &self,
        control: &PlaybackControl,
        rate: u32,
        scheduled: &mut bool,
    ) -> Result<()> {
        if !*scheduled
            && let Some(start) = self.fade_start_frame()
            && let Some(timeline) = control.hardware_timeline.get()
        {
            timeline
                .schedule_output_fade(
                    start,
                    rate,
                    Duration::from_millis(u64::from(control.settings.fadeout_millis)),
                )
                .map_err(anyhow::Error::msg)?;
            *scheduled = true;
        }
        Ok(())
    }
}

fn resolve_pdx(path: &Path, name: &str) -> Result<PathBuf> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or("");
    if name.is_empty() || name == "." || name == ".." {
        bail!("invalid PDX filename");
    }
    let mut names = vec![name.to_owned()];
    if Path::new(name).extension().is_none() {
        names.push(format!("{name}.pdx"));
    }
    let dir = path.parent().context("MDX file has no parent directory")?;
    let mut matches = Vec::new();
    for entry in std::fs::read_dir(dir).context("search PDX directory")? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && names.iter().any(|name| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(name)
            })
        {
            matches.push(entry.path());
        }
    }
    match matches.len() {
        0 => bail!("PDX file '{name}' not found next to {}", path.display()),
        1 => Ok(matches.remove(0)),
        _ => bail!("multiple matches for PDX file '{name}'"),
    }
}

enum Block {
    Audio(Vec<[f32; 2]>),
    End,
}

struct AudioConsumer {
    rx: mpsc::Receiver<Block>,
    events: mpsc::Sender<Result<Instant>>,
    control: Arc<PlaybackControl>,
    frames: Vec<[f32; 2]>,
    position: usize,
    ended: bool,
    channels: usize,
    rate: u32,
    silence_remaining: u64,
}

impl AudioConsumer {
    fn fill<T: SizedSample + FromSample<f32>>(&mut self, out: &mut [T], latency: Duration) {
        self.fill_at(out, Instant::now(), latency);
    }

    fn fill_at<T: SizedSample + FromSample<f32>>(
        &mut self,
        out: &mut [T],
        callback_time: Instant,
        latency: Duration,
    ) {
        out.fill(T::from_sample(0.0));
        if self.ended
            || self.control.paused.load(Ordering::Relaxed)
            || self.control.seeking.load(Ordering::Acquire)
            || self.control.cancel.load(Ordering::Relaxed)
        {
            return;
        }
        let gain = f32::from_bits(self.control.folder_volume_gain.load(Ordering::Acquire));
        let volume = self.control.volume.get() * gain;
        let mut played = 0;
        let mut silence = 0_u64;
        let total_silence = self.control.settings.start_delay_frames(self.rate);
        let silence_start = total_silence.saturating_sub(self.silence_remaining);
        let mut needs_origin = self.control.first_presentation.get().is_none();
        for (frame_index, frame) in out.chunks_mut(self.channels).enumerate() {
            if self.silence_remaining > 0 {
                self.silence_remaining -= 1;
                silence += 1;
                continue;
            }
            if self.position == self.frames.len() {
                match self.rx.try_recv() {
                    Ok(Block::Audio(block)) => {
                        self.frames = block;
                        self.position = 0;
                    }
                    Ok(Block::End) => {
                        self.ended = true;
                        let remaining =
                            Duration::from_secs_f64(frame_index as f64 / f64::from(self.rate));
                        let _ = self.events.send(Ok(callback_time + latency + remaining));
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        self.ended = true;
                        let _ = self
                            .events
                            .send(Err(anyhow::anyhow!("audio buffer underrun")));
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.ended = true;
                        let _ = self
                            .events
                            .send(Err(anyhow::anyhow!("audio producer disconnected")));
                        break;
                    }
                }
            }
            if let Some(&[l, r]) = self.frames.get(self.position) {
                self.position += 1;
                if !l.is_finite() || !r.is_finite() {
                    self.ended = true;
                    let _ = self
                        .events
                        .send(Err(anyhow::anyhow!("non-finite audio sample")));
                    break;
                }
                if needs_origin {
                    let offset = Duration::from_secs_f64(frame_index as f64 / f64::from(self.rate));
                    let Some(presentation) = callback_time
                        .checked_add(latency)
                        .and_then(|time| time.checked_add(offset))
                    else {
                        self.ended = true;
                        let _ = self
                            .events
                            .send(Err(anyhow::anyhow!("audio presentation time overflow")));
                        break;
                    };
                    if self.control.first_presentation.set(presentation).is_err() {
                        self.ended = true;
                        let _ = self.events.send(Err(anyhow::anyhow!(
                            "audio presentation clock already started"
                        )));
                        break;
                    }
                    if let Some(timeline) = self.control.hardware_timeline.get()
                        && let Err(error) = timeline.start(presentation)
                    {
                        self.ended = true;
                        let _ = self.events.send(Err(error.into()));
                        break;
                    }
                    needs_origin = false;
                }
                played += 1;
                let clip = |v: f32| v.clamp(-1.0, 1.0 - f32::EPSILON);
                if self.channels == 1 {
                    frame[0] = T::from_sample(clip((l + r) * 0.5 * volume));
                } else {
                    frame[0] = T::from_sample(clip(l * volume));
                    frame[1] = T::from_sample(clip(r * volume));
                }
            }
        }
        if silence > 0 {
            let result = callback_time
                .checked_add(latency)
                .context("audio presentation time overflow")
                .and_then(|time| {
                    self.control
                        .silence_clock
                        .publish(silence_start, silence, time)
                });
            if let Err(error) = result {
                self.ended = true;
                let _ = self.events.send(Err(error));
            }
        }
        let start = self.control.frames.fetch_add(played, Ordering::Relaxed);
        if played > 0 {
            let result = callback_time
                .checked_add(latency)
                .and_then(|time| {
                    time.checked_add(Duration::from_secs_f64(
                        silence as f64 / f64::from(self.rate),
                    ))
                })
                .context("audio presentation time overflow")
                .and_then(|time| self.control.visual_clock.publish(start, played, time));
            if let Err(error) = result {
                self.ended = true;
                let _ = self.events.send(Err(error));
            }
        }
    }
}

fn handle_output_error(error: cpal::Error, events: &mpsc::Sender<Result<Instant>>) {
    match error.kind() {
        cpal::ErrorKind::DeviceChanged => eprintln!("Audio output route changed: {error}"),
        cpal::ErrorKind::Xrun => eprintln!("Audio output interruption: {error}"),
        _ => {
            let _ = events.send(Err(anyhow::anyhow!("audio device: {error}")));
        }
    }
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    rx: mpsc::Receiver<Block>,
    events: mpsc::Sender<Result<Instant>>,
    control: Arc<PlaybackControl>,
    start_delay: bool,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    if channels == 0 {
        bail!("audio device has no channels");
    }
    let errors = events.clone();
    let silence_remaining = if start_delay {
        control.settings.start_delay_frames(config.sample_rate)
    } else {
        0
    };
    let mut consumer = AudioConsumer {
        rx,
        events,
        control,
        frames: Vec::new(),
        position: 0,
        ended: false,
        channels,
        rate: config.sample_rate,
        silence_remaining,
    };
    Ok(device.build_output_stream(
        *config,
        move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
            let timestamps = info.timestamp();
            let latency = timestamps
                .playback
                .saturating_duration_since(timestamps.callback);
            consumer.fill(out, latency);
        },
        move |error| handle_output_error(error, &errors),
        None,
    )?)
}

fn output_stream(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    config: &cpal::StreamConfig,
    control: Arc<PlaybackControl>,
    start_delay: bool,
) -> Result<(
    mpsc::SyncSender<Block>,
    mpsc::Receiver<Result<Instant>>,
    cpal::Stream,
)> {
    let (tx, rx) = mpsc::sync_channel(QUEUE_BLOCKS);
    let (events, event_rx) = mpsc::channel();
    let result = match supported.sample_format() {
        SampleFormat::F32 => {
            stream::<f32>(device, config, rx, events, control.clone(), start_delay)
        }
        SampleFormat::F64 => {
            stream::<f64>(device, config, rx, events, control.clone(), start_delay)
        }
        SampleFormat::I8 => stream::<i8>(device, config, rx, events, control.clone(), start_delay),
        SampleFormat::I16 => {
            stream::<i16>(device, config, rx, events, control.clone(), start_delay)
        }
        SampleFormat::I32 => {
            stream::<i32>(device, config, rx, events, control.clone(), start_delay)
        }
        SampleFormat::I64 => {
            stream::<i64>(device, config, rx, events, control.clone(), start_delay)
        }
        SampleFormat::U8 => stream::<u8>(device, config, rx, events, control.clone(), start_delay),
        SampleFormat::U16 => {
            stream::<u16>(device, config, rx, events, control.clone(), start_delay)
        }
        SampleFormat::U32 => {
            stream::<u32>(device, config, rx, events, control.clone(), start_delay)
        }
        SampleFormat::U64 => {
            stream::<u64>(device, config, rx, events, control.clone(), start_delay)
        }
        other => bail!("unsupported audio sample format: {other:?}"),
    };
    let stream = result.map_err(|error| {
        crate::audio::with_device_busy_hint(error, control.audio_output_device.as_deref())
    })?;
    Ok((tx, event_rx, stream))
}

pub fn audio_output_devices() -> Result<Vec<(String, String)>> {
    crate::audio::devices(crate::audio::Direction::Output)
        .context("could not enumerate audio output devices")
}

pub fn audio_sample_rates(device_id: Option<&str>) -> Result<Vec<u32>> {
    let device = audio_output_device(device_id)?;
    let ranges = device
        .supported_output_configs()
        .context("could not enumerate supported audio output configurations")
        .map_err(|error| crate::audio::with_device_busy_hint(error, device_id))?
        .collect::<Vec<_>>();
    let mut rates = std::collections::BTreeSet::new();
    for rate in [44_100, 48_000, 96_000, 192_000] {
        if ranges
            .iter()
            .any(|range| range.try_with_sample_rate(rate).is_some())
        {
            rates.insert(rate);
        }
    }
    Ok(rates.into_iter().collect())
}

fn audio_output_device(device_id: Option<&str>) -> Result<cpal::Device> {
    match device_id {
        Some(device_id) => {
            let id = device_id
                .parse::<cpal::DeviceId>()
                .with_context(|| format!("invalid audio output device ID: {device_id}"))?;
            let host = cpal::host_from_id(id.host())
                .with_context(|| format!("audio host for device {device_id} is unavailable"))?;
            host.device_by_id(&id)
                .with_context(|| format!("audio output device is unavailable: {device_id}"))
        }
        None => cpal::default_host()
            .default_output_device()
            .context("no default audio output device"),
    }
}

fn audio_output_config(
    device: &cpal::Device,
    sample_rate: Option<u32>,
) -> Result<cpal::SupportedStreamConfig> {
    let default = device
        .default_output_config()
        .context("no default audio configuration")?;
    let Some(sample_rate) = sample_rate else {
        return Ok(default);
    };
    if sample_rate == default.sample_rate() {
        return Ok(default);
    }
    let ranges = device
        .supported_output_configs()
        .context("could not enumerate supported audio output configurations")?
        .collect::<Vec<_>>();
    let range = ranges
        .iter()
        .copied()
        .find(|range| {
            range.channels() == default.channels()
                && range.sample_format() == default.sample_format()
                && range.try_with_sample_rate(sample_rate).is_some()
        })
        .or_else(|| {
            ranges
                .iter()
                .copied()
                .find(|range| range.try_with_sample_rate(sample_rate).is_some())
        })
        .with_context(|| format!("audio output device does not support {sample_rate} Hz"))?;
    range
        .try_with_sample_rate(sample_rate)
        .with_context(|| format!("audio output device does not support {sample_rate} Hz"))
}

struct PlaybackNanoDrivePolicy {
    inner: chipstream_ndsif::NdsifNanoDrivePolicy,
    mdx: bool,
}

impl PlaybackNanoDrivePolicy {
    fn new(
        path: &Path,
        nd7_devices: &[usize],
        nd8_devices: &[usize],
        device_count: usize,
    ) -> Result<Self> {
        Ok(Self {
            inner: chipstream_ndsif::NdsifNanoDrivePolicy::new(
                nd7_devices.iter().copied(),
                nd8_devices.iter().copied(),
                device_count,
            )?,
            mdx: extension(path) == "mdx",
        })
    }
}

impl chipstream_ndsif::NdsifRoutePolicy for PlaybackNanoDrivePolicy {
    fn select(
        &mut self,
        route: &chipstream_ndsif::NdsifRoute,
        clock: u32,
    ) -> Result<chipstream_ndsif::NdsifRouteOptions, String> {
        let mut options = self.inner.select(route, clock)?;
        // MDX's NanoDrive 8 FM positioning uses the opposite convention to VGM.
        if self.mdx {
            options.invert_ym2151_pan = false;
        }
        Ok(options)
    }
}

fn run(path: &Path, control: Arc<PlaybackControl>, looped: bool) -> Result<()> {
    run_inner(path, control, looped, None)
}

fn run_hardware(
    path: &Path,
    control: Arc<PlaybackControl>,
    looped: bool,
    devices: DeviceHandle<ndsif_transport::NdsifSerialTransport>,
    plan: PlaybackPlan,
) -> Result<()> {
    if !plan.nd7_devices.is_empty() && extension(path) != "mdx" {
        let bytes = read_track(path)?;
        let (header, extra) = if track_format(path) == "S98" {
            (s98_header(&bytes)?, None)
        } else if track_format(path) == "XGM" {
            (
                XgmDocument::parse(&bytes)
                    .context("parse XGM")?
                    .header
                    .timing
                    .vgm_header(),
                None,
            )
        } else {
            let header = soundlog::vgm::VgmHeader::from_bytes(&bytes)?;
            let extra = header.extra_header_from_bytes(&bytes)?;
            (header, extra)
        };
        plan.validate_nd7(&header, extra.as_ref())?;
    }
    let lease = devices.acquire(plan.device_ids.clone())?;
    let supports_master = crate::hardware::supports_master_volume(&lease)?;
    control.volume_mode.store(
        if supports_master {
            VolumeMode::Master as u8
        } else {
            VolumeMode::SoftwareOnly as u8
        },
        Ordering::Release,
    );
    let playback = if control.cancel.load(Ordering::Acquire) {
        Ok(())
    } else {
        run_inner(path, control, looped, Some((&lease, &plan)))
    };
    let cleanup = lease.release();
    match (playback, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error.context("return NanoDrive devices")),
        (Err(error), Err(cleanup)) => {
            Err(error.context(format!("return NanoDrive devices: {cleanup:#}")))
        }
    }
}

fn run_inner(
    path: &Path,
    control: Arc<PlaybackControl>,
    looped: bool,
    hardware: Option<(
        &DeviceLease<ndsif_transport::NdsifSerialTransport>,
        &PlaybackPlan,
    )>,
) -> Result<()> {
    let device = audio_output_device(control.audio_output_device.as_deref())?;
    let supported = audio_output_config(&device, control.audio_sample_rate).map_err(|error| {
        crate::audio::with_device_busy_hint(error, control.audio_output_device.as_deref())
    })?;
    let config = supported.config();
    let routes = hardware.map_or(&[][..], |(_, plan)| plan.routes.as_slice());
    let playback_plan = hardware.map(|(_, plan)| plan);
    let routing = hardware.map_or_else(
        || RoutingPlan::new(&[], control.vgm_settings),
        |(_, plan)| plan.routing.clone(),
    );
    let (mut sequencer, hardware) = if let Some((lease, plan)) = hardware {
        let timeline = Arc::new(NdsifHostTimeline::pending());
        if control.volume_mode.load(Ordering::Acquire) == VolumeMode::Master as u8 {
            timeline
                .set_output_gain(Arc::clone(&control.volume))
                .map_err(anyhow::Error::msg)?;
        }
        control
            .hardware_timeline
            .set(Arc::clone(&timeline))
            .map_err(|_| anyhow::anyhow!("hardware timeline already configured"))?;
        if control.cancel.load(Ordering::Acquire) {
            timeline.cancel();
            return Ok(());
        }
        let recorders = crate::hardware::recorders(lease)?;
        let mut nd8_devices = Vec::new();
        for (index, (id, device)) in lease.devices().iter().enumerate() {
            if !plan
                .routes
                .iter()
                .any(|route| route.device == index && route.chip == Chip::Ym2151)
            {
                continue;
            }
            let mut device = device
                .lock()
                .map_err(|_| anyhow::anyhow!("NanoDrive device {id} worker failed"))?;
            let info = device
                .device_info()
                .with_context(|| format!("Could not identify NanoDrive device {id}"))?;
            if info.model.trim().is_empty() {
                anyhow::bail!("NanoDrive device {id} returned an empty model name");
            }
            if info.model.trim() == "NanoDrive 8" {
                nd8_devices.push(index);
            }
        }
        let policy =
            PlaybackNanoDrivePolicy::new(path, &plan.nd7_devices, &nd8_devices, recorders.len())?;
        let mut factories = chipstream_ndsif::create_routed_transport_factories_with_policy(
            &recorders,
            &plan.routes,
            policy,
        )?;
        crate::adapter::register_software_adapters(
            &mut factories,
            &routing,
            crate::adapter::AdapterMode::Playback,
        );
        crate::adapter::register_vsu_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_huc6280_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_pokey_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_gb_dmg_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_nes_apu_mute(&mut factories, Arc::clone(&control.channel_mute));
        let sequencer = Sequencer::for_playback_with_settings(
            path,
            config.sample_rate,
            looped,
            factories,
            RhythmRomPaths {
                directory: Path::new("."),
                configured: control.ym2608_rhythm_rom.as_deref(),
            },
            &plan.routes,
            control.settings,
        )?;
        let workers = crate::hardware::HardwareWorkers::start(&recorders, timeline)?;
        (sequencer, Some((recorders, workers)))
    } else {
        let mut factories = ChipFactoryRegistry::new();
        crate::adapter::register_software_adapters(
            &mut factories,
            &routing,
            crate::adapter::AdapterMode::Playback,
        );
        crate::adapter::register_vsu_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_huc6280_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_pokey_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_gb_dmg_mute(&mut factories, Arc::clone(&control.channel_mute));
        crate::adapter::register_nes_apu_mute(&mut factories, Arc::clone(&control.channel_mute));
        (
            Sequencer::for_playback_with_settings(
                path,
                config.sample_rate,
                looped,
                factories,
                RhythmRomPaths {
                    directory: Path::new("."),
                    configured: control.ym2608_rhythm_rom.as_deref(),
                },
                &[],
                control.settings,
            )?,
            None,
        )
    };
    let mut sources = Sequencer::gain_sources(&sequencer, routes);
    sequencer.add_spectrum_taps(&sources, &control.spectrum)?;
    prepare_visual_sources(path, routes, &mut sources)?;
    set_source_targets(&mut sources, &routing, playback_plan);
    sequencer.filter_channel_mutes(Arc::clone(&control.channel_mute));
    *control
        .gain_sources
        .lock()
        .map_err(|_| anyhow::anyhow!("chip gain sources are unavailable"))? = Some(sources.clone());
    let mut gain_revision = None;
    let visual_events: VisualEvents = Rc::new(RefCell::new(Vec::new()));
    sequencer.track_visual_events(Rc::clone(&visual_events));
    control
        .sample_rate
        .store(config.sample_rate, Ordering::Relaxed);
    let mut checkpoints = if hardware.is_none() {
        match sequencer.checkpoint() {
            Ok(checkpoint) => Some(SeekCheckpoints::new(checkpoint, config.sample_rate)?),
            Err(error) => {
                eprintln!("Seeking is unavailable for this track: {error:#}");
                None
            }
        }
    } else {
        None
    };
    let (mut tx, mut event_rx, mut stream) =
        output_stream(&device, &supported, &config, control.clone(), true)?;
    let mut exhausted = false;
    let mut hardware_fade_scheduled = false;
    let mut prebuffered_frames = 0_usize;
    let mut hardware_prepared = false;
    for _ in 0..PREBUFFER_BLOCKS {
        Sequencer::apply_chip_gains(&mut sequencer, &sources, &control.gains, &mut gain_revision)?;
        let block = sequencer.render()?;
        control.spectrum.prune(
            control
                .visual_clock
                .position(Instant::now(), config.sample_rate)?,
            config.sample_rate,
        )?;
        flush_visual_events(&control, &visual_events, sequencer.take_visual_overflow())?;
        if let Some(checkpoints) = &mut checkpoints {
            checkpoints.capture_playback(&mut sequencer, &control)?;
        }
        sequencer.schedule_hardware_fade(
            &control,
            config.sample_rate,
            &mut hardware_fade_scheduled,
        )?;
        if let Some((_, workers)) = &hardware {
            if hardware_prepared {
                workers.enqueue(&control.cancel)?;
            } else {
                hardware_prepared = workers.enqueue_prebuffer(
                    prebuffered_frames,
                    config.sample_rate,
                    &control.cancel,
                )?;
            }
        }
        match block {
            Some(block) if !block.frames().is_empty() => {
                prebuffered_frames = prebuffered_frames
                    .checked_add(block.frames().len())
                    .context("audio prebuffer frame count overflow")?;
                tx.send(Block::Audio(block.frames().to_vec()))?;
            }
            Some(_) => bail!("sequencer produced an empty block"),
            None => {
                tx.send(Block::End)?;
                exhausted = true;
                break;
            }
        }
    }
    if control.cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    if prebuffered_frames > 0
        && !hardware_prepared
        && let Some((_, workers)) = &hardware
    {
        workers.prepare_audio(prebuffered_frames, config.sample_rate, &control.cancel)?;
    }
    if control.cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    stream.play().map_err(|error| {
        crate::audio::with_device_busy_hint(error.into(), control.audio_output_device.as_deref())
    })?;
    control
        .seek_available
        .store(checkpoints.is_some(), Ordering::Release);
    let mut preview_worker = match PreviewWorker::start(path, config.sample_rate, looped, &control)
    {
        Ok(worker) => Some(worker),
        Err(error) => {
            let mut preview = control
                .preview
                .lock()
                .map_err(|_| anyhow::anyhow!("piano roll preview is unavailable"))?;
            preview.error = Some(format!("{error:#}"));
            None
        }
    };
    'playback: while !control.cancel.load(Ordering::Relaxed) {
        if let Some(mut request) = control.take_seek_request()? {
            let checkpoints = checkpoints
                .as_mut()
                .context("seek requested without an initial checkpoint")?;
            for result in event_rx.try_iter() {
                if let Err(error) = result {
                    return Err(error);
                }
            }
            drop(stream);
            for result in event_rx.try_iter() {
                if let Err(error) = result {
                    return Err(error);
                }
            }
            drop(tx);
            drop(preview_worker.take());
            loop {
                let target = usize::try_from(
                    u64::from(request.0) * u64::from(config.sample_rate)
                        / u64::from(VGM_SAMPLE_RATE),
                )
                .context("seek target is too large")?;
                let mut start = None;
                let replay = sequencer.seek_to(
                    checkpoints,
                    target,
                    &sources,
                    &control,
                    &visual_events,
                    |position| {
                        let start = *start.get_or_insert(position);
                        let cancelled = control.cancel.load(Ordering::Acquire)
                            || control.recording_failed.load(Ordering::Acquire)
                            || control.seek_serial.load(Ordering::Acquire) != request.1;
                        if !cancelled && target > start {
                            control.update_seek_progress(
                                request.1,
                                position - start,
                                target - start,
                            );
                        }
                        cancelled
                    },
                )?;
                if control.cancel.load(Ordering::Acquire) {
                    return Ok(());
                }
                if control.recording_failed.load(Ordering::Acquire) {
                    bail!("audio input failed");
                }
                if let Some(next) = control.take_seek_request()? {
                    request = next;
                    continue;
                }
                let tail = replay.context("seek replay was interrupted without a new request")?;
                control.update_seek_progress(request.1, target, target);
                control.frames.store(target as u64, Ordering::Release);
                control
                    .visual_clock
                    .publish(target as u64, 0, Instant::now())?;
                control.silence_clock.publish(
                    control.settings.start_delay_frames(config.sample_rate),
                    0,
                    Instant::now(),
                )?;
                *control
                    .preview
                    .lock()
                    .map_err(|_| anyhow::anyhow!("piano roll preview is unavailable"))? =
                    PreviewState::default();
                let (new_tx, new_event_rx, new_stream) =
                    output_stream(&device, &supported, &config, control.clone(), false)?;
                tx = new_tx;
                event_rx = new_event_rx;
                stream = new_stream;
                exhausted = false;
                gain_revision = None;
                if !tail.is_empty() {
                    tx.send(Block::Audio(tail))?;
                }
                for _ in 0..PREBUFFER_BLOCKS {
                    Sequencer::apply_chip_gains(
                        &mut sequencer,
                        &sources,
                        &control.gains,
                        &mut gain_revision,
                    )?;
                    let block = sequencer.render()?;
                    flush_visual_events(
                        &control,
                        &visual_events,
                        sequencer.take_visual_overflow(),
                    )?;
                    checkpoints.capture_playback(&mut sequencer, &control)?;
                    match block {
                        Some(block) if !block.frames().is_empty() => {
                            tx.send(Block::Audio(block.frames().to_vec()))?;
                        }
                        Some(_) => bail!("sequencer produced an empty block"),
                        None => {
                            tx.send(Block::End)?;
                            exhausted = true;
                            break;
                        }
                    }
                }
                stream.play().map_err(|error| {
                    crate::audio::with_device_busy_hint(
                        error.into(),
                        control.audio_output_device.as_deref(),
                    )
                })?;
                preview_worker =
                    match PreviewWorker::start(path, config.sample_rate, looped, &control) {
                        Ok(worker) => Some(worker),
                        Err(error) => {
                            let mut preview = control.preview.lock().map_err(|_| {
                                anyhow::anyhow!("piano roll preview is unavailable")
                            })?;
                            preview.error = Some(format!("{error:#}"));
                            None
                        }
                    };
                let pending = control
                    .seek_request
                    .lock()
                    .map_err(|_| anyhow::anyhow!("seek request state is unavailable"))?;
                if pending.pending.is_none() {
                    control.seeking.store(false, Ordering::Release);
                }
                break;
            }
            continue;
        }
        if control.recording_failed.load(Ordering::Acquire) {
            bail!("audio input failed");
        }
        if let Some((_, workers)) = &hardware
            && let Err(error) = workers.check()
        {
            if control.cancel.load(Ordering::Acquire) {
                break;
            }
            return Err(error);
        }
        if let Ok(result) = event_rx.try_recv() {
            wait_for_audio_with_hardware(
                result?,
                &control,
                hardware.as_ref().map(|(_, workers)| workers),
            )?;
            if control.seeking.load(Ordering::Acquire) {
                continue 'playback;
            }
            break 'playback;
        }
        if !exhausted {
            Sequencer::apply_chip_gains(
                &mut sequencer,
                &sources,
                &control.gains,
                &mut gain_revision,
            )?;
            let rendered = sequencer.render()?;
            control.spectrum.prune(
                control
                    .visual_clock
                    .position(Instant::now(), config.sample_rate)?,
                config.sample_rate,
            )?;
            flush_visual_events(&control, &visual_events, sequencer.take_visual_overflow())?;
            if let Some(checkpoints) = &mut checkpoints {
                checkpoints.capture_playback(&mut sequencer, &control)?;
            }
            sequencer.schedule_hardware_fade(
                &control,
                config.sample_rate,
                &mut hardware_fade_scheduled,
            )?;
            if let Some((_, workers)) = &hardware {
                workers.enqueue(&control.cancel)?;
            }
            let block = match rendered {
                Some(block) if !block.frames().is_empty() => Block::Audio(block.frames().to_vec()),
                Some(_) => bail!("sequencer produced an empty block"),
                None => {
                    exhausted = true;
                    Block::End
                }
            };
            let mut pending = block;
            loop {
                match tx.try_send(pending) {
                    Ok(()) => break,
                    Err(mpsc::TrySendError::Full(block)) => {
                        if control.cancel.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        if control.seeking.load(Ordering::Acquire) {
                            continue 'playback;
                        }
                        if control.recording_failed.load(Ordering::Acquire) {
                            bail!("audio input failed");
                        }
                        if let Ok(result) = event_rx.try_recv() {
                            wait_for_audio_with_hardware(
                                result?,
                                &control,
                                hardware.as_ref().map(|(_, workers)| workers),
                            )?;
                            if control.seeking.load(Ordering::Acquire) {
                                continue 'playback;
                            }
                            break 'playback;
                        }
                        pending = block;
                        thread::sleep(Duration::from_millis(5));
                    }

                    Err(mpsc::TrySendError::Disconnected(_)) => bail!("audio output disconnected"),
                }
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
    drop(stream);
    drop(sequencer);
    if let Some((recorders, workers)) = hardware {
        drop(recorders);
        if (control.cancel.load(Ordering::Acquire) || control.first_presentation.get().is_none())
            && let Some(timeline) = control.hardware_timeline.get()
        {
            timeline.cancel();
        }
        workers.finish()?;
    }
    Ok(())
}

#[cfg(test)]
fn wait_for_audio(deadline: Instant, control: &PlaybackControl) -> Result<()> {
    wait_for_audio_with_hardware(deadline, control, None)
}

fn wait_for_audio_with_hardware(
    deadline: Instant,
    control: &PlaybackControl,
    workers: Option<&crate::hardware::HardwareWorkers>,
) -> Result<()> {
    while (Instant::now() < deadline || control.paused.load(Ordering::Relaxed))
        && !control.cancel.load(Ordering::Relaxed)
        && !control.seeking.load(Ordering::Acquire)
    {
        if control.recording_failed.load(Ordering::Acquire) {
            bail!("audio input failed");
        }
        if let Some(workers) = workers {
            workers.check()?;
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_reports_render_limit_and_can_play_another_song() {
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        struct RenderingBackend;
        impl PlaybackBackend for RenderingBackend {
            fn play(&self, path: &Path, control: Arc<PlaybackControl>, looped: bool) -> Result<()> {
                let mut factories = ChipFactoryRegistry::new();
                crate::adapter::register_huc6280_mute(
                    &mut factories,
                    Arc::clone(&control.channel_mute),
                );
                let mut sequencer = Sequencer::for_playback_with_settings(
                    path,
                    44_100,
                    looped,
                    factories,
                    RhythmRomPaths {
                        directory: path.parent().unwrap(),
                        configured: None,
                    },
                    &[],
                    control.settings,
                )?;
                sequencer.filter_channel_mutes(Arc::clone(&control.channel_mute));
                while sequencer.render()?.is_some() {}
                Ok(())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let make_song = |name: &str, clock| {
            let mut builder = VgmBuilder::new();
            builder.register_chip(Chip::Huc6280, Instance::Primary, clock);
            builder.add_vgm_command(WaitSamples(1024));
            let path = directory.path().join(name);
            std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
            path
        };
        let extreme = make_song("extreme.vgm", 1_073_741_823);
        let normal = make_song("normal.vgm", 3_579_545);
        let mut player = Playback::new();
        player.backend = Arc::new(RenderingBackend);
        player.play(extreme, false, None);
        assert!(matches!(
            player.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Error(id, message)
                if id == player.generation && message.contains("NativeSamplesPerCapture")
        ));
        player.play(normal, false, None);
        assert!(matches!(
            player.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::Finished(id) if id == player.generation
        ));
    }

    #[test]
    fn mdx_nanodrive8_pan_correction_is_hardware_and_format_specific() {
        use ndsif_transport::{NdsifRegisterEvent, NdsifRoutingTransport, NdsifTransport};
        use soundlog::mdx::command::{MdxNote, MdxPan};
        use soundlog::mdx::convert::{MdxToVgmOptions, to_vgm_document};
        use soundlog::mdx::document::MdxBuilder;
        use soundlog::mdx::package::MdxPackage;

        #[derive(Default)]
        struct Recorder(Vec<NdsifRegisterEvent>);
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
                self.0.push(event);
                Ok(())
            }
        }
        impl NdsifRoutingTransport for Recorder {
            fn supports_route_clock(&self, _: ndsif::WriteId, _: u8, _: u32) -> bool {
                true
            }
            fn supports_route_audio(&self, _: u8, _: u32) -> bool {
                false
            }
        }

        let mut builder = MdxBuilder::new();
        for pan in [MdxPan::Right, MdxPan::Left, MdxPan::Center, MdxPan::Mute] {
            builder.add_mdx_command(1, pan).add_mdx_command(
                1,
                MdxNote {
                    note: 0x98,
                    length: 8,
                },
            );
        }
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        let directory = tempfile::tempdir().unwrap();
        let mdx_path = directory.path().join("test.MDX");
        let vgm_path = directory.path().join("test.vgm");
        std::fs::write(&mdx_path, package.mdx.to_bytes().unwrap()).unwrap();
        let vgm = to_vgm_document(&package, &MdxToVgmOptions::default()).unwrap();
        std::fs::write(&vgm_path, Vec::<u8>::try_from(vgm).unwrap()).unwrap();
        let route = chipstream_ndsif::NdsifRoute {
            chip: Chip::Ym2151,
            source: Instance::Primary,
            device: 0,
            target: Instance::Primary,
        };
        for (path, nd8, expected) in [
            (&mdx_path, true, [0x40, 0x80, 0xc0, 0]),
            (&mdx_path, false, [0x40, 0x80, 0xc0, 0]),
            (&vgm_path, true, [0x80, 0x40, 0xc0, 0]),
        ] {
            let recorder = Rc::new(RefCell::new(Recorder::default()));
            let nd8_devices = if nd8 { &[0][..] } else { &[][..] };
            let policy = PlaybackNanoDrivePolicy::new(path, &[], nd8_devices, 1).unwrap();
            let factories = chipstream_ndsif::create_routed_transport_factories_with_policy(
                &[Rc::clone(&recorder)],
                std::slice::from_ref(&route),
                policy,
            )
            .unwrap();
            let mut sequencer = Sequencer::with_factories(path, 44_100, false, factories).unwrap();
            while sequencer.render().unwrap().is_some() {}
            let pan: Vec<_> = recorder
                .borrow()
                .0
                .iter()
                .filter(|event| event.write.address == 0x21)
                .map(|event| event.write.value & 0xc0)
                .collect();
            assert_eq!(pan, expected, "{} nd8={nd8}", path.display());
        }
    }

    #[test]
    fn added_chips_use_the_nddrv_software_playback_path() {
        use crate::adapter::{AdapterMode, register_software_adapters};
        use crate::routing::{RoutingPlan, SoftwareTarget, Target};
        use soundlog::chip::{
            Es5503Spec, Es5506U8Spec, Es5506U16Spec, GbDmgSpec, NesApuSpec, ScspSpec,
            WonderSwanRegSpec, WonderSwanSpec,
        };
        use soundlog::vgm::command::{DataBlock, WaitSamples};
        use soundlog::vgm::header::{ChipClockFlag, ChipId};

        let cases = [
            (Chip::Rf5c68, 12_500_000),
            (Chip::Rf5c164, 12_500_000),
            (Chip::Es5503, 7_000_000),
            (Chip::Scsp, 22_579_200),
            (Chip::Es5505, 16_000_000),
            (Chip::Es5506U8, 16_000_000),
            (Chip::GbDmg, 4_194_304),
            (Chip::WonderSwan, 3_072_000),
            (Chip::Saa1099, 8_000_000),
            (Chip::K051649, 3_579_545),
            (Chip::Huc6280, 3_579_545),
            (Chip::Pokey, 1_789_790),
            (Chip::Ga20, 4_000_000),
            (Chip::C352, 25_401_600),
            (Chip::K053260, 3_579_545),
            (Chip::K054539, 18_432_000),
            (Chip::X1010, 16_000_000),
            (Chip::Ymz280b, 16_934_400),
            (Chip::MultiPcm, 8_064_000),
            (Chip::Upd7759, 640_000),
            (Chip::Mikey, 16_000_000),
            (Chip::NesApu, 1_789_773),
            (Chip::NesApu, 1_789_773 | 0x8000_0000),
        ];
        let directory = tempfile::tempdir().unwrap();
        let plan = RoutingPlan::new(&[], VgmSettings::default());
        for (index, (chip, clock)) in cases.into_iter().enumerate() {
            let fds = chip == Chip::NesApu
                && matches!(
                    ChipClockFlag::from_raw(ChipId::NesApu, clock),
                    Some(ChipClockFlag::NesFds(true))
                );
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(chip.clone(), Instance::Primary, clock);
            if chip == Chip::Es5503 {
                builder.add_vgm_command(DataBlock {
                    marker: 0x66,
                    chip_instance: 0,
                    data_type: 0xe1,
                    size: 5,
                    data: vec![0, 0, 0, 0, 0xc0],
                });
                for (register, value) in [
                    (0x00, 0),
                    (0x20, 0),
                    (0x40, 255),
                    (0x80, 0),
                    (0xc0, 0),
                    (0xa0, 2),
                    (0xe1, 0),
                ] {
                    builder.add_chip_write(Instance::Primary, Es5503Spec { register, value });
                }
            }
            if chip == Chip::Scsp {
                let mut data = 0_u32.to_le_bytes().to_vec();
                for sample in [1000_i16, -1000, 2000, -2000] {
                    data.extend_from_slice(&sample.to_be_bytes());
                }
                builder.add_vgm_command(DataBlock {
                    marker: 0x66,
                    chip_instance: 0,
                    data_type: 0xe0,
                    size: data.len() as u32,
                    data,
                });
                for (offset, value) in [
                    (0x400, 15_u16),
                    (0x006, 4),
                    (0x00c, 0x100),
                    (0x010, 0x5800),
                    (0x016, 0xe000),
                    (0x000, 0x1820),
                ] {
                    for (i, value) in value.to_be_bytes().into_iter().enumerate() {
                        builder.add_chip_write(
                            Instance::Primary,
                            ScspSpec {
                                offset: offset + i as u16,
                                value,
                            },
                        );
                    }
                }
            }
            if matches!(chip, Chip::Es5505 | Chip::Es5506U8) {
                let mut data = 32_u32.to_le_bytes().to_vec();
                data.extend_from_slice(&0_u32.to_le_bytes());
                for sample in 0_i16..16 {
                    data.extend_from_slice(&(sample * 2000).to_le_bytes());
                }
                builder.add_vgm_command(DataBlock {
                    marker: 0x66,
                    chip_instance: 0,
                    data_type: 0x90,
                    size: data.len() as u32,
                    data,
                });
                if chip == Chip::Es5505 {
                    for (register, value) in [
                        (13, 7),
                        (1, 0x400),
                        (4, 0),
                        (5, 0x3800),
                        (6, 0xfff0),
                        (7, 0xfff0),
                        (8, 0xff00),
                        (9, 0xff00),
                        (0, 0x0c08),
                    ] {
                        builder.add_chip_write(
                            Instance::Primary,
                            Es5506U16Spec {
                                register: register * 2,
                                value,
                            },
                        );
                    }
                } else {
                    for (register, value) in [
                        (15, 32),
                        (2, 0x7000),
                        (15, 0),
                        (11, 7),
                        (1, 0x800),
                        (2, 0xffff),
                        (4, 0xffff),
                        (7, 0xffff),
                        (9, 0xffff),
                        (0, 0x308),
                    ] {
                        for (index, value) in (value as u32).to_be_bytes().into_iter().enumerate() {
                            builder.add_chip_write(
                                Instance::Primary,
                                Es5506U8Spec {
                                    register: register * 4 + index as u8,
                                    value,
                                },
                            );
                        }
                    }
                }
            }
            if chip == Chip::GbDmg {
                for (register, value) in [
                    (0x16, 0x80),
                    (0x14, 0x77),
                    (0x15, 0x11),
                    (0x01, 0x80),
                    (0x02, 0xf0),
                    (0x03, 0x80),
                    (0x04, 0x87),
                ] {
                    builder.add_chip_write(Instance::Primary, GbDmgSpec { register, value });
                }
            }
            if chip == Chip::WonderSwan {
                for offset in 0..16 {
                    builder.add_chip_write(
                        Instance::Primary,
                        WonderSwanSpec {
                            offset,
                            value: 0xff,
                        },
                    );
                }
                for (register, value) in [(0x11, 7), (0x08, 0xff), (0x10, 1)] {
                    builder
                        .add_chip_write(Instance::Primary, WonderSwanRegSpec { register, value });
                }
            }
            if fds {
                for (register, value) in [
                    (0x89, 128),
                    (0x40, 63),
                    (0x89, 0),
                    (0x80, 0x9f),
                    (0x82, 0x7b),
                    (0x83, 3),
                ] {
                    builder.add_chip_write(Instance::Primary, NesApuSpec { register, value });
                }
            }
            builder.add_vgm_command(WaitSamples(500));
            let path = directory.path().join(format!("{index}.vgm"));
            std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
            let mut factories = ChipFactoryRegistry::new();
            register_software_adapters(&mut factories, &plan, AdapterMode::Playback);
            let mut player = Sequencer::create(
                &path,
                44_100,
                false,
                factories,
                None,
                PlaybackSettings::default(),
            )
            .unwrap_or_else(|error| panic!("{chip:?}: {error}"));
            let mut sources = Sequencer::gain_sources(&player, &[]);
            set_source_targets(&mut sources, &plan, None);
            assert!(
                sources.iter().any(|source| source.chip == chip
                    && source.target
                        == Some(Target::Software {
                            chip: SoftwareTarget::Native(chip.clone()),
                            instance: crate::routing::ChipInstance::Primary,
                        })),
                "{chip:?}"
            );
            let block = player.render().unwrap().unwrap();
            assert!(!block.frames().is_empty(), "{chip:?}");
            if matches!(
                chip,
                Chip::Es5503
                    | Chip::Scsp
                    | Chip::Es5505
                    | Chip::Es5506U8
                    | Chip::GbDmg
                    | Chip::WonderSwan
            ) || fds
            {
                assert!(
                    block.frames().iter().any(|frame| frame[0].abs() > 0.001),
                    "{chip:?}: peak {}",
                    block
                        .frames()
                        .iter()
                        .map(|frame| frame[0].abs())
                        .fold(0.0_f32, f32::max)
                );
            }
        }
    }

    #[test]
    fn output_device_change_is_nonfatal_but_other_errors_are_reported() {
        let (sender, receiver) = mpsc::channel();
        handle_output_error(cpal::ErrorKind::DeviceChanged.into(), &sender);
        assert!(receiver.try_recv().is_err());
        handle_output_error(cpal::ErrorKind::Xrun.into(), &sender);
        assert!(receiver.try_recv().is_err());
        handle_output_error(cpal::ErrorKind::DeviceNotAvailable.into(), &sender);
        assert!(receiver.try_recv().unwrap().is_err());
    }

    #[test]
    fn recording_starts_before_each_track_and_finalizes_after_playback() {
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let (sender, events) = mpsc::channel();
        let sequence = RefCell::new(Vec::new());
        for title in ["first", "second"] {
            record_and_play(
                Some(RecordingSettings::default()),
                &control,
                &sender,
                |_| {
                    sequence.borrow_mut().push(format!("start {title}"));
                    Ok(title.to_owned())
                },
                || {
                    sequence.borrow_mut().push(format!("play {title}"));
                    Ok(())
                },
                |title| {
                    sequence.borrow_mut().push(format!("finish {title}"));
                    Ok(Some(crate::recording::SavedRecording {
                        path: PathBuf::from(format!("{title}.wav")),
                        xruns: u64::from(title == "second"),
                    }))
                },
            )
            .unwrap();
        }
        assert_eq!(
            *sequence.borrow(),
            [
                "start first",
                "play first",
                "finish first",
                "start second",
                "play second",
                "finish second"
            ]
        );
        assert!(
            matches!(events.try_recv(), Ok(Event::RecordingSaved(saved)) if saved.path == Path::new("first.wav") && saved.xruns == 0)
        );
        assert!(
            matches!(events.try_recv(), Ok(Event::RecordingSaved(saved)) if saved.path == Path::new("second.wav") && saved.xruns == 1)
        );
    }

    #[test]
    fn recording_failure_prevents_playback_and_cancelled_save_errors_are_reported() {
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let (sender, events) = mpsc::channel();
        let played = Cell::new(false);
        let result = record_and_play(
            Some(RecordingSettings::default()),
            &control,
            &sender,
            |_| -> Result<()> { bail!("input unavailable") },
            || {
                played.set(true);
                Ok(())
            },
            |_| Ok(None),
        );
        assert!(result.is_err());
        assert!(!played.get());
        record_and_play(
            Some(RecordingSettings::default()),
            &control,
            &sender,
            |_| Ok(()),
            || {
                control.cancel.store(true, Ordering::Release);
                Ok(())
            },
            |_| bail!("disk full"),
        )
        .unwrap();
        assert!(
            matches!(events.try_recv(), Ok(Event::RecordingError(error)) if error.contains("disk full"))
        );
    }

    #[test]
    fn recording_save_failure_fails_active_playback() {
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let (sender, _) = mpsc::channel();
        let result = record_and_play(
            Some(RecordingSettings::default()),
            &control,
            &sender,
            |_| Ok(()),
            || Ok(()),
            |_| bail!("disk full"),
        );
        assert!(format!("{:#}", result.unwrap_err()).contains("disk full"));
    }

    #[test]
    fn recording_without_input_samples_fails_playback() {
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let (sender, _) = mpsc::channel();
        let result = record_and_play(
            Some(RecordingSettings::default()),
            &control,
            &sender,
            |_| Ok(()),
            || Ok(()),
            |_| Ok(None),
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("no recording samples")
        );
    }

    #[test]
    fn cancelled_playback_does_not_open_an_input_device() {
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        control.cancel.store(true, Ordering::Release);
        let (sender, _) = mpsc::channel();
        let started = Cell::new(false);
        record_and_play(
            Some(RecordingSettings::default()),
            &control,
            &sender,
            |_| {
                started.set(true);
                Ok(())
            },
            || Ok(()),
            |_| Ok(None),
        )
        .unwrap();
        assert!(!started.get());
    }

    #[test]
    fn input_failure_interrupts_audio_presentation_wait() {
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        control.recording_failed.store(true, Ordering::Release);
        assert!(wait_for_audio(Instant::now() + Duration::from_secs(60), &control).is_err());
    }

    #[test]
    fn xgm_playback_preview_and_ndsif_routing() {
        use chipstream_ndsif::ndsif::{NdsifSn76489, register_ymfm_factories};
        use flate2::{Compression, write::GzEncoder};
        use ndsif_transport::{NdsifPsgEvent, NdsifRegisterEvent, NdsifTransport};
        use soundlog::xgm::{XgmBuilder, XgmCommand, XgmRegisterWrite, XgmTiming, XgmTrack};
        use std::io::Write;

        #[derive(Default)]
        struct Recorder {
            writes: Vec<NdsifRegisterEvent>,
            psg: Vec<NdsifPsgEvent>,
        }
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
                self.writes.push(event);
                Ok(())
            }
            fn schedule_psg_write(&mut self, event: NdsifPsgEvent) -> Result<(), String> {
                self.psg.push(event);
                Ok(())
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.set_sample(1, &[0x30; 256]).unwrap();
        builder.add_track(XgmTrack {
            commands: vec![
                XgmCommand::Psg(vec![0x84, 0x10, 0x90]),
                XgmCommand::Ym2612Port0(vec![XgmRegisterWrite {
                    register: 0x22,
                    value: 8,
                }]),
                XgmCommand::Pcm {
                    channel: 0,
                    priority: 0,
                    sample_id: 1,
                },
                XgmCommand::Frame,
                XgmCommand::Frame,
                XgmCommand::Loop(3),
            ],
            gd3: None,
        });
        let bytes = builder.finalize().unwrap().to_bytes().unwrap();
        let xgm = directory.path().join("song.xgm");
        let xgz = directory.path().join("song.xgz");
        std::fs::write(&xgm, &bytes).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&bytes).unwrap();
        std::fs::write(&xgz, encoder.finish().unwrap()).unwrap();

        let settings = PlaybackSettings {
            loop_count: 2,
            fadeout_millis: 10,
            start_delay_millis: 0,
        };
        let mut software = Vec::new();
        for path in [&xgm, &xgz] {
            let mut player = Sequencer::create(
                path,
                44_100,
                false,
                ChipFactoryRegistry::new(),
                None,
                settings,
            )
            .unwrap();
            let sources = Sequencer::gain_sources(&player, &[]);
            assert_eq!(sources.len(), 2);
            let events = Rc::new(RefCell::new(Vec::new()));
            player.track_visual_events(Rc::clone(&events));
            player.filter_channel_mutes(Arc::new(ChannelMute::default()));
            player
                .set_chip_gain(Chip::Sn76489, Instance::Primary, 0.5)
                .unwrap();
            let mut frames = Vec::new();
            while let Some(block) = player.render().unwrap() {
                frames.extend_from_slice(block.frames());
            }
            assert_eq!(frames.len(), 4 * 735 + 441);
            assert_eq!(
                measure_duration(path, false, settings).unwrap(),
                PlaybackDuration::Finite(frames.len() as u32)
            );
            assert_eq!(player.fade_start_frame(), Some(4 * 735));
            assert!(frames.iter().any(|frame| frame[0] != 0.0));
            assert!(
                events
                    .borrow()
                    .iter()
                    .any(|event| event.0 == crate::visualizer::SN76489_INDEX)
            );
            software.push(frames);
            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            run_preview(path, 44_100, false, &control, &AtomicBool::new(false), None).unwrap();
            let mut preview = control.preview.lock().unwrap();
            assert!(
                !preview
                    .roll
                    .snapshot(0, 44_100, RollMode::Incoming)
                    .is_empty()
            );
        }
        assert_eq!(software[0], software[1]);
        let mut looped = Sequencer::create(
            &xgm,
            44_100,
            true,
            ChipFactoryRegistry::new(),
            None,
            settings,
        )
        .unwrap();
        for _ in 0..8 {
            assert!(looped.render().unwrap().is_some());
        }
        assert_eq!(looped.fade_start_frame(), None);
        let recorder = Rc::new(RefCell::new(Recorder::default()));
        let mut factories = ChipFactoryRegistry::new();
        register_ymfm_factories(&mut factories, Rc::clone(&recorder)).unwrap();
        let transport = Rc::clone(&recorder);
        factories.register(Chip::Sn76489, move |config| {
            Ok(Box::new(NdsifSn76489::new(config, Rc::clone(&transport))?))
        });
        let mut player = Sequencer::create(&xgm, 44_100, false, factories, None, settings).unwrap();
        while player.render().unwrap().is_some() {}
        let recorder = recorder.borrow();
        assert!(
            recorder
                .writes
                .iter()
                .any(|event| event.write == ndsif::RegisterWrite::new(0x22, 8))
        );
        assert!(
            recorder
                .writes
                .iter()
                .any(|event| event.write.address == 0x2a)
        );
        assert_eq!(
            recorder
                .psg
                .iter()
                .map(|event| event.value)
                .collect::<Vec<_>>(),
            [0x84, 0x10, 0x90]
        );
    }

    #[test]
    fn s98_millisecond_timer_duration_and_playback_options() {
        use soundlog::s98::{S98Builder, S98Command, S98Header, S98Version};
        use soundlog::vgm::VgmCommandGenerator;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("song.s98");
        let mut header = S98Header::new(S98Version::V3);
        header.timer_numerator = 1;
        header.timer_denominator = 1000;
        let mut builder = S98Builder::new(header);
        builder.push(S98Command::Wait(124_826));
        let document = builder.finalize().unwrap();
        std::fs::write(&path, document.to_bytes().unwrap()).unwrap();

        let settings = PlaybackSettings::default();
        assert_eq!(
            measure_duration(&path, false, settings).unwrap(),
            PlaybackDuration::Finite((124_826_u64 * 44_100 / 1000) as u32)
        );
        let options = s98_options(false, settings);
        let mut generator = S98VgmGenerator::new(document, options.clone().into()).unwrap();
        while generator.next_command().unwrap().is_some() {}
        assert!(options.max_duration.is_some());
        assert!(s98_options(true, settings).max_duration.is_none());
    }

    #[test]
    fn s98_playback_preview_and_ndsif_routing() {
        use chipstream_ndsif::ndsif::register_ymfm_factories;
        use ndsif_transport::{NdsifRegisterEvent, NdsifTransport};
        use soundlog::s98::{
            S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98Port, S98Version,
        };

        #[derive(Default)]
        struct Recorder(Vec<NdsifRegisterEvent>);
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
                self.0.push(event);
                Ok(())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("song.s98");
        let mut header = S98Header::new(S98Version::V3);
        header.timer_numerator = 1;
        header.timer_denominator = 44_100;
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 4_000_000));
        let mut builder = S98Builder::new(header);
        for (register, value) in [(0x28, 0x4c), (0x30, 0), (0x08, 0x78)] {
            builder.push(S98Command::Write {
                device: 0,
                port: S98Port::Normal,
                register,
                value,
            });
        }
        builder.push(S98Command::Wait(100)).mark_loop();
        builder.push(S98Command::Write {
            device: 0,
            port: S98Port::Normal,
            register: 0x08,
            value: 0,
        });
        builder.push(S98Command::Wait(100));
        std::fs::write(&path, builder.finalize().unwrap().to_bytes().unwrap()).unwrap();

        let settings = PlaybackSettings {
            loop_count: 2,
            fadeout_millis: 10,
            start_delay_millis: 0,
        };
        let mut player = Sequencer::create(
            &path,
            44_100,
            false,
            ChipFactoryRegistry::new(),
            None,
            settings,
        )
        .unwrap();
        assert_eq!(
            player.chip_instances(),
            vec![(Chip::Ym2151, Instance::Primary)]
        );
        while player.render().unwrap().is_some() {}
        assert_eq!(player.fade_start_frame(), Some(300));
        assert_eq!(
            measure_duration(&path, false, settings).unwrap(),
            PlaybackDuration::Finite(741)
        );
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        run_preview(
            &path,
            44_100,
            false,
            &control,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        assert!(
            !control
                .preview
                .lock()
                .unwrap()
                .roll
                .snapshot(0, 44_100, RollMode::Incoming)
                .is_empty()
        );

        let recorder = Rc::new(RefCell::new(Recorder::default()));
        let mut factories = ChipFactoryRegistry::new();
        register_ymfm_factories(&mut factories, Rc::clone(&recorder)).unwrap();
        let mut player =
            Sequencer::create(&path, 44_100, false, factories, None, settings).unwrap();
        while player.render().unwrap().is_some() {}
        assert!(
            recorder
                .borrow()
                .0
                .iter()
                .any(|event| event.write == ndsif::RegisterWrite::new(0x08, 0x78))
        );
    }

    #[test]
    fn channel_mute_filters_live_vgm_hardware_writes_per_instance() {
        use chipstream_ndsif::ndsif::register_ymfm_factories;
        use ndsif_transport::{NdsifRegisterEvent, NdsifTransport};
        use soundlog::chip::Ym2151Spec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        #[derive(Default)]
        struct Recorder(Vec<NdsifRegisterEvent>);
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
                self.0.push(event);
                Ok(())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.vgm");
        let mut builder = VgmBuilder::new();
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.register_chip(Chip::Ym2151, instance, 4_000_000);
            builder.add_chip_write(
                instance,
                Ym2151Spec {
                    register: 8,
                    value: 0x78,
                },
            );
        }
        builder.add_vgm_command(WaitSamples(44_100));
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.add_chip_write(
                instance,
                Ym2151Spec {
                    register: 8,
                    value: 0x78,
                },
            );
        }
        builder.add_vgm_command(WaitSamples(44_100));
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.add_chip_write(
                instance,
                Ym2151Spec {
                    register: 8,
                    value: 0x78,
                },
            );
        }
        builder.add_vgm_command(WaitSamples(1_000));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let recorder = Rc::new(RefCell::new(Recorder::default()));
        let mut factories = ChipFactoryRegistry::new();
        register_ymfm_factories(&mut factories, Rc::clone(&recorder)).unwrap();
        let mut player = Sequencer::with_factories(&path, 44_100, false, factories).unwrap();
        let mute = Arc::new(ChannelMute::default());
        assert!(mute.set_muted(&Chip::Ym2151, Instance::Primary, 0, true));
        player.filter_channel_mutes(Arc::clone(&mute));
        let observed = Rc::new(RefCell::new(Vec::new()));
        if let Sequencer::Vgm(vgm) = &mut player {
            vgm.filter_write(|_, mut write: Ym2151Spec, _| {
                write.value |= 0x80;
                write
            });
            let observed = Rc::clone(&observed);
            vgm.on_write(move |instance, write: Ym2151Spec, _, _| {
                observed.borrow_mut().push((instance, write.value));
            });
        }
        player.render().unwrap().unwrap();
        assert!(mute.set_muted(&Chip::Ym2151, Instance::Primary, 0, false));
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Secondary, 0, true));
        while recorder.borrow().0.len() < 4 {
            player.render().unwrap().unwrap();
        }
        assert!(mute.set_soloed(&Chip::Ym2151, Instance::Secondary, 0, false));
        while player.render().unwrap().is_some() {}
        let events = &recorder.borrow().0;
        let writes: Vec<_> = events
            .iter()
            .map(|event| (event.instance, event.write))
            .collect();
        assert_eq!(
            writes,
            vec![
                (0, ndsif::RegisterWrite::new(8, 0)),
                (1, ndsif::RegisterWrite::new(8, 0xf8)),
                (0, ndsif::RegisterWrite::new(8, 0)),
                (1, ndsif::RegisterWrite::new(8, 0xf8)),
                (0, ndsif::RegisterWrite::new(8, 0xf8)),
                (1, ndsif::RegisterWrite::new(8, 0xf8)),
            ]
        );
        assert!(observed.borrow().iter().all(|(_, value)| *value == 0x78));
        assert_eq!(observed.borrow().len(), 6);
    }

    #[test]
    fn channel_mute_register_filters_cover_all_tracked_ymfm_chips() {
        use chipstream_ndsif::ndsif::register_ymfm_factories;
        use ndsif_transport::{NdsifRegisterEvent, NdsifTransport};
        use soundlog::chip::{
            Y8950Spec, Ym2151Spec, Ym2203Spec, Ym2413Spec, Ym2608Spec, Ym2610Spec, Ym2612Spec,
            Ym3526Spec, Ym3812Spec, Ymf262Spec, Ymf278bSpec,
        };
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        #[derive(Default)]
        struct Recorder(Vec<NdsifRegisterEvent>);
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
                self.0.push(event);
                Ok(())
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("chip.vgm");
        for chip in [
            Chip::Ym2151,
            Chip::Ym2203,
            Chip::Ym2413,
            Chip::Ym2608,
            Chip::Ym2610b,
            Chip::Ym2612,
            Chip::Ym3526,
            Chip::Y8950,
            Chip::Ym3812,
            Chip::Ymf262,
            Chip::Ymf278b,
        ] {
            let mut builder = VgmBuilder::new();
            builder.register_chip(chip.clone(), Instance::Primary, 8_000_000);
            let (register, value, expected) = match chip {
                Chip::Ym2151 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym2151Spec {
                            register: 8,
                            value: 0x78,
                        },
                    );
                    (8, 0x78, 0)
                }
                Chip::Ym2203 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym2203Spec {
                            register: 0x28,
                            value: 0xf0,
                        },
                    );
                    (0x28, 0xf0, 0)
                }
                Chip::Ym2413 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym2413Spec {
                            register: 0x20,
                            value: 0x1f,
                        },
                    );
                    (0x20, 0x1f, 0x0f)
                }
                Chip::Ym2608 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym2608Spec {
                            port: 0,
                            register: 0x28,
                            value: 0xf0,
                        },
                    );
                    (0x28, 0xf0, 0)
                }
                Chip::Ym2610b => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym2610Spec {
                            port: 0,
                            register: 0x28,
                            value: 0xf0,
                        },
                    );
                    (0x28, 0xf0, 0)
                }
                Chip::Ym2612 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym2612Spec {
                            port: 0,
                            register: 0x28,
                            value: 0xf0,
                        },
                    );
                    (0x28, 0xf0, 0)
                }
                Chip::Ym3526 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym3526Spec {
                            register: 0xb0,
                            value: 0x3f,
                        },
                    );
                    (0xb0, 0x3f, 0x1f)
                }
                Chip::Y8950 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Y8950Spec {
                            register: 0xb0,
                            value: 0x3f,
                        },
                    );
                    (0xb0, 0x3f, 0x1f)
                }
                Chip::Ym3812 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ym3812Spec {
                            register: 0xb0,
                            value: 0x3f,
                        },
                    );
                    (0xb0, 0x3f, 0x1f)
                }
                Chip::Ymf262 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ymf262Spec {
                            port: 0,
                            register: 0xb0,
                            value: 0x3f,
                        },
                    );
                    (0xb0, 0x3f, 0x1f)
                }
                Chip::Ymf278b => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Ymf278bSpec {
                            port: 0,
                            register: 0xb0,
                            value: 0x3f,
                        },
                    );
                    (0xb0, 0x3f, 0x1f)
                }
                _ => unreachable!(),
            };
            builder.add_vgm_command(WaitSamples(441));
            std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
            let recorder = Rc::new(RefCell::new(Recorder::default()));
            let mut factories = ChipFactoryRegistry::new();
            register_ymfm_factories(&mut factories, Rc::clone(&recorder)).unwrap();
            let mut player = Sequencer::with_factories(&path, 44_100, false, factories).unwrap();
            let mute = Arc::new(ChannelMute::default());
            assert!(mute.set_muted(&chip, Instance::Primary, 0, true));
            player.filter_channel_mutes(mute);
            while player.render().unwrap().is_some() {}
            let writes = &recorder.borrow().0;
            assert!(
                writes
                    .iter()
                    .any(|event| event.write == ndsif::RegisterWrite::new(register, expected)),
                "{chip:?}: expected {expected:#x} instead of {value:#x}"
            );
        }
    }

    #[test]
    fn channel_mute_silences_mdx_without_affecting_original_track() {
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
                    length: 32,
                },
            )
            .add_mdx_command(1, MdxVoiceOrPcmBank { value: 0 })
            .add_mdx_command(1, MdxPan::Center)
            .add_mdx_command(
                1,
                MdxNote {
                    note: 0x9c,
                    length: 32,
                },
            );
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        let render = |muted: [bool; 2], soloed: [bool; 2]| {
            let player =
                MdxSequencer::new(package.clone(), 44_100, 1024, Default::default()).unwrap();
            let mut player = Sequencer::Mdx(player);
            let mute = Arc::new(ChannelMute::default());
            for (channel, muted) in muted.into_iter().enumerate() {
                assert!(mute.set_muted(&Chip::Ym2151, Instance::Primary, channel as u8, muted));
            }
            for (channel, soloed) in soloed.into_iter().enumerate() {
                assert!(mute.set_soloed(&Chip::Ym2151, Instance::Primary, channel as u8, soloed));
            }
            player.filter_channel_mutes(mute);
            let mut peak = 0.0_f32;
            while let Some(block) = player.render().unwrap() {
                for sample in block.frames().iter().flatten() {
                    peak = peak.max(sample.abs());
                }
            }
            peak
        };
        assert!(render([false, false], [false, false]) > 0.001);
        assert!(render([true, false], [false, false]) > 0.001);
        assert!(render([false, true], [false, false]) > 0.001);
        assert_eq!(render([true, true], [false, false]), 0.0);
        assert_eq!(
            render([true, false], [false, false]),
            render([false, false], [false, true])
        );
        assert_eq!(
            render([false, true], [false, false]),
            render([true, true], [true, false])
        );
    }

    #[test]
    fn channel_mute_and_solo_isolate_wavetable_voices() {
        use soundlog::chip::{
            Huc6280Spec, Saa1099Spec, Scc1Spec, VsuSpec, WonderSwanRegSpec, WonderSwanSpec,
        };
        use soundlog::vgm::command::WaitSamples;

        for chip in [
            Chip::K051649,
            Chip::Saa1099,
            Chip::WonderSwan,
            Chip::Vsu,
            Chip::Huc6280,
        ] {
            let mut builder = soundlog::vgm::VgmBuilder::new();
            let clock = match chip {
                Chip::K051649 => 3_579_545,
                Chip::Saa1099 => 8_000_000,
                Chip::WonderSwan => 3_072_000,
                Chip::Vsu => 5_000_000,
                Chip::Huc6280 => 3_579_545,
                _ => unreachable!(),
            };
            builder.register_chip(chip.clone(), Instance::Primary, clock);
            match chip {
                Chip::K051649 => {
                    for register in 0..64 {
                        builder.add_chip_write(
                            Instance::Primary,
                            Scc1Spec {
                                port: 0,
                                register,
                                value: if register % 32 < 16 { 64 } else { 192 },
                            },
                        );
                    }
                    for (port, register, value) in
                        [(2, 0, 15), (2, 1, 15), (1, 0, 70), (1, 2, 140), (3, 0, 3)]
                    {
                        builder.add_chip_write(
                            Instance::Primary,
                            Scc1Spec {
                                port,
                                register,
                                value,
                            },
                        );
                    }
                }
                Chip::Saa1099 => {
                    for (register, value) in [
                        (0, 0xff),
                        (1, 0xff),
                        (8, 0xe3),
                        (9, 0xc3),
                        (0x10, 0x33),
                        (0x14, 3),
                        (0x1c, 1),
                    ] {
                        builder.add_chip_write(Instance::Primary, Saa1099Spec { register, value });
                    }
                }
                Chip::WonderSwan => {
                    for offset in 0..32 {
                        builder.add_chip_write(
                            Instance::Primary,
                            WonderSwanSpec {
                                offset,
                                value: if offset % 16 < 8 { 0xff } else { 0 },
                            },
                        );
                    }
                    for (register, value) in [
                        (0, 0x26),
                        (1, 7),
                        (2, 0x70),
                        (3, 7),
                        (8, 0xff),
                        (9, 0xff),
                        (0x11, 8),
                        (0x10, 3),
                    ] {
                        builder.add_chip_write(
                            Instance::Primary,
                            WonderSwanRegSpec { register, value },
                        );
                    }
                }
                Chip::Vsu => {
                    for offset in 0..32 {
                        builder.add_chip_write(
                            Instance::Primary,
                            VsuSpec {
                                offset,
                                value: if offset < 16 { 63 } else { 0 },
                            },
                        );
                    }
                    for channel in 0..2 {
                        let base = 0x100 + channel * 0x10;
                        for (offset, value) in [
                            (1, 0xff),
                            (2, 0xa0 + channel as u8 * 32),
                            (3, 7),
                            (4, 0xf0),
                            (0, 0x80),
                        ] {
                            builder.add_chip_write(
                                Instance::Primary,
                                VsuSpec {
                                    offset: base + offset,
                                    value,
                                },
                            );
                        }
                    }
                }
                Chip::Huc6280 => {
                    builder.add_chip_write(
                        Instance::Primary,
                        Huc6280Spec {
                            register: 1,
                            value: 0xff,
                        },
                    );
                    for channel in 0..2 {
                        builder.add_chip_write(
                            Instance::Primary,
                            Huc6280Spec {
                                register: 0,
                                value: channel,
                            },
                        );
                        for index in 0..32 {
                            builder.add_chip_write(
                                Instance::Primary,
                                Huc6280Spec {
                                    register: 6,
                                    value: if index < 16 { 31 } else { 0 },
                                },
                            );
                        }
                        for (register, value) in [(2, 20 + channel * 30), (5, 0xff), (4, 0x9f)] {
                            builder
                                .add_chip_write(Instance::Primary, Huc6280Spec { register, value });
                        }
                    }
                }
                _ => unreachable!(),
            }
            builder.add_vgm_command(WaitSamples(4_410));
            let data = Vec::<u8>::try_from(builder.finalize()).unwrap();
            let render = |muted: Option<u8>, soloed: Option<u8>| {
                let mute = Arc::new(ChannelMute::default());
                if let Some(channel) = muted {
                    assert!(mute.set_muted(&chip, Instance::Primary, channel, true));
                }
                if let Some(channel) = soloed {
                    assert!(mute.set_soloed(&chip, Instance::Primary, channel, true));
                }
                let mut factories = ChipFactoryRegistry::new();
                crate::adapter::register_vsu_mute(&mut factories, Arc::clone(&mute));
                crate::adapter::register_huc6280_mute(&mut factories, Arc::clone(&mute));
                let mut player = Sequencer::Vgm(
                    VgmSequencer::from_vgm_with_factories(
                        data.as_slice(),
                        44_100,
                        1024,
                        Default::default(),
                        factories,
                    )
                    .unwrap(),
                );
                player.filter_channel_mutes(mute);
                let mut frames = Vec::new();
                while let Some(block) = player.render().unwrap() {
                    frames.extend_from_slice(block.frames());
                }
                frames
            };
            let both = render(None, None);
            let first = render(Some(1), None);
            let second = render(Some(0), None);
            assert_ne!(both, first, "{chip:?}");
            assert_ne!(both, second, "{chip:?}");
            assert_ne!(first, second, "{chip:?}");
            assert_eq!(first, render(None, Some(0)), "{chip:?}");
            assert_eq!(second, render(None, Some(1)), "{chip:?}");
        }
    }

    #[test]
    fn huc6280_mute_and_solo_isolate_dda_and_secondary_noise() {
        use soundlog::chip::Huc6280Spec;
        use soundlog::vgm::command::WaitSamples;

        let mut builder = soundlog::vgm::VgmBuilder::new();
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.register_chip(Chip::Huc6280, instance, 3_579_545);
            let writes: &[(u8, u8)] = if instance == Instance::Primary {
                &[(1, 0xff), (0, 0), (5, 0xff), (4, 0xdf), (6, 31)]
            } else {
                &[(1, 0xff), (0, 4), (5, 0xff), (7, 0x9f), (4, 0x9f)]
            };
            for &(register, value) in writes {
                builder.add_chip_write(instance, Huc6280Spec { register, value });
            }
        }
        builder.add_vgm_command(WaitSamples(2_205));
        let data = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let render = |muted: Option<(Instance, u8)>, soloed: Option<(Instance, u8)>| {
            let mute = Arc::new(ChannelMute::default());
            if let Some((instance, channel)) = muted {
                assert!(mute.set_muted(&Chip::Huc6280, instance, channel, true));
            }
            if let Some((instance, channel)) = soloed {
                assert!(mute.set_soloed(&Chip::Huc6280, instance, channel, true));
            }
            let mut factories = ChipFactoryRegistry::new();
            crate::adapter::register_huc6280_mute(&mut factories, Arc::clone(&mute));
            let mut player = Sequencer::Vgm(
                VgmSequencer::from_vgm_with_factories(
                    data.as_slice(),
                    44_100,
                    1024,
                    Default::default(),
                    factories,
                )
                .unwrap(),
            );
            player.filter_channel_mutes(mute);
            let mut frames = Vec::new();
            while let Some(block) = player.render().unwrap() {
                frames.extend_from_slice(block.frames());
            }
            frames
        };
        let both = render(None, None);
        let dda = render(Some((Instance::Secondary, 4)), None);
        let noise = render(Some((Instance::Primary, 0)), None);
        assert_ne!(both, dda);
        assert_ne!(both, noise);
        assert_ne!(dda, noise);
        assert_eq!(dda, render(None, Some((Instance::Primary, 0))));
        assert_eq!(noise, render(None, Some((Instance::Secondary, 4))));
    }

    #[test]
    fn pokey_mute_and_solo_preserve_vgm_initialization_for_both_instances() {
        use soundlog::chip::PokeySpec;
        use soundlog::vgm::command::WaitSamples;

        let mut builder = soundlog::vgm::VgmBuilder::new();
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.register_chip(Chip::Pokey, instance, 1_789_790);
            let writes: &[(u8, u8)] = if instance == Instance::Primary {
                &[(0, 4), (1, 0xa5), (8, 0x40), (9, 0)]
            } else {
                &[(4, 8), (5, 0xc5), (8, 0x20), (9, 0)]
            };
            for &(register, value) in writes {
                builder.add_chip_write(instance, PokeySpec { register, value });
            }
        }
        builder.add_vgm_command(WaitSamples(2_205));
        let data = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let render =
            |with_adapter: bool, muted: Option<(Instance, u8)>, soloed: Option<(Instance, u8)>| {
                let mute = Arc::new(ChannelMute::default());
                if let Some((instance, channel)) = muted {
                    assert!(mute.set_muted(&Chip::Pokey, instance, channel, true));
                }
                if let Some((instance, channel)) = soloed {
                    assert!(mute.set_soloed(&Chip::Pokey, instance, channel, true));
                }
                let mut factories = ChipFactoryRegistry::new();
                if with_adapter {
                    crate::adapter::register_pokey_mute(&mut factories, Arc::clone(&mute));
                }
                let mut player = Sequencer::Vgm(
                    VgmSequencer::from_vgm_with_factories(
                        data.as_slice(),
                        44_100,
                        1024,
                        Default::default(),
                        factories,
                    )
                    .unwrap(),
                );
                player.filter_channel_mutes(mute);
                let mut frames = Vec::new();
                while let Some(block) = player.render().unwrap() {
                    frames.extend_from_slice(block.frames());
                }
                frames
            };
        let both = render(true, None, None);
        assert_eq!(both, render(false, None, None));
        let tone = render(true, Some((Instance::Secondary, 2)), None);
        let noise = render(true, Some((Instance::Primary, 0)), None);
        assert!(tone.iter().flatten().any(|sample| sample.abs() > 0.001));
        assert!(noise.iter().flatten().any(|sample| sample.abs() > 0.001));
        assert_ne!(both, tone);
        assert_ne!(both, noise);
        assert_ne!(tone, noise);
        assert_eq!(tone, render(true, None, Some((Instance::Primary, 0))));
        assert_eq!(noise, render(true, None, Some((Instance::Secondary, 2))));
    }

    #[test]
    fn gb_dmg_mute_and_solo_isolate_pulse_and_secondary_noise() {
        use soundlog::chip::GbDmgSpec;
        use soundlog::vgm::command::WaitSamples;

        let mut builder = soundlog::vgm::VgmBuilder::new();
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.register_chip(Chip::GbDmg, instance, 4_194_304);
            let writes: &[(u8, u8)] = if instance == Instance::Primary {
                &[
                    (0x16, 0x80),
                    (0x14, 0x77),
                    (0x15, 0x11),
                    (0x01, 0x80),
                    (0x02, 0xf0),
                    (0x03, 0x80),
                    (0x04, 0x87),
                ]
            } else {
                &[
                    (0x16, 0x80),
                    (0x14, 0x77),
                    (0x15, 0x88),
                    (0x10, 0),
                    (0x11, 0xf0),
                    (0x12, 0x34),
                    (0x13, 0x80),
                ]
            };
            for &(register, value) in writes {
                builder.add_chip_write(instance, GbDmgSpec { register, value });
            }
        }
        builder.add_vgm_command(WaitSamples(2_205));
        let data = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let render =
            |with_adapter: bool, muted: Option<(Instance, u8)>, soloed: Option<(Instance, u8)>| {
                let mute = Arc::new(ChannelMute::default());
                if let Some((instance, channel)) = muted {
                    assert!(mute.set_muted(&Chip::GbDmg, instance, channel, true));
                }
                if let Some((instance, channel)) = soloed {
                    assert!(mute.set_soloed(&Chip::GbDmg, instance, channel, true));
                }
                let mut factories = ChipFactoryRegistry::new();
                if with_adapter {
                    crate::adapter::register_gb_dmg_mute(&mut factories, Arc::clone(&mute));
                }
                let mut player = Sequencer::Vgm(
                    VgmSequencer::from_vgm_with_factories(
                        data.as_slice(),
                        44_100,
                        1024,
                        Default::default(),
                        factories,
                    )
                    .unwrap(),
                );
                player.filter_channel_mutes(mute);
                let mut frames = Vec::new();
                while let Some(block) = player.render().unwrap() {
                    frames.extend_from_slice(block.frames());
                }
                frames
            };
        let both = render(true, None, None);
        assert_eq!(both, render(false, None, None));
        let pulse = render(true, Some((Instance::Secondary, 3)), None);
        let noise = render(true, Some((Instance::Primary, 0)), None);
        assert!(pulse.iter().flatten().any(|sample| sample.abs() > 0.001));
        assert!(noise.iter().flatten().any(|sample| sample.abs() > 0.001));
        assert_ne!(both, pulse);
        assert_ne!(both, noise);
        assert_ne!(pulse, noise);
        assert_eq!(pulse, render(true, None, Some((Instance::Primary, 0))));
        assert_eq!(noise, render(true, None, Some((Instance::Secondary, 3))));
    }

    #[test]
    fn nes_apu_mute_preserves_vgm_backends_ram_and_both_instances() {
        use soundlog::chip::NesApuSpec;
        use soundlog::vgm::command::{DataBlock, WaitSamples};

        for instance in [Instance::Primary, Instance::Secondary] {
            for channel in 0..6 {
                let mut builder = soundlog::vgm::VgmBuilder::new();
                let clock = 1_789_773 | if channel == 5 { 0x8000_0000 } else { 0 };
                builder.register_chip(Chip::NesApu, Instance::Primary, clock);
                if instance == Instance::Secondary {
                    builder.register_chip(Chip::NesApu, Instance::Secondary, clock);
                }
                if channel == 4 {
                    let mut data = vec![0, 0xc0];
                    data.extend((0..64).map(|i| (i * 37 + 19) as u8));
                    builder.add_vgm_command(DataBlock {
                        marker: 0x66,
                        chip_instance: u8::from(instance == Instance::Secondary),
                        data_type: 0xc2,
                        size: data.len() as u32,
                        data,
                    });
                }
                if channel == 5 {
                    for (register, value) in [(0x23, 2), (0x89, 128)] {
                        builder.add_chip_write(instance, NesApuSpec { register, value });
                    }
                    for i in 0..64 {
                        builder.add_chip_write(
                            instance,
                            NesApuSpec {
                                register: 0x40 + i,
                                value: i,
                            },
                        );
                    }
                }
                let writes: &[(u8, u8)] = match channel {
                    0 => &[(0x15, 1), (0, 0xbf), (2, 0x40), (3, 8)],
                    1 => &[(0x15, 2), (4, 0xbf), (6, 0x40), (7, 8)],
                    2 => &[(0x15, 4), (8, 0xff), (0x0a, 0x48), (0x0b, 8)],
                    3 => &[(0x15, 8), (0x0c, 0x3f), (0x0e, 4), (0x0f, 8)],
                    4 => &[(0x10, 0x4f), (0x11, 0x40), (0x12, 0), (0x13, 3), (0x15, 16)],
                    _ => &[(0x89, 0), (0x80, 0x9f), (0x82, 0x7b), (0x83, 3)],
                };
                for &(register, value) in writes {
                    builder.add_chip_write(instance, NesApuSpec { register, value });
                }
                builder.add_vgm_command(WaitSamples(2_205));
                let data = Vec::<u8>::try_from(builder.finalize()).unwrap();
                let render = |with_adapter: bool, muted: bool| {
                    let mute = Arc::new(ChannelMute::default());
                    if muted {
                        assert!(mute.set_muted(&Chip::NesApu, instance, channel, true));
                    }
                    let mut factories = ChipFactoryRegistry::new();
                    if with_adapter {
                        crate::adapter::register_nes_apu_mute(&mut factories, Arc::clone(&mute));
                    }
                    let mut player = Sequencer::Vgm(
                        VgmSequencer::from_vgm_with_factories(
                            data.as_slice(),
                            44_100,
                            1024,
                            Default::default(),
                            factories,
                        )
                        .unwrap(),
                    );
                    player.filter_channel_mutes(mute);
                    let mut frames = Vec::new();
                    if with_adapter && channel >= 4 {
                        let first = player.render().unwrap().unwrap();
                        frames.extend_from_slice(first.frames());
                        let checkpoint = player.checkpoint().unwrap();
                        let next = player.render().unwrap().unwrap().frames().to_vec();
                        player.restore_checkpoint(&checkpoint).unwrap();
                        let restored = player.render().unwrap().unwrap();
                        assert_eq!(next, restored.frames(), "{instance:?}, channel {channel}");
                        frames.extend_from_slice(restored.frames());
                    }
                    while let Some(block) = player.render().unwrap() {
                        frames.extend_from_slice(block.frames());
                    }
                    frames
                };
                let original = render(false, false);
                assert!(
                    original.iter().flatten().any(|sample| sample.abs() > 0.001),
                    "{instance:?}, channel {channel}"
                );
                assert_eq!(
                    original,
                    render(true, false),
                    "{instance:?}, channel {channel}"
                );
                assert!(
                    render(true, true)
                        .iter()
                        .flatten()
                        .all(|sample| sample.abs() < 0.00001),
                    "{instance:?}, channel {channel}"
                );
            }
        }
    }

    #[test]
    fn channel_mute_silences_supported_chip_fixtures() {
        use soundlog::chip::{Ay8910Spec, VsuSpec};
        use soundlog::vgm::command::WaitSamples;
        use soundlog::vgm::header::Ay8910ChipType;

        let ay_fixture = {
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(Chip::Ay8910, Instance::Primary, 1_792_000);
            for (register, value) in [(0, 255), (7, 0xfe), (8, 15)] {
                builder.add_chip_write(Instance::Primary, Ay8910Spec { register, value });
            }
            builder.add_vgm_command(WaitSamples(44_100));
            let mut document = builder.finalize();
            document.header.ay_chip_type = Ay8910ChipType::Ym2149;
            Vec::<u8>::try_from(document).unwrap()
        };
        let vsu_fixture = {
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(Chip::Vsu, Instance::Primary, 5_000_000);
            for offset in 0..32 {
                builder.add_chip_write(Instance::Primary, VsuSpec { offset, value: 63 });
            }
            for (offset, value) in [
                (0x101, 0xff),
                (0x102, 0xa0),
                (0x103, 7),
                (0x104, 0xf0),
                (0x100, 0x80),
            ] {
                builder.add_chip_write(Instance::Primary, VsuSpec { offset, value });
            }
            builder.add_vgm_command(WaitSamples(44_100));
            Vec::<u8>::try_from(builder.finalize()).unwrap()
        };
        let fixtures: &[(Chip, &[u8])] = &[
            (
                Chip::Ym2151,
                include_bytes!("../../soundlog/assets/vgm/ym2151_a4.vgm"),
            ),
            (
                Chip::Ym2203,
                include_bytes!("../../soundlog/assets/vgm/ym2203_fm_a4.vgm"),
            ),
            (
                Chip::Ym2203,
                include_bytes!("../../soundlog/assets/vgm/ym2203_psg_a4.vgm"),
            ),
            (
                Chip::Ym2413,
                include_bytes!("../../soundlog/assets/vgm/ym2413_fm_a4.vgm"),
            ),
            (
                Chip::Ym2608,
                include_bytes!("../../soundlog/assets/vgm/ym2608_fm_a4.vgm"),
            ),
            (
                Chip::Ym2608,
                include_bytes!("../../soundlog/assets/vgm/ym2608_psg_a4.vgm"),
            ),
            (
                Chip::Ym2610b,
                include_bytes!("../../soundlog/assets/vgm/ym2610b_fm_a4.vgm"),
            ),
            (
                Chip::Ym2610b,
                include_bytes!("../../soundlog/assets/vgm/ym2610b_psg_a4.vgm"),
            ),
            (
                Chip::Ym2612,
                include_bytes!("../../soundlog/assets/vgm/ym2612_a4.vgm"),
            ),
            (
                Chip::Ym3526,
                include_bytes!("../../soundlog/assets/vgm/ym3526_fm_a4.vgm"),
            ),
            (
                Chip::Y8950,
                include_bytes!("../../soundlog/assets/vgm/y8950_fm_a4.vgm"),
            ),
            (
                Chip::Ym3812,
                include_bytes!("../../soundlog/assets/vgm/ym3812_fm_a4.vgm"),
            ),
            (
                Chip::Ymf262,
                include_bytes!("../../soundlog/assets/vgm/ymf262_fm_a4.vgm"),
            ),
            (
                Chip::Ymf278b,
                include_bytes!("../../soundlog/assets/vgm/ymf278b_fm_a4.vgm"),
            ),
            (
                Chip::Sn76489,
                include_bytes!("../../soundlog/assets/vgm/sn76489_a4.vgm"),
            ),
            (Chip::Ay8910, &ay_fixture),
            (
                Chip::K051649,
                include_bytes!("../../soundlog/assets/vgm/k051649_a4.vgm"),
            ),
            (
                Chip::Saa1099,
                include_bytes!("../../soundlog/assets/vgm/saa1099_a4.vgm"),
            ),
            (
                Chip::WonderSwan,
                include_bytes!("../../soundlog/assets/vgm/wonderswan_a4.vgm"),
            ),
            (Chip::Vsu, &vsu_fixture),
        ];
        let render = |chip: &Chip, data: &[u8], muted: Option<bool>| {
            let mute = muted.map(|muted| {
                let mute = Arc::new(ChannelMute::default());
                for channel in 0..crate::channel_mute::mask_channels(chip).unwrap() {
                    assert!(mute.set_muted(chip, Instance::Primary, channel, muted));
                }
                mute
            });
            let mut player = if *chip == Chip::Ay8910 {
                let mut factories = ChipFactoryRegistry::new();
                register_ay_emulation(
                    &mut factories,
                    VgmSettings {
                        ay8910_ym2149: true,
                    },
                );
                Sequencer::Vgm(
                    VgmSequencer::from_vgm_with_factories(
                        data,
                        44_100,
                        1024,
                        Default::default(),
                        factories,
                    )
                    .unwrap(),
                )
            } else if let Some(mute) = &mute {
                let mut factories = ChipFactoryRegistry::new();
                crate::adapter::register_vsu_mute(&mut factories, Arc::clone(mute));
                Sequencer::Vgm(
                    VgmSequencer::from_vgm_with_factories(
                        data,
                        44_100,
                        1024,
                        Default::default(),
                        factories,
                    )
                    .unwrap(),
                )
            } else {
                Sequencer::Vgm(
                    VgmSequencer::from_vgm(data, 44_100, 1024, Default::default()).unwrap(),
                )
            };
            if let Some(mute) = mute {
                player.filter_channel_mutes(mute);
            }
            let mut frames = Vec::new();
            while let Some(block) = player.render().unwrap() {
                frames.extend_from_slice(block.frames());
                assert!(frames.len() < 44_100 * 10);
            }
            frames
        };
        for (chip, data) in fixtures {
            let original = render(chip, data, None);
            let unmuted = render(chip, data, Some(false));
            let muted = render(chip, data, Some(true));
            assert_eq!(original.len(), muted.len());
            assert_eq!(original, unmuted, "{chip:?}");
            // YM2612's modeled DAC ladder has a nonzero idle output.
            let idle_limit: f32 = if *chip == Chip::Ym2612 { 0.02 } else { 0.00001 };
            assert!(
                original
                    .iter()
                    .flatten()
                    .any(|sample| sample.abs() > (idle_limit * 2.0).max(0.001)),
                "{chip:?}"
            );
            assert!(
                muted
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < idle_limit),
                "{chip:?}"
            );
        }
        for (chip, data) in [
            (
                Chip::Ym2203,
                &include_bytes!("../../soundlog/assets/vgm/ym2203_psg_a4.vgm")[..],
            ),
            (
                Chip::Ym2608,
                &include_bytes!("../../soundlog/assets/vgm/ym2608_psg_a4.vgm")[..],
            ),
            (
                Chip::Ym2610b,
                &include_bytes!("../../soundlog/assets/vgm/ym2610b_psg_a4.vgm")[..],
            ),
        ] {
            let original = render(&chip, data, None);
            assert!(
                original.iter().flatten().any(|sample| sample.abs() > 0.001),
                "{chip:?}"
            );
            let muted = render(&chip, data, Some(true));
            assert!(
                muted.iter().flatten().all(|sample| sample.abs() < 0.00001),
                "{chip:?}"
            );
        }
    }

    #[test]
    fn chip_gain_accepts_only_zero_to_one_hundred_percent() {
        let player = Playback::new();
        for part in [GainPart::Chip, GainPart::Fm, GainPart::Ssg] {
            for gain in [0.0, 0.5, 1.0] {
                player.set_chip_gain(Chip::Ym2203, part, gain).unwrap();
            }
            for gain in [-0.01, 1.01, f32::NAN, f32::INFINITY] {
                assert!(player.set_chip_gain(Chip::Ym2203, part, gain).is_err());
                assert_eq!(
                    player.gains.values.lock().unwrap()[&(Chip::Ym2203, part)],
                    1.0
                );
            }
        }
    }

    #[test]
    fn opn_fm_and_ssg_gains_are_independent_of_each_other() {
        let fixtures: &[(Chip, &[u8], &[u8])] = &[
            (
                Chip::Ym2203,
                include_bytes!("../../soundlog/assets/vgm/ym2203_fm_a4.vgm"),
                include_bytes!("../../soundlog/assets/vgm/ym2203_psg_a4.vgm"),
            ),
            (
                Chip::Ym2608,
                include_bytes!("../../soundlog/assets/vgm/ym2608_fm_a4.vgm"),
                include_bytes!("../../soundlog/assets/vgm/ym2608_psg_a4.vgm"),
            ),
            (
                Chip::Ym2610b,
                include_bytes!("../../soundlog/assets/vgm/ym2610b_fm_a4.vgm"),
                include_bytes!("../../soundlog/assets/vgm/ym2610b_psg_a4.vgm"),
            ),
        ];
        for (chip, fm, ssg) in fixtures {
            for (data, part, other) in [
                (*fm, GainPart::Fm, GainPart::Ssg),
                (*ssg, GainPart::Ssg, GainPart::Fm),
            ] {
                let render = |muted| {
                    let mut sequencer = Sequencer::Vgm(
                        VgmSequencer::from_vgm(data, 44_100, 1024, Default::default()).unwrap(),
                    );
                    let sources = Sequencer::gain_sources(&sequencer, &[]);
                    let gains = GainState::default();
                    if let Some(part) = muted {
                        gains
                            .values
                            .lock()
                            .unwrap()
                            .insert((chip.clone(), part), 0.0);
                    }
                    Sequencer::apply_chip_gains(&mut sequencer, &sources, &gains, &mut None)
                        .unwrap();
                    sequencer.render().unwrap().unwrap().frames().to_vec()
                };
                let baseline = render(None);
                assert!(baseline.iter().flatten().any(|sample| sample.abs() > 0.001));
                assert_eq!(render(Some(other)), baseline, "{chip:?} {part:?}");
                assert!(
                    render(Some(part))
                        .iter()
                        .flatten()
                        .all(|sample| sample.abs() < 0.00001),
                    "{chip:?} {part:?}"
                );
                assert!(
                    render(Some(GainPart::Chip))
                        .iter()
                        .flatten()
                        .all(|sample| sample.abs() < 0.00001),
                    "{chip:?} master"
                );
            }
        }
    }

    #[test]
    fn applying_default_gains_preserves_mdx_output() {
        let package = MdxPackage::parse(
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
            Some(include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx")),
        )
        .unwrap();
        let render = |apply_gains| {
            let mut sequencer = Sequencer::Mdx(
                MdxSequencer::new(package.clone(), 44_100, 1024, Default::default()).unwrap(),
            );
            if apply_gains {
                let sources = Sequencer::gain_sources(&sequencer, &[]);
                Sequencer::apply_chip_gains(
                    &mut sequencer,
                    &sources,
                    &GainState::default(),
                    &mut None,
                )
                .unwrap();
            }
            let mut frames = Vec::new();
            for _ in 0..4 {
                let Some(block) = sequencer.render().unwrap() else {
                    break;
                };
                frames.extend_from_slice(block.frames());
            }
            frames
        };
        let baseline = render(false);
        assert!(baseline.iter().flatten().any(|sample| sample.abs() > 0.001));
        assert_eq!(render(true), baseline);
    }

    #[test]
    fn ym2413_and_ymf262_group_gains_control_native_outputs() {
        use chipstream::chip::{ChipError, ChipRegisterWrite, SoundChip};
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        struct TestChip {
            chip: Chip,
            clock: u32,
            channels: usize,
            active: usize,
        }
        impl SoundChip for TestChip {
            fn chip_type(&self) -> &Chip {
                &self.chip
            }
            fn clock(&self) -> u32 {
                self.clock
            }
            fn sample_rate(&self) -> u32 {
                44_100
            }
            fn channels(&self) -> usize {
                self.channels
            }
            fn apply_register_write(&mut self, _: ChipRegisterWrite) -> Result<(), ChipError> {
                Ok(())
            }
            fn generate(&mut self, samples: &mut [i32]) -> Result<(), ChipError> {
                for frame in samples.chunks_exact_mut(self.channels) {
                    frame.fill(0);
                    frame[self.active] = 8192;
                }
                Ok(())
            }
            fn reset(&mut self) {}
        }

        for (chip, parts) in [
            (Chip::Ym2413, &[GainPart::Melodic, GainPart::Rhythm][..]),
            (
                Chip::Ymf262,
                &[
                    GainPart::MainOutputs,
                    GainPart::MainOutputs,
                    GainPart::AuxOutputs,
                    GainPart::AuxOutputs,
                ][..],
            ),
        ] {
            for (active, &part) in parts.iter().enumerate() {
                let render = |muted| {
                    let mut builder = VgmBuilder::new();
                    builder.register_chip(chip.clone(), Instance::Primary, 4_000_000);
                    builder.add_vgm_command(WaitSamples(4096));
                    let mut factories = ChipFactoryRegistry::new();
                    let channels = parts.len();
                    factories.register(chip.clone(), move |config| {
                        Ok(Box::new(TestChip {
                            chip: config.chip().clone(),
                            clock: config.clock(),
                            channels,
                            active,
                        }))
                    });
                    let mut sequencer = Sequencer::Vgm(
                        VgmSequencer::new_with_factories(
                            builder.finalize(),
                            44_100,
                            1024,
                            Default::default(),
                            factories,
                        )
                        .unwrap(),
                    );
                    let sources = Sequencer::gain_sources(&sequencer, &[]);
                    let gains = GainState::default();
                    if let Some(part) = muted {
                        gains
                            .values
                            .lock()
                            .unwrap()
                            .insert((chip.clone(), part), 0.0);
                    }
                    Sequencer::apply_chip_gains(&mut sequencer, &sources, &gains, &mut None)
                        .unwrap();
                    sequencer.render().unwrap().unwrap().frames().to_vec()
                };
                let other = parts.iter().copied().find(|&p| p != part).unwrap();
                let baseline = render(None);
                assert!(baseline.iter().flatten().any(|sample| sample.abs() > 0.001));
                assert_eq!(render(Some(other)), baseline, "{chip:?} output {active}");
                assert!(
                    render(Some(part))
                        .iter()
                        .flatten()
                        .all(|sample| sample.abs() < 0.00001),
                    "{chip:?} output {active}"
                );
            }
        }
    }

    #[test]
    fn chip_gains_persist_across_playback_controls_and_skip_hardware() {
        let directory = tempfile::tempdir().unwrap();
        let track = directory.path().join("psg.vgm");
        std::fs::write(
            &track,
            include_bytes!("../../soundlog/assets/vgm/ym2203_psg_a4.vgm"),
        )
        .unwrap();
        let player = Playback::new();
        player
            .set_chip_gain(Chip::Ym2203, GainPart::Chip, 1.0)
            .unwrap();
        player
            .set_chip_gain(Chip::Ym2203, GainPart::Ssg, 0.0)
            .unwrap();
        assert!(
            player
                .set_chip_gain(Chip::Ym2203, GainPart::Ssg, 1.01)
                .is_err()
        );
        let source = GainSource {
            chip: Chip::Ym2203,
            instance: Instance::Primary,
            variant_name: None,
            hardware: false,
            visual_only: false,
            target: None,
            target_device_name: None,
        };
        let render = |hardware| {
            let control =
                PlaybackControl::with_gains(Arc::clone(&player.volume), Arc::clone(&player.gains));
            let mut sequencer = Sequencer::new(&track, 44_100, false).unwrap();
            let mut revision = None;
            Sequencer::apply_chip_gains(
                &mut sequencer,
                &[GainSource {
                    hardware,
                    ..source.clone()
                }],
                &control.gains,
                &mut revision,
            )
            .unwrap();
            sequencer.render().unwrap().unwrap().frames().to_vec()
        };
        let muted_first = render(false);
        let muted_next = render(false);
        let hardware = render(true);
        assert_eq!(muted_first, muted_next);
        assert!(muted_first.iter().all(|frame| frame[0].abs() < 0.00001));
        assert!(hardware.iter().any(|frame| frame[0].abs() > 0.001));
        let mut live = Sequencer::new(&track, 44_100, false).unwrap();
        let mut revision = None;
        Sequencer::apply_chip_gains(
            &mut live,
            std::slice::from_ref(&source),
            &player.gains,
            &mut revision,
        )
        .unwrap();
        assert!(
            live.render()
                .unwrap()
                .unwrap()
                .frames()
                .iter()
                .all(|frame| frame[0].abs() < 0.00001)
        );
        player
            .set_chip_gain(Chip::Ym2203, GainPart::Ssg, 1.0)
            .unwrap();
        Sequencer::apply_chip_gains(
            &mut live,
            std::slice::from_ref(&source),
            &player.gains,
            &mut revision,
        )
        .unwrap();
        let mut live_audible = false;
        for _ in 0..4 {
            live_audible |= live
                .render()
                .unwrap()
                .unwrap()
                .frames()
                .iter()
                .any(|frame| frame[0].abs() > 0.001);
        }
        assert!(live_audible);
        let audible = render(false);
        assert!(audible.iter().any(|frame| frame[0].abs() > 0.001));
    }

    fn rhythm_vgm(instance: Instance) -> Vec<u8> {
        use soundlog::chip::Ym2608Spec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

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
        builder.finalize().try_into().unwrap()
    }

    fn rhythm_audio(
        track: &Path,
        rom_dir: &Path,
        routes: &[chipstream_ndsif::NdsifRoute],
    ) -> Vec<[f32; 2]> {
        let mut player = Sequencer::for_playback(
            track,
            44_100,
            false,
            ChipFactoryRegistry::new(),
            rom_dir,
            routes,
        )
        .unwrap();
        let mut output = Vec::new();
        while let Some(block) = player.render().unwrap() {
            output.extend_from_slice(block.frames());
        }
        output
    }

    #[test]
    fn ymf278b_rom_is_loaded_from_song_directory_then_working_directory() {
        use soundlog::chip::Ymf278bSpec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("music");
        let working = dir.path().join("working");
        std::fs::create_dir(&music).unwrap();
        std::fs::create_dir(&working).unwrap();
        let track = music.join("track.vgm");
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ymf278b, Instance::Primary, 33_868_800);
        for (port, register, value) in [
            (1, 0x05, 0x03),
            (2, 0xf9, 0x00),
            (2, 0x08, 0x00),
            (2, 0x20, 0x00),
            (2, 0x38, 0x00),
            (2, 0x50, 0x01),
            (2, 0x68, 0x80),
        ] {
            builder.add_chip_write(
                Instance::Primary,
                Ymf278bSpec {
                    port,
                    register,
                    value,
                },
            );
            builder.add_vgm_command(WaitSamples(4));
        }
        builder.add_vgm_command(WaitSamples(4410));
        std::fs::write(&track, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let absent = rhythm_audio(&track, &working, &[]);
        let mut rom = vec![0; 512];
        rom[..12].copy_from_slice(&[0, 1, 0, 0, 0, 0xff, 0x80, 0, 0xf0, 0, 0xf0, 0]);
        for (i, sample) in rom[256..384].iter_mut().enumerate() {
            *sample = if i % 32 < 16 { 0x70 } else { 0x90 };
        }
        std::fs::write(working.join(YMF278B_ROM), &rom).unwrap();
        let loaded = rhythm_audio(&track, &working, &[]);
        assert_ne!(absent, loaded);
        assert!(loaded.iter().flatten().any(|sample| sample.abs() > 0.001));
        std::fs::write(music.join(YMF278B_ROM), []).unwrap();
        let error = Sequencer::for_playback(
            &track,
            44_100,
            false,
            ChipFactoryRegistry::new(),
            &working,
            &[],
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("YMF278B ROM is empty"));
        std::fs::write(music.join(YMF278B_ROM), &rom).unwrap();
        assert_eq!(rhythm_audio(&track, &working, &[]), loaded);
    }

    #[test]
    fn ym2608_rhythm_rom_loads_for_software_primary_secondary_and_vgz() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let rom_dir = dir.path().join("working");
        let song_dir = dir.path().join("music");
        std::fs::create_dir(&rom_dir).unwrap();
        std::fs::create_dir(&song_dir).unwrap();
        for instance in [Instance::Primary, Instance::Secondary] {
            for compressed in [false, true] {
                let track = song_dir.join(if compressed { "track.vgz" } else { "track.vgm" });
                let source = rhythm_vgm(instance);
                let bytes = if compressed {
                    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                    encoder.write_all(&source).unwrap();
                    encoder.finish().unwrap()
                } else {
                    source
                };
                std::fs::write(&track, bytes).unwrap();
                let absent = rhythm_audio(&track, &rom_dir, &[]);
                std::fs::write(rom_dir.join(YM2608_RHYTHM_ROM), [0x77; 8192]).unwrap();
                let loaded = rhythm_audio(&track, &rom_dir, &[]);
                assert!(loaded.iter().flatten().any(|sample| sample.abs() > 0.001));
                let mut reference = VgmSequencer::from_vgm(
                    read_track(&track).unwrap(),
                    44_100,
                    CHUNK_FRAMES,
                    VgmSequencerOptions {
                        external_roms: vec![ExternalRom {
                            kind: ExternalRomKind::Ym2608Rhythm,
                            instance,
                            data: Arc::from([0x77; 8192]),
                        }],
                        playback: PlaybackOptions {
                            loop_count: Some(2),
                            fadeout: Some(Duration::from_secs(2)),
                            ..Default::default()
                        },
                        loop_base: Some(0),
                        loop_modifier: Some(0x10),
                        ..Default::default()
                    },
                )
                .unwrap();
                let mut expected = Vec::new();
                while let Some(block) = reference.render().unwrap() {
                    expected.extend_from_slice(block.frames());
                }
                assert_eq!(loaded, expected);
                assert_ne!(loaded, absent);
                std::fs::write(song_dir.join(YM2608_RHYTHM_ROM), [0x11; 8192]).unwrap();
                let adjacent = rhythm_audio(&track, &rom_dir, &[]);
                assert_ne!(adjacent, loaded);
                std::fs::remove_file(rom_dir.join(YM2608_RHYTHM_ROM)).unwrap();
                assert_eq!(rhythm_audio(&track, &rom_dir, &[]), adjacent);
                std::fs::write(rom_dir.join(YM2608_RHYTHM_ROM), [0x77; 8192]).unwrap();
                std::fs::write(song_dir.join(YM2608_RHYTHM_ROM), []).unwrap();
                assert!(
                    format!(
                        "{:#}",
                        Sequencer::for_playback(
                            &track,
                            44_100,
                            false,
                            ChipFactoryRegistry::new(),
                            &rom_dir,
                            &[],
                        )
                        .err()
                        .unwrap()
                    )
                    .contains("empty")
                );
                std::fs::remove_file(song_dir.join(YM2608_RHYTHM_ROM)).unwrap();
                if instance == Instance::Secondary {
                    let route = chipstream_ndsif::NdsifRoute {
                        chip: Chip::Ym2608,
                        source: Instance::Primary,
                        device: 0,
                        target: Instance::Primary,
                    };
                    assert_eq!(rhythm_audio(&track, &rom_dir, &[route]), loaded);
                }
                let route = chipstream_ndsif::NdsifRoute {
                    chip: Chip::Ym2608,
                    source: instance,
                    device: 0,
                    target: Instance::Primary,
                };
                assert_eq!(rhythm_audio(&track, &rom_dir, &[route]), absent);
                std::fs::remove_file(rom_dir.join(YM2608_RHYTHM_ROM)).unwrap();
            }
        }
    }

    #[test]
    fn ym2608_rom_errors_only_affect_relevant_software_playback() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("track.vgm");
        std::fs::write(&track, rhythm_vgm(Instance::Primary)).unwrap();
        let rom = dir.path().join(YM2608_RHYTHM_ROM);
        std::fs::write(&rom, []).unwrap();
        let make = |routes: &[chipstream_ndsif::NdsifRoute]| {
            Sequencer::for_playback(
                &track,
                44_100,
                false,
                ChipFactoryRegistry::new(),
                dir.path(),
                routes,
            )
        };
        assert!(format!("{:#}", make(&[]).err().unwrap()).contains("empty"));
        let route = chipstream_ndsif::NdsifRoute {
            chip: Chip::Ym2608,
            source: Instance::Primary,
            device: 0,
            target: Instance::Primary,
        };
        assert!(make(&[route]).is_ok());
        std::fs::remove_file(&rom).unwrap();
        std::fs::create_dir(&rom).unwrap();
        assert!(format!("{:#}", make(&[]).err().unwrap()).contains("not a file"));
        std::fs::remove_dir(&rom).unwrap();
        let file = std::fs::File::create(&rom).unwrap();
        file.set_len(64 * 1024 * 1024 + 1).unwrap();
        assert!(format!("{:#}", make(&[]).err().unwrap()).contains("exceeds"));
        let other_track = dir.path().join("other.vgm");
        std::fs::write(
            &other_track,
            Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap(),
        )
        .unwrap();
        assert!(
            Sequencer::for_playback(
                &other_track,
                44_100,
                false,
                ChipFactoryRegistry::new(),
                dir.path(),
                &[],
            )
            .is_ok()
        );
        assert!(Sequencer::new(&track, 44_100, false).is_ok());
    }

    #[test]
    fn configured_ym2608_rom_takes_priority_and_reports_errors() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("music");
        let working = dir.path().join("working");
        std::fs::create_dir(&music).unwrap();
        std::fs::create_dir(&working).unwrap();
        let chosen = dir.path().join("custom.rom");
        std::fs::write(&chosen, [0x33; 8192]).unwrap();
        std::fs::write(music.join(YM2608_RHYTHM_ROM), [0x11; 8192]).unwrap();
        std::fs::write(working.join(YM2608_RHYTHM_ROM), [0x77; 8192]).unwrap();
        for instance in [Instance::Primary, Instance::Secondary] {
            let track = music.join(if instance == Instance::Primary {
                "track.vgm"
            } else {
                "track.vgz"
            });
            let bytes = rhythm_vgm(instance);
            let bytes = if instance == Instance::Secondary {
                let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
                gzip.write_all(&bytes).unwrap();
                gzip.finish().unwrap()
            } else {
                bytes
            };
            std::fs::write(&track, bytes).unwrap();
            let render = |explicit: Option<&Path>, routes: &[chipstream_ndsif::NdsifRoute]| {
                let mut player = Sequencer::for_playback_with_settings(
                    &track,
                    44_100,
                    false,
                    ChipFactoryRegistry::new(),
                    RhythmRomPaths {
                        directory: &working,
                        configured: explicit,
                    },
                    routes,
                    PlaybackSettings::default(),
                )?;
                let mut frames = Vec::new();
                while let Some(block) = player.render()? {
                    frames.extend_from_slice(block.frames());
                }
                Ok::<_, anyhow::Error>(frames)
            };
            let selected = render(Some(&chosen), &[]).unwrap();
            let adjacent = render(None, &[]).unwrap();
            assert_ne!(selected, adjacent);
            let mut reference = VgmSequencer::from_vgm(
                read_track(&track).unwrap(),
                44_100,
                CHUNK_FRAMES,
                VgmSequencerOptions {
                    external_roms: vec![ExternalRom {
                        kind: ExternalRomKind::Ym2608Rhythm,
                        instance,
                        data: Arc::from([0x33; 8192]),
                    }],
                    playback: PlaybackOptions {
                        loop_count: Some(2),
                        fadeout: Some(Duration::from_secs(2)),
                        ..Default::default()
                    },
                    loop_base: Some(0),
                    loop_modifier: Some(0x10),
                    ..Default::default()
                },
            )
            .unwrap();
            let mut expected = Vec::new();
            while let Some(block) = reference.render().unwrap() {
                expected.extend_from_slice(block.frames());
            }
            assert_eq!(selected, expected);
            let missing = dir.path().join("missing.rom");
            assert!(
                format!("{:#}", render(Some(&missing), &[]).unwrap_err())
                    .contains("YM2608 rhythm ROM")
            );
            let empty = dir.path().join("empty.rom");
            std::fs::write(&empty, []).unwrap();
            assert!(format!("{:#}", render(Some(&empty), &[]).unwrap_err()).contains("empty"));
            assert!(format!("{:#}", render(Some(&music), &[]).unwrap_err()).contains("not a file"));
            let oversized = dir.path().join("large.rom");
            let file = std::fs::File::create(&oversized).unwrap();
            file.set_len(64 * 1024 * 1024 + 1).unwrap();
            assert!(
                format!("{:#}", render(Some(&oversized), &[]).unwrap_err()).contains("exceeds")
            );
            let route = chipstream_ndsif::NdsifRoute {
                chip: Chip::Ym2608,
                source: instance,
                device: 0,
                target: Instance::Primary,
            };
            if instance == Instance::Secondary {
                assert!(render(Some(&missing), std::slice::from_ref(&route)).is_err());
                let primary = chipstream_ndsif::NdsifRoute {
                    source: Instance::Primary,
                    ..route.clone()
                };
                assert!(render(Some(&missing), &[primary, route]).is_ok());
            } else {
                assert!(render(Some(&missing), &[route]).is_ok());
            }
        }
    }

    #[test]
    fn first_presentation_uses_the_first_played_frame_and_device_latency() {
        let player = Playback::new();
        let control = player.control.clone();
        let timeline = Arc::new(NdsifHostTimeline::pending());
        assert!(control.hardware_timeline.set(Arc::clone(&timeline)).is_ok());
        let (tx, rx) = mpsc::channel();
        let (events, _event_rx) = mpsc::channel();
        tx.send(Block::Audio(vec![[0.1, 0.2], [0.3, 0.4]])).unwrap();
        let mut consumer = AudioConsumer {
            rx,
            events,
            control: control.clone(),
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 44_100,
            silence_remaining: 0,
        };
        let base = Instant::now();
        let latency = Duration::from_millis(40);
        let mut out = [0.0_f32; 2];
        player.set_paused(true);
        consumer.fill_at(&mut out, base, latency);
        assert!(control.first_presentation.get().is_none());
        player.set_paused(false);
        let first_callback = base + Duration::from_millis(10);
        consumer.fill_at(&mut out, first_callback, latency);
        assert_eq!(
            control.first_presentation.get(),
            Some(&(first_callback + latency))
        );
        assert!(timeline.start(first_callback).is_err());
        consumer.fill_at(&mut out, base + Duration::from_secs(1), latency);
        assert_eq!(
            control.first_presentation.get(),
            Some(&(first_callback + latency))
        );
    }

    #[test]
    fn leading_silence_delays_audio_and_hardware_presentation() {
        let mut player = Playback::new();
        assert!(!player.waiting_for_start_at(Instant::now()));
        Arc::get_mut(&mut player.control)
            .unwrap()
            .settings
            .start_delay_millis = 1000;
        let control = player.control.clone();
        let timeline = Arc::new(NdsifHostTimeline::pending());
        assert!(control.hardware_timeline.set(Arc::clone(&timeline)).is_ok());
        let (sender, receiver) = mpsc::channel();
        let (events, _) = mpsc::channel();
        sender
            .send(Block::Audio(vec![[0.25, 0.5], [0.5, 0.25]]))
            .unwrap();
        let mut consumer = AudioConsumer {
            rx: receiver,
            events,
            control: control.clone(),
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 4,
            silence_remaining: 4,
        };
        let now = Instant::now();
        let latency = Duration::from_millis(100);
        let mut output = [1.0_f32; 4];
        consumer.fill_at(&mut output, now, latency);
        assert_eq!(output, [0.0; 4]);
        assert_eq!(consumer.silence_remaining, 2);
        assert_eq!(control.frames.load(Ordering::Relaxed), 0);
        assert!(control.first_presentation.get().is_none());
        assert!(player.waiting_for_start_at(now));
        player.set_paused(true);
        consumer.fill_at(&mut output, now, latency);
        assert_eq!(consumer.silence_remaining, 2);
        player.set_paused(false);
        let mut output = [1.0_f32; 6];
        consumer.fill_at(&mut output, now + Duration::from_millis(500), latency);
        assert_eq!(output, [0.0, 0.0, 0.0, 0.0, 0.25, 0.5]);
        let presentation = now + latency + Duration::from_secs(1);
        assert_eq!(control.first_presentation.get(), Some(&presentation));
        assert!(player.waiting_for_start_at(presentation - Duration::from_nanos(1)));
        assert!(!player.waiting_for_start_at(presentation));
        assert!(timeline.start(now).is_err());
        assert_eq!(control.silence_clock.position(presentation, 4).unwrap(), 4);
        assert_eq!(control.visual_clock.position(presentation, 4).unwrap(), 0);
        assert_eq!(
            control
                .visual_clock
                .position(presentation + Duration::from_millis(250), 4)
                .unwrap(),
            1
        );
    }

    #[test]
    fn fractional_second_delay_is_sample_accurate() {
        let mut player = Playback::new();
        Arc::get_mut(&mut player.control)
            .unwrap()
            .settings
            .start_delay_millis = 125;
        let control = player.control.clone();
        let (sender, receiver) = mpsc::channel();
        let (events, _) = mpsc::channel();
        sender.send(Block::Audio(vec![[0.25, 0.5]])).unwrap();
        let mut consumer = AudioConsumer {
            rx: receiver,
            events,
            control: control.clone(),
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 44_100,
            silence_remaining: control.settings.start_delay_frames(44_100),
        };
        let now = Instant::now();
        let mut output = vec![1.0_f32; (5513 + 1) * 2];
        consumer.fill_at(&mut output, now, Duration::ZERO);
        assert!(output[..5513 * 2].iter().all(|sample| *sample == 0.0));
        assert_eq!(&output[5513 * 2..], &[0.25, 0.5]);
        assert_eq!(
            control.first_presentation.get(),
            Some(&(now + Duration::from_secs_f64(5513.0 / 44_100.0)))
        );
    }

    #[test]
    fn incoming_piano_roll_tracks_the_presented_leading_silence() {
        use soundlog::chip::event::{StateEvent, ToneInfo};

        let mut player = Playback::new();
        Arc::get_mut(&mut player.control)
            .unwrap()
            .settings
            .start_delay_millis = 1000;
        let control = player.control.clone();
        control.sample_rate.store(4, Ordering::Relaxed);
        {
            let mut preview = control.preview.lock().unwrap();
            preview.roll.apply(
                0,
                Instance::Primary,
                0,
                vec![StateEvent::KeyOn {
                    channel: 0,
                    tone: ToneInfo::new(0, 0, Some(440.0)),
                }],
            );
            preview.scanned = 4;
            preview.done = true;
        }
        let (sender, receiver) = mpsc::channel();
        let (events, _) = mpsc::channel();
        sender.send(Block::Audio(vec![[0.25, 0.5]])).unwrap();
        let mut consumer = AudioConsumer {
            rx: receiver,
            events,
            control: control.clone(),
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 4,
            silence_remaining: 4,
        };
        let now = Instant::now();
        let latency = Duration::from_millis(100);
        consumer.fill_at(&mut [0.0_f32; 4], now, latency);
        let before = player
            .visual_snapshot_at(now + latency, RollMode::Incoming)
            .unwrap();
        assert_eq!((before.leading_silence, before.notes[0].start), (4, 4));
        let midway = player
            .visual_snapshot_at(
                now + latency + Duration::from_millis(250),
                RollMode::Incoming,
            )
            .unwrap();
        assert_eq!((midway.leading_silence, midway.notes[0].start), (3, 3));
        assert!(!midway.started);
        let held = player
            .visual_snapshot_at(now + Duration::from_secs(2), RollMode::Incoming)
            .unwrap();
        assert_eq!((held.leading_silence, held.notes[0].start), (2, 2));
        consumer.fill_at(&mut [0.0_f32; 6], now + Duration::from_secs(2), latency);
        let started = player
            .visual_snapshot_at(
                now + Duration::from_secs(2) + latency + Duration::from_millis(500),
                RollMode::Incoming,
            )
            .unwrap();
        assert_eq!((started.leading_silence, started.notes[0].start), (0, 0));
        assert!(started.started);
    }

    #[test]
    fn spectrum_uses_presentation_clock_instead_of_rendered_audio() {
        let player = Playback::new();
        let control = &player.control;
        let rate = 8_192;
        control.sample_rate.store(rate, Ordering::Relaxed);
        let mut tap = control.spectrum.tap(Chip::SegaPcm, Instance::Primary, 0);
        let mut samples = vec![0.0; 4096];
        samples.extend(
            (0..4096)
                .map(|index| (std::f32::consts::TAU * 512.0 * index as f32 / rate as f32).sin()),
        );
        tap.process_native(&mut samples, chipstream::chip::SampleRate::from_hz(rate))
            .unwrap();
        let now = Instant::now();
        let presentation = now + Duration::from_secs(1);
        control.first_presentation.set(presentation).unwrap();
        control.visual_clock.publish(0, 8192, presentation).unwrap();

        for time in [now, presentation, presentation + Duration::from_millis(500)] {
            let snapshot = player.visual_snapshot_at(time, RollMode::Trail).unwrap();
            assert!(snapshot.spectrum.unwrap().iter().all(|value| *value == 0.0));
        }
        let snapshot = player
            .visual_snapshot_at(presentation + Duration::from_secs(1), RollMode::Trail)
            .unwrap();
        assert!(snapshot.spectrum.unwrap().iter().any(|value| *value > 0.9));
    }

    #[test]
    fn seek_preview_hides_notes_until_it_reaches_the_new_position() {
        use soundlog::chip::event::ToneInfo;

        let player = Playback::new();
        let control = &player.control;
        let now = Instant::now();
        control.sample_rate.store(100, Ordering::Release);
        control.first_presentation.set(now).unwrap();
        control.visual_clock.publish(100, 0, now).unwrap();
        *control.gain_sources.lock().unwrap() = Some(vec![GainSource {
            chip: Chip::Ay8910,
            instance: Instance::Primary,
            variant_name: None,
            hardware: false,
            visual_only: false,
            target: None,
            target_device_name: None,
        }]);
        {
            let mut preview = control.preview.lock().unwrap();
            preview.roll.apply(
                crate::visualizer::AY8910_INDEX,
                Instance::Primary,
                0,
                vec![StateEvent::KeyOn {
                    channel: 0,
                    tone: ToneInfo::new(0, 0, Some(440.0)),
                }],
            );
            preview.scanned = 20;
        }
        for mode in [RollMode::Incoming, RollMode::Trail] {
            let snapshot = player.visual_snapshot_at(now, mode).unwrap();
            assert!(snapshot.preparing);
            assert!(snapshot.notes.is_empty());
        }
        control.preview.lock().unwrap().scanned = 100;
        for mode in [RollMode::Incoming, RollMode::Trail] {
            let snapshot = player.visual_snapshot_at(now, mode).unwrap();
            assert_eq!(snapshot.notes.len(), 1);
        }
    }

    #[test]
    fn spectrum_tracks_pcm_from_the_sequencer_timeline() {
        use soundlog::chip::Okim6258Spec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("spectrum.vgm");
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Okim6258, Instance::Primary, 8_000_000);
        builder.add_vgm_command(WaitSamples(8_820));
        builder.add_chip_write(
            Instance::Primary,
            Okim6258Spec {
                register: 0,
                value: 2,
            },
        );
        for index in 0..1600 {
            builder.add_chip_write(
                Instance::Primary,
                Okim6258Spec {
                    register: 1,
                    value: if index % 2 == 0 { 0x17 } else { 0x9f },
                },
            );
            builder.add_vgm_command(WaitSamples(32));
        }
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let rate = 48_000;
        let mut sequencer = Sequencer::new(&path, rate, false).unwrap();
        let monitor = SpectrumMonitor::default();
        let sources = Sequencer::gain_sources(&sequencer, &[]);
        sequencer.add_spectrum_taps(&sources, &monitor).unwrap();
        let mut frames = Vec::new();
        while let Some(block) = sequencer.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }
        assert!(
            frames[..rate as usize * 19 / 100]
                .iter()
                .all(|frame| frame[0].abs() < 0.00001)
        );
        assert!(
            frames[rate as usize / 2..rate as usize]
                .iter()
                .any(|frame| frame[0].abs() > 0.001)
        );
        assert!(
            monitor
                .spectrum(u64::from(rate) * 19 / 100, rate)
                .unwrap()
                .unwrap()
                .iter()
                .all(|value| *value == 0.0)
        );
        assert!(
            monitor
                .spectrum(u64::from(rate) * 3 / 10, rate)
                .unwrap()
                .unwrap()
                .iter()
                .any(|value| *value > 0.9)
        );
    }

    #[test]
    fn idle_piano_preview_includes_configured_leading_silence() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.vgm");
        std::fs::write(
            &path,
            include_bytes!("../../soundlog/assets/vgm/ym2151_a4.vgm"),
        )
        .unwrap();
        let settings = PlaybackSettings {
            start_delay_millis: 2000,
            ..PlaybackSettings::default()
        };
        let preview =
            IdlePreview::start_with_settings(path, false, None, settings, VgmSettings::default())
                .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let snapshot = loop {
            let snapshot = preview.visual_snapshot(RollMode::Incoming).unwrap();
            if !snapshot.scanning {
                break snapshot;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(snapshot.leading_silence, 2 * u64::from(snapshot.rate));
        assert!(!snapshot.notes.is_empty());
        assert!(
            snapshot
                .notes
                .iter()
                .all(|note| note.start >= snapshot.leading_silence)
        );

        let mut player = Playback::new();
        Arc::get_mut(&mut player.control).unwrap().settings = settings;
        let fallback = player
            .visual_snapshot_with_preview(RollMode::Incoming, Some(&preview))
            .unwrap();
        assert_eq!(fallback.leading_silence, 88_200);
        player.control.sample_rate.store(48_000, Ordering::Release);
        let now = Instant::now();
        player
            .control
            .silence_clock
            .publish(48_000, 0, now)
            .unwrap();
        let fallback = player
            .visual_snapshot_with_preview(RollMode::Incoming, Some(&preview))
            .unwrap();
        assert_eq!(fallback.leading_silence, 44_100);
        let trail = preview.visual_snapshot(RollMode::Trail).unwrap();
        assert_eq!(trail.leading_silence, 0);
        assert!(trail.notes.is_empty());
    }

    #[test]
    fn visual_clock_tracks_presentation_and_freezes_at_buffer_end() {
        let clock = PresentationClock::new();
        let origin = clock.epoch + Duration::from_secs(1);
        assert_eq!(clock.position(origin, 100).unwrap(), 0);
        clock.publish(100, 50, origin).unwrap();
        assert_eq!(
            clock
                .position(origin - Duration::from_millis(500), 100)
                .unwrap(),
            50
        );
        assert_eq!(clock.position(origin, 100).unwrap(), 100);
        assert_eq!(
            clock
                .position(origin + Duration::from_millis(250), 100)
                .unwrap(),
            125
        );
        assert_eq!(
            clock
                .position(origin + Duration::from_secs(2), 100)
                .unwrap(),
            150
        );
    }

    #[test]
    fn visual_notes_wait_for_first_presentation() {
        use soundlog::chip::event::{StateEvent, ToneInfo};
        use soundlog::vgm::command::Instance;

        let player = Playback::new();
        let origin = Instant::now() + Duration::from_secs(1);
        player.control.sample_rate.store(100, Ordering::Relaxed);
        player.control.visualizer.lock().unwrap().apply(
            1,
            Instance::Primary,
            0,
            vec![StateEvent::KeyOn {
                channel: 0,
                tone: ToneInfo::new(0, 0, Some(440.0)),
            }],
        );
        assert!(
            player
                .visual_snapshot_at(origin, RollMode::Trail)
                .unwrap()
                .notes
                .is_empty()
        );
        assert!(player.control.first_presentation.set(origin).is_ok());
        player.control.visual_clock.publish(0, 10, origin).unwrap();
        assert!(
            player
                .visual_snapshot_at(origin - Duration::from_millis(1), RollMode::Trail)
                .unwrap()
                .notes
                .is_empty()
        );
        assert_eq!(
            player
                .visual_snapshot_at(origin, RollMode::Trail)
                .unwrap()
                .notes
                .len(),
            1
        );
    }

    #[test]
    fn no_presentation_origin_is_set_for_end_or_invalid_audio() {
        for block in [Block::End, Block::Audio(vec![[f32::NAN, 0.0]])] {
            let player = Playback::new();
            let control = player.control.clone();
            let timeline = Arc::new(NdsifHostTimeline::pending());
            assert!(control.hardware_timeline.set(Arc::clone(&timeline)).is_ok());
            let (tx, rx) = mpsc::channel();
            let (events, _event_rx) = mpsc::channel();
            tx.send(block).unwrap();
            let mut consumer = AudioConsumer {
                rx,
                events,
                control: control.clone(),
                frames: Vec::new(),
                position: 0,
                ended: false,
                channels: 2,
                rate: 44_100,
                silence_remaining: 0,
            };
            consumer.fill_at(&mut [0.0_f32; 2], Instant::now(), Duration::ZERO);
            assert!(control.first_presentation.get().is_none());
            assert!(timeline.start(Instant::now()).is_ok());
        }
    }

    #[test]
    fn paused_or_cancelled_audio_does_not_start_hardware_timeline() {
        for cancelled in [false, true] {
            let player = Playback::new();
            let control = player.control.clone();
            let timeline = Arc::new(NdsifHostTimeline::pending());
            assert!(control.hardware_timeline.set(Arc::clone(&timeline)).is_ok());
            control.paused.store(!cancelled, Ordering::Relaxed);
            control.cancel.store(cancelled, Ordering::Relaxed);
            let (tx, rx) = mpsc::channel();
            let (events, _) = mpsc::channel();
            tx.send(Block::Audio(vec![[0.1, 0.2]])).unwrap();
            let mut consumer = AudioConsumer {
                rx,
                events,
                control,
                frames: Vec::new(),
                position: 0,
                ended: false,
                channels: 2,
                rate: 44_100,
                silence_remaining: 0,
            };
            consumer.fill_at(&mut [0.0_f32; 2], Instant::now(), Duration::ZERO);
            assert!(timeline.start(Instant::now()).is_ok());
        }
    }

    #[test]
    fn folder_volume_adjustment_updates_audio_without_changing_master() {
        let mut player = Playback::new();
        let control = player.control.clone();
        let (tx, rx) = mpsc::channel();
        let (events, _) = mpsc::channel();
        tx.send(Block::Audio(vec![[0.5, -0.5], [0.5, -0.5], [0.9, -0.9]]))
            .unwrap();
        let mut consumer = AudioConsumer {
            rx,
            events,
            control: control.clone(),
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 44_100,
            silence_remaining: 0,
        };
        player.set_volume(0.5).unwrap();
        let minimum_gain = folder_volume_gain(-12.0);
        player.set_folder_volume_gain(minimum_gain).unwrap();
        let mut out = [0.0_f32; 2];
        consumer.fill(&mut out, Duration::ZERO);
        assert!((out[0] - 0.25 * minimum_gain).abs() < 0.000001);
        assert!((out[1] + 0.25 * minimum_gain).abs() < 0.000001);
        player.set_folder_volume_gain(2.0).unwrap();
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [0.5, -0.5]);
        assert_eq!(control.volume.get(), 0.5);
        assert!(player.set_folder_volume_gain(0.0).is_err());
        assert!(
            player
                .set_folder_volume_gain(minimum_gain - 0.0001)
                .is_err()
        );
        assert!(player.set_folder_volume_gain(4.0).is_err());
        assert!(player.set_next_folder_volume_gain(f32::NAN).is_err());
        assert!(player.set_next_folder_volume_gain(4.0).is_err());
        player
            .set_folder_volume_gain(10.0_f32.powf(12.0 / 20.0))
            .unwrap();
        player.set_volume(1.0).unwrap();
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [1.0 - f32::EPSILON, -1.0]);
    }

    #[test]
    fn audio_pause_resume_volume_and_clock_preserve_queued_frames() {
        let player = Playback::new();
        let control = player.control.clone();
        control.sample_rate.store(2, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        tx.send(Block::Audio(vec![[0.8, -0.4], [0.4, 0.2]]))
            .unwrap();
        tx.send(Block::End).unwrap();
        let mut consumer = AudioConsumer {
            rx,
            events,
            control: control.clone(),
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 2,
            silence_remaining: 0,
        };
        let mut out = [0.0_f32; 2];
        player.set_paused(true);
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [0., 0.]);
        assert_eq!(control.frames.load(Ordering::Relaxed), 0);
        player.set_volume(0.5).unwrap();
        player.set_paused(false);
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [0.4, -0.2]);
        assert_eq!(player.elapsed_seconds(), 0);
        player.set_paused(true);
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [0., 0.]);
        assert_eq!(control.frames.load(Ordering::Relaxed), 1);
        player.set_volume(0.).unwrap();
        player.set_paused(false);
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [0., 0.]);
        assert_eq!(player.elapsed_seconds(), 1);
        consumer.fill(&mut out, Duration::ZERO);
        assert!(event_rx.try_recv().unwrap().is_ok());
        assert!(consumer.ended);
    }

    #[test]
    fn seek_requests_silence_old_audio_and_keep_the_latest_target() {
        let player = Playback::new();
        let control = player.control.clone();
        assert!(player.request_seek(10).is_err());
        control.seek_available.store(true, Ordering::Release);
        control.first_presentation.set(Instant::now()).unwrap();
        control.sample_rate.store(44_100, Ordering::Release);
        let (tx, rx) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        tx.send(Block::Audio(vec![[0.5, 0.5]])).unwrap();
        let mut consumer = AudioConsumer {
            rx,
            events,
            control: control.clone(),
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 44_100,
            silence_remaining: 0,
        };
        player.set_paused(true);
        player.request_seek(10).unwrap();
        assert_eq!(player.seek_progress(), Some(0));
        control.update_seek_progress(1, 5, 10);
        assert_eq!(player.seek_progress(), Some(50));
        player.request_seek(20).unwrap();
        assert_eq!(player.seek_progress(), Some(0));
        control.update_seek_progress(1, 10, 10);
        assert_eq!(player.seek_progress(), Some(0));
        control.update_seek_progress(2, 1, 3);
        assert_eq!(player.seek_progress(), Some(33));
        control.update_seek_progress(2, 0, 3);
        assert_eq!(player.seek_progress(), Some(33));
        control.update_seek_progress(2, 0, 0);
        assert_eq!(player.seek_progress(), Some(100));
        player.set_paused(false);
        let mut out = [1.0; 2];
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [0.0, 0.0]);
        assert_eq!(control.frames.load(Ordering::Acquire), 0);
        assert!(event_rx.try_recv().is_err());
        assert_eq!(control.take_seek_request().unwrap(), Some((20, 2)));
        assert!(player.is_seeking());
        let snapshot = player.visual_snapshot(RollMode::Trail).unwrap();
        assert!(snapshot.preparing);
        assert!(snapshot.notes.is_empty());
    }

    #[test]
    fn relative_seek_accumulates_requests_and_clamps_to_track() {
        let player = Playback::new();
        let control = &player.control;
        let total = 30 * VGM_SAMPLE_RATE;
        assert!(player.request_seek_relative(5, total).is_err());
        control.seek_available.store(true, Ordering::Release);
        control.first_presentation.set(Instant::now()).unwrap();
        assert!(player.request_seek_relative(5, total).is_err());
        assert!(player.request_seek_relative(5, 0).is_err());
        control.sample_rate.store(48_000, Ordering::Release);
        control
            .frames
            .store(12 * 48_000 + 24_000, Ordering::Release);
        player.set_paused(true);

        assert_eq!(
            player.request_seek_relative(5, total).unwrap(),
            17 * VGM_SAMPLE_RATE + VGM_SAMPLE_RATE / 2
        );
        assert_eq!(
            control.take_seek_request().unwrap(),
            Some((17 * VGM_SAMPLE_RATE + VGM_SAMPLE_RATE / 2, 1))
        );
        assert_eq!(
            player.request_seek_relative(5, total).unwrap(),
            22 * VGM_SAMPLE_RATE + VGM_SAMPLE_RATE / 2
        );
        assert_eq!(
            player.request_seek_relative(-5, total).unwrap(),
            17 * VGM_SAMPLE_RATE + VGM_SAMPLE_RATE / 2
        );
        assert_eq!(
            control.take_seek_request().unwrap(),
            Some((17 * VGM_SAMPLE_RATE + VGM_SAMPLE_RATE / 2, 3))
        );
        assert!(control.paused.load(Ordering::Acquire));

        player.request_seek(29 * VGM_SAMPLE_RATE).unwrap();
        assert_eq!(player.request_seek_relative(5, total).unwrap(), total - 1);
        let serial = control.seek_serial.load(Ordering::Acquire);
        assert_eq!(player.request_seek_relative(5, total).unwrap(), total - 1);
        assert_eq!(control.seek_serial.load(Ordering::Acquire), serial);

        control.seeking.store(false, Ordering::Release);
        control.frames.store(2 * 48_000, Ordering::Release);
        assert_eq!(player.request_seek_relative(-5, total).unwrap(), 0);
        assert_eq!(player.request_seek_relative(-5, total).unwrap(), 0);
    }

    #[test]
    fn seek_interrupts_paused_end_of_track_wait() {
        let player = Playback::new();
        player.set_paused(true);
        player.control.seeking.store(true, Ordering::Release);
        wait_for_audio(Instant::now() + Duration::from_secs(60), &player.control).unwrap();
    }

    #[test]
    fn cancellation_outputs_silence_without_consuming_audio() {
        let mut player = Playback::new();
        let control = player.control.clone();
        let (tx, rx) = mpsc::channel();
        let (events, _) = mpsc::channel();
        tx.send(Block::Audio(vec![[0.5, 0.5]])).unwrap();
        let mut consumer = AudioConsumer {
            rx,
            events,
            control,
            frames: Vec::new(),
            position: 0,
            ended: false,
            channels: 2,
            rate: 44_100,
            silence_remaining: 0,
        };
        player.stop();
        let mut out = [1.; 2];
        consumer.fill(&mut out, Duration::ZERO);
        assert_eq!(out, [0., 0.]);
        assert_eq!(consumer.position, 0);
        assert_eq!(player.elapsed_seconds(), 0);
    }

    #[test]
    fn paused_tail_does_not_finish_until_resume_or_cancel() {
        let player = Playback::new();
        let control = player.control.clone();
        player.set_paused(true);
        let (tx, rx) = mpsc::channel();
        let worker_control = control.clone();
        let worker = thread::spawn(move || {
            wait_for_audio(Instant::now(), &worker_control).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        player.set_paused(false);
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn replacing_track_cancels_old_backend_and_preserves_volume() {
        struct TestBackend(mpsc::Sender<(bool, Arc<PlaybackControl>)>);
        impl PlaybackBackend for TestBackend {
            fn play(&self, _: &Path, control: Arc<PlaybackControl>, looped: bool) -> Result<()> {
                self.0.send((looped, control.clone()))?;
                while !control.cancel.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }

                bail!("cancelled test backend")
            }
        }
        let (tx, rx) = mpsc::channel();
        let mut player = Playback::new();
        player.backend = Arc::new(TestBackend(tx));
        player.set_volume(0.25).unwrap();
        player.set_next_folder_volume_gain(1.15).unwrap();
        player
            .set_chip_gain(Chip::Ym2203, GainPart::Ssg, 0.6)
            .unwrap();
        let preview_mute = ChannelMute::default();
        player.set_ym2608_rhythm_rom(Some(PathBuf::from("first.rom")));
        assert!(preview_mute.set_muted(&Chip::Ym2151, Instance::Primary, 0, true));
        assert!(preview_mute.set_soloed(&Chip::Ym2151, Instance::Primary, 1, true));
        player.play(PathBuf::from("first.vgm"), true, Some(&preview_mute));
        let first_generation = player.generation;
        let (looped, first) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(looped);
        assert_eq!(
            f32::from_bits(first.folder_volume_gain.load(Ordering::Acquire)),
            1.15
        );
        assert_eq!(
            first.ym2608_rhythm_rom.as_deref(),
            Some(Path::new("first.rom"))
        );
        player.set_ym2608_rhythm_rom(Some(PathBuf::from("second.rom")));
        assert_eq!(
            first.ym2608_rhythm_rom.as_deref(),
            Some(Path::new("first.rom"))
        );
        assert!(
            first
                .channel_mute
                .is_muted(&Chip::Ym2151, Instance::Primary, 0)
        );
        assert!(
            first
                .channel_mute
                .is_soloed(&Chip::Ym2151, Instance::Primary, 1)
        );
        assert!(
            player
                .channel_mute()
                .set_muted(&Chip::Ym2151, Instance::Primary, 0, true)
        );
        assert!(
            player
                .channel_mute()
                .set_soloed(&Chip::Ym2151, Instance::Primary, 1, true)
        );
        player.set_paused(true);
        assert!(first.paused.load(Ordering::Relaxed));
        player.set_folder_volume_gain(0.9).unwrap();
        player.set_next_folder_volume_gain(1.0).unwrap();
        assert_eq!(
            f32::from_bits(first.folder_volume_gain.load(Ordering::Acquire)),
            0.9
        );
        player.play(PathBuf::from("second.vgm"), false, None);
        let (looped, second) = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(!looped);
        assert_eq!(
            f32::from_bits(second.folder_volume_gain.load(Ordering::Acquire)),
            1.0
        );
        assert_eq!(
            second.ym2608_rhythm_rom.as_deref(),
            Some(Path::new("second.rom"))
        );
        assert!(first.cancel.load(Ordering::Relaxed));
        assert!(!second.paused.load(Ordering::Relaxed));
        assert!(
            !second
                .channel_mute
                .is_muted(&Chip::Ym2151, Instance::Primary, 0)
        );
        assert!(
            first
                .channel_mute
                .is_muted(&Chip::Ym2151, Instance::Primary, 0)
        );
        assert!(
            !second
                .channel_mute
                .is_soloed(&Chip::Ym2151, Instance::Primary, 1)
        );
        assert!(
            first
                .channel_mute
                .is_soloed(&Chip::Ym2151, Instance::Primary, 1)
        );
        assert_eq!(second.volume.get(), 0.25);
        assert!(Arc::ptr_eq(&first.gains, &second.gains));
        assert_eq!(
            second
                .gains
                .values
                .lock()
                .unwrap()
                .get(&(Chip::Ym2203, GainPart::Ssg)),
            Some(&0.6)
        );
        assert!(!player.is_current(first_generation));
        player.stop();
        assert!(second.cancel.load(Ordering::Relaxed));
        assert!(
            player
                .events
                .recv_timeout(Duration::from_millis(50))
                .is_err()
        );
    }

    #[test]
    fn replacing_track_waits_for_previous_worker_cleanup() {
        struct TestBackend {
            started: mpsc::Sender<String>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl PlaybackBackend for TestBackend {
            fn play(&self, path: &Path, control: Arc<PlaybackControl>, _: bool) -> Result<()> {
                self.started.send(path.display().to_string())?;
                while !control.cancel.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
                if path == Path::new("first") {
                    self.release
                        .lock()
                        .map_err(|_| anyhow::anyhow!("test lock poisoned"))?
                        .recv()?;
                }
                Ok(())
            }
        }
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut player = Playback::new();
        player.backend = Arc::new(TestBackend {
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        player.play(PathBuf::from("first"), false, None);
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "first"
        );
        player.play(PathBuf::from("second"), false, None);
        assert!(started_rx.recv_timeout(Duration::from_millis(50)).is_err());
        release_tx.send(()).unwrap();
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "second"
        );
        player.stop();
    }

    #[test]
    fn loop_toggle_follows_vgm_and_mdx_song_loops() {
        use chipstream::sequencer::measure_mdx_duration_frames;
        use soundlog::vgm::command::WaitSamples;

        fn render_frames(player: &mut Sequencer) -> usize {
            let mut frames = 0;
            while let Some(block) = player.render().unwrap() {
                frames += block.frames().len();
                assert!(frames < 44_100 * 300, "playback did not end");
            }
            frames
        }

        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("loop.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.set_version(0x171);
        builder.add_vgm_command(WaitSamples(1_000));
        builder.add_vgm_command(WaitSamples(3_000));
        builder.set_loop_index(1);
        let mut vgm_bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        vgm_bytes[0x7e] = 1;
        vgm_bytes[0x7f] = 0x20;
        std::fs::write(&vgm, vgm_bytes).unwrap();
        let mdx = dir.path().join("loop.mdx");
        let mdx_bytes = include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx");
        let pdx_bytes = include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx");
        std::fs::write(&mdx, mdx_bytes).unwrap();
        std::fs::write(dir.path().join("mdx_fm_loop.pdx"), pdx_bytes).unwrap();
        let no_loop = dir.path().join("no-loop.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.add_vgm_command(WaitSamples(1_000));
        std::fs::write(&no_loop, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let no_loop_mdx = dir.path().join("no-loop.mdx");
        let mut builder = soundlog::mdx::document::MdxBuilder::new();
        builder.add_mdx_command(0, soundlog::mdx::command::MdxRest { ticks: 8 });
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        std::fs::write(&no_loop_mdx, package.to_mdx_bytes().unwrap()).unwrap();

        for rate in [44_100_u32, 48_000] {
            let mut finite_vgm = Sequencer::new(&vgm, rate, false).unwrap();
            let expected = ((7_000 + FADEOUT_SAMPLES) as u64 * u64::from(rate) + 22_050) / 44_100;
            assert_eq!(render_frames(&mut finite_vgm), expected as usize);
            let fade_start = (7_000_u64 * u64::from(rate) + 22_050) / 44_100;
            assert_eq!(finite_vgm.fade_start_frame(), Some(fade_start as usize));

            let package = MdxPackage::parse(mdx_bytes, Some(pdx_bytes)).unwrap();
            let options = MdxSequencerOptions {
                playback: PlaybackOptions {
                    loop_count: Some(2),
                    fadeout: Some(Duration::from_secs(2)),
                    ..Default::default()
                },
                ..MdxSequencerOptions::default()
            };
            let expected = measure_mdx_duration_frames(package, rate, options)
                .unwrap()
                .finite_frames()
                .unwrap();
            let mut finite_mdx = Sequencer::new(&mdx, rate, false).unwrap();
            assert_eq!(render_frames(&mut finite_mdx), expected as usize);

            let settings = PlaybackSettings {
                loop_count: 3,
                fadeout_millis: 125,
                start_delay_millis: 0,
            };
            let mut configured_vgm = Sequencer::create(
                &vgm,
                rate,
                false,
                ChipFactoryRegistry::new(),
                None,
                settings,
            )
            .unwrap();
            let expected_vgm = ((10_000 + u64::from(settings.fadeout_samples())) * u64::from(rate)
                + 22_050)
                / 44_100;
            assert_eq!(render_frames(&mut configured_vgm), expected_vgm as usize);
            let configured_mdx_duration = measure_mdx_duration_frames(
                MdxPackage::parse(mdx_bytes, Some(pdx_bytes)).unwrap(),
                rate,
                mdx_options(false, settings),
            )
            .unwrap()
            .finite_frames()
            .unwrap();
            let mut configured_mdx = Sequencer::create(
                &mdx,
                rate,
                false,
                ChipFactoryRegistry::new(),
                None,
                settings,
            )
            .unwrap();
            assert_eq!(
                render_frames(&mut configured_mdx),
                configured_mdx_duration as usize
            );

            for path in [&vgm, &mdx] {
                let mut looped = Sequencer::new(path, rate, true).unwrap();
                for _ in 0..(expected as usize / CHUNK_FRAMES + 10) {
                    assert!(
                        looped.render().unwrap().is_some(),
                        "{} stopped while looping",
                        path.display()
                    );
                }
                assert_eq!(looped.fade_start_frame(), None);
            }
            for looped in [false, true] {
                let mut player = Sequencer::new(&no_loop, rate, looped).unwrap();
                let expected = (1_000_u64 * u64::from(rate) + 22_050) / 44_100;
                assert_eq!(render_frames(&mut player), expected as usize);
            }
            let mut finite = Sequencer::new(&no_loop_mdx, rate, false).unwrap();
            let mut infinite = Sequencer::new(&no_loop_mdx, rate, true).unwrap();
            assert_eq!(render_frames(&mut finite), render_frames(&mut infinite));
            assert_eq!(finite.fade_start_frame(), None);
            assert_eq!(infinite.fade_start_frame(), None);
        }
    }

    #[test]
    fn finite_vgm_fades_linearly_after_two_traversals() {
        use soundlog::chip::{Chip, PsgSpec};
        use soundlog::vgm::command::{Instance, WaitSamples};

        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("loop.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
        for value in [0x80, 0x20, 0x90] {
            builder.add_chip_write(Instance::Primary, PsgSpec { value });
        }
        builder.set_loop_index(3);
        builder.add_vgm_command(WaitSamples(3_000));
        std::fs::write(&vgm, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let mut finite = Sequencer::new(&vgm, 44_100, false).unwrap();
        let mut samples = Vec::new();
        while let Some(block) = finite.render().unwrap() {
            samples.extend_from_slice(block.frames());
            assert!(samples.len() < 44_100 * 300, "playback did not end");
        }
        let fade_start = samples.len() - FADEOUT_SAMPLES as usize;
        assert_eq!(fade_start, 6_000);
        assert_eq!(finite.fade_start_frame(), Some(fade_start));
        let mut infinite = Sequencer::new(&vgm, 44_100, true).unwrap();
        let mut reference = Vec::new();
        while reference.len() < samples.len() {
            reference.extend_from_slice(infinite.render().unwrap().unwrap().frames());
        }
        let mut audible = 0;
        for (index, (actual, original)) in samples.iter().zip(&reference).enumerate() {
            let gain = if index < fade_start {
                1.0
            } else {
                1.0 - (index - fade_start) as f32 / (FADEOUT_SAMPLES - 1) as f32
            };
            for channel in 0..2 {
                if original[channel].abs() > 0.001 && index >= fade_start {
                    audible += 1;
                }
                assert!(
                    (actual[channel] - original[channel] * gain).abs() < 0.0001,
                    "frame {index}, channel {channel}, gain {gain}"
                );
            }
        }
        assert!(audible > 100, "fade test must contain audible samples");
    }

    #[test]
    fn finite_mdx_fades_linearly_after_two_traversals() {
        use chipstream::sequencer::measure_mdx_duration_frames;
        use soundlog::mdx::command::{
            MdxCommand, MdxNote, MdxPan, MdxRelativeOffset, MdxVoiceOrPcmBank,
        };
        use soundlog::mdx::tone::{MdxOperator, MdxTone};

        let dir = tempfile::tempdir().unwrap();
        let mdx = dir.path().join("loop.mdx");
        let mut builder = soundlog::mdx::document::MdxBuilder::new();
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
                    length: 32,
                },
            )
            .add_mdx_command(
                0,
                MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                    opcode: 0xf1,
                    offset: -5,
                }),
            );
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        std::fs::write(&mdx, package.to_mdx_bytes().unwrap()).unwrap();

        for rate in [44_100, 48_000] {
            let options = MdxSequencerOptions {
                playback: PlaybackOptions {
                    loop_count: Some(2),
                    fadeout: None,
                    ..Default::default()
                },
                ..MdxSequencerOptions::default()
            };
            let boundary = measure_mdx_duration_frames(package.clone(), rate, options)
                .unwrap()
                .finite_frames()
                .unwrap() as usize;
            let mut finite = Sequencer::new(&mdx, rate, false).unwrap();
            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            let timeline = Arc::new(NdsifHostTimeline::pending());
            assert!(control.hardware_timeline.set(Arc::clone(&timeline)).is_ok());
            let mut scheduled = false;
            assert_eq!(finite.fade_start_frame(), None);
            let mut samples = Vec::new();
            while let Some(block) = finite.render().unwrap() {
                finite
                    .schedule_hardware_fade(&control, rate, &mut scheduled)
                    .unwrap();
                samples.extend_from_slice(block.frames());
                assert!(samples.len() < rate as usize * 300, "playback did not end");
            }
            assert_eq!(samples.len(), boundary + rate as usize * 2);
            assert_eq!(finite.fade_start_frame(), Some(boundary));
            assert!(scheduled);
            assert!(
                timeline
                    .schedule_output_fade(0, rate, Duration::from_secs(2))
                    .is_err()
            );

            let mut infinite = Sequencer::new(&mdx, rate, true).unwrap();
            let mut reference = Vec::new();
            while reference.len() < samples.len() {
                reference.extend_from_slice(infinite.render().unwrap().unwrap().frames());
            }
            let fade_frames = rate as usize * 2;
            let mut audible = 0;
            for (index, (actual, original)) in samples.iter().zip(&reference).enumerate() {
                let gain = if index < boundary {
                    1.0
                } else {
                    1.0 - (index - boundary) as f32 / (fade_frames - 1) as f32
                };
                for channel in 0..2 {
                    if original[channel].abs() > 0.001 && index >= boundary {
                        audible += 1;
                    }
                    assert!(
                        (actual[channel] - original[channel] * gain).abs() < 0.0001,
                        "rate {rate}, frame {index}, channel {channel}, gain {gain}"
                    );
                }
            }
            assert!(audible > 100, "fade test must contain audible samples");
        }
    }

    #[test]
    fn sequencer_seek_replays_from_initial_checkpoint() {
        use soundlog::chip::PsgSpec;
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seek.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
        for value in [0x82, 0x05, 0x90] {
            builder.add_chip_write(Instance::Primary, PsgSpec { value });
        }
        builder.add_vgm_command(WaitSamples(4_410));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let mut sequencer = Sequencer::new(&path, 44_100, false).unwrap();
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        control.sample_rate.store(44_100, Ordering::Release);
        let events = Rc::new(RefCell::new(Vec::new()));
        sequencer.track_visual_events(Rc::clone(&events));
        sequencer.filter_channel_mutes(Arc::clone(&control.channel_mute));
        let mut checkpoints =
            SeekCheckpoints::new(sequencer.checkpoint().unwrap(), 44_100).unwrap();
        let first = sequencer.render().unwrap().unwrap();
        assert!(first.frames().iter().flatten().any(|sample| *sample != 0.0));

        let mut positions = Vec::new();
        let tail = sequencer
            .seek_to(&mut checkpoints, 333, &[], &control, &events, |position| {
                positions.push(position);
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(positions, [0, 0, 333]);
        assert_eq!(tail, &first.frames()[333..]);
        assert!(
            !control
                .visualizer
                .lock()
                .unwrap()
                .snapshot(333, 44_100, RollMode::Trail)
                .is_empty()
        );

        let mut checks = 0;
        let cancelled = sequencer
            .seek_to(&mut checkpoints, 2_500, &[], &control, &events, |_| {
                checks += 1;
                checks == 3
            })
            .unwrap();
        assert!(cancelled.is_none());
        let retried = sequencer
            .seek_to(&mut checkpoints, 333, &[], &control, &events, |_| false)
            .unwrap()
            .unwrap();
        assert_eq!(retried, &first.frames()[333..]);

        sequencer.restore_checkpoint(&checkpoints.initial).unwrap();
        assert_eq!(sequencer.render().unwrap().unwrap(), first);
    }

    #[test]
    fn forward_seek_reuses_rendered_state_and_retries_after_cancellation() {
        use soundlog::chip::PsgSpec;
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forward.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
        for value in [0x82, 0x05, 0x90] {
            builder.add_chip_write(Instance::Primary, PsgSpec { value });
        }
        builder.add_vgm_command(WaitSamples(10_000));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let mut reference = Sequencer::new(&path, 44_100, false).unwrap();
        let mut frames = Vec::new();
        while let Some(block) = reference.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }

        let mut sequencer = Sequencer::new(&path, 44_100, false).unwrap();
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        control.sample_rate.store(44_100, Ordering::Release);
        let events = Rc::new(RefCell::new(Vec::new()));
        sequencer.track_visual_events(Rc::clone(&events));
        sequencer.filter_channel_mutes(Arc::clone(&control.channel_mute));
        let mut checkpoints =
            SeekCheckpoints::new(sequencer.checkpoint().unwrap(), 44_100).unwrap();
        sequencer.render().unwrap().unwrap();
        flush_visual_events(&control, &events, sequencer.take_visual_overflow()).unwrap();

        let mut positions = Vec::new();
        let cancelled = sequencer
            .seek_to(
                &mut checkpoints,
                7_000,
                &[],
                &control,
                &events,
                |position| {
                    positions.push(position);
                    position >= 3_072
                },
            )
            .unwrap();
        assert!(cancelled.is_none());
        assert_eq!(positions, [1_024, 1_024, 2_048, 3_072]);

        positions.clear();
        let tail = sequencer
            .seek_to(
                &mut checkpoints,
                3_072,
                &[],
                &control,
                &events,
                |position| {
                    positions.push(position);
                    false
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(positions, [3_072, 3_072]);
        assert!(tail.is_empty());

        positions.clear();
        let tail = sequencer
            .seek_to(
                &mut checkpoints,
                4_000,
                &[],
                &control,
                &events,
                |position| {
                    positions.push(position);
                    false
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(positions, [3_072, 3_072, 4_000]);
        assert_eq!(tail, &frames[4_000..4_096]);
        assert_eq!(
            sequencer.render().unwrap().unwrap().frames(),
            &frames[4_096..5_120]
        );
        assert!(
            !control
                .visualizer
                .lock()
                .unwrap()
                .snapshot(4_000, 44_100, RollMode::Trail)
                .is_empty()
        );

        positions.clear();
        let tail = sequencer
            .seek_to(&mut checkpoints, 333, &[], &control, &events, |position| {
                positions.push(position);
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(positions, [0, 0, 333]);
        assert_eq!(tail, &frames[333..1_024]);
    }

    #[test]
    fn forward_seek_preserves_mute_latch_state() {
        use soundlog::chip::PsgSpec;
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mute.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
        for value in [0x82, 0x05, 0x90] {
            builder.add_chip_write(Instance::Primary, PsgSpec { value });
        }
        builder.add_vgm_command(WaitSamples(2_000));
        builder.add_chip_write(Instance::Primary, PsgSpec { value: 0 });
        builder.add_vgm_command(WaitSamples(3_000));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        control.sample_rate.store(44_100, Ordering::Release);
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut sequencer = Sequencer::new(&path, 44_100, false).unwrap();
        sequencer.filter_channel_mutes(Arc::clone(&control.channel_mute));
        let mut checkpoints =
            SeekCheckpoints::new(sequencer.checkpoint().unwrap(), 44_100).unwrap();
        let first = sequencer.render().unwrap().unwrap();
        assert!(first.frames().iter().flatten().any(|sample| *sample != 0.0));
        assert!(
            control
                .channel_mute
                .set_muted(&Chip::Sn76489, Instance::Primary, 0, true)
        );

        let tail = sequencer
            .seek_to(&mut checkpoints, 2_600, &[], &control, &events, |_| false)
            .unwrap()
            .unwrap();
        assert!(tail.iter().flatten().all(|sample| sample.abs() < 0.0001));
    }

    #[test]
    fn seek_checkpoints_restore_recent_state_and_discard_future_history() {
        use soundlog::chip::PsgSpec;
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("checkpoints.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
        for value in [0x82, 0x05, 0x90] {
            builder.add_chip_write(Instance::Primary, PsgSpec { value });
        }
        builder.add_vgm_command(WaitSamples(2_500));
        builder.add_chip_write(Instance::Primary, PsgSpec { value: 0 });
        builder.add_vgm_command(WaitSamples(2_000));
        builder.add_chip_write(Instance::Primary, PsgSpec { value: 0xa1 });
        builder.add_vgm_command(WaitSamples(5_000));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let mut reference = Sequencer::new(&path, 44_100, false).unwrap();
        let mut frames = Vec::new();
        while let Some(block) = reference.render().unwrap() {
            frames.extend_from_slice(block.frames());
        }

        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        control.sample_rate.store(44_100, Ordering::Release);
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut sequencer = Sequencer::new(&path, 44_100, false).unwrap();
        sequencer.track_visual_events(Rc::clone(&events));
        sequencer.filter_channel_mutes(Arc::clone(&control.channel_mute));
        // Use a short interval to exercise multiple block-boundary checkpoints.
        let mut checkpoints = SeekCheckpoints::new(sequencer.checkpoint().unwrap(), 100).unwrap();
        for played in [0, 1_024, 2_048, 3_072, 4_096] {
            sequencer.render().unwrap().unwrap();
            flush_visual_events(&control, &events, sequencer.take_visual_overflow()).unwrap();
            checkpoints
                .capture_if_due(&mut sequencer, &control, played)
                .unwrap();
        }
        assert_eq!(
            checkpoints
                .recent
                .iter()
                .map(|saved| saved.position)
                .collect::<Vec<_>>(),
            [2_048, 3_072, 4_096]
        );
        assert_eq!(checkpoints.staged.front().unwrap().position, 5_120);

        let mut start = None;
        assert!(
            sequencer
                .seek_to(
                    &mut checkpoints,
                    3_500,
                    &[],
                    &control,
                    &events,
                    |position| {
                        start = Some(position);
                        true
                    }
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(start, Some(3_072));
        assert_eq!(checkpoints.recent.len(), 3);
        assert_eq!(checkpoints.staged.len(), 1);
        assert_eq!(sequencer.position_frames(), 5_120);

        control.frames.store(4_096, Ordering::Release);
        assert!(
            sequencer
                .seek_to(
                    &mut checkpoints,
                    9_000,
                    &[],
                    &control,
                    &events,
                    |position| { position >= 8_192 }
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(
            checkpoints
                .recent
                .iter()
                .map(|saved| saved.position)
                .collect::<Vec<_>>(),
            [2_048, 3_072, 4_096]
        );
        assert_eq!(
            checkpoints
                .staged
                .iter()
                .map(|saved| saved.position)
                .collect::<Vec<_>>(),
            [6_144, 7_168, 8_192]
        );

        assert!(
            control
                .channel_mute
                .set_muted(&Chip::Sn76489, Instance::Primary, 0, true)
        );
        start = None;
        let tail = sequencer
            .seek_to(
                &mut checkpoints,
                3_500,
                &[],
                &control,
                &events,
                |position| {
                    start.get_or_insert(position);
                    false
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(start, Some(3_072));
        assert_eq!(tail, &frames[3_500..4_096]);
        assert_eq!(checkpoints.recent.back().unwrap().position, 3_072);
        assert!(checkpoints.staged.is_empty());
        assert_eq!(
            control.channel_mute.sn76489_write(Instance::Primary, 0),
            0x0f
        );
        assert!(
            !control
                .visualizer
                .lock()
                .unwrap()
                .snapshot(3_500, 44_100, RollMode::Trail)
                .is_empty()
        );

        start = None;
        let tail = sequencer
            .seek_to(
                &mut checkpoints,
                1_500,
                &[],
                &control,
                &events,
                |position| {
                    start.get_or_insert(position);
                    false
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(start, Some(0));
        assert_eq!(
            checkpoints
                .recent
                .iter()
                .map(|saved| saved.position)
                .collect::<Vec<_>>(),
            [1_024]
        );
        assert_eq!(tail.len(), 2_048 - 1_500);
    }

    #[test]
    fn channel_mute_applies_to_s98_and_xgm_playback() {
        use soundlog::s98::{
            S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98Port, S98Version,
        };
        use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

        let dir = tempfile::tempdir().unwrap();
        let mut header = S98Header::new(S98Version::V3);
        header.timer_numerator = 1;
        header.timer_denominator = 44_100;
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ay8910, 1_789_773));
        let mut s98 = S98Builder::new(header);
        for (register, value) in [(0, 0x40), (1, 0), (7, 0x3e), (8, 15)] {
            s98.push(S98Command::Write {
                device: 0,
                port: S98Port::Normal,
                register,
                value,
            });
        }
        s98.push(S98Command::Wait(4_410));
        let s98_path = dir.path().join("song.s98");
        std::fs::write(&s98_path, s98.finalize().unwrap().to_bytes().unwrap()).unwrap();

        let mut xgm = XgmBuilder::new(XgmTiming::Ntsc);
        xgm.add_track(XgmTrack {
            commands: vec![
                XgmCommand::Psg(vec![0xbf, 0xdf, 0xff, 0x84, 0x10, 0x90]),
                XgmCommand::Frame,
                XgmCommand::Frame,
                XgmCommand::End,
            ],
            gd3: None,
        });
        let xgm_path = dir.path().join("song.xgm");
        std::fs::write(&xgm_path, xgm.finalize().unwrap().to_bytes().unwrap()).unwrap();

        for (path, chip) in [(&s98_path, Chip::Ay8910), (&xgm_path, Chip::Sn76489)] {
            let render_peak = |muted| {
                let mut factories = ChipFactoryRegistry::new();
                factories.register(Chip::Ay8910, |config| {
                    Ok(Box::new(chipstream::chip::Ay8910::new(config.clock())?))
                });
                let mut player = Sequencer::with_factories(path, 44_100, false, factories).unwrap();
                if chip == Chip::Sn76489 {
                    player
                        .set_chip_gain(Chip::Ym2612, Instance::Primary, 0.0)
                        .unwrap();
                }
                let policy = Arc::new(ChannelMute::default());
                assert!(policy.set_muted(&chip, Instance::Primary, 0, muted));
                player.filter_channel_mutes(policy);
                let mut peak = 0.0_f32;
                while let Some(block) = player.render().unwrap() {
                    for sample in block.frames().iter().flatten() {
                        peak = peak.max(sample.abs());
                    }
                }
                peak
            };
            let peak = render_peak(false);
            assert!(peak > 0.001, "{}: peak {peak}", path.display());
            assert_eq!(render_peak(true), 0.0, "{}", path.display());
        }
    }

    #[test]
    fn seek_replay_supports_mdx_s98_and_xgm() {
        use soundlog::s98::{
            S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98Port, S98Version,
        };
        use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

        let dir = tempfile::tempdir().unwrap();
        let mdx = dir.path().join("mdx_fm_loop.mdx");
        std::fs::write(
            &mdx,
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mdx_fm_loop.pdx"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx"),
        )
        .unwrap();

        let mut header = S98Header::new(S98Version::V3);
        header.timer_numerator = 1;
        header.timer_denominator = 44_100;
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 4_000_000));
        let mut builder = S98Builder::new(header);
        builder.push(S98Command::Write {
            device: 0,
            port: S98Port::Normal,
            register: 0x28,
            value: 0x4c,
        });
        builder.push(S98Command::Wait(4_410));
        let s98 = dir.path().join("song.s98");
        std::fs::write(&s98, builder.finalize().unwrap().to_bytes().unwrap()).unwrap();

        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.add_track(XgmTrack {
            commands: vec![
                XgmCommand::Psg(vec![0x84, 0x10, 0x90]),
                XgmCommand::Frame,
                XgmCommand::Frame,
                XgmCommand::Frame,
                XgmCommand::End,
            ],
            gd3: None,
        });
        let xgm = dir.path().join("song.xgm");
        std::fs::write(&xgm, builder.finalize().unwrap().to_bytes().unwrap()).unwrap();

        for path in [&mdx, &s98, &xgm] {
            let mut sequencer = Sequencer::new(path, 44_100, false).unwrap();
            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            control.sample_rate.store(44_100, Ordering::Release);
            let events = Rc::new(RefCell::new(Vec::new()));
            sequencer.track_visual_events(Rc::clone(&events));
            sequencer.filter_channel_mutes(Arc::clone(&control.channel_mute));
            let mut checkpoints =
                SeekCheckpoints::new(sequencer.checkpoint().unwrap(), 100).unwrap();
            let first = sequencer.render().unwrap().unwrap();
            assert!(first.frames().len() > 333, "{}", path.display());
            let tail = sequencer
                .seek_to(&mut checkpoints, 333, &[], &control, &events, |_| false)
                .unwrap()
                .unwrap();
            assert_eq!(tail, &first.frames()[333..], "{}", path.display());

            let mut reference = Sequencer::new(path, 44_100, false).unwrap();
            reference.render().unwrap().unwrap();
            let second = reference.render().unwrap().unwrap();
            let mut starts = Vec::new();
            let tail = sequencer
                .seek_to(
                    &mut checkpoints,
                    1_124,
                    &[],
                    &control,
                    &events,
                    |position| {
                        starts.push(position);
                        false
                    },
                )
                .unwrap()
                .unwrap();
            assert_eq!(starts, [1_024, 1_024, 1_124], "{}", path.display());
            assert_eq!(tail, &second.frames()[100..], "{}", path.display());

            checkpoints
                .capture_if_due(&mut sequencer, &control, 2_048)
                .unwrap();
            let third = reference.render().unwrap().unwrap();
            sequencer.render().unwrap().unwrap();
            let mut starts = Vec::new();
            let tail = sequencer
                .seek_to(
                    &mut checkpoints,
                    2_100,
                    &[],
                    &control,
                    &events,
                    |position| {
                        starts.push(position);
                        false
                    },
                )
                .unwrap()
                .unwrap();
            assert_eq!(starts, [2_048, 2_048, 2_100], "{}", path.display());
            assert_eq!(tail, &third.frames()[52..], "{}", path.display());
        }
    }

    #[test]
    fn visualization_tracks_vgm_and_mdx_without_changing_pcm() {
        use soundlog::chip::{Chip, Ym2151Spec};
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("track.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        for (register, value) in [(0x28, 0x4c), (0x30, 0), (0x08, 0x78)] {
            builder.add_chip_write(Instance::Primary, Ym2151Spec { register, value });
        }
        builder.add_vgm_command(WaitSamples(44_100));
        builder.add_chip_write(
            Instance::Primary,
            Ym2151Spec {
                register: 0x08,
                value: 0,
            },
        );
        builder.add_vgm_command(WaitSamples(44_100));
        std::fs::write(&vgm, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let mdx = dir.path().join("track.mdx");
        std::fs::write(
            &mdx,
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mdx_fm_loop.pdx"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx"),
        )
        .unwrap();

        for path in [&vgm, &mdx] {
            let mut plain = Sequencer::new(path, 44_100, false).unwrap();
            let mut tracked = Sequencer::new(path, 44_100, false).unwrap();
            let events = Rc::new(RefCell::new(Vec::new()));
            tracked.track_visual_events(Rc::clone(&events));
            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            let mut position = 0;
            let mut observed = false;
            for _ in 0..180 {
                let expected = plain.render().unwrap();
                let actual = tracked.render().unwrap();
                assert_eq!(actual, expected, "PCM changed for {}", path.display());
                flush_visual_events(&control, &events, tracked.take_visual_overflow()).unwrap();
                let Some(block) = actual else {
                    break;
                };
                position += block.frames().len() as u64;
                observed |= !control
                    .visualizer
                    .lock()
                    .unwrap()
                    .snapshot(position, 44_100, RollMode::Trail)
                    .is_empty();
            }
            assert!(observed, "no notes captured for {}", path.display());
        }
    }

    #[test]
    fn preview_stream_waits_accumulate_across_loops() {
        use soundlog::chip::{Chip, Ym2151Spec};
        use soundlog::vgm::command::WaitSamples;
        use std::cell::Cell;

        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        builder.set_loop_index(0);
        builder.add_vgm_command(WaitSamples(441));
        builder.add_chip_write(
            Instance::Primary,
            Ym2151Spec {
                register: 8,
                value: 0x78,
            },
        );
        builder.add_vgm_command(WaitSamples(882));
        let mut stream = soundlog::vgm::VgmCallbackStream::from_document(builder.finalize());
        stream.set_loop_count(None);
        let position = Rc::new(Cell::new(0_u64));
        let waiting = Rc::clone(&position);
        stream.on_wait(move |wait, _, _| waiting.set(waiting.get() + u64::from(wait.0)));
        let writes = Rc::new(RefCell::new(Vec::new()));
        let recorded = Rc::clone(&writes);
        stream.on_write(move |_, _: Ym2151Spec, _, _| recorded.borrow_mut().push(position.get()));
        while writes.borrow().len() < 2 {
            stream.next().unwrap().unwrap();
        }
        assert_eq!(*writes.borrow(), [441, 1764]);
    }

    #[test]
    fn playback_keeps_idle_preview_until_live_preview_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.vgm");
        std::fs::write(
            &path,
            include_bytes!("../../soundlog/assets/vgm/ym2151_a4.vgm"),
        )
        .unwrap();
        let preview = IdlePreview::start(path, false, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while preview
            .visual_snapshot(RollMode::Incoming)
            .unwrap()
            .scanning
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let player = Playback::new();
        let idle = preview.visual_snapshot(RollMode::Incoming).unwrap();
        assert!(!idle.notes.is_empty());
        let initial = player
            .visual_snapshot_with_preview(RollMode::Incoming, Some(&preview))
            .unwrap();
        assert_eq!(initial.notes.len(), idle.notes.len());
        assert_eq!(initial.position, 0);
        assert!(!initial.started);
        assert!(
            player
                .visual_snapshot_with_preview(RollMode::Trail, Some(&preview))
                .unwrap()
                .notes
                .is_empty()
        );

        player.control.sample_rate.store(48_000, Ordering::Release);
        let now = Instant::now();
        player.control.visual_clock.publish(24_000, 0, now).unwrap();
        assert!(player.control.first_presentation.set(now).is_ok());
        let advancing = player
            .visual_snapshot_with_preview(RollMode::Incoming, Some(&preview))
            .unwrap();
        assert_eq!(advancing.position, 22_050);
        assert_eq!(advancing.rate, 44_100);
        assert!(advancing.started);

        player.control.preview.lock().unwrap().done = true;
        let live = player
            .visual_snapshot_with_preview(RollMode::Incoming, Some(&preview))
            .unwrap();
        assert_eq!(live.rate, 48_000);
        assert_eq!(live.position, 24_000);
        assert!(live.notes.is_empty());

        player.control.preview.lock().unwrap().error = Some("test failure".into());
        assert!(
            player
                .visual_snapshot_with_preview(RollMode::Incoming, Some(&preview))
                .err()
                .expect("live preview error must be shown")
                .to_string()
                .contains("test failure")
        );
    }

    #[test]
    fn idle_preview_reads_vgm_and_mdx_without_playback() {
        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("notes.vgm");
        let mdx = dir.path().join("notes.mdx");
        std::fs::write(
            &vgm,
            include_bytes!("../../soundlog/assets/vgm/ym2151_a4.vgm"),
        )
        .unwrap();
        std::fs::write(
            &mdx,
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mdx_fm_loop.pdx"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx"),
        )
        .unwrap();
        let plan = PlaybackPlan {
            device_ids: vec![1],
            device_names: HashMap::new(),
            nd7_devices: vec![],
            routing: RoutingPlan::new(
                &[crate::routing::Connection {
                    chip: crate::routing::HardwareChip::Ym2151,
                    source: crate::routing::ChipInstance::Primary,
                    device_id: 1,
                    target: crate::routing::ChipInstance::Primary,
                }],
                VgmSettings::default(),
            ),
            routes: vec![chipstream_ndsif::NdsifRoute {
                chip: Chip::Ym2151,
                source: Instance::Primary,
                device: 0,
                target: Instance::Primary,
            }],
        };
        for path in [vgm, mdx] {
            let preview = IdlePreview::start(path.clone(), false, Some(&plan)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let snapshot = preview.visual_snapshot(RollMode::Incoming).unwrap();
                let sources = preview.gain_sources().unwrap();
                if !snapshot.scanning
                    && let Some(sources) = sources
                {
                    assert!(!snapshot.notes.is_empty(), "{}", path.display());
                    assert_eq!(snapshot.position, 0);
                    assert!(!snapshot.started);
                    assert!(sources.iter().any(|source| {
                        source.chip == Chip::Ym2151
                            && source.instance == Instance::Primary
                            && source.hardware
                    }));
                    let trail = preview.visual_snapshot(RollMode::Trail).unwrap();
                    assert!(trail.notes.is_empty());
                    assert!(!trail.preparing);
                    break;
                }
                assert!(Instant::now() < deadline, "{}", path.display());
                thread::sleep(Duration::from_millis(10));
            }
            let control = Arc::clone(&preview.control);
            drop(preview);
            assert!(control.cancel.load(Ordering::Acquire));
        }
    }

    #[test]
    fn idle_preview_shows_spectrum_only_for_software_pcm() {
        use crate::routing::{ChipInstance, Connection, HardwareChip};
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let dir = tempfile::tempdir().unwrap();
        let make_track = |name: &str, chips: &[(Chip, u32)]| {
            let path = dir.path().join(name);
            let mut builder = VgmBuilder::new();
            for (chip, clock) in chips {
                builder.register_chip(chip.clone(), Instance::Primary, *clock);
            }
            builder.add_vgm_command(WaitSamples(4_410));
            std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
            path
        };
        let pcm = make_track("pcm.vgm", &[(Chip::Okim6258, 4_000_000)]);
        let fm = make_track("fm.vgm", &[(Chip::Ym2151, 4_000_000)]);
        let mixed = make_track(
            "mixed.vgm",
            &[(Chip::Okim6258, 4_000_000), (Chip::Ym2151, 4_000_000)],
        );
        let plan = PlaybackPlan {
            device_ids: vec![1],
            device_names: HashMap::new(),
            nd7_devices: vec![],
            routing: RoutingPlan::new(
                &[Connection {
                    chip: HardwareChip::Okim6258,
                    source: ChipInstance::Primary,
                    device_id: 1,
                    target: ChipInstance::Primary,
                }],
                VgmSettings::default(),
            ),
            routes: vec![chipstream_ndsif::NdsifRoute {
                chip: Chip::Okim6258,
                source: Instance::Primary,
                device: 0,
                target: Instance::Primary,
            }],
        };
        for (path, plan, expected) in [
            (&pcm, None, true),
            (&mixed, None, true),
            (&fm, None, false),
            (&pcm, Some(&plan), false),
            (&mixed, Some(&plan), false),
        ] {
            let preview = IdlePreview::start(path.clone(), false, plan).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let snapshot = preview.visual_snapshot(RollMode::Incoming).unwrap();
                if preview.gain_sources().unwrap().is_some() && !snapshot.scanning {
                    assert_eq!(snapshot.spectrum.is_some(), expected, "{}", path.display());
                    if let Some(spectrum) = snapshot.spectrum {
                        assert!(spectrum.iter().all(|level| *level == 0.0));
                    }
                    assert_eq!(
                        preview
                            .visual_snapshot(RollMode::Trail)
                            .unwrap()
                            .spectrum
                            .is_some(),
                        expected
                    );
                    break;
                }
                assert!(Instant::now() < deadline, "{}", path.display());
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn idle_preview_uses_initial_opl_mode_not_future_mode() {
        use soundlog::chip::Ymf262Spec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opl3.vgm");
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ymf262, Instance::Primary, 14_318_180);
        builder.add_chip_write(
            Instance::Primary,
            Ymf262Spec {
                port: 1,
                register: 4,
                value: 1,
            },
        );
        builder.add_chip_write(
            Instance::Primary,
            Ymf262Spec {
                port: 0,
                register: 0xbd,
                value: 0x20,
            },
        );
        builder.add_vgm_command(WaitSamples(44_100));
        builder.add_chip_write(
            Instance::Primary,
            Ymf262Spec {
                port: 1,
                register: 4,
                value: 0,
            },
        );
        builder.add_vgm_command(WaitSamples(44_100));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let preview = IdlePreview::start(path, false, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while preview.gain_sources().unwrap().is_none() {
            preview.visual_snapshot(RollMode::Incoming).unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            preview
                .channel_mute()
                .paired_channel(&Chip::Ymf262, Instance::Primary, 0),
            Some(3)
        );
        assert!(
            preview
                .channel_mute()
                .rhythm_channel(&Chip::Ymf262, Instance::Primary, 6)
        );
    }

    #[test]
    fn idle_preview_uses_initial_ymf271_sync_not_future_mode() {
        use soundlog::chip::Ymf271Spec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ymf271.vgm");
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ymf271, Instance::Primary, 16_934_400);
        builder.add_chip_write(
            Instance::Primary,
            Ymf271Spec {
                port: 6,
                register: 0,
                value: 1,
            },
        );
        builder.add_vgm_command(WaitSamples(44_100));
        builder.add_chip_write(
            Instance::Primary,
            Ymf271Spec {
                port: 6,
                register: 0,
                value: 3,
            },
        );
        builder.add_vgm_command(WaitSamples(44_100));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let preview = IdlePreview::start(path, false, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let snapshot = preview.visual_snapshot(RollMode::Incoming).unwrap();
            if preview.gain_sources().unwrap().is_some() && !snapshot.scanning {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            preview
                .channel_mute()
                .channel_group(&Chip::Ymf271, Instance::Primary, 0),
            Some((1_u64 << 0) | (1_u64 << 24))
        );
    }

    #[test]
    fn idle_preview_reports_file_errors() {
        let dir = tempfile::tempdir().unwrap();
        let preview = IdlePreview::start(dir.path().join("missing.vgm"), false, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match preview.visual_snapshot(RollMode::Incoming) {
                Err(error) => {
                    assert!(format!("{error:#}").contains("missing.vgm"));
                    break;
                }
                Ok(_) => {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn preview_reads_upcoming_vgm_and_mdx_notes_and_follows_position() {
        use soundlog::chip::{Chip, Ym2151Spec};
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("preview.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        builder.set_loop_index(0);
        builder.add_vgm_command(WaitSamples(44_100));
        for (register, value) in [(0x28, 0x4c), (0x30, 0), (0x08, 0x78)] {
            builder.add_chip_write(Instance::Primary, Ym2151Spec { register, value });
        }
        builder.add_vgm_command(WaitSamples(44_100));
        builder.add_chip_write(
            Instance::Primary,
            Ym2151Spec {
                register: 0x08,
                value: 0,
            },
        );
        std::fs::write(&vgm, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let mdx = dir.path().join("preview.mdx");
        std::fs::write(
            &mdx,
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mdx_fm_loop.pdx"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx"),
        )
        .unwrap();

        let rate = 8_000;
        for path in [&vgm, &mdx] {
            let control = Arc::new(PlaybackControl::new(Arc::new(NdsifOutputGain::new())));
            let worker = PreviewWorker::start(path, rate, true, &control).unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let mut preview = control.preview.lock().unwrap();
                assert!(preview.error.is_none(), "{:?}", preview.error);
                if preview.scanned >= u64::from(rate) * WINDOW_SECONDS {
                    let notes = preview.roll.snapshot(0, rate, RollMode::Incoming);
                    assert!(
                        !notes.is_empty(),
                        "no notes for {}: {notes:?}",
                        path.display(),
                    );
                    if path == &vgm {
                        assert!(
                            notes.iter().any(|note| {
                                (8_000..=8_010).contains(&note.start)
                                    && note.end.is_some_and(|end| (16_000..=16_010).contains(&end))
                            }),
                            "first delayed note missing or mistimed: {notes:?}"
                        );
                        assert!(
                            notes.iter().any(|note| note.start >= 24_000),
                            "looped notes missing: {notes:?}"
                        );
                    }
                    break;
                }
                drop(preview);
                assert!(
                    Instant::now() < deadline,
                    "preview timed out for {}",
                    path.display()
                );
                thread::sleep(Duration::from_millis(10));
            }
            control
                .visual_clock
                .publish(24_000, 1, Instant::now())
                .unwrap();
            loop {
                let preview = control.preview.lock().unwrap();
                assert!(preview.error.is_none(), "{:?}", preview.error);
                if preview.scanned >= 24_000 + u64::from(rate) * WINDOW_SECONDS {
                    break;
                }
                drop(preview);
                assert!(Instant::now() < deadline, "preview did not advance");
                thread::sleep(Duration::from_millis(10));
            }
            drop(worker);
        }
    }

    #[test]
    fn preview_uses_per_instance_extra_header_clocks() {
        use soundlog::chip::Ym2151Spec;
        use soundlog::vgm::command::WaitSamples;
        use soundlog::vgm::header::{ChipClock, ChipId, VgmExtraHeader};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clocks.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        builder.register_chip(Chip::Ym2151, Instance::Secondary, 4_000_000);
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Ym2151, 2_000_000)],
            ..Default::default()
        });
        builder.add_vgm_command(WaitSamples(4_410));
        for instance in [Instance::Primary, Instance::Secondary] {
            for (register, value) in [(0x28, 0x4c), (0x30, 0), (0x08, 0x78)] {
                builder.add_chip_write(instance, Ym2151Spec { register, value });
            }
        }
        builder.add_vgm_command(WaitSamples(4_410));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        for rate in [8_000, 44_100, 48_000] {
            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            run_preview(&path, rate, false, &control, &AtomicBool::new(false), None).unwrap();
            let mut preview = control.preview.lock().unwrap();
            let mut notes = preview.roll.snapshot(0, rate, RollMode::Incoming);
            notes.sort_by_key(|note| note.pitch);
            assert_eq!(notes.len(), 2);
            assert_eq!(notes[1].pitch - notes[0].pitch, 12);
            assert!(notes.iter().all(|note| note.start == u64::from(rate) / 10));
            assert!(
                notes
                    .iter()
                    .all(|note| note.end == Some(u64::from(rate) / 5))
            );
        }
    }

    #[test]
    fn piano_source_names_follow_per_instance_vgm_variants() {
        use soundlog::vgm::header::{ChipClock, ChipId};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("variants.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.register_chip(Chip::Ym2413, instance, 3_579_545);
        }
        builder.set_extra_header(soundlog::VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Ym2413, 3_579_545 | 0x8000_0000)],
            ..Default::default()
        });
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let sequencer = Sequencer::new(&path, 44_100, false).unwrap();
        let mut sources = Sequencer::gain_sources(&sequencer, &[]);
        prepare_visual_sources(&path, &[], &mut sources).unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].display_name(), "YM2413");
        assert_eq!(sources[1].display_name(), "VRC7");
        assert_eq!(sources[0].chip, Chip::Ym2413);
        assert_eq!(sources[1].chip, Chip::Ym2413);
    }

    #[test]
    fn ay_preview_and_trail_follow_volume_clocks_and_routes() {
        use soundlog::chip::Ay8910Spec;
        use soundlog::vgm::command::WaitSamples;
        use soundlog::vgm::header::{Ay8910ChipType, ChipClock, ChipId, VgmExtraHeader};

        let dir = tempfile::tempdir().unwrap();
        for divider in [false, true] {
            let path = dir.path().join(format!("ay-{divider}.vgm"));
            let mut builder = soundlog::vgm::VgmBuilder::new();
            for instance in [Instance::Primary, Instance::Secondary] {
                builder.register_chip(Chip::Ay8910, instance, 1_792_000);
            }
            builder.set_extra_header(VgmExtraHeader {
                chip_clocks: vec![ChipClock::new(ChipId::Ay8910, 896_000)],
                ..Default::default()
            });
            for instance in [Instance::Primary, Instance::Secondary] {
                for channel in 0..3 {
                    builder.add_chip_write(
                        instance,
                        Ay8910Spec {
                            register: 2 * channel,
                            value: 255,
                        },
                    );
                }
                builder.add_chip_write(
                    instance,
                    Ay8910Spec {
                        register: 7,
                        value: 0xf8,
                    },
                );
                for channel in 0..3 {
                    builder.add_chip_write(
                        instance,
                        Ay8910Spec {
                            register: 8 + channel,
                            value: 15,
                        },
                    );
                }
            }
            builder.add_vgm_command(WaitSamples(4_410));
            for instance in [Instance::Primary, Instance::Secondary] {
                for channel in 0..3 {
                    builder.add_chip_write(
                        instance,
                        Ay8910Spec {
                            register: 8 + channel,
                            value: 0,
                        },
                    );
                }
            }
            builder.add_vgm_command(WaitSamples(100));
            let mut document = builder.finalize();
            document.header.ay_chip_type = Ay8910ChipType::Ym2149;
            document.header.ay8910_flags.ym_pin26_low = divider;
            std::fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();

            let mut sources = Vec::new();
            prepare_visual_sources(&path, &[], &mut sources).unwrap();
            assert_eq!(sources.len(), 2);
            assert!(
                sources
                    .iter()
                    .all(|source| source.visual_only && !source.hardware)
            );
            let route = chipstream_ndsif::NdsifRoute {
                chip: Chip::Ay8910,
                source: Instance::Primary,
                device: 0,
                target: Instance::Secondary,
            };
            let mut routed = Vec::new();
            prepare_visual_sources(&path, &[route], &mut routed).unwrap();
            assert!(
                routed
                    .iter()
                    .any(|source| source.instance == Instance::Primary
                        && source.hardware
                        && !source.visual_only)
            );
            assert!(
                routed
                    .iter()
                    .any(|source| source.instance == Instance::Secondary && source.visual_only)
            );

            let player = Playback::new();
            *player.control.gain_sources.lock().unwrap() = Some(sources);
            player.control.sample_rate.store(44_100, Ordering::Relaxed);
            run_preview(
                &path,
                44_100,
                false,
                &player.control,
                &AtomicBool::new(false),
                None,
            )
            .unwrap();
            let now = Instant::now();
            assert!(
                player
                    .visual_snapshot_at(now, RollMode::Trail)
                    .unwrap()
                    .notes
                    .is_empty()
            );
            player.control.first_presentation.set(now).unwrap();
            player.control.visual_clock.publish(2_205, 0, now).unwrap();
            let incoming = player.visual_snapshot_at(now, RollMode::Incoming).unwrap();
            let trail = player.visual_snapshot_at(now, RollMode::Trail).unwrap();
            for notes in [incoming.notes, trail.notes] {
                assert_eq!(notes.len(), 6);
                for note in notes {
                    assert_eq!(note.chip, crate::visualizer::AY8910_INDEX);
                    assert!(note.channel < 3);
                    assert_eq!(
                        note.pitch,
                        69 - 12 * note.instance - if divider { 12 } else { 0 }
                    );
                    assert_eq!((note.start, note.end), (0, Some(4_410)));
                }
            }
        }
    }

    #[test]
    fn ay_nd7_hardware_route_and_preview_run_together() {
        use chipstream_ndsif::{NdsifAyCompatibility, NdsifSoundChip};
        use ndsif_transport::{NdsifPsgEvent, NdsifRegisterEvent, NdsifTransport};
        use soundlog::chip::Ay8910Spec;
        use soundlog::vgm::command::WaitSamples;
        use soundlog::vgm::header::Ay8910ChipType;

        #[derive(Default)]
        struct Recorder(Vec<NdsifRegisterEvent>);
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_psg_write(&mut self, _: NdsifPsgEvent) -> Result<(), String> {
                Err("unexpected PSG write".into())
            }
            fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
                self.0.push(event);
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nd7.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ay8910, Instance::Primary, 1_792_000);
        for (register, value) in [(0, 255), (7, 0xfe), (8, 15)] {
            builder.add_chip_write(Instance::Primary, Ay8910Spec { register, value });
        }
        builder.add_vgm_command(WaitSamples(4_410));
        builder.add_chip_write(
            Instance::Primary,
            Ay8910Spec {
                register: 8,
                value: 0,
            },
        );
        builder.add_vgm_command(WaitSamples(100));
        let mut document = builder.finalize();
        document.header.ay_chip_type = Ay8910ChipType::Ym2149;
        std::fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();

        let transport = Rc::new(RefCell::new(Recorder::default()));
        let mut factories = ChipFactoryRegistry::new();
        let target = Rc::clone(&transport);
        factories.register(Chip::Ay8910, move |config| {
            Ok(Box::new(NdsifSoundChip::with_target_ay_compatibility(
                config,
                Instance::Secondary,
                Rc::clone(&target),
                NdsifAyCompatibility::Ay8910AndYm2149,
            )?))
        });
        let mut sequencer = Sequencer::with_factories(&path, 44_100, false, factories).unwrap();
        let route = chipstream_ndsif::NdsifRoute {
            chip: Chip::Ay8910,
            source: Instance::Primary,
            device: 0,
            target: Instance::Secondary,
        };
        let mut sources = Sequencer::gain_sources(&sequencer, std::slice::from_ref(&route));
        prepare_visual_sources(&path, &[route], &mut sources).unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].hardware && !sources[0].visual_only);
        while sequencer.render().unwrap().is_some() {}
        assert!(!transport.borrow().0.is_empty());
        assert!(transport.borrow().0.iter().all(|event| event.instance == 1
            && event.write_id == ndsif::WriteId::try_from(0xa0).unwrap()));

        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        run_preview(
            &path,
            44_100,
            false,
            &control,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        let notes = control
            .preview
            .lock()
            .unwrap()
            .roll
            .snapshot(0, 44_100, RollMode::Incoming);
        assert_eq!(notes.len(), 1);
        assert_eq!(
            (notes[0].pitch, notes[0].start, notes[0].end),
            (69, 0, Some(4_410))
        );
    }

    #[test]
    fn source_targets_snapshot_multiple_devices_and_software() {
        use crate::routing::{ChipInstance, Connection, HardwareChip, SoftwareTarget, Target};

        let connections = [
            Connection {
                chip: HardwareChip::Ay8910,
                source: ChipInstance::Primary,
                device_id: 1,
                target: ChipInstance::Secondary,
            },
            Connection {
                chip: HardwareChip::Ay8910,
                source: ChipInstance::Secondary,
                device_id: 2,
                target: ChipInstance::Primary,
            },
        ];
        let mut plan = PlaybackPlan {
            device_ids: vec![1, 2],
            device_names: HashMap::from([(1, "NanoDrive 7".into()), (2, "NanoDrive 6".into())]),
            routes: vec![],
            nd7_devices: vec![],
            routing: RoutingPlan::new(&connections, VgmSettings::default()),
        };
        let mut sources = vec![
            GainSource {
                chip: Chip::Ay8910,
                instance: Instance::Primary,
                variant_name: None,
                hardware: true,
                visual_only: false,
                target: None,
                target_device_name: None,
            },
            GainSource {
                chip: Chip::Ay8910,
                instance: Instance::Secondary,
                variant_name: None,
                hardware: true,
                visual_only: false,
                target: None,
                target_device_name: None,
            },
            GainSource {
                chip: Chip::Ym2151,
                instance: Instance::Primary,
                variant_name: None,
                hardware: false,
                visual_only: false,
                target: None,
                target_device_name: None,
            },
        ];
        set_source_targets(&mut sources, &plan.routing, Some(&plan));
        plan.device_names.insert(1, "Renamed".into());
        plan.routing = RoutingPlan::new(&[], VgmSettings::default());
        assert_eq!(
            sources[0].target_device_name.as_deref(),
            Some("NanoDrive 7")
        );
        assert_eq!(
            sources[1].target_device_name.as_deref(),
            Some("NanoDrive 6")
        );
        assert_eq!(
            sources[0].target,
            Some(Target::Hardware {
                device_id: 1,
                chip: HardwareChip::Ay8910,
                instance: ChipInstance::Secondary,
            })
        );
        assert_eq!(
            sources[1].target,
            Some(Target::Hardware {
                device_id: 2,
                chip: HardwareChip::Ay8910,
                instance: ChipInstance::Primary,
            })
        );
        assert_eq!(
            sources[2].target,
            Some(Target::Software {
                chip: SoftwareTarget::Native(Chip::Ym2151),
                instance: ChipInstance::Primary,
            })
        );
    }

    #[test]
    fn ay_emulation_respects_settings_and_per_instance_hardware_routes() {
        use crate::routing::{ChipInstance, HardwareChip, SoftwareTarget, Target};
        use ndsif_transport::{NdsifPsgEvent, NdsifRegisterEvent, NdsifTransport};
        use soundlog::chip::Ay8910Spec;
        use soundlog::vgm::command::WaitSamples;
        use soundlog::vgm::header::Ay8910ChipType;

        fn assert_targets(sources: &[GainSource], hardware: bool, enabled: bool) {
            assert_eq!(sources.len(), 2);
            for source in sources {
                let instance = match source.instance {
                    Instance::Primary => ChipInstance::Primary,
                    Instance::Secondary => ChipInstance::Secondary,
                };
                let is_hardware = hardware && source.instance == Instance::Primary;
                let expected = if is_hardware {
                    Target::Hardware {
                        device_id: 1,
                        chip: HardwareChip::Ay8910,
                        instance: ChipInstance::Secondary,
                    }
                } else if enabled {
                    Target::Software {
                        chip: SoftwareTarget::Ym2149,
                        instance,
                    }
                } else {
                    Target::Software {
                        chip: SoftwareTarget::Native(Chip::Ay8910),
                        instance,
                    }
                };
                assert_eq!(source.hardware, is_hardware);
                assert!(!source.visual_only);
                assert_eq!(source.target.as_ref(), Some(&expected));
                assert_eq!(
                    source.target_device_name.as_deref(),
                    is_hardware.then_some("NanoDrive 7")
                );
            }
        }

        #[derive(Default)]
        struct Recorder(Vec<NdsifRegisterEvent>, bool);
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_psg_write(&mut self, _: NdsifPsgEvent) -> Result<(), String> {
                Err("unexpected PSG write".into())
            }
            fn schedule_register_write(&mut self, event: NdsifRegisterEvent) -> Result<(), String> {
                self.0.push(event);
                Ok(())
            }
        }
        impl ndsif_transport::NdsifRoutingTransport for Recorder {
            fn supports_route_clock(&self, _: ndsif::WriteId, _: u8, _: u32) -> bool {
                !self.1
            }
            fn supports_route_audio(&self, _: u8, _: u32) -> bool {
                false
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ay.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.register_chip(Chip::Ay8910, instance, 1_792_000);
            for (register, value) in [(0, 255), (7, 0xfe), (8, 15)] {
                builder.add_chip_write(instance, Ay8910Spec { register, value });
            }
        }
        builder.add_vgm_command(WaitSamples(4_410));
        let mut document = builder.finalize();
        document.header.ay_chip_type = Ay8910ChipType::Ay8910;
        std::fs::write(&path, Vec::<u8>::try_from(&document).unwrap()).unwrap();
        let route = chipstream_ndsif::NdsifRoute {
            chip: Chip::Ay8910,
            source: Instance::Primary,
            device: 0,
            target: Instance::Secondary,
        };
        for enabled in [false, true] {
            for hardware in [false, true] {
                let transport = Rc::new(RefCell::new(Recorder::default()));
                let settings = VgmSettings {
                    ay8910_ym2149: enabled,
                };
                let mut plan = if hardware {
                    let device = crate::routing::Device {
                        id: 1,
                        name: "NanoDrive 7".into(),
                        port: "test".into(),
                        baud_rate: 115_200,
                    };
                    let capability = ndsif::CapabilityEntry {
                        write_id: 0xa0,
                        instance: 1,
                        page: 0,
                        features: 0,
                        clock_mode: ndsif::ClockMode::Variable,
                        fixed_clock_hz: 0,
                    };
                    let mut session = crate::routing::SessionRouting::default();
                    session.refresh(
                        std::slice::from_ref(&device),
                        &HashMap::from([(1, vec![capability])]),
                    );
                    let plan = session.playback_plan(&[device], settings).unwrap();
                    assert_eq!(plan.routes.as_slice(), std::slice::from_ref(&route));
                    assert_eq!(plan.nd7_devices, [0]);
                    plan.validate_nd7(&document.header, None).unwrap();
                    Some(plan)
                } else {
                    None
                };
                let routes = plan.as_ref().map_or(&[][..], |plan| plan.routes.as_slice());
                let routing = plan.as_ref().map_or_else(
                    || RoutingPlan::new(&[], settings),
                    |plan| plan.routing.clone(),
                );
                let mut factories = if let Some(plan) = &plan {
                    chipstream_ndsif::create_routed_transport_factories_with_policy(
                        std::slice::from_ref(&transport),
                        routes,
                        chipstream_ndsif::NdsifNd7Policy::new(plan.nd7_devices.iter().copied(), 1)
                            .unwrap(),
                    )
                    .unwrap()
                } else {
                    ChipFactoryRegistry::new()
                };
                crate::adapter::register_software_adapters(
                    &mut factories,
                    &routing,
                    crate::adapter::AdapterMode::Playback,
                );
                let player =
                    Sequencer::for_playback(&path, 44_100, false, factories, dir.path(), routes);
                {
                    let mut player = player.unwrap();
                    let mut sources = Sequencer::gain_sources(&player, routes);
                    assert_eq!(sources.len(), 2);
                    if hardware {
                        assert!(
                            sources
                                .iter()
                                .any(|s| s.instance == Instance::Primary && s.hardware)
                        );
                    }
                    assert!(sources.iter().any(|s| s.instance == Instance::Secondary
                        && !s.hardware
                        && !s.visual_only));
                    prepare_visual_sources(&path, routes, &mut sources).unwrap();
                    set_source_targets(&mut sources, &routing, plan.as_ref());
                    assert_targets(&sources, hardware, enabled);
                    let mut peak = 0.0_f32;
                    while let Some(block) = player.render().unwrap() {
                        for sample in block.frames().iter().flatten() {
                            peak = peak.max(sample.abs());
                        }
                    }
                    assert!(peak > 0.001, "hardware={hardware}, peak={peak}");
                    assert_eq!(!transport.borrow().0.is_empty(), hardware);
                    assert!(transport.borrow().0.iter().all(|event| event.instance == 1));
                }

                let preview = IdlePreview::start_with_settings(
                    path.clone(),
                    false,
                    plan.as_ref(),
                    PlaybackSettings::default(),
                    VgmSettings {
                        ay8910_ym2149: enabled,
                    },
                )
                .unwrap();
                if let Some(plan) = &mut plan {
                    plan.device_names.insert(1, "Renamed".into());
                    plan.routing = RoutingPlan::new(&[], VgmSettings::default());
                }
                let deadline = Instant::now() + Duration::from_secs(10);
                let sources = loop {
                    if let Some(sources) = preview.gain_sources().unwrap() {
                        break sources;
                    }
                    assert!(Instant::now() < deadline, "AY idle preview did not start");
                    thread::sleep(Duration::from_millis(10));
                };
                assert_targets(&sources, hardware, enabled);
            }
        }

        for (chip_type, raw_output) in [
            (Ay8910ChipType::Ay8930, false),
            (Ay8910ChipType::Ym2149, true),
        ] {
            document.header.ay_chip_type = chip_type;
            document.header.ay8910_flags.raw_output = raw_output;
            std::fs::write(&path, Vec::<u8>::try_from(&document).unwrap()).unwrap();
            let mut factories = ChipFactoryRegistry::new();
            register_ay_emulation(
                &mut factories,
                VgmSettings {
                    ay8910_ym2149: true,
                },
            );
            assert!(
                Sequencer::for_playback(&path, 44_100, false, factories, dir.path(), &[]).is_err()
            );
        }

        let transport = Rc::new(RefCell::new(Recorder(Vec::new(), true)));
        let connections = [crate::routing::Connection {
            chip: crate::routing::HardwareChip::Ay8910,
            source: crate::routing::ChipInstance::Primary,
            device_id: 1,
            target: crate::routing::ChipInstance::Secondary,
        }];
        let routing = RoutingPlan::new(
            &connections,
            VgmSettings {
                ay8910_ym2149: true,
            },
        );
        document.header.ay_chip_type = Ay8910ChipType::Ym2149;
        document.header.ay8910_flags.raw_output = false;
        std::fs::write(&path, Vec::<u8>::try_from(&document).unwrap()).unwrap();
        let mut missing_hardware = ChipFactoryRegistry::new();
        crate::adapter::register_software_adapters(
            &mut missing_hardware,
            &routing,
            crate::adapter::AdapterMode::Playback,
        );
        let error = Sequencer::for_playback(
            &path,
            44_100,
            false,
            missing_hardware,
            dir.path(),
            std::slice::from_ref(&route),
        )
        .err()
        .expect("a missing hardware factory must not fall back");
        assert!(format!("{error:#}").contains("hardware route has no active factory"));
        let mut factories = chipstream_ndsif::create_routed_transport_factories_with_policy(
            std::slice::from_ref(&transport),
            std::slice::from_ref(&route),
            chipstream_ndsif::NdsifNd7Policy::new([0], 1).unwrap(),
        )
        .unwrap();
        crate::adapter::register_software_adapters(
            &mut factories,
            &routing,
            crate::adapter::AdapterMode::Playback,
        );
        let error = Sequencer::for_playback(&path, 44_100, false, factories, dir.path(), &[route])
            .err()
            .expect("hardware errors must not fall back to software");
        assert!(format!("{error:#}").contains("does not support"));
        assert!(transport.borrow().0.is_empty());
    }

    #[test]
    fn ay_emulation_pitch_and_stereo_match_vgm_and_piano_roll() {
        use soundlog::chip::Ay8910Spec;
        use soundlog::vgm::command::{Ay8910StereoMask, WaitSamples};
        use soundlog::vgm::header::Ay8910ChipType;

        let dir = tempfile::tempdir().unwrap();
        for divider in [false, true] {
            let path = dir.path().join(format!("ym2149-{divider}.vgm"));
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(Chip::Ay8910, Instance::Primary, 1_792_000);
            builder.add_vgm_command(Ay8910StereoMask::from_mask(0x02));
            for (register, value) in [(0, 255), (7, 0xfe), (8, 15)] {
                builder.add_chip_write(Instance::Primary, Ay8910Spec { register, value });
            }
            builder.add_vgm_command(WaitSamples(44_100));
            let mut document = builder.finalize();
            document.header.ay_chip_type = Ay8910ChipType::Ym2149;
            document.header.ay8910_flags.ym_pin26_low = divider;
            std::fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();
            let mut factories = ChipFactoryRegistry::new();
            register_ay_emulation(
                &mut factories,
                VgmSettings {
                    ay8910_ym2149: true,
                },
            );
            let mut player =
                Sequencer::for_playback(&path, 44_100, false, factories, dir.path(), &[]).unwrap();
            let mut frames = Vec::new();
            while let Some(block) = player.render().unwrap() {
                frames.extend_from_slice(block.frames());
            }
            assert!(frames.iter().all(|frame| frame[0].abs() < 0.00001));
            let peak = frames.iter().map(|frame| frame[1]).fold(0.0_f32, f32::max);
            assert!(peak > 0.001);
            let mut previous = false;
            let mut rising = 0;
            for frame in &frames[100..44_000] {
                let high = frame[1] > peak / 2.0;
                rising += usize::from(high && !previous);
                previous = high;
            }
            let expected = if divider { 219 } else { 437 };
            assert!((rising as isize - expected).abs() <= 2, "{rising}");

            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            run_preview(
                &path,
                44_100,
                false,
                &control,
                &AtomicBool::new(false),
                None,
            )
            .unwrap();
            let notes =
                control
                    .preview
                    .lock()
                    .unwrap()
                    .roll
                    .snapshot(0, 44_100, RollMode::Incoming);
            assert_eq!(notes.len(), 1);
            assert_eq!(notes[0].pitch, if divider { 57 } else { 69 });

            let mut factories = ChipFactoryRegistry::new();
            register_ay_emulation(
                &mut factories,
                VgmSettings {
                    ay8910_ym2149: true,
                },
            );
            let mut muted =
                Sequencer::for_playback(&path, 44_100, false, factories, dir.path(), &[]).unwrap();
            let sources = Sequencer::gain_sources(&muted, &[]);
            let gains = GainState::default();
            gains
                .values
                .lock()
                .unwrap()
                .insert((Chip::Ay8910, GainPart::Chip), 0.0);
            Sequencer::apply_chip_gains(&mut muted, &sources, &gains, &mut None).unwrap();
            assert!(
                muted
                    .render()
                    .unwrap()
                    .unwrap()
                    .frames()
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < 0.00001)
            );
        }
    }

    #[test]
    fn pitched_chip_piano_roll_matches_preview() {
        use soundlog::chip::{
            GbDmgSpec, Huc6280Spec, NesApuSpec, PokeySpec, Saa1099Spec, Scc1Spec,
        };
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};

        fn write(
            builder: &mut VgmBuilder,
            chip: &Chip,
            instance: Instance,
            port: u8,
            register: u8,
            value: u8,
        ) {
            match chip {
                Chip::Saa1099 => builder.add_chip_write(instance, Saa1099Spec { register, value }),
                Chip::K051649 => builder.add_chip_write(
                    instance,
                    Scc1Spec {
                        port,
                        register,
                        value,
                    },
                ),
                Chip::Huc6280 => builder.add_chip_write(instance, Huc6280Spec { register, value }),
                Chip::Pokey => builder.add_chip_write(instance, PokeySpec { register, value }),
                Chip::GbDmg => builder.add_chip_write(instance, GbDmgSpec { register, value }),
                Chip::NesApu => builder.add_chip_write(instance, NesApuSpec { register, value }),
                _ => unreachable!(),
            };
        }

        type RegisterWrite = (u8, u8, u8);
        type PitchedCase<'a> = (Chip, u32, bool, &'a [RegisterWrite], RegisterWrite, u8);
        let cases: &[PitchedCase<'_>] = &[
            (
                Chip::Saa1099,
                8_000_000,
                false,
                &[
                    (0, 0, 0xff),
                    (0, 8, 0x20),
                    (0, 0x10, 0x33),
                    (0, 0x14, 1),
                    (0, 0x1c, 1),
                ],
                (0, 0x1c, 0),
                0,
            ),
            (
                Chip::K051649,
                3_579_545,
                false,
                &[(1, 0, 0xfe), (1, 1, 0), (2, 0, 15), (3, 0, 1), (4, 0x8f, 0)],
                (3, 0, 0),
                0,
            ),
            (
                Chip::Huc6280,
                3_579_545,
                false,
                &[(0, 0, 0), (0, 2, 0xfe), (0, 3, 0), (0, 4, 0x9f)],
                (0, 4, 0),
                0,
            ),
            (
                Chip::Pokey,
                1_789_790,
                false,
                &[(0, 0, 71), (0, 1, 0xaf)],
                (0, 1, 0),
                0,
            ),
            (
                Chip::GbDmg,
                4_194_304,
                false,
                &[
                    (0, 0x16, 0x80),
                    (0, 0x15, 0x11),
                    (0, 2, 0xf0),
                    (0, 3, 0xd6),
                    (0, 4, 0x86),
                ],
                (0, 0x16, 0),
                0,
            ),
            (
                Chip::NesApu,
                1_789_773,
                false,
                &[(0, 2, 0xfd), (0, 3, 0), (0, 0x15, 1)],
                (0, 0x15, 0),
                0,
            ),
            (
                Chip::NesApu,
                1_789_773,
                false,
                &[(0, 2, 0xfd), (0, 3, 0)],
                (0, 0x15, 0),
                0,
            ),
            (
                Chip::NesApu,
                1_789_773,
                false,
                &[(0, 0x15, 0), (0, 2, 0xfd), (0, 3, 0), (0, 0x15, 1)],
                (0, 0x15, 0),
                0,
            ),
            (
                Chip::NesApu,
                1_789_773,
                true,
                &[(0, 0x80, 0x9f), (0, 0x82, 0), (0, 0x83, 4)],
                (0, 0x83, 0x84),
                5,
            ),
        ];
        let normalize = |notes: Vec<crate::visualizer::Note>| {
            let mut notes: Vec<_> = notes
                .into_iter()
                .map(|n| (n.chip, n.instance, n.channel, n.pitch, n.start, n.end))
                .collect();
            notes.sort();
            notes
        };
        for (chip, clock, fds, writes, off, channel) in cases {
            for instance in [Instance::Primary, Instance::Secondary] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("pitched.vgm");
                let mut builder = VgmBuilder::new();
                builder.register_chip(chip.clone(), Instance::Primary, *clock);
                if instance == Instance::Secondary {
                    builder.register_chip(chip.clone(), Instance::Secondary, *clock);
                }
                for &(port, register, value) in *writes {
                    write(&mut builder, chip, instance, port, register, value);
                }
                builder.add_vgm_command(WaitSamples(4410));
                write(&mut builder, chip, instance, off.0, off.1, off.2);
                builder.add_vgm_command(WaitSamples(100));
                let mut document = builder.finalize();
                if *fds {
                    document.header.nes_apu_clock |= 0x8000_0000;
                }
                std::fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();
                let preview_control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
                run_preview(
                    &path,
                    44_100,
                    false,
                    &preview_control,
                    &AtomicBool::new(false),
                    None,
                )
                .unwrap();
                let preview = preview_control.preview.lock().unwrap().roll.snapshot(
                    0,
                    44_100,
                    RollMode::Incoming,
                );
                let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
                let pending = Rc::new(RefCell::new(Vec::new()));
                let mut player = Sequencer::new(&path, 44_100, false).unwrap();
                player.track_visual_events(Rc::clone(&pending));
                while player.render().unwrap().is_some() {
                    flush_visual_events(&control, &pending, player.take_visual_overflow()).unwrap();
                }
                let live =
                    control
                        .visualizer
                        .lock()
                        .unwrap()
                        .snapshot(0, 44_100, RollMode::Incoming);
                let notes = normalize(live);
                assert_eq!(normalize(preview), notes, "{chip:?}, FDS={fds}");
                assert_eq!(notes.len(), 1, "{chip:?}, FDS={fds}: {notes:?}");
                assert_eq!(notes[0].0, crate::visualizer::tracked_chip(chip).unwrap().0);
                assert_eq!(notes[0].1, instance as u8);
                assert_eq!(notes[0].2, *channel);
                assert_eq!(notes[0].5, Some(4410), "{chip:?}, FDS={fds}");
            }
        }
    }

    #[test]
    fn channel_mute_ymf271_solo_isolates_two_operator_voices() {
        use soundlog::chip::Ymf271Spec;
        use soundlog::vgm::command::WaitSamples;

        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ymf271, Instance::Primary, 16_934_400);
        let mut write = |port, register, value| {
            builder.add_chip_write(
                Instance::Primary,
                Ymf271Spec {
                    port,
                    register,
                    value,
                },
            );
        };
        write(6, 0, 1);
        for port in 0..4 {
            for (register, value) in [(0x30, 1), (0x50, 31), (0x80, 15)] {
                write(port, register, value);
            }
        }
        for port in 0..2 {
            for (register, value) in [
                (0xc0, 3),
                (0xa0, 8),
                (0x90, 0x10 + port * 32),
                (0xd0, 0x0f),
                (0, 1),
            ] {
                write(port, register, value);
            }
        }
        builder.add_vgm_command(WaitSamples(4_410));
        let data = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let render = |muted: Option<u8>, soloed: Option<u8>| {
            let mut player = Sequencer::Vgm(
                VgmSequencer::from_vgm(data.as_slice(), 44_100, 1024, Default::default()).unwrap(),
            );
            let mute = Arc::new(ChannelMute::default());
            mute.ymf271_write(Instance::Primary, 6, 0, 1);
            if let Some(channel) = muted {
                assert!(mute.set_muted(&Chip::Ymf271, Instance::Primary, channel, true));
            }
            if let Some(channel) = soloed {
                assert!(mute.set_soloed(&Chip::Ymf271, Instance::Primary, channel, true));
            }
            player.filter_channel_mutes(mute);
            let mut frames = Vec::new();
            while let Some(block) = player.render().unwrap() {
                frames.extend_from_slice(block.frames());
            }
            frames
        };
        let both = render(None, None);
        let first = render(Some(12), None);
        let second = render(Some(0), None);
        assert_ne!(both, first);
        assert_ne!(both, second);
        assert_ne!(first, second);
        assert_eq!(first, render(None, Some(0)));
        assert_eq!(second, render(None, Some(12)));
    }

    #[test]
    fn channel_mute_silences_ymf271_fm_and_pcm_voices() {
        use soundlog::chip::Ymf271Spec;
        use soundlog::vgm::command::{DataBlock, WaitSamples};

        for (instance, (mode, pcm, muted_channel)) in [Instance::Primary, Instance::Secondary]
            .into_iter()
            .flat_map(|instance| {
                [
                    (0, false, 36),
                    (1, false, 24),
                    (2, false, 12),
                    (3, false, 0),
                    (3, true, 0),
                ]
                .into_iter()
                .map(move |configuration| (instance, configuration))
            })
        {
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(Chip::Ymf271, Instance::Primary, 16_934_400);
            if instance == Instance::Secondary {
                builder.register_chip(Chip::Ymf271, Instance::Secondary, 16_934_400);
            }
            if pcm {
                let mut data = Vec::new();
                data.extend_from_slice(&5_u32.to_le_bytes());
                data.extend_from_slice(&0_u32.to_le_bytes());
                data.extend_from_slice(&[0x20, 0x40, 0x60, 0x7f, 0]);
                builder.add_vgm_command(DataBlock {
                    marker: 0x66,
                    chip_instance: u8::from(instance == Instance::Secondary),
                    data_type: 0x85,
                    size: data.len() as u32,
                    data,
                });
            }
            let mut write = |port, register, value| {
                builder.add_chip_write(
                    instance,
                    Ymf271Spec {
                        port,
                        register,
                        value,
                    },
                );
            };
            write(6, 0, mode);
            if pcm {
                write(4, 0x30, 4);
                write(4, 0x60, 1);
            }
            for port in 0..4 {
                for (register, value) in [(0x30, 1), (0x50, 31), (0x80, 15)] {
                    write(port, register, value);
                }
            }
            if pcm {
                write(0, 0xb0, 7);
            }
            for (register, value) in [(0xc0, 15), (0xa0, 8), (0x90, 0), (0xd0, 0x0f), (0, 1)] {
                write(0, register, value);
            }
            builder.add_vgm_command(WaitSamples(4_410));
            let data = Vec::<u8>::try_from(builder.finalize()).unwrap();
            let render = |muted: Option<bool>| {
                let mut player = Sequencer::Vgm(
                    VgmSequencer::from_vgm(data.as_slice(), 44_100, 1024, Default::default())
                        .unwrap(),
                );
                if let Some(muted) = muted {
                    let mute = Arc::new(ChannelMute::default());
                    mute.ymf271_write(instance, 6, 0, mode);
                    assert!(mute.set_muted(&Chip::Ymf271, instance, muted_channel, muted));
                    player.filter_channel_mutes(mute);
                }
                let mut frames = Vec::new();
                while let Some(block) = player.render().unwrap() {
                    frames.extend_from_slice(block.frames());
                }
                frames
            };
            let original = render(None);
            assert_eq!(
                original,
                render(Some(false)),
                "{instance:?}, mode {mode}, pcm={pcm}"
            );
            assert!(
                original.iter().flatten().any(|sample| sample.abs() > 0.001),
                "{instance:?}, mode {mode}, pcm={pcm}"
            );
            assert!(
                render(Some(true))
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() < 0.00001),
                "{instance:?}, mode {mode}, pcm={pcm}"
            );
        }
    }

    #[test]
    fn ymf271_playback_and_piano_roll_match_preview() {
        use soundlog::chip::Ymf271Spec;
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ymf271.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ymf271, Instance::Primary, 16_934_400);
        for (port, register, value) in [
            (6, 0, 3),
            (0, 0xb0, 7),
            (0, 0xa0, 0x45),
            (0, 0x90, 0x1c),
            (0, 0, 1),
            (2, 0x30, 1),
            (2, 0x50, 31),
            (2, 0x80, 15),
            (2, 0xd0, 0x0f),
            (2, 0xa0, 0x45),
            (2, 0x90, 0x1c),
            (2, 0, 1),
        ] {
            builder.add_chip_write(
                Instance::Primary,
                Ymf271Spec {
                    port,
                    register,
                    value,
                },
            );
        }
        builder.add_vgm_command(WaitSamples(4_410));
        builder.add_chip_write(
            Instance::Primary,
            Ymf271Spec {
                port: 2,
                register: 0,
                value: 0,
            },
        );
        builder.add_vgm_command(WaitSamples(100));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let preview_control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        run_preview(
            &path,
            44_100,
            false,
            &preview_control,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        let preview =
            preview_control
                .preview
                .lock()
                .unwrap()
                .roll
                .snapshot(0, 44_100, RollMode::Incoming);
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let pending = Rc::new(RefCell::new(Vec::new()));
        let mut player = Sequencer::new(&path, 44_100, false).unwrap();
        player.track_visual_events(Rc::clone(&pending));
        let mut audible = false;
        while let Some(block) = player.render().unwrap() {
            audible |= block.frames().iter().any(|frame| frame[0].abs() > 0.01);
            flush_visual_events(&control, &pending, player.take_visual_overflow()).unwrap();
        }
        let playback = control
            .visualizer
            .lock()
            .unwrap()
            .snapshot(0, 44_100, RollMode::Incoming);
        let normalize = |notes: Vec<crate::visualizer::Note>| {
            notes
                .into_iter()
                .map(|n| (n.chip, n.instance, n.channel, n.pitch, n.start, n.end))
                .collect::<Vec<_>>()
        };
        assert!(audible);
        let notes = normalize(playback);
        assert_eq!(normalize(preview), notes);
        assert_eq!(
            notes,
            [(crate::visualizer::YMF271_INDEX, 0, 24, 69, 0, Some(4_410))]
        );
    }

    #[test]
    fn vsu_playback_and_piano_roll_match_preview() {
        use soundlog::chip::VsuSpec;
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vsu.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Vsu, Instance::Primary, 5_000_000);
        for offset in 0..32 {
            builder.add_chip_write(Instance::Primary, VsuSpec { offset, value: 63 });
        }
        for channel in [0, 5] {
            let base = 0x100 + channel * 0x10;
            for (offset, value) in [(1, 0xff), (2, 0xa0), (3, 7), (4, 0xf0), (0, 0x80)] {
                builder.add_chip_write(
                    Instance::Primary,
                    VsuSpec {
                        offset: base + offset,
                        value,
                    },
                );
            }
        }
        builder.add_vgm_command(WaitSamples(4_410));
        builder.add_chip_write(
            Instance::Primary,
            VsuSpec {
                offset: 0x160,
                value: 1,
            },
        );
        builder.add_vgm_command(WaitSamples(100));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let preview_control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        run_preview(
            &path,
            44_100,
            false,
            &preview_control,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        let preview =
            preview_control
                .preview
                .lock()
                .unwrap()
                .roll
                .snapshot(0, 44_100, RollMode::Incoming);
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let pending = Rc::new(RefCell::new(Vec::new()));
        let mut player = Sequencer::new(&path, 44_100, false).unwrap();
        player.track_visual_events(Rc::clone(&pending));
        let mut audible = false;
        while let Some(block) = player.render().unwrap() {
            audible |= block.frames().iter().any(|frame| frame[0].abs() > 0.01);
            flush_visual_events(&control, &pending, player.take_visual_overflow()).unwrap();
        }
        let playback = control
            .visualizer
            .lock()
            .unwrap()
            .snapshot(0, 44_100, RollMode::Incoming);
        let normalize = |notes: Vec<crate::visualizer::Note>| {
            notes
                .into_iter()
                .map(|n| (n.chip, n.instance, n.channel, n.pitch, n.start, n.end))
                .collect::<Vec<_>>()
        };
        assert!(audible);
        let notes = normalize(playback);
        assert_eq!(normalize(preview), notes);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, crate::visualizer::VSU_INDEX);
        assert_eq!(notes[0].2, 0);
        assert_eq!(notes[0].5, Some(4_410));
    }

    #[test]
    fn wonderswan_speaker_playback_and_piano_roll_match_preview() {
        use soundlog::chip::{WonderSwanRegSpec, WonderSwanSpec};
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wonderswan.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::WonderSwan, Instance::Primary, 3_072_000);
        for offset in 0..64 {
            builder.add_chip_write(
                Instance::Primary,
                WonderSwanSpec {
                    offset,
                    value: 0xff,
                },
            );
        }
        for channel in 0..4 {
            for (register, value) in [
                (channel * 2, 0x26),
                (channel * 2 + 1, 7),
                (0x08 + channel, 0xff),
            ] {
                builder.add_chip_write(Instance::Primary, WonderSwanRegSpec { register, value });
            }
        }
        for (register, value) in [(0x11, 7), (0x10, 0x8f)] {
            builder.add_chip_write(Instance::Primary, WonderSwanRegSpec { register, value });
        }
        builder.add_vgm_command(WaitSamples(4_410));
        builder.add_chip_write(
            Instance::Primary,
            WonderSwanRegSpec {
                register: 0x10,
                value: 0,
            },
        );
        builder.add_vgm_command(WaitSamples(100));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let preview_control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        run_preview(
            &path,
            44_100,
            false,
            &preview_control,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        let preview_notes =
            preview_control
                .preview
                .lock()
                .unwrap()
                .roll
                .snapshot(0, 44_100, RollMode::Incoming);

        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let pending = Rc::new(RefCell::new(Vec::new()));
        let mut player = Sequencer::new(&path, 44_100, false).unwrap();
        player.track_visual_events(Rc::clone(&pending));
        let mut audible = false;
        while let Some(block) = player.render().unwrap() {
            audible |= block.frames().iter().any(|frame| frame[0].abs() > 0.01);
            flush_visual_events(&control, &pending, player.take_visual_overflow()).unwrap();
        }
        assert!(audible);
        let playback_notes =
            control
                .visualizer
                .lock()
                .unwrap()
                .snapshot(0, 44_100, RollMode::Incoming);
        let normalize = |notes: Vec<crate::visualizer::Note>| {
            let mut notes: Vec<_> = notes
                .into_iter()
                .map(|n| (n.chip, n.instance, n.channel, n.pitch, n.start, n.end))
                .collect();
            notes.sort();
            notes
        };
        let actual = normalize(playback_notes);
        assert_eq!(normalize(preview_notes), actual);
        assert_eq!(actual.len(), 3);
        for (index, note) in actual.iter().enumerate() {
            assert_eq!(
                *note,
                (
                    crate::visualizer::WONDERSWAN_INDEX,
                    0,
                    index as u8,
                    69,
                    0,
                    Some(4_410)
                )
            );
        }
    }

    #[test]
    fn sn76489_preview_and_playback_track_tones_per_instance() {
        use soundlog::chip::{GameGearPsgSpec, PsgSpec};
        use soundlog::vgm::command::WaitSamples;
        use soundlog::vgm::header::{ChipClock, ChipId, VgmExtraHeader};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("psg.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        for instance in [Instance::Primary, Instance::Secondary] {
            builder.register_chip(Chip::Sn76489, instance, 3_579_545);
        }
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Sn76489, 1_789_772)],
            ..Default::default()
        });
        for (instance, channel) in [
            (Instance::Primary, 0),
            (Instance::Primary, 1),
            (Instance::Primary, 2),
            (Instance::Secondary, 0),
        ] {
            for value in [0x80 | (channel << 5), 0x0f, 0x90 | (channel << 5)] {
                builder.add_chip_write(instance, PsgSpec { value });
            }
        }
        builder.add_chip_write(Instance::Primary, PsgSpec { value: 0xe0 });
        builder.add_chip_write(Instance::Primary, PsgSpec { value: 0xf0 });
        builder.add_vgm_command(WaitSamples(4_410));
        builder.add_chip_write(Instance::Primary, GameGearPsgSpec { value: 0x9f });
        for (instance, channel) in [
            (Instance::Primary, 0),
            (Instance::Primary, 1),
            (Instance::Primary, 2),
            (Instance::Secondary, 0),
        ] {
            builder.add_chip_write(
                instance,
                PsgSpec {
                    value: 0x8f | (channel << 5),
                },
            );
        }
        builder.add_vgm_command(WaitSamples(4_410));
        for (instance, channel) in [
            (Instance::Primary, 0),
            (Instance::Primary, 1),
            (Instance::Primary, 2),
            (Instance::Secondary, 0),
        ] {
            builder.add_chip_write(
                instance,
                PsgSpec {
                    value: 0x9f | (channel << 5),
                },
            );
        }
        builder.add_vgm_command(WaitSamples(100));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let preview_control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        run_preview(
            &path,
            44_100,
            false,
            &preview_control,
            &AtomicBool::new(false),
            None,
        )
        .unwrap();
        let mut preview = preview_control.preview.lock().unwrap();
        let mut preview_notes = preview.roll.snapshot(0, 44_100, RollMode::Incoming);
        drop(preview);

        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let pending = Rc::new(RefCell::new(Vec::new()));
        let mut player = Sequencer::new(&path, 44_100, false).unwrap();
        player.track_visual_events(Rc::clone(&pending));
        while player.render().unwrap().is_some() {
            flush_visual_events(&control, &pending, player.take_visual_overflow()).unwrap();
        }
        let mut playback_notes =
            control
                .visualizer
                .lock()
                .unwrap()
                .snapshot(0, 44_100, RollMode::Incoming);
        let key = |note: &crate::visualizer::Note| (note.instance, note.channel, note.start);
        preview_notes.sort_by_key(key);
        playback_notes.sort_by_key(key);
        assert_eq!(preview_notes.len(), 8);
        assert_eq!(
            preview_notes
                .iter()
                .map(|n| (n.chip, n.instance, n.channel, n.pitch, n.start, n.end))
                .collect::<Vec<_>>(),
            playback_notes
                .iter()
                .map(|n| (n.chip, n.instance, n.channel, n.pitch, n.start, n.end))
                .collect::<Vec<_>>()
        );
        for note in preview_notes {
            assert_eq!(note.chip, crate::visualizer::SN76489_INDEX);
            assert!(note.channel < 3);
            assert_eq!(
                note.pitch,
                if note.instance == 0 {
                    if note.start == 0 { 70 } else { 69 }
                } else if note.start == 0 {
                    58
                } else {
                    57
                }
            );
            assert_eq!(
                (note.start, note.end),
                if note.start == 0 {
                    (0, Some(4_410))
                } else {
                    (4_410, Some(8_820))
                }
            );
        }
    }

    #[test]
    fn sn76489_preview_and_playback_honor_header_frequency_flags() {
        use soundlog::chip::PsgSpec;
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        for (zero_is_1024, divider_8, expected_pitch) in [
            (false, true, None),
            (true, true, Some(45)),
            (true, false, Some(81)),
        ] {
            let path = dir.path().join(format!("{zero_is_1024}-{divider_8}.vgm"));
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
            for value in [0x80, 0x00, 0x90] {
                builder.add_chip_write(Instance::Primary, PsgSpec { value });
            }
            builder.add_vgm_command(WaitSamples(4_410));
            builder.add_chip_write(Instance::Primary, PsgSpec { value: 0x9f });
            builder.add_vgm_command(WaitSamples(100));
            let mut document = builder.finalize();
            document.header.sn76489_flags.frequency_0_is_400 = zero_is_1024;
            document.header.sn76489_flags.clock_divider_8 = divider_8;
            std::fs::write(&path, Vec::<u8>::try_from(document).unwrap()).unwrap();

            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            run_preview(
                &path,
                44_100,
                false,
                &control,
                &AtomicBool::new(false),
                None,
            )
            .unwrap();
            let notes =
                control
                    .preview
                    .lock()
                    .unwrap()
                    .roll
                    .snapshot(0, 44_100, RollMode::Incoming);
            assert_eq!(notes.first().map(|note| note.pitch), expected_pitch);

            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            let pending = Rc::new(RefCell::new(Vec::new()));
            let mut player = Sequencer::new(&path, 44_100, false).unwrap();
            let mut plain = Sequencer::new(&path, 44_100, false).unwrap();
            player.track_visual_events(Rc::clone(&pending));
            loop {
                let tracked = player.render().unwrap();
                let untracked = plain.render().unwrap();
                assert_eq!(
                    tracked.as_ref().map(|block| block.frames()),
                    untracked.as_ref().map(|block| block.frames())
                );
                flush_visual_events(&control, &pending, player.take_visual_overflow()).unwrap();
                if tracked.is_none() {
                    break;
                }
            }
            let notes = control
                .visualizer
                .lock()
                .unwrap()
                .snapshot(0, 44_100, RollMode::Incoming);
            assert_eq!(notes.first().map(|note| note.pitch), expected_pitch);
        }
    }

    #[test]
    fn sn76489_hardware_writes_produce_piano_notes() {
        use chipstream_ndsif::NdsifSn76489;
        use ndsif_transport::{NdsifPsgEvent, NdsifRegisterEvent, NdsifTransport};
        use soundlog::chip::PsgSpec;
        use soundlog::vgm::command::WaitSamples;

        #[derive(Default)]
        struct Recorder(Vec<NdsifPsgEvent>);
        impl NdsifTransport for Recorder {
            fn configure_chip(&mut self, _: ndsif::WriteId, _: u8, _: u32) -> Result<(), String> {
                Ok(())
            }
            fn schedule_psg_write(&mut self, event: NdsifPsgEvent) -> Result<(), String> {
                self.0.push(event);
                Ok(())
            }
            fn schedule_register_write(&mut self, _: NdsifRegisterEvent) -> Result<(), String> {
                Err("unexpected register write".into())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hardware.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
        for value in [0x8e, 0x0f, 0x90] {
            builder.add_chip_write(Instance::Primary, PsgSpec { value });
        }
        builder.add_vgm_command(WaitSamples(4_410));
        builder.add_chip_write(Instance::Primary, PsgSpec { value: 0x9f });
        builder.add_vgm_command(WaitSamples(100));
        std::fs::write(&path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let transport = Rc::new(RefCell::new(Recorder::default()));
        let mut factories = ChipFactoryRegistry::new();
        let target = Rc::clone(&transport);
        factories.register(Chip::Sn76489, move |config| {
            Ok(Box::new(NdsifSn76489::with_target_instance(
                config,
                Instance::Secondary,
                Rc::clone(&target),
            )?))
        });
        let mut player = Sequencer::with_factories(&path, 44_100, false, factories).unwrap();
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let pending = Rc::new(RefCell::new(Vec::new()));
        player.track_visual_events(Rc::clone(&pending));
        while player.render().unwrap().is_some() {
            flush_visual_events(&control, &pending, player.take_visual_overflow()).unwrap();
        }
        let notes = control
            .visualizer
            .lock()
            .unwrap()
            .snapshot(0, 44_100, RollMode::Incoming);
        assert_eq!(notes.len(), 1);
        assert_eq!(
            (
                notes[0].chip,
                notes[0].instance,
                notes[0].channel,
                notes[0].pitch
            ),
            (crate::visualizer::SN76489_INDEX, 0, 0, 69)
        );
        assert!(notes[0].end.is_some());
        assert_eq!(
            transport
                .borrow()
                .0
                .iter()
                .map(|event| event.value)
                .collect::<Vec<_>>(),
            vec![0x8e, 0x0f, 0x90, 0x9f]
        );
    }

    #[test]
    fn finite_preview_matches_playback_duration() {
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("finite.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.add_vgm_command(WaitSamples(1_000));
        builder.set_loop_index(1);
        builder.add_vgm_command(WaitSamples(3_000));
        std::fs::write(&vgm, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let mdx = dir.path().join("finite.mdx");
        std::fs::write(
            &mdx,
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mdx_fm_loop.pdx"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx"),
        )
        .unwrap();

        for settings in [
            PlaybackSettings::default(),
            PlaybackSettings {
                loop_count: 3,
                fadeout_millis: 1000,
                start_delay_millis: 0,
            },
            PlaybackSettings {
                loop_count: 1,
                fadeout_millis: 0,
                start_delay_millis: 0,
            },
        ] {
            for rate in [8_000, 44_100, 48_000] {
                for path in [&vgm, &mdx] {
                    let mut player = Sequencer::create(
                        path,
                        rate,
                        false,
                        ChipFactoryRegistry::new(),
                        None,
                        settings,
                    )
                    .unwrap();
                    let mut expected = 0_u64;
                    while let Some(block) = player.render().unwrap() {
                        expected += block.frames().len() as u64;
                        assert!(expected < u64::from(rate) * 300);
                    }
                    if rate == VGM_SAMPLE_RATE {
                        assert_eq!(
                            measure_duration(path, false, settings).unwrap(),
                            PlaybackDuration::Finite(expected as u32)
                        );
                    }
                    let mut control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
                    control.settings = settings;
                    control
                        .visual_clock
                        .publish(u64::from(rate) * 300, 1, Instant::now())
                        .unwrap();
                    run_preview(path, rate, false, &control, &AtomicBool::new(false), None)
                        .unwrap();
                    let preview = control.preview.lock().unwrap();
                    assert!(preview.done);
                    assert_eq!(
                        preview.scanned,
                        expected,
                        "{} at {rate} Hz with {settings:?}",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn duration_scan_handles_natural_end_and_unbounded_vgm() {
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let finite = dir.path().join("finite.vgm");
        let looped = dir.path().join("looped.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.add_vgm_command(WaitSamples(1_000));
        std::fs::write(&finite, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.set_loop_index(0);
        builder.add_vgm_command(WaitSamples(1_000));
        std::fs::write(&looped, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let settings = PlaybackSettings::default();
        assert_eq!(
            measure_duration(&finite, true, settings).unwrap(),
            PlaybackDuration::Finite(1_000)
        );
        assert_eq!(
            measure_duration(&looped, true, settings).unwrap(),
            PlaybackDuration::Unbounded
        );
        assert!(measure_duration(&dir.path().join("missing.vgm"), false, settings).is_err());
    }

    #[test]
    fn preview_errors_do_not_cancel_playback() {
        let control = Arc::new(PlaybackControl::new(Arc::new(NdsifOutputGain::new())));
        let worker = PreviewWorker::start(
            Path::new("/nonexistent/nddrv-preview.vgm"),
            8_000,
            false,
            &control,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if control.preview.lock().unwrap().error.is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "preview error not reported");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!control.cancel.load(Ordering::Acquire));
        drop(worker);
    }

    #[test]
    fn short_mdx_schedules_hardware_fade_during_prebuffer() {
        use soundlog::mdx::command::{MdxCommand, MdxRelativeOffset, MdxRest};

        let dir = tempfile::tempdir().unwrap();
        let mdx = dir.path().join("short.mdx");
        let mut builder = soundlog::mdx::document::MdxBuilder::new();
        builder
            .add_mdx_command(0, MdxRest { ticks: 1 })
            .add_mdx_command(
                0,
                MdxCommand::EndOfTrackLoop(MdxRelativeOffset {
                    opcode: 0xf1,
                    offset: -4,
                }),
            );
        let package = MdxPackage {
            mdx: builder.finalize().unwrap(),
            pdx: None,
        };
        std::fs::write(&mdx, package.to_mdx_bytes().unwrap()).unwrap();

        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let timeline = Arc::new(NdsifHostTimeline::pending());
        assert!(control.hardware_timeline.set(Arc::clone(&timeline)).is_ok());
        let mut player = Sequencer::new(&mdx, 44_100, false).unwrap();
        let mut scheduled = false;
        for _ in 0..4 {
            assert!(player.render().unwrap().is_some());
            player
                .schedule_hardware_fade(&control, 44_100, &mut scheduled)
                .unwrap();
        }
        assert!(scheduled);
        assert!(player.fade_start_frame().unwrap() < 4 * CHUNK_FRAMES);
        assert!(
            timeline
                .schedule_output_fade(0, 44_100, Duration::from_secs(2))
                .is_err()
        );
    }

    #[test]
    fn short_vgm_schedules_hardware_fade_during_prebuffer() {
        use soundlog::vgm::command::WaitSamples;

        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("short.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.set_loop_index(0);
        builder.add_vgm_command(WaitSamples(100));
        std::fs::write(&vgm, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
        let timeline = Arc::new(NdsifHostTimeline::pending());
        control
            .hardware_timeline
            .set(Arc::clone(&timeline))
            .unwrap_or_else(|_| panic!("timeline already set"));
        let mut player = Sequencer::new(&vgm, 44_100, false).unwrap();
        let mut scheduled = false;
        for _ in 0..4 {
            player.render().unwrap().unwrap();
            player
                .schedule_hardware_fade(&control, 44_100, &mut scheduled)
                .unwrap();
        }
        assert!(scheduled);
        assert_eq!(player.fade_start_frame(), Some(200));
        assert!(
            timeline
                .schedule_output_fade(0, 44_100, Duration::from_secs(2))
                .is_err()
        );

        let no_loop = dir.path().join("no-loop.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.add_vgm_command(WaitSamples(100));
        std::fs::write(&no_loop, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        for (path, looped) in [(&vgm, true), (&no_loop, false)] {
            let control = PlaybackControl::new(Arc::new(NdsifOutputGain::new()));
            let timeline = Arc::new(NdsifHostTimeline::pending());
            assert!(control.hardware_timeline.set(Arc::clone(&timeline)).is_ok());
            let mut player = Sequencer::new(path, 44_100, looped).unwrap();
            let mut scheduled = false;
            for _ in 0..4 {
                if player.render().unwrap().is_none() {
                    break;
                }
                player
                    .schedule_hardware_fade(&control, 44_100, &mut scheduled)
                    .unwrap();
            }
            assert!(!scheduled);
            assert!(
                timeline
                    .schedule_output_fade(0, 44_100, Duration::from_secs(2))
                    .is_ok()
            );
        }
    }

    #[test]
    fn sequencers_render_vgm_and_mdx() {
        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("song.vgm");
        std::fs::write(
            &vgm,
            include_bytes!("../../soundlog/assets/vgm/ym2612_a4.vgm"),
        )
        .unwrap();
        let mdx = dir.path().join("song.mdx");
        std::fs::write(
            &mdx,
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mdx_fm_loop.pdx"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx"),
        )
        .unwrap();
        for path in [vgm, mdx] {
            let mut sequencer = Sequencer::new(&path, 44_100, false).unwrap();
            let block = sequencer.render().unwrap().expect("expected PCM");
            assert!(!block.frames().is_empty());
            assert!(
                block
                    .frames()
                    .iter()
                    .flatten()
                    .all(|sample| sample.is_finite())
            );
        }
    }

    #[test]
    fn sequencers_use_supplied_factories_and_propagate_errors() {
        use chipstream::chip::ChipError;
        use chipstream::sequencer::Chip;

        let dir = tempfile::tempdir().unwrap();
        let vgm = dir.path().join("song.vgm");
        std::fs::write(
            &vgm,
            include_bytes!("../../soundlog/assets/vgm/ym2612_a4.vgm"),
        )
        .unwrap();
        let mdx = dir.path().join("song.mdx");
        std::fs::write(
            &mdx,
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mdx_fm_loop.pdx"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.pdx"),
        )
        .unwrap();
        for (path, chip) in [(vgm, Chip::Ym2612), (mdx, Chip::Ym2151)] {
            let mut factories = ChipFactoryRegistry::new();
            factories.register_optional(chip.clone(), move |_| {
                Err(ChipError::External {
                    chip: chip.clone(),
                    message: "injected factory failure".into(),
                })
            });
            let error = match Sequencer::with_factories(&path, 44_100, false, factories) {
                Ok(_) => panic!("{} unexpectedly used emulation", path.display()),
                Err(error) => error,
            };
            assert!(format!("{error:#}").contains("injected factory failure"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn routed_render_records_before_device_io_and_returns_the_connection() {
        run_recorded_routing(false);
    }

    #[cfg(unix)]
    #[test]
    fn recorded_device_error_stops_replay_and_returns_the_connection() {
        run_recorded_routing(true);
    }

    #[cfg(unix)]
    fn run_recorded_routing(reject_clock: bool) {
        use crate::device::{DeviceEvent, DeviceService};
        use crate::routing::Device;
        use chipstream::sequencer::{Chip, Instance};
        use chipstream_ndsif::create_routed_transport_factories;
        use ndsif::{Capabilities, Decoder, Reply, Request, Response};
        use ndsif_transport::NdsifRecordingTransport;
        use serialport::SerialPort;
        use soundlog::chip::Ym2151Spec;
        use soundlog::vgm::{VgmBuilder, command::WaitSamples};
        use std::cell::RefCell;
        use std::io::{Read, Write};
        use std::num::NonZeroUsize;
        use std::rc::Rc;

        let (mut fake_device, port) = serialport::TTYPort::pair().unwrap();
        let path = port.name().unwrap();
        fake_device.set_timeout(Duration::from_secs(2)).unwrap();
        let (release_device, wait_for_release) = mpsc::channel();
        let (device_started, device_started_rx) = mpsc::channel();
        let device_worker = thread::spawn(move || {
            let mut decoder = Decoder::new();
            for index in 0..if reject_clock { 5 } else { 6 } {
                let mut frame = None;
                while frame.is_none() {
                    let mut byte = [0];
                    fake_device.read_exact(&mut byte).unwrap();
                    decoder.push(&byte, |result| frame = Some(result.unwrap()));
                }
                let frame = frame.unwrap();
                if index == 3 {
                    device_started.send(()).unwrap();
                }
                let reply = match (index, Request::decode(&frame).unwrap()) {
                    (0, Request::Ping(data)) => Some(Reply::Ping(data)),
                    (1, Request::GetCapabilities { offset: 0 }) => {
                        let entries = &[0x54, 0, 0, 4, 2, 0, 0, 0, 0];
                        Some(Reply::Capabilities(
                            Capabilities::new(256, 0, 0, 0, u16::MAX, entries).unwrap(),
                        ))
                    }
                    (2, Request::GetInfo) => Some(Reply::Info(ndsif::DeviceInfo {
                        model: "Test NanoDrive",
                        firmware: "test",
                    })),
                    (3, Request::SetChipClock { hz: 4_000_000, .. }) => Some(if reject_clock {
                        Reply::Rejected
                    } else {
                        Reply::Complete
                    }),
                    (4, Request::WriteRegisters { writes, .. }) if !reject_clock => {
                        assert_eq!(writes.as_bytes(), &[0x20, 0xc7]);
                        None
                    }
                    (4, Request::Reset) if reject_clock => Some(Reply::Complete),
                    (5, Request::Reset) => Some(Reply::Complete),
                    (_, request) => panic!("unexpected request {index}: {request:?}"),
                };
                if let Some(reply) = reply {
                    let response = Response::for_request(&frame, reply)
                        .unwrap()
                        .to_frame()
                        .unwrap()
                        .encode();
                    fake_device.write_all(response.as_bytes()).unwrap();
                }
            }
            wait_for_release.recv().unwrap();
        });

        let device = Device {
            id: 7,
            name: "Test NanoDrive".into(),
            port: path,
            baud_rate: crate::device::BAUD_RATE,
        };
        let service = DeviceService::new();
        service.connect(device.clone()).unwrap();
        let capabilities = match service.events.recv_timeout(Duration::from_secs(2)).unwrap() {
            DeviceEvent::Connected(7, _, capabilities) => capabilities,
            _ => panic!("expected connected device"),
        };
        let mut routing = crate::routing::SessionRouting::default();
        routing.refresh(
            std::slice::from_ref(&device),
            &std::collections::HashMap::from([(7, capabilities)]),
        );
        let plan = routing
            .playback_plan(&[device], VgmSettings::default())
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.vgm");
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        builder.add_chip_write(
            Instance::Primary,
            Ym2151Spec {
                register: 0x20,
                value: 0xc7,
            },
        );
        builder.add_vgm_command(WaitSamples(441));
        std::fs::write(&song, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();

        let handle = service.playback_handle();
        thread::spawn(move || {
            let lease = handle.acquire(plan.device_ids).unwrap();
            let recorder = Rc::new(RefCell::new(NdsifRecordingTransport::new(
                &lease.devices()[0].1.lock().unwrap(),
                NonZeroUsize::new(4096).unwrap(),
            )));
            let factories =
                create_routed_transport_factories(std::slice::from_ref(&recorder), &plan.routes)
                    .unwrap();
            let mut sequencer = Sequencer::with_factories(&song, 44_100, false, factories).unwrap();
            let mut batches = Vec::new();
            loop {
                let block = sequencer.render().unwrap();
                let batch = recorder.borrow_mut().take_batch().unwrap();
                if !batch.is_empty() {
                    batches.push(batch);
                }
                if block.is_none() {
                    break;
                }
            }
            drop(sequencer);
            assert!(
                device_started_rx
                    .recv_timeout(Duration::from_millis(100))
                    .is_err(),
                "rendering must not send commands to the device"
            );
            let mut error = None;
            for batch in batches {
                if let Err(failure) = batch.replay(&mut *lease.devices()[0].1.lock().unwrap()) {
                    error = Some(failure);
                    break;
                }
            }
            if reject_clock {
                let error = error.expect("a rejected clock must stop replay");
                assert_eq!(error.index, 0);
                assert!(error.message.contains("rejected"));
            } else {
                assert!(error.is_none());
            }
            device_started_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap();
            lease.release().unwrap();
        })
        .join()
        .unwrap();
        release_device.send(()).unwrap();
        device_worker.join().unwrap();
        drop(port);
    }

    #[test]
    fn pdx_lookup_reports_missing_and_ambiguous_files() {
        let dir = tempfile::tempdir().unwrap();
        let mdx = dir.path().join("song.mdx");
        assert!(resolve_pdx(&mdx, "sample").is_err());
        std::fs::write(dir.path().join("sample.PDX"), []).unwrap();
        assert_eq!(
            resolve_pdx(&mdx, "sample").unwrap(),
            dir.path().join("sample.PDX")
        );
        std::fs::write(dir.path().join("sample"), []).unwrap();
        assert!(resolve_pdx(&mdx, "sample").is_err());
    }
}
