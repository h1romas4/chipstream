use std::fs;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use comfy_table::{Cell, ContentArrangement, Table, presets::NOTHING};
use soundlog::s98::{S98Document, S98PlaybackOptions, S98VgmGenerator};
use soundlog::vgm::VgmStream;
use soundlog::vgm::command::{EndOfData, VgmCommand};
use soundlog::{VgmBuilder, VgmCommandGenerator, VgmDocument};

use crate::logger::Logger;

fn parse_document(input: &Path, bytes: &[u8]) -> Result<S98Document> {
    S98Document::parse(bytes)
        .with_context(|| format!("failed to parse S98 file: {}", input.display()))
}

fn log_summary(document: &S98Document, logger: &Logger) -> Result<()> {
    let tag = document.tag_text()?;
    if logger.is_noop() {
        return Ok(());
    }

    let _ = logger.info(format_args!("S98:"));
    let mut table = Table::new();
    table.load_style(NOTHING);
    table.set_content_arrangement(ContentArrangement::Dynamic);
    table.set_header(vec![Cell::new("Field"), Cell::new("Value")]);
    table.add_row(vec![
        Cell::new("version"),
        Cell::new(format!("{:?}", document.header.version)),
    ]);
    table.add_row(vec![
        Cell::new("timer"),
        Cell::new(format!(
            "{}/{}",
            document.header.timer_numerator, document.header.timer_denominator
        )),
    ]);
    let devices = document.header.effective_devices();
    table.add_row(vec![
        Cell::new("devices"),
        Cell::new(
            devices
                .iter()
                .map(|device| {
                    format!(
                        "{:?} @ {} Hz (PAN 0x{:08X})",
                        device.kind, device.clock, device.pan
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    ]);
    table.add_row(vec![
        Cell::new("commands"),
        Cell::new(document.commands.len().to_string()),
    ]);
    table.add_row(vec![
        Cell::new("loop_index"),
        Cell::new(
            document
                .loop_index
                .map_or_else(|| "(none)".to_string(), |index| index.to_string()),
        ),
    ]);
    if let Some(tag) = tag {
        table.add_row(vec![Cell::new("tag"), Cell::new(tag)]);
    }
    let _ = logger.info(format_args!("{table}"));
    Ok(())
}

/// Parse an S98 file and display its commands.
pub fn parse_s98(input: &Path, bytes: &[u8], logger: Arc<Logger>) -> Result<()> {
    let document = parse_document(input, bytes)?;
    log_summary(&document, &logger)?;
    let _ = logger.info(format_args!("{:<8} Command", "Index"));
    for (index, command) in document.commands.iter().enumerate() {
        let _ = logger.info(format_args!("{:<8} {:?}", index, command));
    }
    Ok(())
}

fn to_vgm_document(
    document: S98Document,
    options: S98PlaybackOptions,
    input: &Path,
) -> Result<VgmDocument> {
    let mut generator = S98VgmGenerator::new(document, options)
        .with_context(|| format!("failed to initialize S98 playback: {}", input.display()))?;
    let header = generator.vgm_header().clone();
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
    commands.push(VgmCommand::EndOfData(EndOfData));
    let document = VgmDocument {
        header,
        extra_header: None,
        commands,
        gd3: None,
    };
    Ok(VgmBuilder::from(document).finalize())
}

/// Convert an S98 file to VGM and verify that both formats round-trip.
pub fn test_s98(
    input: &Path,
    bytes: &[u8],
    logger: Arc<Logger>,
    options: S98PlaybackOptions,
) -> Result<()> {
    let document = parse_document(input, bytes)?;
    let serialized: Vec<u8> = (&document)
        .try_into()
        .context("failed to serialize S98 document")?;
    let reparsed = S98Document::parse(&serialized).context("serialized S98 failed to parse")?;
    anyhow::ensure!(document == reparsed, "S98 parse/build round trip mismatch");
    log_summary(&document, &logger)?;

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

/// Convert an S98 file to VGM.
pub fn convert_s98(
    input: &Path,
    output: &Path,
    bytes: &[u8],
    options: S98PlaybackOptions,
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

/// Stream an S98 file through the shared register-write and event logger.
pub fn stream_s98(
    input: &Path,
    bytes: &[u8],
    logger: Arc<Logger>,
    options: S98PlaybackOptions,
) -> Result<()> {
    let document = parse_document(input, bytes)?;
    let generator = S98VgmGenerator::new(document, options)
        .with_context(|| format!("failed to initialize S98 playback: {}", input.display()))?;
    let instances = generator.vgm_header().chip_instances();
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
    use soundlog::s98::{
        S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98PlaybackError, S98Port,
        S98Version,
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn s98_commands_roundtrip_convert_and_stream() {
        let mut header = S98Header::new(S98Version::V3);
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 4_000_000));
        let mut builder = S98Builder::new(header);
        builder
            .push(S98Command::Write {
                device: 0,
                port: S98Port::Normal,
                register: 0x08,
                value: 0x78,
            })
            .push(S98Command::Wait(1));
        let bytes: Vec<u8> = builder.finalize().unwrap().try_into().unwrap();
        let input = Path::new("song.s98");
        let logger = Arc::new(Logger::new_noop());
        let options = S98PlaybackOptions::default();

        parse_s98(input, &bytes, logger.clone()).unwrap();
        test_s98(input, &bytes, logger.clone(), options).unwrap();
        stream_s98(input, &bytes, logger.clone(), options).unwrap();

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let output = std::env::temp_dir().join(format!(
            "soundlog-s98-convert-{}-{unique}.vgm",
            std::process::id()
        ));
        convert_s98(input, &output, &bytes, options).unwrap();
        let converted = fs::read(&output).unwrap();
        VgmDocument::parse(&converted).unwrap();
        fs::remove_file(output).unwrap();
    }

    #[test]
    fn conversion_rejects_duration_exceeding_vgm_header_limit() {
        let mut header = S98Header::new(S98Version::V3);
        header.timer_numerator = 100_000;
        header.timer_denominator = 1;
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 4_000_000));
        let mut builder = S98Builder::new(header);
        builder.push(S98Command::Wait(1));
        let bytes: Vec<u8> = builder.finalize().unwrap().try_into().unwrap();
        let error = test_s98(
            Path::new("long.s98"),
            &bytes,
            Arc::new(Logger::new_noop()),
            S98PlaybackOptions {
                max_duration: None,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.chain().any(|cause| matches!(
            cause.downcast_ref::<S98PlaybackError>(),
            Some(S98PlaybackError::TimeOverflow)
        )));
    }
}
