use anyhow::{Result, anyhow};
use soundlog::xgm::{XgmCommand, XgmDocument};

use super::{ByteRange, MappedRange, SourceAdapter, SourceNode};

const HEADER_SIZE: usize = 0x104;

/// Entry point for XGM v1 parsing and byte-level source mapping.
pub struct XgmAdapter;

impl SourceAdapter for XgmAdapter {
    type Document = XgmDocument;

    fn parse(bytes: &[u8]) -> Result<Self::Document> {
        Self::parse(bytes)
    }

    fn canonical_bytes(document: &Self::Document) -> Result<Vec<u8>> {
        Self::canonical_bytes(document)
    }
}

impl XgmAdapter {
    pub fn parse(bytes: &[u8]) -> Result<XgmDocument> {
        XgmDocument::parse(bytes).map_err(|error| anyhow!("failed to parse XGM: {error}"))
    }

    pub fn canonical_bytes(document: &XgmDocument) -> Result<Vec<u8>> {
        document
            .to_bytes()
            .map_err(|error| anyhow!("failed to serialize XGM: {error}"))
    }

    pub fn header_node(document: &XgmDocument, bytes: &[u8]) -> SourceNode {
        let flags = bytes.get(0x103).copied().unwrap_or_default();
        let mut children = vec![
            SourceNode::new(0, "Identifier", "XGM ").with_range(MappedRange::original(0, 4)),
            SourceNode::new(1, "Timing", format!("{:?}", document.header.timing))
                .with_range(MappedRange::original(0x103, 1)),
            SourceNode::new(
                2,
                "Sample data length",
                format!("{} bytes", document.sample_data.len()),
            )
            .with_range(MappedRange::original(0x100, 2)),
            SourceNode::new(3, "Version", "1").with_range(MappedRange::original(0x102, 1)),
            SourceNode::new(
                4,
                "Flags",
                format!(
                    "0x{flags:02x} (GD3: {}, multitrack: {})",
                    flags & 2 != 0,
                    flags & 4 != 0
                ),
            )
            .with_range(MappedRange::original(0x103, 1)),
        ];
        let samples = document
            .header
            .samples
            .iter()
            .enumerate()
            .filter_map(|(index, sample)| {
                sample.map(|sample| {
                    SourceNode::new(
                        index as u64,
                        format!("Sample {}", index + 1),
                        format!(
                            "offset 0x{:x}, length {} bytes",
                            sample.offset, sample.length
                        ),
                    )
                    .with_range(MappedRange::original(4 + index * 4, 4))
                    .with_children(vec![
                        SourceNode::new(0, "Data", format!("{} bytes", sample.length)).with_range(
                            MappedRange::original(
                                HEADER_SIZE + sample.offset as usize,
                                sample.length as usize,
                            ),
                        ),
                    ])
                })
            })
            .collect::<Vec<_>>();
        if !samples.is_empty() {
            children.push(
                SourceNode::new(5, "Sample table", format!("{} samples", samples.len()))
                    .with_range(MappedRange::original(4, 63 * 4))
                    .with_children(samples),
            );
        }
        SourceNode::new(0, "XGM Header", "XGM v1 header")
            .with_range(MappedRange::original(0, HEADER_SIZE))
            .with_children(children)
    }

    pub fn sample_bank_node(document: &XgmDocument) -> Option<SourceNode> {
        if document.sample_data.is_empty() {
            return None;
        }
        let samples = document
            .header
            .samples
            .iter()
            .enumerate()
            .filter_map(|(index, sample)| {
                sample.map(|sample| {
                    SourceNode::new(
                        index as u64,
                        format!("Sample {}", index + 1),
                        format!("{} bytes", sample.length),
                    )
                    .with_range(MappedRange::original(
                        HEADER_SIZE + sample.offset as usize,
                        sample.length as usize,
                    ))
                })
            })
            .collect::<Vec<_>>();
        Some(
            SourceNode::new(
                1,
                "Sample data",
                format!("{} bytes", document.sample_data.len()),
            )
            .with_range(MappedRange::original(
                HEADER_SIZE,
                document.sample_data.len(),
            ))
            .with_children(samples),
        )
    }

    pub fn track_command_nodes(
        document: &XgmDocument,
        bytes: &[u8],
        track_index: usize,
        start: usize,
        count: usize,
    ) -> Result<Vec<SourceNode>> {
        let track = document
            .tracks
            .get(track_index)
            .ok_or_else(|| anyhow!("XGM track {track_index} is out of range"))?;
        let (music_start, music_end) = track_music_range(document, bytes, track_index)?;
        let mut position = music_start;
        let mut ranges = Vec::with_capacity(track.commands.len());
        for command in &track.commands {
            let command_len = match command {
                XgmCommand::Frame | XgmCommand::End => 1,
                XgmCommand::Psg(values) | XgmCommand::Ym2612Key(values) => 1 + values.len(),
                XgmCommand::Ym2612Port0(writes) | XgmCommand::Ym2612Port1(writes) => {
                    1 + writes.len() * 2
                }
                XgmCommand::Pcm { .. } => 2,
                XgmCommand::Loop(_) => 4,
            };
            let end = position
                .checked_add(command_len)
                .filter(|end| *end <= music_end)
                .ok_or_else(|| anyhow!("XGM command range is out of bounds"))?;
            ranges.push(ByteRange::new(position, command_len));
            position = end;
        }
        if position != music_end {
            return Err(anyhow!("XGM command ranges do not cover the music block"));
        }

        Ok(track
            .commands
            .iter()
            .enumerate()
            .skip(start)
            .take(count)
            .map(|(index, command)| {
                let detail = format!("{command:?}");
                SourceNode::new(
                    ((track_index as u64) << 32) | index as u64,
                    format!("{index}: {detail}"),
                    detail,
                )
                .with_range(MappedRange::original(
                    ranges[index].start,
                    ranges[index].len,
                ))
            })
            .collect())
    }

