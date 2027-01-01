use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use cstools::{PlayOptions, audio_output_devices, play};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Play retro sound-chip music",
    subcommand_negates_reqs = true,
    args_conflicts_with_subcommands = true
)]
struct Args {
    /// VGM, VGZ, MDX, MML, XGM, XGZ, or S98 input file.
    #[arg(value_name = "FILE", required = true)]
    file: Option<PathBuf>,

    /// Render a stereo 16-bit PCM WAV file instead of using the audio device; use - for stdout.
    #[arg(value_name = "OUTPUT")]
    output: Option<PathBuf>,

    /// Audio output device ID from `csplay device list`.
    #[arg(long, value_name = "ID", conflicts_with = "output")]
    output_device: Option<String>,

    /// Output sample rate in Hz (WAV default: 44100; device default otherwise).
    #[arg(long, value_name = "HZ", value_parser = clap::value_parser!(u32).range(1..))]
    sample_rate: Option<u32>,

    /// PDX sample file for MDX/MML (otherwise resolved alongside the input).
    #[arg(long, value_name = "PDX_FILE")]
    pdx: Option<PathBuf>,

    /// Zero-based track index for XGM/XGZ (default: 0).
    #[arg(long, value_name = "INDEX")]
    xgm_track: Option<usize>,

    /// Raw YM2608 rhythm ROM for VGM/VGZ or S98 playback.
    #[arg(long, value_name = "ROM_FILE")]
    ym2608_rhythm_rom: Option<PathBuf>,

    /// Raw YMF278B ROM for VGM/VGZ playback.
    #[arg(long, value_name = "ROM_FILE")]
    ymf278b_rom: Option<PathBuf>,

    /// Number of playthroughs (default: 2; 0 means 1).
    #[arg(
        long,
        value_name = "COUNT",
        default_value = "2",
        conflicts_with = "infinite"
    )]
    loop_count: Option<u32>,

    /// Fade after the final loop, in 44,100 Hz samples (default: 88,200; 0 disables).
    #[arg(long, value_name = "SAMPLES", default_value = "88200")]
    fadeout_samples: Option<u32>,

    /// Repeat indefinitely when the file has a loop point.
    #[arg(long, conflicts_with = "output")]
    infinite: bool,

    /// Override the VGM loop modifier (0 means the default multiplier).
    #[arg(long)]
    loop_modifier: Option<u8>,

    /// Override the VGM signed loop base.
    #[arg(long, allow_hyphen_values = true)]
    loop_base: Option<i8>,

    /// Enable the VGM PWM bad-rip workaround (default: true).
    #[arg(long, value_name = "BOOL")]
    compat_vgm_pwm: Option<bool>,

    /// Approximate VGM or S98 AY8910 with YM2149 (default: true).
    #[arg(long, value_name = "BOOL")]
    ay8910_ym2149: Option<bool>,

    /// Use native AY-3-8910/8912/8913 emulation instead of YM2149 approximation.
    #[arg(long, conflicts_with = "ay8910_ym2149")]
    ay8910_native: bool,

    /// Do not display playback progress on standard output.
    #[arg(long)]
    no_progress: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Manage audio output devices.
    Device {
        #[command(subcommand)]
        command: DeviceCommand,
    },
}

#[derive(Debug, Subcommand)]
enum DeviceCommand {
    /// List audio output device IDs and names.
    List,
}

