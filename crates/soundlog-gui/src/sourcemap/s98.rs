use anyhow::{Result, anyhow};
use soundlog::s98::{S98Command, S98Document};

use super::{ByteRange, MappedRange, SourceAdapter, SourceNode};

/// Entry point for S98 parsing and byte-level source mapping.
pub struct S98Adapter;

impl SourceAdapter for S98Adapter {
    type Document = S98Document;

    fn parse(bytes: &[u8]) -> Result<Self::Document> {
        Self::parse(bytes)
    }

    fn canonical_bytes(document: &Self::Document) -> Result<Vec<u8>> {
        Self::canonical_bytes(document)
    }
}

impl S98Adapter {
    pub fn parse(bytes: &[u8]) -> Result<S98Document> {
        S98Document::parse(bytes).map_err(|error| anyhow!("failed to parse S98: {error}"))
    }

    pub fn canonical_bytes(document: &S98Document) -> Result<Vec<u8>> {
        document
            .to_bytes()
            .map_err(|error| anyhow!("failed to serialize S98: {error}"))
    }

    pub fn header_node(document: &S98Document, bytes: &[u8]) -> SourceNode {
        let version = format!("{:?}", document.header.version);
        let mut children = vec![
            SourceNode::new(0, "Version", version).with_range(MappedRange::original(0, 4)),
            SourceNode::new(
                1,
                "Timer",
                format!(
                    "{}/{}",
                    document.header.timer_numerator, document.header.timer_denominator
                ),
            )
            .with_range(MappedRange::original(4, 8)),
            SourceNode::new(
                2,
                "Compression",
                format!("0x{:08x}", read_u32(bytes, 12).unwrap_or_default()),
            )
            .with_range(MappedRange::original(12, 4)),
        ];
        let tag_offset = read_u32(bytes, 16).unwrap_or_default() as usize;
        children.push(
            SourceNode::new(
                3,
                "Tag offset",
                if tag_offset == 0 {
                    "(none)".to_owned()
                } else {
                    format!("0x{tag_offset:08x}")
                },
            )
            .with_range(MappedRange::original(16, 4)),
        );
        children.push(
            SourceNode::new(
                4,
                "Data offset",
                format!("0x{:08x}", read_u32(bytes, 20).unwrap_or_default()),
            )
            .with_range(MappedRange::original(20, 4)),
        );
        let loop_offset = read_u32(bytes, 24).unwrap_or_default() as usize;
        children.push(
            SourceNode::new(
                5,
                "Loop offset",
                if loop_offset == 0 {
                    "(none)".to_owned()
                } else {
                    format!("0x{loop_offset:08x}")
                },
            )
            .with_range(MappedRange::original(24, 4)),
        );
        if document.header.version == soundlog::s98::S98Version::V3 {
            children.push(
                SourceNode::new(6, "Device count", document.header.devices.len().to_string())
                    .with_range(MappedRange::original(28, 4)),
            );
        }
        let device_table_start = 32;
        let devices = document
            .header
            .devices
            .iter()
            .enumerate()
            .map(|(index, device)| {
                SourceNode::new(
                    index as u64,
                    format!("{index}: {:?}", device.kind),
                    format!(
                        "clock={} Hz, pan=0x{:08x}, reserved=0x{:08x}",
                        device.clock, device.pan, device.reserved
                    ),
                )
                .with_range(MappedRange::original(device_table_start + index * 16, 16))
            })
            .collect::<Vec<_>>();
        if !devices.is_empty() {
            children.push(
                SourceNode::new(7, "Devices", format!("{} devices", devices.len()))
                    .with_range(MappedRange::original(
                        device_table_start,
                        devices.len() * 16,
                    ))
                    .with_children(devices),
            );
        }
        if let Some(tag) = &document.tag {
            let tag_len = tag.len();
            children.push(
                SourceNode::new(8, "Tag", String::from_utf8_lossy(tag))
                    .with_range(MappedRange::original(tag_offset, tag_len)),
            );
        }
        SourceNode::new(0, "S98 Header", "S98 header and device declarations")
            .with_range(MappedRange::original(
                0,
                read_u32(bytes, 20).unwrap_or(32) as usize,
            ))
            .with_children(children)
    }

    pub fn command_ranges(bytes: &[u8], command_count: usize) -> Result<Vec<ByteRange>> {
        let data_offset =
            read_u32(bytes, 20).ok_or_else(|| anyhow!("S98 data offset is unavailable"))? as usize;
        let tag_offset = read_u32(bytes, 16).unwrap_or_default() as usize;
        let dump_end = if tag_offset > data_offset {
            tag_offset
        } else {
            bytes.len()
        };
        let mut ranges = Vec::with_capacity(command_count);
        let mut position = data_offset;
        while ranges.len() < command_count {
            let start = position;
            let opcode = *bytes
                .get(position)
                .filter(|_| position < dump_end)
                .ok_or_else(|| anyhow!("S98 command data ended unexpectedly"))?;
            position += 1;
            match opcode {
                0xff => {}
                0xfe => loop {
                    let byte = *bytes
                        .get(position)
                        .filter(|_| position < dump_end)
                        .ok_or_else(|| anyhow!("S98 wait command ended unexpectedly"))?;
                    position += 1;
                    if byte & 0x80 == 0 {
                        break;
                    }
                },
                0xfd => return Err(anyhow!("S98 command terminator occurred unexpectedly")),
                _ => {
                    position = position
                        .checked_add(2)
                        .filter(|end| *end <= dump_end)
                        .ok_or_else(|| anyhow!("S98 write command ended unexpectedly"))?;
                }
            }
            ranges.push(ByteRange::new(start, position - start));
        }
        Ok(ranges)
    }

    pub fn command_nodes(
        document: &S98Document,
        bytes: &[u8],
        start: usize,
        count: usize,
    ) -> Result<Vec<SourceNode>> {
        let ranges = Self::command_ranges(bytes, document.commands.len())?;
        Ok(document
            .commands
            .iter()
            .enumerate()
            .skip(start)
            .take(count)
            .map(|(index, command)| {
                let detail = match command {
                    S98Command::Write { .. } | S98Command::Wait(_) => format!("{command:?}"),
                };
                SourceNode::new(index as u64, format!("{index}: {detail}"), detail).with_range(
                    MappedRange::original(ranges[index].start, ranges[index].len),
                )
            })
            .collect())
    }
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::S98Adapter;
    use crate::sourcemap::SourceAdapter;
    use soundlog::s98::{
        S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98Port, S98Version,
    };

    fn sample() -> Vec<u8> {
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
            .push(S98Command::Wait(1))
            .push(S98Command::Wait(300));
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    #[test]
    fn adapter_parses_and_maps_header_and_commands() {
        let bytes = sample();
        let document = S98Adapter::parse(&bytes).unwrap();
        let header = S98Adapter::header_node(&document, &bytes);
        assert_eq!(header.label, "S98 Header");
        let nodes = S98Adapter::command_nodes(&document, &bytes, 0, 3).unwrap();
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].range.unwrap().range.len, 3);
        assert_eq!(nodes[1].range.unwrap().range.len, 1);
        assert_eq!(nodes[2].range.unwrap().range.len, 3);
    }

    #[test]
    fn adapter_canonicalizes_s98_document() {
        let bytes = sample();
        let document = <S98Adapter as SourceAdapter>::parse(&bytes).unwrap();
        assert_eq!(
            S98Adapter::canonical_bytes(&document).unwrap(),
            document.to_bytes().unwrap()
        );
    }
}
