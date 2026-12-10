//! Command-line debugger for VGM, MDX, XGM, and S98 files.

use anyhow::Context;
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use flate2::read::GzDecoder;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;

// Use the library crate's CUI and logger.
use soundlog::mdx::convert::{AdpcmMode, MdxToVgmOptions};
use soundlog_cli::cui;
use soundlog_cli::logger::Logger;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AdpcmModeArg {
    Through,
    Resample,
    Lpf,
}

impl From<AdpcmModeArg> for AdpcmMode {
    fn from(mode: AdpcmModeArg) -> Self {
        match mode {
            AdpcmModeArg::Through => Self::Through,
            AdpcmModeArg::Resample => Self::Resample,
            AdpcmModeArg::Lpf => Self::Lpf,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum MmlOutputFormat {
    Mdx,
    Vgm,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum PdxExportFormatArg {
    #[default]
    Raw,
    Wav,
}

impl From<MmlOutputFormat> for soundlog_cli::cui::mdx::OutputFormat {
    fn from(format: MmlOutputFormat) -> Self {
        match format {
            MmlOutputFormat::Mdx => Self::Mdx,
            MmlOutputFormat::Vgm => Self::Vgm,
        }
    }
}

/// Command-line operations for inspecting and converting sound files.
#[derive(Subcommand, Debug)]
enum Commands {
    /// Test a VGM or VGZ file with a parse/build round trip and display its header
    Test {
        /// VGM or VGZ input file path (use '-' for stdin)
        #[arg(value_name = "VGM_FILE")]
        file: PathBuf,

        /// Dry-run: do not print standard one-line outputs; only emit errors/panics
        #[arg(long)]
        dry_run: bool,
    },
    /// Re-dump a VGM or VGZ file, expanding DAC streams to chip writes
    Redump {
        /// Input VGM or VGZ file path
        #[arg(value_name = "INPUT_VGM")]
        input: PathBuf,

        /// Output VGM file path (use '-' for stdout)
        #[arg(value_name = "OUTPUT_VGM")]
        output: PathBuf,

        /// Print diagnostic output after redump (re-parse output and show diagnostics)
        #[arg(long)]
        diag: bool,
    },
    /// Parse a VGM or VGZ file and display its commands, offsets, and lengths
    Parse {
        /// VGM or VGZ file path to parse
        #[arg(value_name = "VGM_FILE")]
        file: PathBuf,
    },
    /// Generate shell completion scripts
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
    /// Stream a VGM or VGZ file and display its register writes and detected events
    Stream {
        /// VGM or VGZ file path to stream
        #[arg(value_name = "VGM_FILE")]
        file: PathBuf,

        /// Dry-run mode: process the file without printing output (only errors/panics)
        #[arg(long)]
        dry_run: bool,

        /// Loop count limit (default: 1 when unspecified — play once).
        /// Pass an explicit value to override (e.g. `--loop-count 2` to play twice).
        #[arg(long)]
        loop_count: Option<u32>,

        /// VGM loop_modifier override (0 = use file default; see VGM spec §loop_modifier)
        #[arg(long)]
        loop_modifier: Option<u8>,

        /// VGM loop_base override (see VGM spec §loop_base)
        #[arg(long)]
        loop_base: Option<i8>,
    },
    /// MDX file operations
    Mdx {
        #[command(subcommand)]
        command: MdxCommands,
    },
    /// XGM v1 file operations
    Xgm {
        #[command(subcommand)]
        command: XgmCommands,
    },
    /// S98 file operations
    S98 {
        #[command(subcommand)]
        command: S98Commands,
    },
    /// PDX file operations
    Pdx {
        #[command(subcommand)]
        command: PdxCommands,
    },
}

#[derive(Subcommand, Debug)]
enum XgmCommands {
    /// Parse an XGM v1 file and display its tracks and commands
    Parse {
        /// XGM or XGZ input file path
        #[arg(value_name = "XGM_FILE")]
        input: PathBuf,
    },
    /// Test XGM parse/build round-trip and verify generated VGM
    Test {
        /// XGM or XGZ input file path
        #[arg(value_name = "XGM_FILE")]
        input: PathBuf,
        /// Zero-based track index to play
        #[arg(long, default_value_t = 0)]
        track: usize,
        /// Dry-run mode: process the file without printing diagnostics
        #[arg(long)]
        dry_run: bool,
        /// Number of whole-song playthroughs (default: 1; 0 means 1)
        #[arg(long, value_name = "COUNT", default_value_t = 1)]
        loop_count: u32,
        /// Maximum source time in seconds per traversal (0 disables the limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
        /// Maximum commands between frame waits (0 disables the limit)
        #[arg(long, value_name = "COMMANDS", default_value_t = soundlog::xgm::XgmPlaybackOptions::default().max_commands_per_frame.unwrap_or(0))]
        max_commands: u32,
    },
    /// Convert an XGM track to VGM
    Convert {
        /// XGM or XGZ input file path
        #[arg(value_name = "XGM_FILE")]
        input: PathBuf,
        /// VGM output file path
        #[arg(value_name = "VGM_FILE")]
        output: PathBuf,
        /// Zero-based track index to convert
        #[arg(long, default_value_t = 0)]
        track: usize,
        /// Number of whole-song playthroughs to write (default: 1; 0 means 1)
        #[arg(long, value_name = "COUNT", default_value_t = 1)]
        loop_count: u32,
        /// Maximum source time in seconds per traversal (0 disables the limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
        /// Maximum commands between frame waits (0 disables the limit)
        #[arg(long, value_name = "COMMANDS", default_value_t = soundlog::xgm::XgmPlaybackOptions::default().max_commands_per_frame.unwrap_or(0))]
        max_commands: u32,
    },
    /// Stream an XGM track and display its register writes and detected events
    Stream {
        /// XGM or XGZ input file path
        #[arg(value_name = "XGM_FILE")]
        input: PathBuf,
        /// Zero-based track index to stream
        #[arg(long, default_value_t = 0)]
        track: usize,
        /// Dry-run mode: process the file without printing output
        #[arg(long)]
        dry_run: bool,
        /// Number of whole-song playthroughs (default: 1; 0 means 1)
        #[arg(long, value_name = "COUNT", default_value_t = 1)]
        loop_count: u32,
        /// Maximum source time in seconds per traversal (0 disables the limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
        /// Maximum commands between frame waits (0 disables the limit)
        #[arg(long, value_name = "COMMANDS", default_value_t = soundlog::xgm::XgmPlaybackOptions::default().max_commands_per_frame.unwrap_or(0))]
        max_commands: u32,
    },
}

#[derive(Subcommand, Debug)]
enum S98Commands {
    /// Parse an S98 file and display its commands
    Parse {
        /// S98 input file path
        #[arg(value_name = "S98_FILE")]
        input: PathBuf,
    },
    /// Test S98 parse/build round-trip and verify generated VGM
    Test {
        /// S98 input file path
        #[arg(value_name = "S98_FILE")]
        input: PathBuf,
        /// Dry-run mode: process the file without printing diagnostics
        #[arg(long)]
        dry_run: bool,
        /// Number of whole-song playthroughs (default: 1; 0 means 1)
        #[arg(long, value_name = "COUNT", default_value_t = 1)]
        loop_count: u32,
        /// Maximum source time in seconds per traversal (0 disables the time limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
        /// Maximum consecutive source commands without a wait (0 disables the limit)
        #[arg(long, value_name = "COMMANDS", default_value_t = soundlog::s98::S98PlaybackOptions::default().max_commands_without_wait.unwrap_or(0))]
        max_commands: u32,
    },
    /// Convert an S98 file to VGM
    Convert {
        /// S98 input file path
        #[arg(value_name = "S98_FILE")]
        input: PathBuf,
        /// VGM output file path
        #[arg(value_name = "VGM_FILE")]
        output: PathBuf,
        /// Number of whole-song playthroughs to write (default: 1; 0 means 1)
        #[arg(long, value_name = "COUNT", default_value_t = 1)]
        loop_count: u32,
        /// Maximum source time in seconds per traversal (0 disables the time limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
        /// Maximum consecutive source commands without a wait (0 disables the limit)
        #[arg(long, value_name = "COMMANDS", default_value_t = soundlog::s98::S98PlaybackOptions::default().max_commands_without_wait.unwrap_or(0))]
        max_commands: u32,
    },
    /// Stream an S98 file and display its register writes and detected events
    Stream {
        /// S98 input file path
        #[arg(value_name = "S98_FILE")]
        input: PathBuf,
        /// Dry-run mode: process the file without printing output
        #[arg(long)]
        dry_run: bool,
        /// Number of whole-song playthroughs (default: 1; 0 means 1)
        #[arg(long, value_name = "COUNT", default_value_t = 1)]
        loop_count: u32,
        /// Maximum source time in seconds per traversal (0 disables the time limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
        /// Maximum consecutive source commands without a wait (0 disables the limit)
        #[arg(long, value_name = "COMMANDS", default_value_t = soundlog::s98::S98PlaybackOptions::default().max_commands_without_wait.unwrap_or(0))]
        max_commands: u32,
    },
}

#[derive(Subcommand, Debug)]
enum MdxCommands {
    /// Parse, compile, and check finite lazy playback of MML without loading PDX
    ///
    /// Uses synthetic PCM samples, not actual PDX data. Runtime diagnostics
    /// include MML source locations when available and zero-based MDX indices.
    Check {
        /// MML source file to parse, or '-' to read from stdin
        #[arg(value_name = "MML_FILE")]
        input: PathBuf,

        /// Read source from stdin while using MML_FILE for diagnostic locations
        #[arg(long)]
        stdin: bool,

        /// Print the parsed MML syntax tree
        #[arg(short, long)]
        verbose: bool,

        /// Only parse MML, skipping compilation and playback
        #[arg(long)]
        parse_only: bool,

        /// Number of whole-song playthroughs to check
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..), conflicts_with = "parse_only")]
        loop_count: u32,

        /// Maximum playback ticks; reaching this limit reports an incomplete check
        #[arg(long, default_value_t = 100_000, value_parser = clap::value_parser!(u32).range(1..), conflicts_with = "parse_only")]
        max_ticks: u32,

        /// Maximum executed MDX commands, including commands within a single tick
        #[arg(long, default_value_t = 1_000_000, value_parser = clap::value_parser!(u32).range(1..), conflicts_with = "parse_only")]
        max_commands: u32,
    },
    /// Compile an MML source file into an MDX or VGM binary file
    Compile {
        /// MML source file to parse
        #[arg(value_name = "MML_FILE")]
        input: PathBuf,

        /// Output MDX or VGM file path
        #[arg(value_name = "OUTPUT_FILE")]
        output: PathBuf,

        /// Output format. VGM output uses default settings with native looping (same as `mdx convert --native-loop`).
        #[arg(long, value_enum, default_value_t = MmlOutputFormat::Mdx)]
        output_format: MmlOutputFormat,

        /// ADPCM processing mode for VGM output
        #[arg(long, value_enum, default_value_t = AdpcmModeArg::Through)]
        adpcm_mode: AdpcmModeArg,

        /// Skip bounded playback validation for MDX output (VGM conversion still reports playback errors)
        #[arg(long)]
        no_playback_check: bool,
    },
    /// Parse an MDX or MML file and display its track commands
    Parse {
        /// MDX or MML input file path
        #[arg(value_name = "MDX_OR_MML_FILE")]
        input: PathBuf,

        /// Optional PDX file to parse alongside an MDX input
        #[arg(long, value_name = "PDX_FILE")]
        pdx: Option<PathBuf>,
    },
    /// Convert an MDX file and verify that the generated VGM parses
    Test {
        /// MDX input file path
        #[arg(value_name = "MDX_FILE")]
        input: PathBuf,

        /// Optional PDX file used for PCM references
        #[arg(long, value_name = "PDX_FILE")]
        pdx: Option<PathBuf>,

        /// Dry-run mode: process the file without printing diagnostics
        #[arg(long)]
        dry_run: bool,

        /// YM2151 clock in Hz
        #[arg(long, default_value_t = 4_000_000)]
        ym2151_clock: u32,

        /// OKIM6258 clock in Hz (only used for files with PCM8/PCM8A tracks)
        #[arg(long, default_value_t = soundlog::mdx::pcm_mixer::PCM8_RECOMMENDED_OKIM6258_CLOCK_HZ)]
        okim6258_clock: u32,

        /// Number of whole-song playthroughs; COUNT follows VGM semantics (0 means 1)
        #[arg(long, value_name = "COUNT")]
        loop_count: Option<u32>,

        /// ADPCM mode: through, resample, or lpf (default: through)
        #[arg(long, value_enum, default_value_t = AdpcmModeArg::Through)]
        adpcm_mode: AdpcmModeArg,
        /// Maximum source time in seconds between shared loop boundaries (0 disables the limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
    },
    /// Convert an MDX file to a VGM file
    Convert {
        /// MDX input file path
        #[arg(value_name = "MDX_FILE")]
        input: PathBuf,

        /// VGM output file path
        #[arg(value_name = "VGM_FILE")]
        output: PathBuf,

        /// Optional PDX file used for PCM references
        #[arg(long, value_name = "PDX_FILE")]
        pdx: Option<PathBuf>,

        /// YM2151 clock in Hz
        #[arg(long, default_value_t = 4_000_000)]
        ym2151_clock: u32,

        /// OKIM6258 clock in Hz
        #[arg(long, default_value_t = soundlog::mdx::pcm_mixer::PCM8_RECOMMENDED_OKIM6258_CLOCK_HZ)]
        okim6258_clock: u32,

        /// Number of whole-song playthroughs to write (default: 1; 0 means 1; no VGM loop point)
        #[arg(long, value_name = "COUNT", conflicts_with = "native_loop")]
        loop_count: Option<u32>,

        /// Use a native VGM loop point instead of a finite loop count.
        /// Sets VGM header loop_offset and loop_samples when a loop is detected.
        /// The estimated loop point may be inaccurate for per-track MDX F1 loops.
        #[arg(long, conflicts_with = "loop_count")]
        native_loop: bool,

        /// ADPCM mode: through, resample, or lpf
        #[arg(long, value_enum, default_value_t = AdpcmModeArg::Through)]
        adpcm_mode: AdpcmModeArg,
        /// Maximum source time in seconds between shared loop boundaries (0 disables the limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
    },
    /// Convert an MDX or MML file lazily to a command stream and print register writes
    /// and events in the same format as `soundlog stream`
    Stream {
        /// MDX or MML input file path
        #[arg(value_name = "MDX_OR_MML_FILE")]
        input: PathBuf,

        /// Optional PDX file used for PCM references
        #[arg(long, value_name = "PDX_FILE")]
        pdx: Option<PathBuf>,

        /// Dry-run mode: process the file without printing output (only errors/panics)
        #[arg(long)]
        dry_run: bool,

        /// YM2151 clock in Hz
        #[arg(long, default_value_t = 4_000_000)]
        ym2151_clock: u32,

        /// OKIM6258 clock in Hz (only used for files with PCM8/PCM8A tracks;
        /// see `MdxCommands::Test`'s `okim6258_clock`)
        #[arg(long, default_value_t = soundlog::mdx::pcm_mixer::PCM8_RECOMMENDED_OKIM6258_CLOCK_HZ)]
        okim6258_clock: u32,

        /// Number of whole-song playthroughs (default: 1; COUNT follows VGM semantics, 0 means 1)
        #[arg(long, value_name = "COUNT")]
        loop_count: Option<u32>,

        /// ADPCM mode: through, resample, or lpf (default: through)
        #[arg(long, value_enum, default_value_t = AdpcmModeArg::Through)]
        adpcm_mode: AdpcmModeArg,
        /// Maximum source time in seconds between shared loop boundaries (0 disables the limit)
        #[arg(long, value_name = "SECONDS", default_value_t = 1200)]
        max_seconds: u32,
    },
}

#[derive(Subcommand, Debug)]
enum PdxCommands {
    /// Validate a PDX file and display its banks and sample allocation
    Test {
        /// PDX input file
        #[arg(value_name = "PDX_FILE")]
        input: PathBuf,

        /// Dry-run: validate the file without printing its summary
        #[arg(long)]
        dry_run: bool,
    },
    /// Convert WAV/raw samples to ADPCM as needed and write a PDX file
    #[command(override_usage = "soundlog pdx build [OPTIONS] <INPUT_WAV_OR_RAW>... <OUTPUT_PDX>")]
    Build {
        /// Input WAV/raw samples followed by the output PDX path
        #[arg(value_name = "INPUT_WAV_OR_RAW_OR_OUTPUT_PDX", num_args = 2..)]
        files: Vec<PathBuf>,

        /// Print detailed input and output information
        #[arg(short = 'v', long)]
        verbose: bool,

        /// Skip 16-bit WAV PCM scaling; the ADPCM encoder still clamps to signed 12-bit
        #[arg(long)]
        disable_12bit_conversion: bool,

        /// Store the PDX payload using LZ compression
        #[arg(long)]
        enable_lz: bool,
    },
    /// Export PDX samples as raw ADPCM bytes or mono WAV files
    ///
    /// LZ-compressed PDX input is decompressed first. Raw output contains the
    /// original ADPCM sample bytes, not the PDX-level LZ stream.
    Export {
        /// Input PDX file
        #[arg(value_name = "INPUT_PDX")]
        input: PathBuf,

        /// Directory for exported sample files
        #[arg(value_name = "OUTPUT_DIR")]
        output_dir: PathBuf,

        /// Sample rate for WAV output (ignored for raw output)
        #[arg(long, default_value_t = 15_625, value_name = "HZ")]
        sample_rate: u32,

        /// Export samples as raw ADPCM bytes or decoded WAV audio
        #[arg(long, value_enum, default_value_t = PdxExportFormatArg::Raw)]
        output_format: PdxExportFormatArg,
        /// Print detailed information about exported samples
        #[arg(short = 'v', long)]
        verbose: bool,
    },
}

#[derive(Parser, Debug)]
#[command(
     name = "soundlog",
     author = env!("CARGO_PKG_AUTHORS"),
     version = env!("CARGO_PKG_VERSION"),
     about = env!("CARGO_PKG_DESCRIPTION"),
 )]
