//! Playback operations used by the chipstream command-line frontend.

mod input;
mod output;
mod playback;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub use playback::audio_output_devices;

/// Options for playing or rendering a VGM, VGZ, MDX, MML, XGM, XGZ, or S98 file.
pub struct PlayOptions {
    /// Input file.
    pub file: PathBuf,
    /// WAV output path, `-` for stdout, or `None` for device playback.
    pub output: Option<PathBuf>,
    /// Audio output device ID; `None` uses the default device. Incompatible with WAV output.
    pub output_device: Option<String>,
    /// Output rate in Hz; defaults to 44,100 for WAV or the device rate.
    pub sample_rate: Option<u32>,
    /// Optional PDX path; otherwise resolve the MDX or MML's filename.
    pub pdx: Option<PathBuf>,
    /// Zero-based XGM track index; `None` selects the first track.
    pub xgm_track: Option<usize>,
    /// Optional YM2608 rhythm ROM path for VGM or S98.
    pub ym2608_rhythm_rom: Option<PathBuf>,
    /// Optional YMF278B ROM path for VGM/VGZ.
    pub ymf278b_rom: Option<PathBuf>,
    /// Finite playthrough count; `None` and zero both mean one.
    pub loop_count: Option<u32>,
    /// Fade duration in 44,100 Hz samples.
    pub fadeout_samples: Option<u32>,
    /// Repeat indefinitely; incompatible with `output` and `loop_count`.
    pub infinite: bool,
    /// Override the VGM loop modifier.
    pub loop_modifier: Option<u8>,
    /// Override the VGM loop base.
    pub loop_base: Option<i8>,
    /// Configure the VGM PWM workaround; `None` enables it by default.
    pub compat_vgm_pwm: Option<bool>,
    /// Approximate VGM or S98 AY8910 with YM2149; `None` enables it by default.
    pub ay8910_ym2149: Option<bool>,
    /// Use native AY-3-8910/8912/8913 emulation instead of YM2149 approximation.
    pub ay8910_native: bool,
    /// Suppress playback progress output for audio-device playback.
    pub no_progress: bool,
}

/// Play through the default device, or render to WAV when an output is given.
pub fn play(options: PlayOptions) -> Result<()> {
    let PlayOptions {
        file,
        output,
        output_device,
        sample_rate,
        pdx,
        xgm_track,
        ym2608_rhythm_rom,
        ymf278b_rom,
        loop_count,
        fadeout_samples,
        infinite,
        loop_modifier,
        loop_base,
        compat_vgm_pwm,
        ay8910_ym2149,
        ay8910_native,
        no_progress,
    } = options;
    if infinite && (output.is_some() || loop_count.is_some()) {
        anyhow::bail!("infinite playback cannot be combined with WAV output or a loop count");
    }
    if sample_rate == Some(0) {
        anyhow::bail!("sample rate must be nonzero");
    }
    if output.is_some() && output_device.is_some() {
        anyhow::bail!("audio output device cannot be combined with WAV output");
    }
    if ay8910_native && ay8910_ym2149.is_some() {
        anyhow::bail!("native AY8910 and YM2149 approximation options cannot be combined");
    }
    let output_path = output.as_deref().filter(|path| *path != Path::new("-"));
    input::protect_source(&file, output_path)?;
    if let Some(path) = ym2608_rhythm_rom.as_deref() {
        input::protect_source(path, output_path)?;
    }
    if let Some(path) = ymf278b_rom.as_deref() {
        input::protect_source(path, output_path)?;
    }
    let mut data = input::load(&file, pdx.as_deref(), output_path)
        .with_context(|| format!("failed to load {}", file.display()))?;
    match &mut data {
        input::Input::Xgm(document, track) => {
            *track = xgm_track.unwrap_or(0);
            if *track >= document.tracks.len() {
                anyhow::bail!("XGM track index {track} is out of range");
            }
        }
        _ if xgm_track.is_some() => anyhow::bail!("--xgm-track applies only to XGM/XGZ"),
        _ => {}
    }
    if ym2608_rhythm_rom.is_some() && !matches!(data, input::Input::Vgm(_) | input::Input::S98(_)) {
        anyhow::bail!("--ym2608-rhythm-rom applies only to VGM/VGZ and S98");
    }
    if ymf278b_rom.is_some() && !matches!(data, input::Input::Vgm(_)) {
        anyhow::bail!("--ymf278b-rom applies only to VGM/VGZ");
    }
    let ym2608_rhythm_rom = ym2608_rhythm_rom
        .as_deref()
        .map(input::load_ym2608_rhythm_rom)
        .transpose()?;
    let ymf278b_rom = ymf278b_rom
        .as_deref()
        .map(input::load_ymf278b_rom)
        .transpose()?;
    let options = playback::Options {
        loop_count: if infinite {
            None
        } else {
            Some(loop_count.unwrap_or(1))
        },
        fadeout_samples,
        loop_modifier,
        loop_base,
        compat_vgm_pwm,
        ay8910_ym2149,
        ay8910_native,
        ym2608_rhythm_rom,
        ymf278b_rom,
    };
    match output {
        Some(path) if path == Path::new("-") => {
            output::write_wav_stdout(data, options, sample_rate.unwrap_or(44_100))
                .with_context(|| format!("failed to render {}", file.display()))
        }
        Some(path) => output::write_wav(data, options, sample_rate.unwrap_or(44_100), &path)
            .with_context(|| format!("failed to render {}", file.display())),
        None => playback::play(
            data,
            options,
            sample_rate,
            output_device.as_deref(),
            no_progress,
        )
        .with_context(|| format!("failed to play {}", file.display())),
    }
}
