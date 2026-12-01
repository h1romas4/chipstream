use std::fs;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use comfy_table::{Cell, ContentArrangement, Table, presets::NOTHING};
use soundlog::vgm::VgmStream;
use soundlog::vgm::command::{EndOfData, VgmCommand};
use soundlog::xgm::{XgmDocument, XgmPlaybackOptions, XgmVgmGenerator};
use soundlog::{VgmBuilder, VgmCommandGenerator, VgmDocument};

use crate::logger::Logger;

fn parse_document(input: &Path, bytes: &[u8]) -> Result<XgmDocument> {
    XgmDocument::parse(bytes)
        .with_context(|| format!("failed to parse XGM file: {}", input.display()))
}

fn log_summary(document: &XgmDocument, logger: &Logger) {
    if logger.is_noop() {
        return;
    }

    let _ = logger.info(format_args!("XGM v1:"));
    let mut table = Table::new();
    table.load_style(NOTHING);
    table.set_content_arrangement(ContentArrangement::Dynamic);
    table.set_header(vec![Cell::new("Field"), Cell::new("Value")]);
    table.add_row(vec![
        Cell::new("timing"),
        Cell::new(format!("{:?}", document.header.timing)),
    ]);
    table.add_row(vec![
        Cell::new("samples"),
        Cell::new(document.header.samples.iter().flatten().count().to_string()),
    ]);
    table.add_row(vec![
        Cell::new("sample_data"),
        Cell::new(format!("{} bytes", document.sample_data.len())),
    ]);
    table.add_row(vec![
        Cell::new("tracks"),
        Cell::new(document.tracks.len().to_string()),
    ]);
    for (index, track) in document.tracks.iter().enumerate() {
        table.add_row(vec![
            Cell::new(format!("track {index}")),
            Cell::new(format!(
                "{} commands{}",
                track.commands.len(),
                if track.gd3.is_some() {
                    ", GD3 metadata"
                } else {
                    ""
                }
            )),
        ]);
    }
    let _ = logger.info(format_args!("{table}"));
}

/// Parse an XGM file and display its tracks and commands.
pub fn parse_xgm(input: &Path, bytes: &[u8], logger: Arc<Logger>) -> Result<()> {
    let document = parse_document(input, bytes)?;
    log_summary(&document, &logger);
    for (track_index, track) in document.tracks.iter().enumerate() {
        let _ = logger.info(format_args!("Track {track_index}:"));
        let _ = logger.info(format_args!("{:<8} Command", "Index"));
        for (index, command) in track.commands.iter().enumerate() {
            let _ = logger.info(format_args!("{:<8} {:?}", index, command));
        }
    }
    Ok(())
}

fn to_vgm_document(
    document: XgmDocument,
    options: XgmPlaybackOptions,
    input: &Path,
) -> Result<VgmDocument> {
    let header = document.header.timing.vgm_header();
    let gd3 = document
        .tracks
        .get(options.track)
        .with_context(|| format!("XGM track {} is out of range", options.track))?
        .gd3
        .clone();
    let mut generator = XgmVgmGenerator::new(document, options)
        .with_context(|| format!("failed to initialize XGM playback: {}", input.display()))?;
    let mut commands = Vec::new();
    let mut total_samples = 0u64;
    while let Some(command) = generator
        .next_command()
        .with_context(|| format!("failed to generate VGM commands from {}", input.display()))?
    {
        let wait_samples = match &command {
            VgmCommand::WaitSamples(wait) => u64::from(wait.0),
            VgmCommand::Wait735Samples(_) => 735,
            VgmCommand::Wait882Samples(_) => 882,
            VgmCommand::WaitNSample(wait) => u64::from(wait.0) + 1,
            VgmCommand::YM2612Port0Address2AWriteAndWaitN(wait) => u64::from(wait.0),
            _ => 0,
        };
        total_samples = total_samples
            .checked_add(wait_samples)
            .context("generated VGM sample count overflow")?;
        anyhow::ensure!(
            total_samples <= u64::from(u32::MAX),
            "generated VGM playback duration exceeds the VGM header limit"
        );
        commands.push(command);
    }
    if !matches!(commands.last(), Some(VgmCommand::EndOfData(_))) {
        commands.push(VgmCommand::EndOfData(EndOfData));
    }
    let document = VgmDocument {
        header,
        extra_header: None,
        commands,
        gd3,
    };
    Ok(VgmBuilder::from(document).finalize())
}