struct Args {
    /// Command to run.
    #[command(subcommand)]
    command: Commands,
}

/// Maximum input file size before gzip decompression (64 MiB).
const MAX_INPUT_FILE_SIZE: usize = 64 * 1024 * 1024;

/// Maximum gzip output size (64 MiB).
const MAX_GZIP_OUTPUT_SIZE: usize = 64 * 1024 * 1024;

/// Reads at most one byte beyond the limit to distinguish exact-size input from overflow.
fn read_bytes_with_limit(
    reader: impl Read,
    limit: usize,
    description: &str,
) -> anyhow::Result<Vec<u8>> {
    let read_limit = u64::try_from(limit)
        .ok()
        .and_then(|limit| limit.checked_add(1))
        .context("byte limit is too large")?;
    let mut data = Vec::new();
    reader
        .take(read_limit)
        .read_to_end(&mut data)
        .with_context(|| format!("failed to read {description}"))?;
    anyhow::ensure!(
        data.len() <= limit,
        "{description} size limit exceeded: limit {limit} bytes"
    );
    Ok(data)
}

/// Reads VGM/VGZ input with bounded file and gzip output sizes.
fn load_bytes_from_path(path: &PathBuf) -> anyhow::Result<Vec<u8>> {
    load_bytes_from_path_with_limits(path, MAX_INPUT_FILE_SIZE, MAX_GZIP_OUTPUT_SIZE)
}

