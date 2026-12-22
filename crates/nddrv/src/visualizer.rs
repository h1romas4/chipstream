use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use chipstream::audio::NativeEffect;
use chipstream::chip::SampleRate;
use chipstream::sequencer::{Chip, NativeOutput};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use rustfft::{Fft, FftPlanner, num_complex::Complex};
use soundlog::chip::event::StateEvent;
use soundlog::vgm::command::Instance;

const MAX_NOTES: usize = 8192;
const SPECTRUM_FFT_SIZE: usize = 2048;
const SPECTRUM_BINS: usize = 56;
const SPECTRUM_MIN_HZ: f32 = 40.0;
const SPECTRUM_MAX_HZ: f32 = 16_000.0;
pub const WINDOW_SECONDS: u64 = 6;
pub const SN76489_INDEX: u8 = 13;
pub const AY8910_INDEX: u8 = SN76489_INDEX + 1;
pub const WONDERSWAN_INDEX: u8 = AY8910_INDEX + 1;
pub const VSU_INDEX: u8 = WONDERSWAN_INDEX + 1;
pub const SAA1099_INDEX: u8 = VSU_INDEX + 1;
pub const K051649_INDEX: u8 = SAA1099_INDEX + 1;
pub const HUC6280_INDEX: u8 = K051649_INDEX + 1;
pub const POKEY_INDEX: u8 = HUC6280_INDEX + 1;
pub const GB_DMG_INDEX: u8 = POKEY_INDEX + 1;
pub const NES_APU_INDEX: u8 = GB_DMG_INDEX + 1;
pub const YMF271_INDEX: u8 = NES_APU_INDEX + 1;
const NOTE_COLORS: [(u32, &str); 8] = [
    (0x50ccbdff, "Turquoise"),
    (0x6990ccff, "Blue"),
    (0xc283ccff, "Purple"),
    (0xccab70ff, "Amber"),
    (0x78cc9eff, "Green"),
    (0xcc7e9bff, "Rose"),
    (0xb2bb68ff, "Lime"),
    (0xc97a6cff, "Coral"),
];

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct SpectrumSource {
    chip: Chip,
    instance: u8,
    output: usize,
}

#[derive(Default)]
struct CapturedOutput {
    origin: f64,
    segments: VecDeque<CapturedSegment>,
}

struct CapturedSegment {
    start: f64,
    rate: SampleRate,
    first: usize,
    samples: VecDeque<f32>,
}

impl CapturedSegment {
    fn sample_rate(&self) -> f64 {
        f64::from(self.rate.numerator()) / f64::from(self.rate.denominator().get())
    }

    fn end(&self) -> f64 {
        self.start + (self.first + self.samples.len()) as f64 / self.sample_rate()
    }

    fn index_at(&self, time: f64) -> usize {
        ((time - self.start).max(0.0) * self.sample_rate()).floor() as usize
    }
}

impl CapturedOutput {
    fn prune(&mut self, time: f64) {
        while self.segments.len() > 1
            && self
                .segments
                .front()
                .is_some_and(|segment| segment.end() <= time)
        {
            self.segments.pop_front();
        }
        if let Some(segment) = self.segments.front_mut() {
            let keep_from = segment.index_at(time).saturating_sub(SPECTRUM_FFT_SIZE * 2);
            let remove = keep_from
                .saturating_sub(segment.first)
                .min(segment.samples.len());
            segment.samples.drain(..remove);
            segment.first += remove;
        }
    }

    fn window(&self, time: f64) -> Option<(f32, Vec<f32>)> {
        let segment = self
            .segments
            .iter()
            .rev()
            .find(|segment| segment.start <= time)?;
        let end = segment
            .index_at(time)
            .saturating_sub(segment.first)
            .min(segment.samples.len());
        let count = end.min(SPECTRUM_FFT_SIZE);
        let mut samples = vec![0.0; SPECTRUM_FFT_SIZE - count];
        samples.extend(segment.samples.range(end - count..end).copied());
        Some((segment.sample_rate() as f32, samples))
    }
}

#[derive(Clone, Default)]
pub(crate) struct SpectrumMonitor {
    outputs: Arc<Mutex<HashMap<SpectrumSource, CapturedOutput>>>,
    suspended: Arc<AtomicBool>,
}

pub(crate) struct SpectrumCapturePause(Arc<AtomicBool>);

impl Drop for SpectrumCapturePause {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl SpectrumMonitor {
    pub(crate) fn suspend(&self) -> SpectrumCapturePause {
        self.suspended.store(true, Ordering::Release);
        SpectrumCapturePause(Arc::clone(&self.suspended))
    }

    pub(crate) fn reset_at(&self, position: u64, rate: u32) -> Result<()> {
        if rate == 0 {
            return Err(anyhow!("PCM spectrum output rate is zero"));
        }
        let origin = position as f64 / f64::from(rate);
        let mut outputs = self
            .outputs
            .lock()
            .map_err(|_| anyhow!("PCM spectrum capture is unavailable"))?;
        for output in outputs.values_mut() {
            output.segments.clear();
            output.origin = origin;
        }
        Ok(())
    }

    pub(crate) fn tap(&self, chip: Chip, instance: Instance, output: usize) -> SpectrumTap {
        let source = SpectrumSource {
            chip,
            instance: instance as u8,
            output,
        };
        self.outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(source.clone())
            .or_default();
        SpectrumTap {
            source,
            outputs: Arc::clone(&self.outputs),
            suspended: Arc::clone(&self.suspended),
        }
    }

    pub(crate) fn prune(&self, position: u64, rate: u32) -> Result<()> {
        if rate == 0 {
            return Ok(());
        }
        let time = position as f64 / f64::from(rate);
        let mut outputs = self
            .outputs
            .lock()
            .map_err(|_| anyhow!("PCM spectrum capture is unavailable"))?;
        for output in outputs.values_mut() {
            output.prune(time);
        }
        Ok(())
    }