/// Convert an XGM track to VGM and verify that both formats round-trip.
pub fn test_xgm(
    input: &Path,
    bytes: &[u8],
    logger: Arc<Logger>,
    options: XgmPlaybackOptions,
) -> Result<()> {
    let document = parse_document(input, bytes)?;
    let serialized: Vec<u8> = (&document)
        .try_into()
        .context("failed to serialize XGM document")?;
    let reparsed = XgmDocument::parse(&serialized).context("serialized XGM failed to parse")?;
    anyhow::ensure!(document == reparsed, "XGM parse/build round-trip mismatch");
    log_summary(&document, &logger);

    let vgm = to_vgm_document(document, options, input)?;
    let vgm_bytes: Vec<u8> = (&vgm)
        .try_into()
        .context("failed to serialize generated VGM")?;
    let reparsed_vgm = VgmDocument::parse(&vgm_bytes).context("generated VGM failed to parse")?;
    if !logger.is_noop() {
        crate::cui::vgm::print_vgm_diag_table(&vgm, &reparsed_vgm, &logger);
    }
    Ok(())
}

/// Convert an XGM track to VGM.
pub fn convert_xgm(
    input: &Path,
    output: &Path,
    bytes: &[u8],
    options: XgmPlaybackOptions,
) -> Result<()> {
    let document = parse_document(input, bytes)?;
    let vgm = to_vgm_document(document, options, input)?;
    let vgm_bytes: Vec<u8> = (&vgm)
        .try_into()
        .context("failed to serialize generated VGM")?;
    fs::write(output, vgm_bytes)
        .with_context(|| format!("failed to write VGM output: {}", output.display()))?;
    Ok(())
}

/// Stream an XGM track through the shared register-write and event logger.
pub fn stream_xgm(
    input: &Path,
    bytes: &[u8],
    logger: Arc<Logger>,
    options: XgmPlaybackOptions,
) -> Result<()> {
    let document = parse_document(input, bytes)?;
    let instances = document.header.timing.vgm_header().chip_instances();
    let generator = XgmVgmGenerator::new(document, options)
        .with_context(|| format!("failed to initialize XGM playback: {}", input.display()))?;
    let stream = VgmStream::from_generator(Box::new(generator));
    crate::cui::stream::run_callback_stream(
        stream,
        logger,
        &input.display().to_string(),
        |callback_stream| callback_stream.track_chips(&instances),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn sample_xgm() -> Vec<u8> {
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.add_track(XgmTrack {
            commands: vec![XgmCommand::Frame, XgmCommand::End],
            gd3: None,
        });
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    #[test]
    fn xgm_commands_roundtrip_convert_and_stream() {
        let bytes = sample_xgm();
        let input = Path::new("song.xgm");
        let logger = Arc::new(Logger::new_noop());
        let options = XgmPlaybackOptions::default();

        parse_xgm(input, &bytes, logger.clone()).unwrap();
        test_xgm(input, &bytes, logger.clone(), options).unwrap();
        stream_xgm(input, &bytes, logger.clone(), options).unwrap();

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let output = std::env::temp_dir().join(format!(
            "soundlog-xgm-convert-{}-{unique}.vgm",
            std::process::id()
        ));
        convert_xgm(input, &output, &bytes, options).unwrap();
        let converted = fs::read(&output).unwrap();
        VgmDocument::parse(&converted).unwrap();
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn conversion_rejects_out_of_range_track() {
        let mut options = XgmPlaybackOptions::default();
        options.track = 1;
        let error = test_xgm(
            Path::new("song.xgm"),
            &sample_xgm(),
            Arc::new(Logger::new_noop()),
            options,
        )
        .unwrap_err();
        assert!(error.to_string().contains("track 1 is out of range"));
    }
}