/// Reads an uncompressed S98 file with the same input-size limit as VGM files.
fn load_s98_bytes(path: &Path) -> anyhow::Result<Vec<u8>> {
    let file =
        fs::File::open(path).with_context(|| format!("failed to open file: {}", path.display()))?;
    read_bytes_with_limit(
        file,
        MAX_INPUT_FILE_SIZE,
        &format!("S98 input file {}", path.display()),
    )
}

/// Reads a path with independent input and gzip output limits.
fn load_bytes_from_path_with_limits(
    path: &PathBuf,
    input_limit: usize,
    gzip_output_limit: usize,
) -> anyhow::Result<Vec<u8>> {
    let file =
        fs::File::open(path).with_context(|| format!("failed to open file: {}", path.display()))?;
    let data = read_bytes_with_limit(file, input_limit, &format!("input file {}", path.display()))?;

    // Detect gzip by extension or by header (0x1f 0x8b)
    let is_gzip = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("vgz") || s.eq_ignore_ascii_case("gz"))
        .unwrap_or(false)
        || (data.len() >= 2 && data[0] == 0x1f && data[1] == 0x8b);

    if is_gzip {
        read_bytes_with_limit(
            GzDecoder::new(Cursor::new(data)),
            gzip_output_limit,
            &format!("gzip output for {}", path.display()),
        )
    } else {
        Ok(data)
    }
}