fn main() -> Result<()> {
    let Args {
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
        command,
    } = Args::parse();
    if let Some(Command::Device {
        command: DeviceCommand::List,
    }) = command
    {
        for (id, name) in audio_output_devices()? {
            println!(
                "{id}\t{}",
                name.split_whitespace().collect::<Vec<_>>().join(" ")
            );
        }
        return Ok(());
    }
    crate::play(PlayOptions {
        file: file.expect("clap requires FILE for playback"),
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_list_and_output_device_arguments() {
        let args = Args::try_parse_from(["csplay", "device", "list"]).unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Device {
                command: DeviceCommand::List
            })
        ));
        assert!(args.file.is_none());
        assert!(Args::try_parse_from(["csplay", "device"]).is_err());
        assert!(Args::try_parse_from(["csplay"]).is_err());
        let args =
            Args::try_parse_from(["csplay", "song.vgm", "--output-device", "alsa:test"]).unwrap();
        assert_eq!(args.output_device.as_deref(), Some("alsa:test"));
        assert!(
            Args::try_parse_from([
                "csplay",
                "song.vgm",
                "song.wav",
                "--output-device",
                "alsa:test"
            ])
            .is_err()
        );
        assert!(
            Args::try_parse_from(["csplay", "song.vgm", "-", "--output-device", "alsa:test"])
                .is_err()
        );
    }

    #[test]
    fn play_options_follow_soundlog_loop_semantics() {
        let args = Args::try_parse_from([
            "csplay",
            "song.vgz",
            "--loop-count",
            "2",
            "--fadeout-samples",
            "44100",
            "--loop-modifier",
            "16",
            "--loop-base",
            "-1",
            "--compat-vgm-pwm",
            "false",
            "--ym2608-rhythm-rom",
            "ym2608.rom",
            "--ymf278b-rom",
            "yrw801.rom",
        ])
        .unwrap();
        let Args {
            loop_count,
            fadeout_samples,
            loop_modifier,
            loop_base,
            compat_vgm_pwm,
            ym2608_rhythm_rom,
            ymf278b_rom,
            ..
        } = args;
        assert_eq!(
            (loop_count, loop_modifier, loop_base),
            (Some(2), Some(16), Some(-1))
        );
        assert_eq!(fadeout_samples, Some(44_100));
        assert_eq!(compat_vgm_pwm, Some(false));
        assert_eq!(ym2608_rhythm_rom, Some(PathBuf::from("ym2608.rom")));
        assert_eq!(ymf278b_rom, Some(PathBuf::from("yrw801.rom")));
        assert!(
            Args::try_parse_from(["csplay", "song.vgm", "--loop-count", "2", "--infinite",])
                .is_err()
        );
    }

    #[test]
    fn playback_defaults_to_two_loops_and_two_second_fade() {
        let Args {
            loop_count,
            fadeout_samples,
            ..
        } = Args::try_parse_from(["csplay", "song.vgm"]).unwrap();
        assert_eq!(loop_count, Some(2));
        assert_eq!(fadeout_samples, Some(88_200));
    }

    #[test]
    fn wav_output_is_positional_and_dash_is_allowed() {
        let args = Args::try_parse_from(["csplay", "song.vgm", "song.wav"]).unwrap();
        assert_eq!(args.output, Some(PathBuf::from("song.wav")));

        let args = Args::try_parse_from(["csplay", "song.vgm", "-"]).unwrap();
        assert_eq!(args.output, Some(PathBuf::from("-")));
        assert!(Args::try_parse_from(["csplay", "song.vgm", "-o", "song.wav"]).is_err());
        assert!(Args::try_parse_from(["csplay", "song.vgm", "-", "--infinite"]).is_err());
    }

    #[test]
    fn no_progress_option_defaults_off_and_can_be_enabled() {
        let args = Args::try_parse_from(["csplay", "song.vgm"]).unwrap();
        assert!(!args.no_progress);

        let args = Args::try_parse_from(["csplay", "song.vgm", "--no-progress"]).unwrap();
        assert!(args.no_progress);
    }

    #[test]
    fn ay8910_ym2149_option_accepts_explicit_booleans() {
        for (arguments, expected) in [
            (vec!["csplay", "song.vgm"], None),
            (
                vec!["csplay", "song.vgm", "--ay8910-ym2149", "true"],
                Some(true),
            ),
            (
                vec!["csplay", "song.vgm", "--ay8910-ym2149", "false"],
                Some(false),
            ),
        ] {
            assert_eq!(
                Args::try_parse_from(arguments).unwrap().ay8910_ym2149,
                expected
            );
        }
        for arguments in [
            vec!["csplay", "song.vgm", "--ay8910-ym2149"],
            vec!["csplay", "song.vgm", "--ay8910-ym2149", "invalid"],
        ] {
            assert!(Args::try_parse_from(arguments).is_err());
        }
    }

    #[test]
    fn compat_vgm_pwm_requires_boolean_value() {
        for (arguments, expected) in [
            (vec!["csplay", "song.vgm"], None),
            (
                vec!["csplay", "song.vgm", "--compat-vgm-pwm", "true"],
                Some(true),
            ),
            (
                vec!["csplay", "song.vgm", "--compat-vgm-pwm", "false"],
                Some(false),
            ),
        ] {
            let Args { compat_vgm_pwm, .. } = Args::try_parse_from(arguments).unwrap();
            assert_eq!(compat_vgm_pwm, expected);
        }
        for arguments in [
            vec!["csplay", "song.vgm", "--compat-vgm-pwm"],
            vec!["csplay", "song.vgm", "--compat-vgm-pwm", "invalid"],
            vec!["csplay", "song.vgm", "--compat-pwm", "false"],
            vec!["csplay", "song.vgm", "--no-pwm-compatibility"],
        ] {
            assert!(Args::try_parse_from(arguments).is_err());
        }
    }
}