    pub fn track_node(
        document: &XgmDocument,
        track_index: usize,
        bytes: &[u8],
    ) -> Result<SourceNode> {
        let track = document
            .tracks
            .get(track_index)
            .ok_or_else(|| anyhow!("XGM track {track_index} is out of range"))?;
        let (music_start, music_end) = track_music_range(document, bytes, track_index)?;
        let mut node = SourceNode::new(
            0x1000_0000 | track_index as u64,
            format!("Track {track_index}"),
            format!("{} commands", track.commands.len()),
        )
        .with_range(MappedRange::original(
            music_start,
            music_end.saturating_sub(music_start),
        ));
        if let Some(gd3) = &track.gd3 {
            let gd3_start = music_end;
            let gd3_len = gd3.to_bytes().len();
            node.children.push(
                SourceNode::new(1, "GD3", format!("{gd3:?}"))
                    .with_range(MappedRange::original(gd3_start, gd3_len)),
            );
        }
        Ok(node)
    }
}

fn track_music_range(
    document: &XgmDocument,
    bytes: &[u8],
    track_index: usize,
) -> Result<(usize, usize)> {
    let sample_data_len = usize::from(
        read_u16(bytes, 0x100).ok_or_else(|| anyhow!("XGM sample data length is unavailable"))?,
    ) * 256;
    let mut position = HEADER_SIZE
        .checked_add(sample_data_len)
        .ok_or_else(|| anyhow!("XGM track offset overflow"))?;
    let flags = bytes
        .get(0x103)
        .copied()
        .ok_or_else(|| anyhow!("XGM flags are unavailable"))?;
    for (index, track) in document.tracks.iter().enumerate() {
        let music_len = read_u32(bytes, position)
            .ok_or_else(|| anyhow!("XGM track length is unavailable"))?
            as usize;
        let music_start = position
            .checked_add(4)
            .ok_or_else(|| anyhow!("XGM track offset overflow"))?;
        let music_end = music_start
            .checked_add(music_len)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| anyhow!("XGM music block is out of bounds"))?;
        if index == track_index {
            return Ok((music_start, music_end));
        }
        position = music_end;
        if flags & 2 != 0 {
            let gd3_len = track
                .gd3
                .as_ref()
                .ok_or_else(|| anyhow!("XGM track metadata is missing"))?
                .to_bytes()
                .len();
            position = position
                .checked_add(gd3_len)
                .filter(|end| *end <= bytes.len())
                .ok_or_else(|| anyhow!("XGM GD3 chunk is out of bounds"))?;
        }
    }
    Err(anyhow!("XGM track {track_index} is out of range"))
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::XgmAdapter;
    use crate::sourcemap::SourceAdapter;
    use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

    fn sample() -> Vec<u8> {
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.set_sample(1, &[0; 256]).unwrap();
        builder
            .add_track(XgmTrack {
                commands: vec![XgmCommand::Frame, XgmCommand::End],
                gd3: None,
            })
            .add_track(XgmTrack {
                commands: vec![XgmCommand::Psg(vec![0x90]), XgmCommand::End],
                gd3: None,
            });
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    #[test]
    fn adapter_maps_header_samples_and_multi_track_commands() {
        let bytes = sample();
        let document = XgmAdapter::parse(&bytes).unwrap();
        let header = XgmAdapter::header_node(&document, &bytes);
        assert_eq!(header.label, "XGM Header");
        let sample_bank = XgmAdapter::sample_bank_node(&document).unwrap();
        assert_eq!(sample_bank.range.unwrap().range.start, 0x104);
        let track = XgmAdapter::track_node(&document, 1, &bytes).unwrap();
        assert_eq!(track.label, "Track 1");
        let commands = XgmAdapter::track_command_nodes(&document, &bytes, 1, 0, 2).unwrap();
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].range.unwrap().range.start, 0x104 + 256 + 10);
        assert_eq!(commands[0].range.unwrap().range.len, 2);
    }

    #[test]
    fn adapter_canonicalizes_xgm_document() {
        let bytes = sample();
        let document = <XgmAdapter as SourceAdapter>::parse(&bytes).unwrap();
        assert_eq!(
            XgmAdapter::canonical_bytes(&document).unwrap(),
            document.to_bytes().unwrap()
        );
    }
}