    pub(crate) fn spectrum(&self, position: u64, rate: u32) -> Result<Option<Vec<f32>>> {
        let captured = {
            let outputs = self
                .outputs
                .lock()
                .map_err(|_| anyhow!("PCM spectrum capture is unavailable"))?;
            if outputs.is_empty() {
                return Ok(None);
            }
            let time = if rate == 0 {
                0.0
            } else {
                position as f64 / f64::from(rate)
            };
            outputs
                .values()
                .filter_map(|output| output.window(time))
                .collect::<Vec<_>>()
        };
        let mut spectrum = vec![0.0_f32; SPECTRUM_BINS];
        if captured.is_empty() {
            return Ok(Some(spectrum));
        }
        let fft = spectrum_fft();
        for (sample_rate, samples) in captured {
            let max_frequency = (sample_rate * 0.5).min(SPECTRUM_MAX_HZ);
            if max_frequency <= SPECTRUM_MIN_HZ {
                continue;
            }
            let mut input = vec![Complex::default(); SPECTRUM_FFT_SIZE];
            for (index, sample) in samples.iter().enumerate() {
                let window =
                    0.5 - 0.5 * (TAU * index as f32 / (SPECTRUM_FFT_SIZE - 1) as f32).cos();
                input[index].re = sample * window;
            }
            fft.process(&mut input);
            let mut magnitudes = [None; SPECTRUM_BINS];
            let mut peak = 0.0_f32;
            for (index, value) in input
                .iter()
                .enumerate()
                .take(SPECTRUM_FFT_SIZE / 2 + 1)
                .skip(1)
            {
                let frequency = index as f32 * sample_rate / SPECTRUM_FFT_SIZE as f32;
                let bin = spectrum_bin(frequency, max_frequency);
                if let Some(bin) = bin {
                    let magnitude = value.norm();
                    magnitudes[bin] = Some(magnitudes[bin].unwrap_or(0.0_f32).max(magnitude));
                    peak = peak.max(magnitude);
                }
            }
            if peak <= f32::EPSILON || !interpolate_spectrum_gaps(&mut magnitudes) {
                continue;
            }
            for (target, magnitude) in spectrum.iter_mut().zip(magnitudes) {
                let relative = magnitude.expect("spectrum gaps were filled") / peak;
                *target = (*target)
                    .max(((20.0 * relative.max(0.001).log10() + 60.0) / 60.0).clamp(0.0, 1.0));
            }
        }
        Ok(Some(spectrum))
    }
}

pub(crate) struct SpectrumTap {
    source: SpectrumSource,
    outputs: Arc<Mutex<HashMap<SpectrumSource, CapturedOutput>>>,
    suspended: Arc<AtomicBool>,
}

impl Clone for SpectrumTap {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            outputs: Arc::clone(&self.outputs),
            suspended: Arc::clone(&self.suspended),
        }
    }
}

impl NativeEffect for SpectrumTap {
    fn process_native(
        &mut self,
        samples: &mut [f32],
        rate: SampleRate,
    ) -> Result<(), chipstream::audio::AudioError> {
        if rate.numerator() == 0 {
            return Err(chipstream::audio::AudioError::InvalidSampleRate);
        }
        if samples.is_empty() || self.suspended.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut outputs = self
            .outputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let output = outputs.entry(self.source.clone()).or_default();
        if output
            .segments
            .back()
            .is_none_or(|segment| segment.rate != rate)
        {
            let start = output
                .segments
                .back()
                .map_or(output.origin, CapturedSegment::end);
            output.segments.push_back(CapturedSegment {
                start,
                rate,
                first: 0,
                samples: VecDeque::new(),
            });
        }
        output
            .segments
            .back_mut()
            .expect("segment exists")
            .samples
            .extend(samples.iter().copied());
        Ok(())
    }
}

fn spectrum_fft() -> Arc<dyn Fft<f32>> {
    static FFT: std::sync::OnceLock<Arc<dyn Fft<f32>>> = std::sync::OnceLock::new();
    Arc::clone(FFT.get_or_init(|| FftPlanner::new().plan_fft_forward(SPECTRUM_FFT_SIZE)))
}

fn spectrum_bin(frequency: f32, max_frequency: f32) -> Option<usize> {
    if !(SPECTRUM_MIN_HZ..=max_frequency).contains(&frequency) {
        return None;
    }
    let scale = (frequency / SPECTRUM_MIN_HZ).ln() / (max_frequency / SPECTRUM_MIN_HZ).ln();
    Some(((scale * SPECTRUM_BINS as f32) as usize).min(SPECTRUM_BINS - 1))
}

fn interpolate_spectrum_gaps(magnitudes: &mut [Option<f32>]) -> bool {
    let Some(first) = magnitudes.iter().position(Option::is_some) else {
        return false;
    };
    let first_value = magnitudes[first];
    magnitudes[..first].fill(first_value);
    let mut previous = first;
    for next in first + 1..magnitudes.len() {
        if let Some(value) = magnitudes[next] {
            let start = magnitudes[previous].expect("previous magnitude exists");
            for index in previous + 1..next {
                let fraction = (index - previous) as f32 / (next - previous) as f32;
                magnitudes[index] = Some(start + (value - start) * fraction);
            }
            previous = next;
        }
    }
    let last = magnitudes[previous];
    magnitudes[previous + 1..].fill(last);
    true
}