/// Entry point.
///
/// This binary uses the library crate's CUI modules and logging macros.
fn main() {
    let args = Args::parse();
    // Create a default logger; some subcommands will override this based on their dry_run flags.
    let mut logger = Arc::new(Logger::new_stdout(false));

    // Handle subcommands
    match args.command {
        Commands::Mdx { command } => match command {
            MdxCommands::Check {
                input,
                stdin,
                verbose,
                parse_only,
                loop_count,
                max_ticks,
                max_commands,
            } => match cui::mdx::check_with_options(
                &input,
                verbose,
                stdin,
                cui::mdx::CheckOptions {
                    parse_only,
                    loop_count,
                    limits: soundlog::mdx::convert::MdxPlaybackCheckLimits {
                        max_ticks,
                        max_commands,
                    },
                },
            ) {
                Ok(()) => process::exit(0),
                Err(error) => {
                    soundlog_cli::log_error!(&*logger, "{error:#}");
                    process::exit(1);
                }
            },
            MdxCommands::Compile {
                input,
                output,
                output_format,
                adpcm_mode,
                no_playback_check,
            } => {
                match cui::mdx::compile_with_playback_check(
                    &input,
                    &output,
                    output_format.into(),
                    adpcm_mode.into(),
                    !no_playback_check,
                ) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "{error:#}");
                        process::exit(1);
                    }
                }
            }
            MdxCommands::Parse { input, pdx } => {
                match cui::mdx::parse_mdx(&input, pdx.as_deref(), logger.clone()) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "{error:#}");
                        process::exit(1);
                    }
                }
            }
            MdxCommands::Test {
                input,
                pdx,
                dry_run,
                ym2151_clock,
                okim6258_clock,
                loop_count,
                adpcm_mode,
                max_seconds,
            } => {
                logger = Arc::new(Logger::new_stdout(dry_run));
                let options = MdxToVgmOptions {
                    ym2151_clock,
                    okim6258_clock,
                    loop_count,
                    adpcm_mode: adpcm_mode.into(),
                    max_duration: duration_limit(max_seconds),
                    ..Default::default()
                };
                match cui::mdx::test_mdx(&input, pdx.as_deref(), logger.clone(), &options) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "mdx test failed: {}", error);
                        process::exit(1);
                    }
                }
            }
            MdxCommands::Convert {
                input,
                output,
                pdx,
                ym2151_clock,
                okim6258_clock,
                loop_count,
                native_loop,
                adpcm_mode,
                max_seconds,
            } => {
                let options = MdxToVgmOptions {
                    ym2151_clock,
                    okim6258_clock,
                    loop_count: if native_loop {
                        None
                    } else {
                        Some(loop_count.unwrap_or(1))
                    },
                    adpcm_mode: adpcm_mode.into(),
                    max_duration: duration_limit(max_seconds),
                    ..Default::default()
                };
                match cui::mdx::convert_mdx(&input, &output, pdx.as_deref(), &options) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "mdx convert failed: {}", error);
                        process::exit(1);
                    }
                }
            }
            MdxCommands::Stream {
                input,
                pdx,
                dry_run,
                ym2151_clock,
                okim6258_clock,
                loop_count,
                adpcm_mode,
                max_seconds,
            } => {
                // Configure logger according to dry_run so main's messages respect it.
                logger = Arc::new(Logger::new_stdout(dry_run));
                let loop_count = loop_count.or(Some(1));
                let options = MdxToVgmOptions {
                    ym2151_clock,
                    okim6258_clock,
                    loop_count,
                    adpcm_mode: adpcm_mode.into(),
                    max_duration: duration_limit(max_seconds),
                    ..Default::default()
                };
                match cui::mdx::stream_mdx(&input, pdx.as_deref(), logger.clone(), &options) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "{error:#}");
                        process::exit(1);
                    }
                }
            }
        },
        Commands::Xgm { command } => match command {
            XgmCommands::Parse { input } => match load_bytes_from_path(&input) {
                Ok(bytes) => match cui::xgm::parse_xgm(&input, &bytes, logger.clone()) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "xgm parse failed: {error:#}");
                        process::exit(1);
                    }
                },
                Err(error) => {
                    soundlog_cli::log_error!(&*logger, "failed to read XGM file: {error:#}");
                    process::exit(1);
                }
            },
            XgmCommands::Test {
                input,
                track,
                dry_run,
                loop_count,
                max_seconds,
                max_commands,
            } => {
                logger = Arc::new(Logger::new_stdout(dry_run));
                match load_bytes_from_path(&input) {
                    Ok(bytes) => match cui::xgm::test_xgm(
                        &input,
                        &bytes,
                        logger.clone(),
                        xgm_playback_options(track, loop_count, max_seconds, max_commands),
                    ) {
                        Ok(()) => process::exit(0),
                        Err(error) => {
                            soundlog_cli::log_error!(&*logger, "xgm test failed: {error:#}");
                            process::exit(1);
                        }
                    },
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "failed to read XGM file: {error:#}");
                        process::exit(1);
                    }
                }
            }
            XgmCommands::Convert {
                input,
                output,
                track,
                loop_count,
                max_seconds,
                max_commands,
            } => match load_bytes_from_path(&input) {
                Ok(bytes) => match cui::xgm::convert_xgm(
                    &input,
                    &output,
                    &bytes,
                    xgm_playback_options(track, loop_count, max_seconds, max_commands),
                ) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "xgm convert failed: {error:#}");
                        process::exit(1);
                    }
                },
                Err(error) => {
                    soundlog_cli::log_error!(&*logger, "failed to read XGM file: {error:#}");
                    process::exit(1);
                }
            },
            XgmCommands::Stream {
                input,
                track,
                dry_run,
                loop_count,
                max_seconds,
                max_commands,
            } => {
                logger = Arc::new(Logger::new_stdout(dry_run));
                match load_bytes_from_path(&input) {
                    Ok(bytes) => match cui::xgm::stream_xgm(
                        &input,
                        &bytes,
                        logger.clone(),
                        xgm_playback_options(track, loop_count, max_seconds, max_commands),
                    ) {
                        Ok(()) => process::exit(0),
                        Err(error) => {
                            soundlog_cli::log_error!(&*logger, "xgm stream failed: {error:#}");
                            process::exit(1);
                        }
                    },
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "failed to read XGM file: {error:#}");
                        process::exit(1);
                    }
                }
            }
        },
        Commands::S98 { command } => match command {
            S98Commands::Parse { input } => match load_s98_bytes(&input) {
                Ok(bytes) => match cui::s98::parse_s98(&input, &bytes, logger.clone()) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "s98 parse failed: {error:#}");
                        process::exit(1);
                    }
                },
                Err(error) => {
                    soundlog_cli::log_error!(&*logger, "failed to read S98 file: {error:#}");
                    process::exit(1);
                }
            },
            S98Commands::Test {
                input,
                dry_run,
                loop_count,
                max_seconds,
                max_commands,
            } => {
                logger = Arc::new(Logger::new_stdout(dry_run));
                match load_s98_bytes(&input) {
                    Ok(bytes) => match cui::s98::test_s98(
                        &input,
                        &bytes,
                        logger.clone(),
                        s98_playback_options(loop_count, max_seconds, max_commands),
                    ) {
                        Ok(()) => process::exit(0),
                        Err(error) => {
                            soundlog_cli::log_error!(&*logger, "s98 test failed: {error:#}");
                            process::exit(1);
                        }
                    },
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "failed to read S98 file: {error:#}");
                        process::exit(1);
                    }
                }
            }
            S98Commands::Convert {
                input,
                output,
                loop_count,
                max_seconds,
                max_commands,
            } => match load_s98_bytes(&input) {
                Ok(bytes) => match cui::s98::convert_s98(
                    &input,
                    &output,
                    &bytes,
                    s98_playback_options(loop_count, max_seconds, max_commands),
                ) {
                    Ok(()) => process::exit(0),
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "s98 convert failed: {error:#}");
                        process::exit(1);
                    }
                },
                Err(error) => {
                    soundlog_cli::log_error!(&*logger, "failed to read S98 file: {error:#}");
                    process::exit(1);
                }
            },
            S98Commands::Stream {
                input,
                dry_run,
                loop_count,
                max_seconds,
                max_commands,
            } => {
                logger = Arc::new(Logger::new_stdout(dry_run));
                match load_s98_bytes(&input) {
                    Ok(bytes) => match cui::s98::stream_s98(
                        &input,
                        &bytes,
                        logger.clone(),
                        s98_playback_options(loop_count, max_seconds, max_commands),
                    ) {
                        Ok(()) => process::exit(0),
                        Err(error) => {
                            soundlog_cli::log_error!(&*logger, "s98 stream failed: {error:#}");
                            process::exit(1);
                        }
                    },
                    Err(error) => {
                        soundlog_cli::log_error!(&*logger, "failed to read S98 file: {error:#}");
                        process::exit(1);
                    }
                }
            }
        },
        Commands::Pdx {
            command: PdxCommands::Test { input, dry_run },
        } => {
            logger = Arc::new(Logger::new_stdout(dry_run));
            match cui::pdx::test_pdx(&input, logger.clone()) {
                Ok(()) => process::exit(0),
                Err(error) => {
                    soundlog_cli::log_error!(&*logger, "PDX test failed: {error:#}");
                    process::exit(1);
                }
            }
        }
        Commands::Pdx {
            command:
                PdxCommands::Build {
                    files,
                    verbose,
                    disable_12bit_conversion,
                    enable_lz,
                },
        } => match cui::pdx::build_pdx_with_report(&files, enable_lz, disable_12bit_conversion) {
            Ok(report) => {
                if verbose {
                    let stdout_logger = Logger::new_stdout(false);
                    if let Err(error) = cui::pdx::log_build_report(&report, &stdout_logger) {
                        let stderr_logger = Logger::new_stderr(false);
                        soundlog_cli::log_error!(
                            &stderr_logger,
                            "failed to write PDX build report: {error:#}"
                        );
                        process::exit(1);
                    }
                }
                process::exit(0);
            }
            Err(error) => {
                let stderr_logger = Logger::new_stderr(false);
                soundlog_cli::log_error!(&stderr_logger, "PDX build failed: {error:#}");
                process::exit(1);
            }
        },
        Commands::Pdx {
            command:
                PdxCommands::Export {
                    input,
                    output_dir,
                    sample_rate,
                    output_format,
                    verbose,
                },
        } => match cui::pdx::export_pdx_with_report(
            &input,
            &output_dir,
            sample_rate,
            match output_format {
                PdxExportFormatArg::Raw => cui::pdx::PdxExportFormat::Raw,
                PdxExportFormatArg::Wav => cui::pdx::PdxExportFormat::Wav,
            },
        ) {
            Ok(report) => {
                if verbose {
                    let stdout_logger = Logger::new_stdout(false);
                    if let Err(error) = cui::pdx::log_export_report(&report, &stdout_logger) {
                        let stderr_logger = Logger::new_stderr(false);
                        soundlog_cli::log_error!(
                            &stderr_logger,
                            "failed to write PDX export report: {error:#}"
                        );
                        process::exit(1);
                    }
                }
                process::exit(0);
            }
            Err(error) => {
                let stderr_logger = Logger::new_stderr(false);
                soundlog_cli::log_error!(&stderr_logger, "PDX export failed: {error:#}");
                process::exit(1);
            }
        },
        Commands::Test { file, dry_run } => {
            // Configure logger according to dry_run so main's messages respect it.
            logger = Arc::new(Logger::new_stdout(dry_run));
            // Pass `dry_run` through directly so that `--dry-run` results in no normal/stdout output
            match load_bytes_from_path(&file) {
                Ok(bytes) => {
                    match cui::vgm::test_roundtrip(&file, bytes, dry_run) {
                        Ok(_) => process::exit(0),
                        Err(e) => {
                            // Qualify macro with crate name so the exported macro is resolved.
                            soundlog_cli::log_error!(&*logger, "test_roundtrip failed: {}", e);
                            process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    soundlog_cli::log_error!(&*logger, "failed to read input for test: {}", e);
                    process::exit(1);
                }
            }
        }
        Commands::Redump {
            input,
            output,
            diag,
        } => {
            // Load input bytes
            match load_bytes_from_path(&input) {
                Ok(bytes) => {
                    // Call redump_vgm (preserves original loop and fadeout information from the file)
                    match cui::vgm::redump_vgm(&input, &output, bytes, diag) {
                        Ok(_) => {
                            // redump succeeded; diagnostics (if diag) are produced inside `redump_vgm`.
                            process::exit(0);
                        }
                        Err(e) => {
                            soundlog_cli::log_error!(&*logger, "redump failed: {}", e);
                            process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    soundlog_cli::log_error!(&*logger, "failed to read input for redump: {}", e);
                    process::exit(1);
                }
            }
        }
        Commands::Parse { file } => {
            // Load file
            match load_bytes_from_path(&file) {
                Ok(bytes) => {
                    // Call parse_vgm (pass logger Arc so the parse path can use centralized logging)
                    match cui::vgm::parse_vgm(&file, bytes, logger.clone()) {
                        Ok(_) => {
                            process::exit(0);
                        }
                        Err(e) => {
                            soundlog_cli::log_error!(&*logger, "parse failed: {}", e);
                            process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    soundlog_cli::log_error!(&*logger, "failed to read file: {}", e);
                    process::exit(1);
                }
            }
        }
        Commands::Completions { shell } => {
            let mut command = Args::command();
            let mut stdout = std::io::stdout();
            generate(shell, &mut command, "soundlog", &mut stdout);
            process::exit(0);
        }
        Commands::Stream {
            file,
            dry_run,
            loop_count,
            loop_modifier,
            loop_base,
        } => {
            // Configure logger according to dry_run so main-level messages respect it.
            logger = Arc::new(Logger::new_stdout(dry_run));
            match load_bytes_from_path(&file) {
                Ok(bytes) => {
                    // Default loop_count to Some(1) when unspecified
                    let loop_count = loop_count.or(Some(1));
                    // Process the VGM stream.
                    match cui::stream::stream_vgm(
                        &file,
                        bytes,
                        logger.clone(),
                        loop_count,
                        loop_modifier,
                        loop_base,
                    ) {
                        Ok(_) => {
                            process::exit(0);
                        }
                        Err(e) => {
                            soundlog_cli::log_error!(&*logger, "stream failed: {}", e);
                            process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    soundlog_cli::log_error!(&*logger, "failed to read file: {}", e);
                    process::exit(1);
                }
            }
        }
    }
}

fn duration_limit(seconds: u32) -> Option<std::time::Duration> {
    (seconds != 0).then(|| std::time::Duration::from_secs(u64::from(seconds)))
}

fn s98_playback_options(
    loop_count: u32,
    max_seconds: u32,
    max_commands: u32,
) -> soundlog::s98::S98PlaybackOptions {
    soundlog::s98::S98PlaybackOptions {
        loop_count: Some(loop_count),
        max_duration: duration_limit(max_seconds),
        max_commands_without_wait: (max_commands != 0).then_some(max_commands),
    }
}

fn xgm_playback_options(
    track: usize,
    loop_count: u32,
    max_seconds: u32,
    max_commands: u32,
) -> soundlog::xgm::XgmPlaybackOptions {
    soundlog::xgm::XgmPlaybackOptions {
        track,
        loop_count: Some(loop_count),
        max_duration: duration_limit(max_seconds),
        max_commands_per_frame: (max_commands != 0).then_some(max_commands),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct InputFile(PathBuf);

    impl InputFile {
        fn new(name: &str, data: &[u8]) -> Self {
            static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);
            let input = Self(std::env::temp_dir().join(format!(
                "soundlog-input-{}-{}-{name}",
                process::id(),
                NEXT_FILE.fetch_add(1, Ordering::Relaxed)
            )));
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&input.0)
                .unwrap()
                .write_all(data)
                .unwrap();
            input
        }
    }

    impl Drop for InputFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn gzip_input(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn input_read_limit_accepts_exact_size_and_stops_after_one_extra_byte() {
        for (data, limit, accepted) in [
            (&b""[..], 0, true),
            (&b"x"[..], 0, false),
            (&b"abc"[..], 4, true),
            (&b"abcd"[..], 4, true),
            (&b"abcde"[..], 4, false),
            (&b"abcdefgh"[..], 4, false),
        ] {
            let mut reader = Cursor::new(data);
            let result = read_bytes_with_limit(&mut reader, limit, "input");
            assert_eq!(reader.position() as usize, data.len().min(limit + 1));
            if accepted {
                assert_eq!(result.unwrap(), data);
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    format!("input size limit exceeded: limit {limit} bytes")
                );
            }
        }
    }

    #[test]
    fn input_load_plain_file_limits() {
        for size in [0, 3, 4, 5] {
            let data = vec![0; size];
            let input = InputFile::new("plain.vgm", &data);
            assert_eq!(load_bytes_from_path(&input.0).unwrap(), data);
            let result = load_bytes_from_path_with_limits(&input.0, 4, 0);
            if size <= 4 {
                assert_eq!(result.unwrap(), data);
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    format!(
                        "input file {} size limit exceeded: limit 4 bytes",
                        input.0.display()
                    )
                );
            }
        }
    }

    #[test]
    fn input_load_gzip_limits_are_independent_and_detection_is_preserved() {
        for data in [&b""[..], &b"Vgm "[..]] {
            let compressed = gzip_input(data);
            for name in [
                "song.vgz", "song.VGZ", "song.xgz", "song.XGZ", "song.gz", "song.GZ", "song.vgm",
                "song",
            ] {
                let input = InputFile::new(name, &compressed);
                assert_eq!(load_bytes_from_path(&input.0).unwrap(), data);
                assert_eq!(
                    load_bytes_from_path_with_limits(&input.0, compressed.len(), data.len())
                        .unwrap(),
                    data
                );
                let error =
                    load_bytes_from_path_with_limits(&input.0, compressed.len() - 1, data.len())
                        .unwrap_err();
                assert_eq!(
                    error.to_string(),
                    format!(
                        "input file {} size limit exceeded: limit {} bytes",
                        input.0.display(),
                        compressed.len() - 1
                    )
                );
                if !data.is_empty() {
                    let error = load_bytes_from_path_with_limits(
                        &input.0,
                        compressed.len(),
                        data.len() - 1,
                    )
                    .unwrap_err();
                    assert_eq!(
                        error.to_string(),
                        format!(
                            "gzip output for {} size limit exceeded: limit {} bytes",
                            input.0.display(),
                            data.len() - 1
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn input_load_highly_compressed_gzip_is_bounded() {
        let data = vec![0; 64 * 1024];
        let compressed = gzip_input(&data);
        assert!(compressed.len() < 1024);
        let input = InputFile::new("compressed.vgz", &compressed);
        let error = load_bytes_from_path_with_limits(&input.0, 1024, 128).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "gzip output for {} size limit exceeded: limit 128 bytes",
                input.0.display()
            )
        );
    }

    #[test]
    fn input_load_corrupt_gzip_preserves_io_errors() {
        let compressed = gzip_input(b"Vgm ");
        let mut bad_crc = compressed.clone();
        let crc_offset = bad_crc.len() - 8;
        bad_crc[crc_offset] ^= 1;
        for (name, data) in [
            ("empty.vgz", Vec::new()),
            ("plain.gz", b"not gzip".to_vec()),
            ("header", vec![0x1f, 0x8b]),
            ("truncated.vgz", compressed[..compressed.len() - 4].to_vec()),
            ("crc.vgz", bad_crc),
        ] {
            let input = InputFile::new(name, &data);
            let error = load_bytes_from_path_with_limits(&input.0, 1024, 4).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("failed to read gzip output for {}", input.0.display())
            );
            assert!(
                error
                    .root_cause()
                    .downcast_ref::<std::io::Error>()
                    .is_some()
            );
        }
    }

    #[test]
    fn mdx_conversion_arguments_accept_duration_limits() {
        for command in ["convert", "stream", "test"] {
            for value in [None, Some("0"), Some("2"), Some("4294967295")] {
                let mut arguments = vec!["soundlog", "mdx", command, "song.mdx"];
                if command == "convert" {
                    arguments.push("song.vgm");
                }
                if let Some(value) = value {
                    arguments.extend(["--max-seconds", value]);
                }
                let args = Args::try_parse_from(arguments).unwrap();
                let max_seconds = match args.command {
                    Commands::Mdx {
                        command:
                            MdxCommands::Convert { max_seconds, .. }
                            | MdxCommands::Stream { max_seconds, .. }
                            | MdxCommands::Test { max_seconds, .. },
                    } => max_seconds,
                    _ => panic!("expected MDX conversion arguments"),
                };
                assert_eq!(
                    max_seconds,
                    value.map_or(1200, |value| value.parse().unwrap())
                );
            }
            let mut arguments = vec!["soundlog", "mdx", command, "song.mdx"];
            if command == "convert" {
                arguments.push("song.vgm");
            }
            arguments.extend(["--max-seconds", "4294967296"]);
            assert!(Args::try_parse_from(arguments).is_err());
        }
        let args = Args::try_parse_from([
            "soundlog",
            "mdx",
            "convert",
            "song.mdx",
            "song.vgm",
            "--native-loop",
            "--max-seconds",
            "2",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Commands::Mdx {
                command: MdxCommands::Convert {
                    native_loop: true,
                    max_seconds: 2,
                    ..
                }
            }
        ));
    }

    #[test]
    fn s98_subcommands_parse() {
        for arguments in [
            vec!["soundlog", "s98", "parse", "song.s98"],
            vec!["soundlog", "s98", "test", "song.s98"],
            vec!["soundlog", "s98", "convert", "song.s98", "song.vgm"],
            vec!["soundlog", "s98", "stream", "song.s98"],
        ] {
            assert!(Args::try_parse_from(arguments).is_ok());
        }
        let args = Args::try_parse_from([
            "soundlog",
            "s98",
            "convert",
            "song.s98",
            "song.vgm",
            "--loop-count",
            "3",
            "--max-seconds",
            "5000",
            "--max-commands",
            "25",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Commands::S98 {
                command: S98Commands::Convert {
                    loop_count: 3,
                    max_seconds: 5000,
                    max_commands: 25,
                    ..
                }
            }
        ));
    }

    #[test]
    fn s98_duration_limit_can_be_disabled() {
        for command in ["test", "convert", "stream"] {
            for enabled in [false, true] {
                let mut args = vec!["soundlog", "s98", command, "song.s98"];
                if command == "convert" {
                    args.push("song.vgm");
                }
                if enabled {
                    args.extend(["--max-seconds", "0"]);
                }
                let args = Args::try_parse_from(args).unwrap();
                let max_seconds = match args.command {
                    Commands::S98 {
                        command:
                            S98Commands::Test { max_seconds, .. }
                            | S98Commands::Convert { max_seconds, .. }
                            | S98Commands::Stream { max_seconds, .. },
                    } => max_seconds,
                    _ => panic!("expected S98 conversion arguments"),
                };
                let options = s98_playback_options(1, max_seconds, 100_000);
                assert_eq!(
                    options.max_duration,
                    (!enabled).then(|| std::time::Duration::from_secs(1200))
                );
            }
        }
    }

    #[test]
    fn xgm_subcommands_parse_with_track_and_limits() {
        for arguments in [
            vec!["soundlog", "xgm", "parse", "song.xgm"],
            vec!["soundlog", "xgm", "test", "song.xgz"],
            vec!["soundlog", "xgm", "convert", "song.xgm", "song.vgm"],
            vec!["soundlog", "xgm", "stream", "song.xgm"],
        ] {
            assert!(Args::try_parse_from(arguments).is_ok());
        }
        let args = Args::try_parse_from([
            "soundlog",
            "xgm",
            "convert",
            "song.xgm",
            "song.vgm",
            "--track",
            "2",
            "--loop-count",
            "3",
            "--max-seconds",
            "5000",
            "--max-commands",
            "25",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Commands::Xgm {
                command: XgmCommands::Convert {
                    track: 2,
                    loop_count: 3,
                    max_seconds: 5000,
                    max_commands: 25,
                    ..
                }
            }
        ));
    }

    #[test]
    fn mdx_compile_playback_check_is_enabled_by_default_and_can_be_skipped() {
        let args =
            Args::try_parse_from(["soundlog", "mdx", "compile", "song.mml", "song.mdx"]).unwrap();
        assert!(matches!(
            args.command,
            Commands::Mdx {
                command: MdxCommands::Compile {
                    no_playback_check: false,
                    ..
                }
            }
        ));
        let args = Args::try_parse_from([
            "soundlog",
            "mdx",
            "compile",
            "song.mml",
            "song.mdx",
            "--no-playback-check",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Commands::Mdx {
                command: MdxCommands::Compile {
                    no_playback_check: true,
                    ..
                }
            }
        ));
    }

    /// Checks default playback settings and parse-only compatibility.
    #[test]
    fn mdx_check_arguments_accept_defaults_and_parse_only() {
        let args = Args::try_parse_from(["soundlog", "mdx", "check", "song.mml"]).unwrap();
        assert!(matches!(
            args.command,
            Commands::Mdx {
                command: MdxCommands::Check {
                    parse_only: false,
                    loop_count: 1,
                    max_ticks: 100_000,
                    max_commands: 1_000_000,
                    ..
                }
            }
        ));
        let args = Args::try_parse_from([
            "soundlog",
            "mdx",
            "check",
            "song.mml",
            "--stdin",
            "--parse-only",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Commands::Mdx {
                command: MdxCommands::Check {
                    stdin: true,
                    parse_only: true,
                    ..
                }
            }
        ));
    }

    /// Checks positive execution limits and incompatible parse-only options.
    #[test]
    fn mdx_check_arguments_validate_playback_options() {
        for option in ["--loop-count", "--max-ticks", "--max-commands"] {
            assert!(Args::try_parse_from(["soundlog", "mdx", "check", "-", option, "0"]).is_err());
            assert!(
                Args::try_parse_from([
                    "soundlog",
                    "mdx",
                    "check",
                    "-",
                    "--parse-only",
                    option,
                    "2"
                ])
                .is_err()
            );
        }
        let args = Args::try_parse_from([
            "soundlog",
            "mdx",
            "check",
            "-",
            "--loop-count",
            "3",
            "--max-ticks",
            "64",
            "--max-commands",
            "1000",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Commands::Mdx {
                command: MdxCommands::Check {
                    loop_count: 3,
                    max_ticks: 64,
                    max_commands: 1000,
                    ..
                }
            }
        ));
    }
}