pub(crate) fn is_pcm_spectrum_output(chip: &Chip, output: NativeOutput) -> bool {
    if *chip == Chip::Ymf278b {
        return matches!(output, NativeOutput::Unmixed(0..=3));
    }
    matches!(
        chip,
        Chip::SegaPcm
            | Chip::Rf5c68
            | Chip::Rf5c164
            | Chip::Ymz280b
            | Chip::Pwm
            | Chip::MultiPcm
            | Chip::Upd7759
            | Chip::Okim6258
            | Chip::Okim6295
            | Chip::K054539
            | Chip::C140
            | Chip::K053260
            | Chip::Qsound
            | Chip::Es5503
            | Chip::Es5505
            | Chip::Es5506U8
            | Chip::Es5506U16
            | Chip::X1010
            | Chip::C352
            | Chip::Ga20
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RollMode {
    #[default]
    Incoming,
    Trail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Voice {
    chip: u8,
    instance: u8,
    channel: u8,
}

#[derive(Clone, Debug)]
pub struct Note {
    pub pitch: u8,
    pub chip: u8,
    pub instance: u8,
    pub channel: u8,
    pub start: u64,
    pub end: Option<u64>,
}

#[derive(Default)]
pub struct Snapshot {
    pub position: u64,
    pub rate: u32,
    pub notes: Vec<Note>,
    pub spectrum: Option<Vec<f32>>,
    pub scanned: u64,
    pub incomplete: bool,
    pub started: bool,
    pub preparing: bool,
    pub scanning: bool,
    pub leading_silence: u64,
}

impl Snapshot {
    pub fn with_leading_silence(mut self, frames: u64) -> Self {
        self.leading_silence = frames;
        self.scanned = self.scanned.saturating_add(frames);
        for note in &mut self.notes {
            note.start = note.start.saturating_add(frames);
            note.end = note.end.map(|end| end.saturating_add(frames));
        }
        self
    }
}

#[derive(Clone, Default)]
pub struct PianoRoll {
    active: HashMap<Voice, Note>,
    finished: VecDeque<Note>,
    incomplete: bool,
}

impl PianoRoll {
    pub fn apply(&mut self, chip: u8, instance: Instance, frame: usize, events: Vec<StateEvent>) {
        let frame = frame as u64;
        for event in events {
            let channel = match &event {
                StateEvent::KeyOn { channel, .. }
                | StateEvent::KeyOff { channel }
                | StateEvent::ToneChange { channel, .. } => *channel,
            };
            if (chip == VSU_INDEX && channel == 5)
                || (chip == GB_DMG_INDEX && channel == 3)
                || (chip == NES_APU_INDEX && (channel == 3 || channel == 4))
            {
                continue;
            }
            let voice = Voice {
                chip,
                instance: instance as u8,
                channel,
            };
            match event {
                StateEvent::KeyOff { .. } => self.end(voice, frame),
                StateEvent::KeyOn { tone, .. } => {
                    self.end(voice, frame);
                    if let Some(pitch) = tone.freq_hz.and_then(frequency_to_pitch) {
                        self.begin(voice, pitch, frame);
                    }
                }
                StateEvent::ToneChange { tone, .. } => {
                    let pitch = tone.freq_hz.and_then(frequency_to_pitch);
                    if self.active.get(&voice).map(|note| note.pitch) != pitch {
                        self.end(voice, frame);
                        if let Some(pitch) = pitch {
                            self.begin(voice, pitch, frame);
                        }
                    }
                }
            }
        }
    }

    fn begin(&mut self, voice: Voice, pitch: u8, frame: u64) {
        self.active.insert(
            voice,
            Note {
                pitch,
                chip: voice.chip,
                instance: voice.instance,
                channel: voice.channel,
                start: frame,
                end: None,
            },
        );
    }

    fn end(&mut self, voice: Voice, frame: u64) {
        if let Some(mut note) = self.active.remove(&voice) {
            note.end = Some(frame.max(note.start));
            self.finished.push_back(note);
            while self.finished.len() > MAX_NOTES {
                self.finished.pop_front();
                self.incomplete = true;
            }
        }
    }

    pub fn report_overflow(&mut self) {
        self.active.clear();
        self.finished.clear();
        self.incomplete = true;
    }

    pub fn incomplete(&self) -> bool {
        self.incomplete
    }

    pub fn finish(&mut self, frame: u64) {
        let voices: Vec<_> = self.active.keys().copied().collect();
        for voice in voices {
            self.end(voice, frame);
        }
    }

    pub fn prune(&mut self, position: u64, rate: u32) {
        let cutoff = position.saturating_sub(u64::from(rate) * WINDOW_SECONDS);
        self.finished
            .retain(|note| note.end.is_some_and(|end| end >= cutoff));
    }

    pub fn snapshot(&mut self, position: u64, rate: u32, mode: RollMode) -> Vec<Note> {
        let window = u64::from(rate) * WINDOW_SECONDS;
        let cutoff = position.saturating_sub(window);
        let limit = match mode {
            RollMode::Incoming => position.saturating_add(window),
            RollMode::Trail => position,
        };
        self.prune(position, rate);
        self.finished
            .iter()
            .chain(self.active.values())
            .filter(|note| {
                note.start <= limit
                    && note.end.is_none_or(|end| {
                        end >= if mode == RollMode::Incoming {
                            position
                        } else {
                            cutoff
                        }
                    })
            })
            .cloned()
            .collect()
    }
}

fn frequency_to_pitch(frequency: f32) -> Option<u8> {
    if !frequency.is_finite() || frequency <= 0.0 {
        return None;
    }
    let pitch = 69.0 + 12.0 * (frequency / 440.0).log2();
    if !(0.0..=127.0).contains(&pitch) {
        return None;
    }
    Some(pitch.round() as u8)
}

fn is_black(pitch: u8) -> bool {
    matches!(pitch % 12, 1 | 3 | 6 | 8 | 10)
}

fn key_position(pitch: u8) -> Option<(f32, f32)> {
    if !(21..=108).contains(&pitch) {
        return None;
    }
    let before = (21..pitch).filter(|pitch| !is_black(*pitch)).count() as f32;
    let black = is_black(pitch);
    Some((
        (before + if black { 0.0 } else { 0.5 }) / 52.0,
        if black { 0.60 / 52.0 } else { 0.90 / 52.0 },
    ))
}

pub fn source_color_index(chip: u8, instance: u8) -> u8 {
    if chip >= SN76489_INDEX {
        2 * chip + instance
    } else {
        chip + instance * SN76489_INDEX
    }
}

pub fn tracked_chip(chip: &chipstream::sequencer::Chip) -> Option<(u8, u8)> {
    if matches!(chip, chipstream::sequencer::Chip::Sn76489) {
        Some((SN76489_INDEX, 4))
    } else if matches!(chip, chipstream::sequencer::Chip::Ay8910) {
        Some((AY8910_INDEX, 3))
    } else if matches!(chip, chipstream::sequencer::Chip::WonderSwan) {
        Some((WONDERSWAN_INDEX, 4))
    } else if matches!(chip, chipstream::sequencer::Chip::Vsu) {
        Some((VSU_INDEX, 6))
    } else if matches!(chip, chipstream::sequencer::Chip::Saa1099) {
        Some((SAA1099_INDEX, 6))
    } else if matches!(chip, chipstream::sequencer::Chip::K051649) {
        Some((K051649_INDEX, 5))
    } else if matches!(chip, chipstream::sequencer::Chip::Huc6280) {
        Some((HUC6280_INDEX, 6))
    } else if matches!(chip, chipstream::sequencer::Chip::Pokey) {
        Some((POKEY_INDEX, 4))
    } else if matches!(chip, chipstream::sequencer::Chip::GbDmg) {
        Some((GB_DMG_INDEX, 4))
    } else if matches!(chip, chipstream::sequencer::Chip::NesApu) {
        Some((NES_APU_INDEX, 6))
    } else if matches!(chip, chipstream::sequencer::Chip::Ymf271) {
        Some((YMF271_INDEX, 48))
    } else {
        Some((
            crate::channel_mute::chip_index(chip)? as u8,
            crate::channel_mute::tracked_channels(chip)?,
        ))
    }
}

pub fn channel_color(source: u8, channel: u8) -> u32 {
    let ymf271_source = 2 * YMF271_INDEX;
    let index = if source >= ymf271_source {
        usize::from(ymf271_source) * 18
            + usize::from(source - ymf271_source) * 48
            + usize::from(channel)
    } else {
        usize::from(source) * 18 + usize::from(channel)
    };
    if index < NOTE_COLORS.len() {
        return NOTE_COLORS[index].0;
    }
    let hue = ((index - NOTE_COLORS.len()) * 137) % 1530;
    let part = (hue % 255) as u32;
    let (r, g, b) = match hue / 255 {
        0 => (255, part, 0),
        1 => (255 - part, 255, 0),
        2 => (0, 255, part),
        3 => (0, 255 - part, 255),
        4 => (part, 0, 255),
        _ => (255, 0, 255 - part),
    };
    (r << 24) | (g << 16) | (b << 8) | 0xff
}

fn note_color(note: &Note) -> u32 {
    channel_color(source_color_index(note.chip, note.instance), note.channel)
}

fn focused_note_color(note: &Note, focused: Option<(u8, u8)>) -> u32 {
    let color = note_color(note);
    if focused.is_some_and(|channel| {
        channel != (source_color_index(note.chip, note.instance), note.channel)
    }) {
        (color & 0xffffff00) | 0x40
    } else {
        color
    }
}

fn ordered_notes(notes: &[Note], focused: Option<(u8, u8)>) -> Vec<&Note> {
    let mut ordered: Vec<_> = notes.iter().collect();
    ordered.sort_by_key(|note| {
        (
            focused == Some((source_color_index(note.chip, note.instance), note.channel)),
            note.start,
            note.chip,
            note.instance,
            note.channel,
        )
    });
    ordered
}

fn active_key_colors(
    notes: &[&Note],
    position: u64,
    started: bool,
    focused: Option<(u8, u8)>,
) -> [Option<u32>; 128] {
    let mut active = [None; 128];
    if started {
        for note in notes {
            if focused.is_none_or(|channel| {
                channel == (source_color_index(note.chip, note.instance), note.channel)
            }) && (21..=108).contains(&note.pitch)
                && note.start <= position
                && note.end.is_none_or(|end| end > position)
            {
                active[usize::from(note.pitch)] = Some(note_color(note));
            }
        }
    }
    active
}

fn polygon(window: &mut Window, points: &[(f32, f32)], color: Rgba) {
    if points.len() < 3 {
        return;
    }
    let mut path = PathBuilder::fill();
    path.move_to(point(px(points[0].0), px(points[0].1)));
    for &(x, y) in &points[1..] {
        path.line_to(point(px(x), px(y)));
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn line(window: &mut Window, points: &[(f32, f32)], width: f32, color: Rgba) {
    if points.len() < 2 {
        return;
    }
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(point(px(points[0].0), px(points[0].1)));
    for &(x, y) in &points[1..] {
        path.line_to(point(px(x), px(y)));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn note_depths(
    note: &Note,
    position: u64,
    rate: u32,
    mode: RollMode,
    scanned: u64,
) -> Option<(f32, f32)> {
    if rate == 0 {
        return None;
    }
    let duration = u64::from(rate) * WINDOW_SECONDS;
    let (near, far) = match mode {
        RollMode::Trail => {
            if note.start > position {
                return None;
            }
            let end = note.end.unwrap_or(position).min(position);
            (
                position.saturating_sub(end) as f32 / duration as f32,
                position.saturating_sub(note.start) as f32 / duration as f32,
            )
        }
        RollMode::Incoming => {
            if note.end.is_some_and(|end| end < position) {
                return None;
            }
            let end = note.end.unwrap_or(scanned);
            (
                note.start.saturating_sub(position) as f32 / duration as f32,
                end.saturating_sub(position) as f32 / duration as f32,
            )
        }
    };
    if near >= 1.0 {
        return None;
    }
    Some((near, far.max(near + 0.004).min(1.0)))
}

struct RollProjection {
    left: f32,
    right: f32,
    keyboard_y: f32,
    horizon: f32,
}

impl RollProjection {
    fn project(&self, key: f32, depth: f32) -> (f32, f32) {
        let depth = depth.clamp(0.0, 1.0).powf(0.7);
        let center = (self.left + self.right) * 0.5;
        let scale = 1.0 - depth * 0.68;
        (
            center + (self.left + key * (self.right - self.left) - center) * scale,
            self.keyboard_y - (self.keyboard_y - self.horizon) * depth,
        )
    }
}

struct RollPaint<'a> {
    position: u64,
    rate: u32,
    notes: &'a [Note],
    mode: RollMode,
    started: bool,
    scanned: u64,
    focused_channel: Option<(u8, u8)>,
}

fn paint_roll(window: &mut Window, bounds: Bounds<Pixels>, data: RollPaint<'_>) {
    let RollPaint {
        position,
        rate,
        notes,
        mode,
        started,
        scanned,
        focused_channel,
    } = data;
    let x = bounds.origin.x.as_f32();
    let y = bounds.origin.y.as_f32();
    let width = bounds.size.width.as_f32();
    let height = bounds.size.height.as_f32();
    if width < 40.0 || height < 80.0 {
        return;
    }
    let left = x + width * 0.04;
    let right = x + width * 0.96;
    let keyboard_y = y + height * 0.78;
    let horizon = y + height * 0.19;
    let keyboard_h = (height * 0.12).clamp(20.0, 100.0);
    let projection = RollProjection {
        left,
        right,
        keyboard_y,
        horizon,
    };
    let project = |key, depth| projection.project(key, depth);

    polygon(
        window,
        &[
            project(0.0, 1.0),
            project(1.0, 1.0),
            project(1.0, 0.0),
            project(0.0, 0.0),
        ],
        rgba(0x102435b0),
    );
    for key in 0..=52 {
        let color = if key % 7 == 0 { 0x4bdddb70 } else { 0x318eaa35 };
        line(
            window,
            &[
                project(key as f32 / 52.0, 0.0),
                project(key as f32 / 52.0, 1.0),
            ],
            1.0,
            rgba(color),
        );
    }
    for row in 0..=12 {
        let depth = row as f32 / 12.0;
        line(
            window,
            &[project(0.0, depth), project(1.0, depth)],
            1.0,
            rgba(0x40b8d535),
        );
    }

    let ordered = ordered_notes(notes, focused_channel);
    let active = active_key_colors(&ordered, position, started, focused_channel);
    for note in ordered {
        let Some((key, key_width)) = key_position(note.pitch) else {
            continue;
        };
        let Some((near, far)) = note_depths(note, position, rate, mode, scanned) else {
            continue;
        };
        let half = key_width * 0.42;
        polygon(
            window,
            &[
                project(key - half, far),
                project(key + half, far),
                project(key + half, near),
                project(key - half, near),
            ],
            rgba(focused_note_color(note, focused_channel)),
        );
    }

    for pitch in 21..=108 {
        if is_black(pitch) {
            continue;
        }
        let (key, key_width) = key_position(pitch).expect("piano key in range");
        let left_key = left + (key - key_width * 0.5) * (right - left);
        let right_key = left + (key + key_width * 0.5) * (right - left);
        let color = active[pitch as usize].unwrap_or(0xd8f3f5ff);
        polygon(
            window,
            &[
                (left_key, keyboard_y),
                (right_key, keyboard_y),
                (right_key, keyboard_y + keyboard_h),
                (left_key, keyboard_y + keyboard_h),
            ],
            rgba(color),
        );
    }
    for pitch in 21..=108 {
        if !is_black(pitch) {
            continue;
        }
        let (key, key_width) = key_position(pitch).expect("piano key in range");
        let left_key = left + (key - key_width * 0.5) * (right - left);
        let right_key = left + (key + key_width * 0.5) * (right - left);
        let color = active[pitch as usize].unwrap_or(0x142737ff);
        polygon(
            window,
            &[
                (left_key, keyboard_y),
                (right_key, keyboard_y),
                (right_key, keyboard_y + keyboard_h * 0.62),
                (left_key, keyboard_y + keyboard_h * 0.62),
            ],
            rgba(color),
        );
    }
    line(
        window,
        &[(left, keyboard_y), (right, keyboard_y)],
        2.0,
        rgba(0x63fff3dd),
    );
}

pub struct ViewPlayback {
    pub playing: bool,
    pub previewing: bool,
    pub paused: bool,
    pub seek_progress: Option<u8>,
    pub time: (String, String),
    pub progress: Option<f32>,
}

fn spectrum_panel(bins: &[f32]) -> Div {
    let bins = bins.to_vec();
    div()
        .relative()
        .left(px(-24.))
        .size(px(216.))
        .px_2()
        .py_1()
        .bg(rgb(0x080f1c))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .relative()
                .size(px(192.))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let size = bounds.size.width.as_f32().min(bounds.size.height.as_f32());
                            let center = (
                                bounds.origin.x.as_f32() + bounds.size.width.as_f32() * 0.5,
                                bounds.origin.y.as_f32() + bounds.size.height.as_f32() * 0.5,
                            );
                            let point_at = |angle: f32, radius: f32| {
                                (
                                    center.0 + angle.cos() * radius,
                                    center.1 + angle.sin() * radius,
                                )
                            };
                            let inner = size * 0.24;
                            for (index, level) in bins.iter().enumerate() {
                                let angle = TAU * index as f32 / bins.len() as f32 - TAU * 0.25;
                                let level = level.clamp(0.0, 1.0);
                                let start = point_at(angle, inner + size * 0.012);
                                let end = point_at(angle, inner + size * (0.025 + level * 0.18));
                                line(window, &[start, end], 3.75, rgba(0x0b355f44));
                                line(window, &[start, end], 1.5, rgba(0x1b405fff));
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .text_color(rgb(0x64eadc))
                        .child(div().text_size(px(10.5)).child("PCM"))
                        .child(
                            div()
                                .text_size(px(9.))
                                .text_color(rgb(0x709aa9))
                                .child("SPECTRUM"),
                        ),
                ),
        )
}

pub fn view(
    title: String,
    artist: Option<String>,
    playback: ViewPlayback,
    mode: RollMode,
    focused_channel: Option<(u8, u8)>,
    snapshot: Result<Snapshot, String>,
    playback_buttons: Div,
    seek_control: Option<AnyElement>,
) -> Div {
    let ViewPlayback {
        playing,
        previewing,
        paused,
        seek_progress,
        time,
        progress,
    } = playback;
    let (snapshot, error) = match snapshot {
        Ok(snapshot) => (snapshot, None),
        Err(error) => (Snapshot::default(), Some(error)),
    };
    let Snapshot {
        position,
        rate,
        notes,
        spectrum,
        scanned,
        incomplete,
        started,
        preparing,
        ..
    } = snapshot;
    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(rgb(0x080f1c))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    paint_roll(
                        window,
                        bounds,
                        RollPaint {
                            position,
                            rate,
                            notes: &notes,
                            mode,
                            started,
                            scanned,
                            focused_channel,
                        },
                    )
                },
            )
            .absolute()
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .top(px(24.))
                .left(px(28.))
                .right(px(28.))
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(rgb(0x64eadc)).child(match mode {
                    RollMode::Incoming => "NDDRV  /  INCOMING PIANO ROLL",
                    RollMode::Trail => "NDDRV  /  LIVE PIANO ROLL",
                }))
                .child(
                    div().pr(px(268.)).min_w_0().child(
                        div()
                            .text_xl()
                            .text_color(rgb(0xe4ffff))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(title),
                    ),
                )
                .when_some(artist, |header, artist| {
                    header.child(
                        div()
                            .pr(px(268.))
                            .min_w_0()
                            .overflow_hidden()
                            .text_sm()
                            .text_color(rgb(0x9ab3c1))
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(format!("Composer · {artist}")),
                    )
                })
                .child(div().text_sm().text_color(rgb(0x82a8bb)).child(
                    if let Some(progress) = seek_progress {
                        format!("SEEKING  ·  {progress}%")
                    } else if paused {
                        "PAUSED".to_owned()
                    } else if playing {
                        "LIVE  ·  TRACKED CHIP VOICES".to_owned()
                    } else if previewing {
                        "READY  ·  PLAYLIST PREVIEW".to_owned()
                    } else {
                        "Select a track and start playback".to_owned()
                    },
                ))
                .child(playback_buttons.mt_2())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .mt_1()
                        .h_6()
                        .w(px(288.))
                        .max_w(relative(1.))
                        .text_xs()
                        .text_color(rgb(0x9ab3c1))
                        .child(div().child(time.0))
                        .child(
                            div().flex_1().min_w_0().child(match seek_control {
                                Some(control) => control,
                                None => div()
                                    .h(px(3.))
                                    .rounded_full()
                                    .overflow_hidden()
                                    .bg(rgb(0x30414d))
                                    .when_some(progress, |bar, progress| {
                                        bar.child(
                                            div()
                                                .h_full()
                                                .w(relative(progress))
                                                .rounded_full()
                                                .bg(rgb(0x64eadc)),
                                        )
                                    })
                                    .into_any_element(),
                            }),
                        )
                        .child(div().child(time.1)),
                )
                .when_some(spectrum, |view, spectrum| {
                    view.child(spectrum_panel(&spectrum).mt_5())
                })
                .when_some(error, |view, error| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xff9e96))
                            .child(format!("Piano roll error: {error}")),
                    )
                })
                .when(incomplete, |view| {
                    view.child(
                        div().text_sm().text_color(rgb(0xffc583)).child(
                            "Some notes were skipped because a visualization buffer was full.",
                        ),
                    )
                })
                .when(preparing && seek_progress.is_none(), |view| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x82a8bb))
                            .child("Preparing piano roll..."),
                    )
                }),
        )
        .child(
            div()
                .absolute()
                .bottom(px(16.))
                .left(px(28.))
                .text_xs()
                .text_color(rgb(0x6a8fa3))
                .child("Pitch from chip state  ·  PCM and noise are not shown"),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        AY8910_INDEX, GB_DMG_INDEX, MAX_NOTES, Note, PianoRoll, RollMode, RollProjection,
        SN76489_INDEX, SPECTRUM_BINS, SPECTRUM_FFT_SIZE, SPECTRUM_MAX_HZ, SpectrumMonitor,
        WONDERSWAN_INDEX, YMF271_INDEX, active_key_colors, channel_color, focused_note_color,
        frequency_to_pitch, interpolate_spectrum_gaps, is_pcm_spectrum_output, key_position,
        note_color, note_depths, ordered_notes, source_color_index, spectrum_bin, tracked_chip,
    };
    use chipstream::audio::NativeEffect;
    use chipstream::chip::SampleRate;
    use chipstream::sequencer::{Chip, NativeOutput};
    use soundlog::chip::event::StateEvent;
    use soundlog::chip::event::ToneInfo;
    use soundlog::vgm::command::Instance;
    use std::collections::HashSet;

    fn tone(frequency: f32) -> ToneInfo {
        ToneInfo::new(0, 0, Some(frequency))
    }

    #[test]
    fn focused_note_color_dims_only_other_channels_and_instances() {
        let note = Note {
            pitch: 60,
            chip: SN76489_INDEX,
            instance: 1,
            channel: 2,
            start: 0,
            end: None,
        };
        let source = source_color_index(note.chip, note.instance);
        assert_eq!(focused_note_color(&note, None), note_color(&note));
        assert_eq!(
            focused_note_color(&note, Some((source, 2))),
            note_color(&note)
        );
        assert_eq!(focused_note_color(&note, Some((source, 1))) & 0xff, 0x40);
        assert_eq!(
            focused_note_color(&note, Some((source_color_index(note.chip, 0), 2))) & 0xff,
            0x40
        );
    }

    #[test]
    fn spectrum_tap_preserves_samples_and_analyzes_native_pcm() {
        let monitor = SpectrumMonitor::default();
        let mut tap = monitor.tap(Chip::SegaPcm, Instance::Primary, 0);
        let original: Vec<_> = (0..4096)
            .map(|index| (std::f32::consts::TAU * 512.0 * index as f32 / 8192.0).sin())
            .collect();
        let mut samples = original.clone();
        tap.process_native(&mut samples, SampleRate::from_hz(8192))
            .unwrap();
        assert_eq!(samples, original);
        let spectrum = monitor.spectrum(4096, 8192).unwrap().unwrap();
        assert_eq!(spectrum.len(), 56);
        assert!(spectrum.iter().any(|bin| *bin > 0.9));
    }

    #[test]
    fn spectrum_rebases_after_suspended_seek_replay() {
        let monitor = SpectrumMonitor::default();
        let mut tap = monitor.tap(Chip::SegaPcm, Instance::Primary, 0);
        let rate = SampleRate::from_hz(4096);
        tap.process_native(&mut vec![1.0; 4096], rate).unwrap();
        {
            let _pause = monitor.suspend();
            tap.process_native(&mut vec![2.0; 4096], rate).unwrap();
            monitor.reset_at(40_960, 4096).unwrap();
        }
        tap.process_native(&mut vec![3.0; 2048], rate).unwrap();
        let outputs = monitor.outputs.lock().unwrap();
        let output = outputs.values().next().unwrap();
        assert!(output.window(9.9).is_none());
        assert_eq!(output.window(10.5).unwrap().1, vec![3.0; SPECTRUM_FFT_SIZE]);
    }

    #[test]
    fn spectrum_selects_each_sources_presented_samples() {
        let monitor = SpectrumMonitor::default();
        let mut low = monitor.tap(Chip::SegaPcm, Instance::Primary, 0);
        let mut high = monitor.tap(Chip::SegaPcm, Instance::Primary, 1);
        low.process_native(&mut vec![1.0; 8192], SampleRate::from_hz(4096))
            .unwrap();
        high.process_native(&mut vec![2.0; 16384], SampleRate::from_hz(8192))
            .unwrap();
        let outputs = monitor.outputs.lock().unwrap();
        let mut windows: Vec<_> = outputs
            .values()
            .map(|output| output.window(0.25).unwrap())
            .collect();
        windows.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(&windows[0].1[..1024], &[0.0; 1024]);
        assert_eq!(&windows[0].1[1024..], &[1.0; 1024]);
        assert_eq!(windows[1].1, vec![2.0; SPECTRUM_FFT_SIZE]);
    }

    #[test]
    fn spectrum_retains_rate_changes_and_prunes_only_played_history() {
        let monitor = SpectrumMonitor::default();
        let mut tap = monitor.tap(Chip::SegaPcm, Instance::Primary, 0);
        tap.process_native(&mut vec![1.0; 8192], SampleRate::from_hz(4096))
            .unwrap();
        tap.process_native(&mut vec![2.0; 8192], SampleRate::from_hz(8192))
            .unwrap();
        monitor.prune(6144, 4096).unwrap();
        {
            let outputs = monitor.outputs.lock().unwrap();
            let output = outputs.values().next().unwrap();
            assert_eq!(output.window(1.0).unwrap().1, vec![1.0; SPECTRUM_FFT_SIZE]);
            assert_eq!(output.window(2.25).unwrap().1, vec![2.0; SPECTRUM_FFT_SIZE]);
            assert_eq!(output.segments.len(), 2);
            assert_eq!(output.segments.front().unwrap().samples.len(), 6144);
        }
        monitor.prune(9216, 4096).unwrap();
        let outputs = monitor.outputs.lock().unwrap();
        let output = outputs.values().next().unwrap();
        assert_eq!(output.segments.len(), 1);
        assert_eq!(output.window(2.25).unwrap().1, vec![2.0; SPECTRUM_FFT_SIZE]);
        assert_eq!(output.window(3.0).unwrap().1, vec![2.0; SPECTRUM_FFT_SIZE]);
    }

    #[test]
    fn spectrum_fills_unmeasured_bins_without_overwriting_silence() {
        let mut bins = [None, Some(1.0), None, Some(0.0), None];
        assert!(interpolate_spectrum_gaps(&mut bins));
        assert_eq!(
            bins,
            [Some(1.0), Some(1.0), Some(0.5), Some(0.0), Some(0.0)]
        );
        assert!(!interpolate_spectrum_gaps(&mut [None; 3]));
    }

    #[test]
    fn spectrum_uses_available_frequency_range_at_different_sample_rates() {
        for sample_rate in [8_192.0_f32, 44_100.0, 96_000.0] {
            let max_frequency = (sample_rate * 0.5).min(SPECTRUM_MAX_HZ);
            let mut bins = [None; SPECTRUM_BINS];
            for index in 1..=SPECTRUM_FFT_SIZE / 2 {
                let frequency = index as f32 * sample_rate / SPECTRUM_FFT_SIZE as f32;
                if let Some(bin) = spectrum_bin(frequency, max_frequency) {
                    bins[bin] = Some(1.0);
                }
            }
            assert!(bins[SPECTRUM_BINS - 1].is_some());
            assert!(interpolate_spectrum_gaps(&mut bins));
            assert!(bins.iter().all(|bin| *bin == Some(1.0)));
        }
    }

    #[test]
    fn pcm_spectrum_taps_skip_combined_outputs() {
        assert!(is_pcm_spectrum_output(&Chip::SegaPcm, NativeOutput::Left));
        assert!(is_pcm_spectrum_output(
            &Chip::Ymf278b,
            NativeOutput::Unmixed(3)
        ));
        assert!(!is_pcm_spectrum_output(&Chip::Ymf278b, NativeOutput::Left));
        assert!(!is_pcm_spectrum_output(
            &Chip::Ym2608,
            NativeOutput::FmAdpcmLeft
        ));
    }

    #[test]
    fn channels_and_instances_have_distinct_colors_and_independent_focus() {
        let notes: Vec<_> = (0..=8)
            .map(|channel| Note {
                pitch: 60 + channel,
                chip: 0,
                instance: 0,
                channel,
                start: 0,
                end: None,
            })
            .collect();
        let colors: HashSet<_> = (0..46)
            .flat_map(|chip| (0..18).map(move |channel| channel_color(chip, channel)))
            .collect();
        assert_eq!(colors.len(), 46 * 18);
        let ymf271_colors: HashSet<_> = (0..2)
            .flat_map(|instance| {
                (0..48).map(move |channel| {
                    channel_color(source_color_index(YMF271_INDEX, instance), channel)
                })
            })
            .collect();
        assert_eq!(ymf271_colors.len(), 96);
        assert_eq!(
            tracked_chip(&chipstream::sequencer::Chip::Sn76489),
            Some((SN76489_INDEX, 4))
        );
        assert_eq!(source_color_index(SN76489_INDEX, 0), 2 * SN76489_INDEX);
        assert_eq!(source_color_index(SN76489_INDEX, 1), 2 * SN76489_INDEX + 1);
        assert_eq!(
            tracked_chip(&chipstream::sequencer::Chip::Ay8910),
            Some((AY8910_INDEX, 3))
        );
        assert_eq!(source_color_index(AY8910_INDEX, 0), 2 * AY8910_INDEX);
        assert_eq!(source_color_index(AY8910_INDEX, 1), 2 * AY8910_INDEX + 1);
        assert_eq!(
            tracked_chip(&chipstream::sequencer::Chip::WonderSwan),
            Some((WONDERSWAN_INDEX, 4))
        );
        assert_eq!(
            tracked_chip(&chipstream::sequencer::Chip::GbDmg),
            Some((GB_DMG_INDEX, 4))
        );
        assert_eq!(
            source_color_index(WONDERSWAN_INDEX, 0),
            2 * WONDERSWAN_INDEX
        );
        assert_eq!(
            source_color_index(WONDERSWAN_INDEX, 1),
            2 * WONDERSWAN_INDEX + 1
        );

        let focused = Some((0, 6));
        let ordered = ordered_notes(&notes, focused);
        assert_eq!(ordered.len(), 9);
        assert_eq!(ordered.last().unwrap().channel, 6);
        let active = active_key_colors(&ordered, 0, true, focused);
        assert_eq!(active[66], Some(note_color(&notes[6])));
        assert_eq!(active[67], None);
        assert_eq!(ordered_notes(&notes, None).len(), 9);

        let psg_notes = vec![
            Note {
                pitch: 69,
                chip: SN76489_INDEX,
                instance: 0,
                channel: 0,
                start: 0,
                end: None,
            },
            Note {
                pitch: 69,
                chip: SN76489_INDEX,
                instance: 1,
                channel: 0,
                start: 0,
                end: None,
            },
        ];
        let focused = Some((source_color_index(SN76489_INDEX, 0), 0));
        let ordered = ordered_notes(&psg_notes, focused);
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered.last().unwrap().instance, 0);
        assert_eq!(
            active_key_colors(&ordered, 0, true, focused)[69],
            Some(note_color(&psg_notes[0]))
        );
        let mute = crate::channel_mute::ChannelMute::default();
        assert!(mute.set_soloed(
            &chipstream::sequencer::Chip::Ym2151,
            Instance::Primary,
            0,
            true
        ));
        assert!(mute.is_effectively_muted(
            &chipstream::sequencer::Chip::Sn76489,
            Instance::Primary,
            0
        ));
        assert!(mute.set_muted(
            &chipstream::sequencer::Chip::Sn76489,
            Instance::Primary,
            0,
            true
        ));
        assert!(mute.set_soloed(
            &chipstream::sequencer::Chip::Sn76489,
            Instance::Primary,
            0,
            true
        ));
    }

    #[test]
    fn active_keys_match_note_colors_and_resolve_overlaps() {
        let notes = vec![
            Note {
                pitch: 60,
                chip: 2,
                instance: 0,
                channel: 0,
                start: 20,
                end: Some(40),
            },
            Note {
                pitch: 61,
                chip: 1,
                instance: 0,
                channel: 0,
                start: 10,
                end: None,
            },
            Note {
                pitch: 60,
                chip: 0,
                instance: 0,
                channel: 0,
                start: 10,
                end: Some(50),
            },
            Note {
                pitch: 60,
                chip: 3,
                instance: 0,
                channel: 0,
                start: 30,
                end: None,
            },
            Note {
                pitch: 130,
                chip: 1,
                instance: 0,
                channel: 0,
                start: 0,
                end: None,
            },
        ];
        let ordered = ordered_notes(&notes, None);
        assert!(
            active_key_colors(&ordered, 25, false, None)
                .iter()
                .all(Option::is_none)
        );
        let active = active_key_colors(&ordered, 25, true, None);
        assert_eq!(active[60], Some(note_color(&notes[0])));
        assert_eq!(active[61], Some(note_color(&notes[1])));
        assert_ne!(active[60], active[61]);
        let active = active_key_colors(&ordered, 40, true, None);
        assert_eq!(active[60], Some(note_color(&notes[3])));
        assert!(note_color(&notes[0]) & 0xff == 0xff);

        let reversed: Vec<_> = notes.iter().rev().cloned().collect();
        assert_eq!(
            active_key_colors(&ordered_notes(&reversed, None), 25, true, None),
            active_key_colors(&ordered, 25, true, None)
        );

        let tied = vec![
            Note {
                pitch: 60,
                chip: 2,
                instance: 0,
                channel: 0,
                start: 10,
                end: Some(20),
            },
            Note {
                pitch: 60,
                chip: 0,
                instance: 0,
                channel: 0,
                start: 10,
                end: None,
            },
        ];
        let ordered = ordered_notes(&tied, None);
        assert_eq!(
            active_key_colors(&ordered, 15, true, None)[60],
            Some(note_color(&tied[0]))
        );
        assert_eq!(
            active_key_colors(&ordered, 20, true, None)[60],
            Some(note_color(&tied[1]))
        );
        assert_eq!(active_key_colors(&ordered, 9, true, None)[60], None);
    }

    #[test]
    fn focus_preserves_notes_and_limits_active_keys() {
        let notes = vec![
            Note {
                pitch: 60,
                chip: 0,
                instance: 0,
                channel: 0,
                start: 10,
                end: None,
            },
            Note {
                pitch: 60,
                chip: 1,
                instance: 0,
                channel: 0,
                start: 20,
                end: None,
            },
            Note {
                pitch: 61,
                chip: 8,
                instance: 0,
                channel: 0,
                start: 10,
                end: None,
            },
            Note {
                pitch: 62,
                chip: 2,
                instance: 0,
                channel: 0,
                start: 30,
                end: None,
            },
        ];
        let all = ordered_notes(&notes, None);
        assert_eq!(all.len(), 4);
        assert_eq!(
            active_key_colors(&all, 25, true, None)[60],
            Some(note_color(&notes[1]))
        );

        let focused = Some((0, 0));
        let ordered = ordered_notes(&notes, focused);
        assert_eq!(ordered.len(), 4);
        assert_eq!(ordered.last().unwrap().chip, 0);
        assert_eq!(
            active_key_colors(&ordered, 25, true, focused)[60],
            Some(note_color(&notes[0]))
        );
        assert_eq!(active_key_colors(&ordered, 25, true, focused)[61], None);
        assert_eq!(active_key_colors(&ordered, 25, true, focused)[62], None);
        assert_eq!(
            focused_note_color(&notes[0], focused),
            note_color(&notes[0])
        );
        assert_eq!(focused_note_color(&notes[1], focused) & 0xff, 0x40);
        assert_eq!(ordered_notes(&notes, None).len(), 4);
    }

    #[test]
    fn note_lanes_align_with_perspective_grid_at_every_depth() {
        for projection in [
            RollProjection {
                left: 100.0,
                right: 1200.0,
                keyboard_y: 650.0,
                horizon: 150.0,
            },
            RollProjection {
                left: 70.0,
                right: 430.0,
                keyboard_y: 310.0,
                horizon: 110.0,
            },
        ] {
            for pitch in 21..=108 {
                let (key, width) = key_position(pitch).unwrap();
                for lane in [key - width * 0.8, key, key + width * 0.8] {
                    let near = projection.project(lane, 0.0);
                    let far = projection.project(lane, 1.0);
                    for depth in [0.01, 0.125, 0.25, 0.5, 0.75, 0.99] {
                        let point = projection.project(lane, depth);
                        let fraction = (near.1 - point.1) / (near.1 - far.1);
                        let expected_x = near.0 + fraction * (far.0 - near.0);
                        assert!(
                            (point.0 - expected_x).abs() < 0.0002,
                            "pitch {pitch}, depth {depth}: {} vs {expected_x}",
                            point.0
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn tracks_notes_pitch_changes_and_independent_instances() {
        let mut roll = PianoRoll::default();
        roll.apply(
            1,
            Instance::Primary,
            10,
            vec![StateEvent::KeyOn {
                channel: 0,
                tone: tone(440.0),
            }],
        );
        roll.apply(
            1,
            Instance::Secondary,
            20,
            vec![StateEvent::KeyOn {
                channel: 0,
                tone: tone(220.0),
            }],
        );
        roll.apply(
            1,
            Instance::Primary,
            30,
            vec![StateEvent::ToneChange {
                channel: 0,
                tone: tone(880.0),
            }],
        );
        roll.apply(
            1,
            Instance::Primary,
            40,
            vec![StateEvent::KeyOff { channel: 0 }],
        );
        let notes = roll.snapshot(40, 100, RollMode::Trail);
        let primary = notes.iter().find(|note| note.pitch == 69).unwrap();
        let secondary = notes.iter().find(|note| note.pitch == 57).unwrap();
        assert_eq!(primary.chip, 1);
        assert_eq!(secondary.chip, 1);
        assert_eq!(primary.instance, 0);
        assert_eq!(secondary.instance, 1);
        assert_ne!(note_color(primary), note_color(secondary));
        assert!(
            notes
                .iter()
                .any(|note| note.pitch == 69 && note.end == Some(30))
        );
        assert!(
            notes
                .iter()
                .any(|note| note.pitch == 81 && note.end == Some(40))
        );
        assert!(
            notes
                .iter()
                .any(|note| note.pitch == 57 && note.end.is_none())
        );
        assert_eq!(roll.snapshot(5, 100, RollMode::Trail).len(), 0);
    }

    #[test]
    fn rejects_invalid_frequencies_and_bounds_history() {
        for frequency in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(frequency_to_pitch(frequency), None);
        }
        let mut roll = PianoRoll::default();
        for frame in 0..MAX_NOTES + 10 {
            roll.apply(
                0,
                Instance::Primary,
                frame,
                vec![
                    StateEvent::KeyOn {
                        channel: 0,
                        tone: tone(440.0),
                    },
                    StateEvent::KeyOff { channel: 0 },
                ],
            );
        }
        assert_eq!(roll.finished.len(), MAX_NOTES);
        assert!(roll.incomplete());
        assert!(roll.snapshot(100_000, 1, RollMode::Trail).is_empty());
    }

    #[test]
    fn incoming_notes_move_toward_the_keyboard() {
        let note = Note {
            pitch: 69,
            chip: 0,
            instance: 0,
            channel: 0,
            start: 200,
            end: Some(300),
        };
        let (near, far) = note_depths(&note, 0, 100, RollMode::Incoming, 600).unwrap();
        assert!((near - 1.0 / 3.0).abs() < 0.0001);
        assert!((far - 0.5).abs() < 0.0001);
        let (near, far) = note_depths(&note, 200, 100, RollMode::Incoming, 800).unwrap();
        assert_eq!(near, 0.0);
        assert!((far - 1.0 / 6.0).abs() < 0.0001);
        assert!(note_depths(&note, 301, 100, RollMode::Incoming, 900).is_none());
        assert!(note_depths(&note, 0, 100, RollMode::Trail, 0).is_none());
        assert!(note_depths(&note, 0, 0, RollMode::Incoming, 600).is_none());
        let sustained = Note { end: None, ..note };
        let (_, far) = note_depths(&sustained, 0, 100, RollMode::Incoming, 250).unwrap();
        assert!((far - 250.0 / 600.0).abs() < 0.0001);
    }

    #[test]
    fn incoming_snapshot_includes_future_and_finishes_sustained_notes() {
        let mut roll = PianoRoll::default();
        roll.apply(
            0,
            Instance::Primary,
            200,
            vec![StateEvent::KeyOn {
                channel: 0,
                tone: tone(440.0),
            }],
        );
        assert!(roll.snapshot(0, 100, RollMode::Trail).is_empty());
        assert_eq!(roll.snapshot(0, 100, RollMode::Incoming).len(), 1);
        roll.finish(300);
        let notes = roll.snapshot(100, 100, RollMode::Incoming);
        assert_eq!(notes[0].end, Some(300));
        assert!(roll.snapshot(301, 100, RollMode::Incoming).is_empty());
    }
}
