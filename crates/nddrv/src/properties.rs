use std::path::Path;

use anyhow::{Context, Result, bail};
use sha1_smol::Sha1;
use soundlog::mdx::compat::normalize_mdx_for_playback;
use soundlog::mdx::header::MdxHeader;
use soundlog::meta::Gd3;
use soundlog::s98::S98Document;
use soundlog::vgm::header::{ChipClockFlag, ChipId, VgmHeader};
use soundlog::xgm::XgmDocument;

use crate::library;
use crate::library::chip_clock_active;

pub struct Section {
    pub title: String,
    pub rows: Vec<(String, String)>,
}

impl Section {
    pub(crate) fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            rows: Vec::new(),
        }
    }

    pub(crate) fn add(&mut self, name: impl Into<String>, value: impl ToString) {
        self.rows.push((name.into(), value.to_string()));
    }

    fn optional(&mut self, name: &str, value: &Option<String>) {
        if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
            self.add(name, value);
        }
    }
}

pub struct Properties {
    pub sections: Vec<Section>,
}

impl Properties {
    pub fn clipboard_text(&self) -> String {
        self.sections
            .iter()
            .map(|section| {
                std::iter::once(format!("[{}]", section.title))
                    .chain(
                        section
                            .rows
                            .iter()
                            .map(|(name, value)| format!("{name}: {value}")),
                    )
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

pub fn read(path: &Path) -> Result<Properties> {
    let raw = library::read_track_file(path)?;
    let size = raw.len();
    let mut sha1 = Sha1::new();
    sha1.update(&raw);
    let sha1 = sha1.digest();
    let bytes = library::decode_track(path, raw)?;
    let mut file = Section::new("File");
    file.add("Path", path.display());
    file.add("Format", library::track_format(path));
    file.add("File size", format!("{size} bytes"));
    file.add("SHA-1", sha1);
    file.add("Decoded size", format!("{} bytes", bytes.len()));
    let mut sections = vec![file];
    match library::track_format(path) {
        "VGM" => vgm(&bytes, &mut sections)?,
        "MDX" => mdx(&bytes, &mut sections)?,
        "XGM" => xgm(&bytes, &mut sections)?,
        "S98" => s98(&bytes, &mut sections)?,
        format => bail!("Unsupported format: {format}"),
    }
    Ok(Properties { sections })
}

fn gd3_section(title: impl Into<String>, gd3: &Gd3) -> Section {
    let mut section = Section::new(title);
    section.add(
        "GD3 version",
        format!("{:x}.{:02x}", gd3.version >> 8, gd3.version & 0xff),
    );
    section.optional("Title (English)", &gd3.track_name_en);
    section.optional("Title (original)", &gd3.track_name_origin);
    section.optional("Game (English)", &gd3.game_name_en);
    section.optional("Game (original)", &gd3.game_name_origin);
    section.optional("System (English)", &gd3.system_name_en);
    section.optional("System (original)", &gd3.system_name_origin);
    section.optional("Author (English)", &gd3.author_name_en);
    section.optional("Author (original)", &gd3.author_name_origin);
    section.optional("Release date", &gd3.release_date);
    section.optional("Creator", &gd3.creator);
    section.optional("Notes", &gd3.notes);
    section
}

fn clock_flag_details(flag: ChipClockFlag) -> (&'static str, &'static str) {
    let (label, set, clear) = match flag {
        ChipClockFlag::T6w28(_) => ("T6W28", "Yes", "No"),
        ChipClockFlag::Vrc7(_) => ("YM2413 variant", "VRC7", "YM2413"),
        ChipClockFlag::Ym3438(_) => ("YM2612 variant", "YM3438", "YM2612"),
        ChipClockFlag::Ym2164(_) => ("YM2151 variant", "YM2164", "YM2151"),
        ChipClockFlag::Ym2610b(_) => ("YM2610 variant", "YM2610B", "YM2610"),
        ChipClockFlag::Ym3812Stereo(_) => ("YM3812 hard-panned stereo", "Enabled", "Disabled"),
        ChipClockFlag::NesFds(_) => ("FDS", "Present", "Absent"),
        ChipClockFlag::Upd7759Slave(_) => ("uPD7759 mode", "Slave", "Standalone"),
        ChipClockFlag::Okim6295Pin7High(_) => ("OKIM6295 pin 7", "High", "Low"),
        ChipClockFlag::K052539(_) => ("K051649 variant", "K052539", "K051649"),
        ChipClockFlag::Es5506(_) => ("ES550x variant", "ES5506", "ES5505"),
        ChipClockFlag::C352DisableRear(_) => ("C352 rear outputs", "Disabled", "Enabled"),
    };
    (label, if flag.is_set() { set } else { clear })
}

fn vgm(bytes: &[u8], sections: &mut Vec<Section>) -> Result<()> {
    let header = VgmHeader::from_bytes(bytes).context("invalid VGM header")?;
    let clock_fields = [
        (ChipId::Sn76489, header.sn76489_clock),
        (ChipId::Ym2413, header.ym2413_clock),
        (ChipId::Ym2612, header.ym2612_clock),
        (ChipId::Ym2151, header.ym2151_clock),
        (ChipId::Ym2610, header.ym2610b_clock),
        (ChipId::Ym3812, header.ym3812_clock),
        (ChipId::NesApu, header.nes_apu_clock),
        (ChipId::Upd7759, header.upd7759_clock),
        (ChipId::Okim6295, header.okim6295_clock),
        (ChipId::K051649, header.k051649_clock),
        (ChipId::Es5506, header.es5506_clock),
        (ChipId::C352, header.c352_clock),
    ];
    let mut info = Section::new("VGM header");
    info.add(
        "Version",
        format!("{:x}.{:02x}", header.version >> 8, header.version & 0xff),
    );
    info.add("Total samples (44,100 Hz)", header.total_samples);
    info.add("Loop samples (44,100 Hz)", header.loop_samples);
    info.add(
        "Duration from samples",
        sample_duration(header.total_samples),
    );
    if header.loop_offset != 0 {
        info.add(
            "Loop duration from samples",
            sample_duration(header.loop_samples),
        );
    }
    info.add("Recording rate", format!("{} Hz", header.sample_rate));
    info.add("Data offset", format!("0x{:08X}", header.data_offset));
    info.add("GD3 offset", format!("0x{:08X}", header.gd3_offset));
    info.add("Loop offset", format!("0x{:08X}", header.loop_offset));
    info.add("EOF offset", format!("0x{:08X}", header.eof_offset));
    info.add("Volume modifier", header.volume_modifier);
    info.add("Loop base", header.loop_base);
    info.add("Loop modifier", header.loop_modifier);
    if chip_clock_active(header.sn76489_clock) {
        info.add("SN76489 feedback", format!("{:?}", header.sn76489_feedback));
        info.add(
            "SN76489 shift width",
            format!("{:?}", header.sn76489_shift_register_width),
        );
        info.add("SN76489 flags", format!("{:?}", header.sn76489_flags));
    }
    if chip_clock_active(header.sega_pcm_clock) {
        info.add(
            "Sega PCM interface",
            format!("0x{:08X}", header.spcm_interface),
        );
    }
    if chip_clock_active(header.ay8910_clock) {
        info.add("AY chip type", format!("{:?}", header.ay_chip_type));
        info.add("AY flags", format!("{:?}", header.ay8910_flags));
    }
    if chip_clock_active(header.ym2203_clock) {
        info.add(
            "YM2203 AY flags",
            format!("{:?}", header.ym2203_ay8910_flags),
        );
    }
    if chip_clock_active(header.ym2608_clock) {
        info.add(
            "YM2608 AY flags",
            format!("{:?}", header.ym2608_ay8910_flags),
        );
    }
    if chip_clock_active(header.okim6258_clock) {
        info.add("OKIM6258 flags", format!("{:?}", header.okim6258_flags));
    }
    if chip_clock_active(header.k054539_clock) {
        info.add("K054539 flags", format!("{:?}", header.k054539_flags));
    }
    if chip_clock_active(header.c140_clock) {
        info.add("C140 type", format!("{:?}", header.c140_chip_type));
    }
    if chip_clock_active(header.es5503_clock) {
        info.add("ES5503 output channels", header.es5503_output_channels);
    }
    if chip_clock_active(header.es5506_clock) {
        info.add("ES5506 output channels", header.es5506_output_channels);
    }
    if chip_clock_active(header.c352_clock) {
        info.add("C352 clock divider", header.c352_clock_divider);
    }
    sections.push(info);

    let mut chips = Section::new("VGM chip clocks");
    let misc = header.misc();
    for (instance, chip, _) in header.chip_instances() {
        let clock = header.get_chip_clock(&chip) & 0x3fff_ffff;
        let derived = clock == 0;
        let clock = if derived {
            match chip {
                soundlog::chip::Chip::Ym2612 => misc.use_ym2413_clock_for_ym2612,
                soundlog::chip::Chip::Ym2151 => misc.use_ym2413_clock_for_ym2151,
                _ => None,
            }
            .unwrap_or(0)
        } else {
            clock
        };
        chips.add(
            format!("{} ({instance:?})", library::Track::chip_name(&chip)),
            format!(
                "{clock} Hz ({})",
                if derived { "heuristic" } else { "main header" }
            ),
        );
    }
    if chips.rows.is_empty() {
        chips.add("Chips", "None");
    }
    sections.push(chips);
    let mut flags = Section::new("VGM clock flags (main header)");
    for (id, clock) in clock_fields {
        if chip_clock_active(clock)
            && let Some(flag) = ChipClockFlag::from_raw(id, clock)
        {
            let (label, value) = clock_flag_details(flag);
            flags.add(label, value);
        }
    }
    if !flags.rows.is_empty() {
        sections.push(flags);
    }
    let mut details = Section::new("VGM interpretation");
    for (label, value) in [
        (
            "YM2612 clock reuse (heuristic)",
            misc.use_ym2413_clock_for_ym2612,
        ),
        (
            "YM2151 clock reuse (heuristic)",
            misc.use_ym2413_clock_for_ym2151,
        ),
    ] {
        details.add(
            label,
            value.map_or_else(|| "Not indicated".to_string(), |v| format!("{v} Hz")),
        );
    }
    sections.push(details);
    let mut extra_section = Section::new("VGM extra header");
    if let Some(extra) = header
        .extra_header_from_bytes(bytes)
        .context("invalid VGM extra header")?
    {
        let mut extra_flags = Section::new("VGM clock flags (extra header, secondary)");
        for entry in &extra.chip_clocks {
            if chip_clock_active(entry.clock)
                && clock_fields.iter().any(|(id, clock)| {
                    *id == entry.chip_id && chip_clock_active(*clock) && clock & 0x4000_0000 != 0
                })
                && let Some(flag) = ChipClockFlag::from_raw(entry.chip_id, entry.clock)
            {
                let (label, value) = clock_flag_details(flag);
                extra_flags.add(label, value);
            }
        }
        if !extra_flags.rows.is_empty() {
            sections.push(extra_flags);
        }
        extra_section.add("Header size", format!("{} bytes", extra.header_size));
        extra_section.add("Clock offset", format!("0x{:08X}", extra.chip_clock_offset));
        extra_section.add("Volume offset", format!("0x{:08X}", extra.chip_vol_offset));
        for entry in extra.chip_clocks {
            extra_section.add(
                format!("{:?} secondary clock", entry.chip_id),
                format!(
                    "{} Hz (raw 0x{:08X})",
                    entry.clock & 0x3fff_ffff,
                    entry.clock
                ),
            );
        }
        for entry in extra.chip_volumes {
            extra_section.add(
                format!("{:?} {:?} volume", entry.chip_id, entry.instance),
                format!(
                    "{} ({}, paired: {})",
                    entry.volume,
                    if entry.relative {
                        "relative"
                    } else {
                        "absolute"
                    },
                    entry.paired_chip
                ),
            );
        }
    } else {
        extra_section.add("Present", "No");
    }
    sections.push(extra_section);
    if header.gd3_offset != 0 {
        let start = header
            .gd3_offset
            .checked_add(0x14)
            .context("GD3 offset overflow")? as usize;
        let data = bytes.get(start..).context("GD3 offset exceeds file")?;
        sections.push(gd3_section(
            "GD3 metadata",
            &Gd3::parse(data).context("invalid GD3")?,
        ));
    }
    Ok(())
}

fn sample_duration(samples: u32) -> String {
    let milliseconds = u64::from(samples) * 1_000 / 44_100;
    format!(
        "{}:{:02}.{:03}",
        milliseconds / 60_000,
        milliseconds / 1_000 % 60,
        milliseconds % 1_000
    )
}

fn mdx(bytes: &[u8], sections: &mut Vec<Section>) -> Result<()> {
    let normalized = normalize_mdx_for_playback(bytes).map_err(anyhow::Error::msg)?;
    let (header, _) = MdxHeader::parse(&normalized).context("invalid MDX header")?;
    let mut info = Section::new("MDX header (playback-normalized)");
    info.add("Title", &header.title);
    info.add("PDX", header.pdx_name.as_deref().unwrap_or("None"));
    info.add("Track slots", header.track_count());
    info.add("Base offset", format!("0x{:X}", header.base_offset));
    info.add(
        "Tone data offset",
        format!("0x{:X}", header.tone_data_offset),
    );
    for (index, offset) in header.track_offsets.iter().enumerate() {
        info.add(
            format!("Track {} offset", index + 1),
            offset.map_or_else(|| "Absent".to_string(), |value| format!("0x{value:04X}")),
        );
    }
    sections.push(info);
    Ok(())
}

fn xgm(bytes: &[u8], sections: &mut Vec<Section>) -> Result<()> {
    let document = XgmDocument::parse(bytes).context("invalid XGM")?;
    let mut info = Section::new("XGM header");
    info.add("Version", "1");
    info.add("Timing", format!("{:?}", document.header.timing));
    let chip_header = document.header.timing.vgm_header();
    for chip in [soundlog::chip::Chip::Ym2612, soundlog::chip::Chip::Sn76489] {
        info.add(
            format!("{} clock (timing)", library::Track::chip_name(&chip)),
            format!("{} Hz", chip_header.get_chip_clock(&chip)),
        );
    }
    info.add("Tracks", document.tracks.len());
    info.add(
        "Sample bank",
        format!("{} bytes", document.sample_data.len()),
    );
    info.add(
        "Defined samples",
        document.header.samples.iter().flatten().count(),
    );
    for (index, sample) in document.header.samples.iter().enumerate() {
        if let Some(sample) = sample {
            info.add(
                format!("Sample {}", index + 1),
                format!("offset 0x{:X}, {} bytes", sample.offset, sample.length),
            );
        }
    }
    sections.push(info);
    for (index, track) in document.tracks.iter().enumerate() {
        if let Some(gd3) = &track.gd3 {
            sections.push(gd3_section(
                format!("Track {} GD3 metadata", index + 1),
                gd3,
            ));
        }
    }
    Ok(())
}

fn s98(bytes: &[u8], sections: &mut Vec<Section>) -> Result<()> {
    let document = S98Document::parse(bytes).context("invalid S98")?;
    let mut info = Section::new("S98 header");
    info.add("Version", format!("{:?}", document.header.version));
    info.add("Timer numerator (raw)", document.header.timer_numerator);
    info.add("Timer denominator (raw)", document.header.timer_denominator);
    info.add(
        "Loop command index",
        document
            .loop_index
            .map_or_else(|| "None".to_string(), |index| index.to_string()),
    );
    let implicit = document.header.devices.is_empty();
    for (index, device) in document.header.effective_devices().iter().enumerate() {
        info.add(
            format!(
                "Device {}{}",
                index + 1,
                if implicit { " (default)" } else { "" }
            ),
            format!(
                "{:?}, {} Hz, pan 0x{:08X}, reserved 0x{:08X}",
                device.kind, device.clock, device.pan, device.reserved
            ),
        );
    }
    sections.push(info);
    if let Some(tag) = document.tag_text().context("invalid S98 tag")? {
        let mut metadata = Section::new("S98 tags");
        metadata.add("Tags", tag);
        sections.push(metadata);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};
    use soundlog::chip::Chip;
    use soundlog::mdx::document::MdxBuilder;
    use soundlog::s98::{S98Builder, S98Header, S98Version};
    use soundlog::vgm::VgmBuilder;
    use soundlog::vgm::command::Instance;
    use soundlog::vgm::header::{ChipClock, ChipId, ChipVolume, VgmExtraHeader};
    use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

    use super::*;

    #[test]
    fn clipboard_text_includes_sections_rows_and_multiline_values_in_order() {
        let properties = Properties {
            sections: vec![
                Section {
                    title: "File".into(),
                    rows: vec![
                        ("Path".into(), "/music/song.vgm".into()),
                        ("Format".into(), "VGM".into()),
                    ],
                },
                Section {
                    title: "Metadata".into(),
                    rows: vec![
                        ("Title".into(), "曲名".into()),
                        ("Notes".into(), "first line\nsecond line".into()),
                        ("Notes".into(), String::new()),
                    ],
                },
            ],
        };
        assert_eq!(
            properties.clipboard_text(),
            "[File]\nPath: /music/song.vgm\nFormat: VGM\n\n[Metadata]\nTitle: 曲名\nNotes: first line\nsecond line\nNotes: "
        );
    }

    fn value<'a>(properties: &'a Properties, section: &str, name: &str) -> &'a str {
        properties
            .sections
            .iter()
            .find(|s| s.title == section)
            .unwrap()
            .rows
            .iter()
            .find(|(key, _)| key == name)
            .unwrap()
            .1
            .as_str()
    }

    fn write_track(dir: &Path, extension: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join(format!("track.{extension}"));
        let bytes = if matches!(extension, "vgz" | "xgz") {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(bytes).unwrap();
            encoder.finish().unwrap()
        } else {
            bytes.to_vec()
        };
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn file_sha1_hashes_original_vgm_and_compressed_vgz_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut vgm = vec![0; 65];
        vgm[..4].copy_from_slice(b"Vgm ");
        vgm[4..8].copy_from_slice(&61_u32.to_le_bytes());
        vgm[8..12].copy_from_slice(&0x100_u32.to_le_bytes());
        vgm[64] = 0x66;
        let vgz = [
            31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 11, 75, 207, 85, 176, 101, 0, 2, 70, 6, 178, 64, 26,
            0, 192, 36, 196, 122, 65, 0, 0, 0,
        ];
        for (extension, bytes, expected) in [
            (
                "vgm",
                vgm.as_slice(),
                "eeb532863ad923be8121627a13e05e01fc18551e",
            ),
            (
                "vgz",
                vgz.as_slice(),
                "4168092c479fa227ccdae3731765104300abfdaf",
            ),
        ] {
            let path = dir.path().join(format!("digest.{extension}"));
            fs::write(&path, bytes).unwrap();
            let properties = read(&path).unwrap();
            assert_eq!(value(&properties, "File", "SHA-1"), expected);
            assert_eq!(
                value(&properties, "File", "File size"),
                format!("{} bytes", bytes.len())
            );
            assert_eq!(value(&properties, "File", "Decoded size"), "65 bytes");
            assert!(
                properties
                    .clipboard_text()
                    .contains(&format!("SHA-1: {expected}"))
            );
        }
    }

    #[test]
    fn vgm_clock_flags_show_only_active_main_header_chips() {
        type Clock = fn(&mut VgmHeader) -> &mut u32;
        let cases: [(Clock, &str, &str, &str); 12] = [
            (|h| &mut h.sn76489_clock, "T6W28", "Yes", "No"),
            (|h| &mut h.ym2413_clock, "YM2413 variant", "VRC7", "YM2413"),
            (
                |h| &mut h.ym2612_clock,
                "YM2612 variant",
                "YM3438",
                "YM2612",
            ),
            (
                |h| &mut h.ym2151_clock,
                "YM2151 variant",
                "YM2164",
                "YM2151",
            ),
            (
                |h| &mut h.ym2610b_clock,
                "YM2610 variant",
                "YM2610B",
                "YM2610",
            ),
            (
                |h| &mut h.ym3812_clock,
                "YM3812 hard-panned stereo",
                "Enabled",
                "Disabled",
            ),
            (|h| &mut h.nes_apu_clock, "FDS", "Present", "Absent"),
            (
                |h| &mut h.upd7759_clock,
                "uPD7759 mode",
                "Slave",
                "Standalone",
            ),
            (|h| &mut h.okim6295_clock, "OKIM6295 pin 7", "High", "Low"),
            (
                |h| &mut h.k051649_clock,
                "K051649 variant",
                "K052539",
                "K051649",
            ),
            (
                |h| &mut h.es5506_clock,
                "ES550x variant",
                "ES5506",
                "ES5505",
            ),
            (
                |h| &mut h.c352_clock,
                "C352 rear outputs",
                "Disabled",
                "Enabled",
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        for (clock, label, set, clear) in cases {
            for (raw, expected) in [
                (0, None),
                (4_000_000, Some(clear)),
                (0x8000_0000 | 4_000_000, Some(set)),
                (0x8000_0000, None),
                (0x4000_0000, None),
            ] {
                let mut document = VgmBuilder::new().finalize();
                document.header.version = 0x171;
                *clock(&mut document.header) = raw;
                let bytes = Vec::<u8>::try_from(document).unwrap();
                let properties = read(&write_track(dir.path(), "vgm", &bytes)).unwrap();
                let section = properties
                    .sections
                    .iter()
                    .find(|s| s.title == "VGM clock flags (main header)");
                match expected {
                    Some(expected) => {
                        let rows = &section.unwrap().rows;
                        assert_eq!(rows, &[(label.to_string(), expected.to_string())]);
                    }
                    None => assert!(section.is_none(), "{label}"),
                }
            }
        }
    }

    #[test]
    fn vgm_chip_specific_properties_require_an_active_chip() {
        type Clock = fn(&mut VgmHeader) -> &mut u32;
        let cases: [(Clock, &[&str]); 11] = [
            (
                |h| &mut h.sn76489_clock,
                &["SN76489 feedback", "SN76489 shift width", "SN76489 flags"],
            ),
            (|h| &mut h.sega_pcm_clock, &["Sega PCM interface"]),
            (|h| &mut h.ay8910_clock, &["AY chip type", "AY flags"]),
            (|h| &mut h.ym2203_clock, &["YM2203 AY flags"]),
            (|h| &mut h.ym2608_clock, &["YM2608 AY flags"]),
            (|h| &mut h.okim6258_clock, &["OKIM6258 flags"]),
            (|h| &mut h.k054539_clock, &["K054539 flags"]),
            (|h| &mut h.c140_clock, &["C140 type"]),
            (|h| &mut h.es5503_clock, &["ES5503 output channels"]),
            (|h| &mut h.es5506_clock, &["ES5506 output channels"]),
            (|h| &mut h.c352_clock, &["C352 clock divider"]),
        ];
        let dir = tempfile::tempdir().unwrap();
        let all_names: Vec<_> = cases
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .collect();
        for (clock, expected) in cases {
            for raw in [0x8000_0000, 0x4000_0000 | 4_000_000] {
                let mut document = VgmBuilder::new().finalize();
                document.header.version = 0x171;
                *clock(&mut document.header) = raw;
                let bytes = Vec::<u8>::try_from(document).unwrap();
                let properties = read(&write_track(dir.path(), "vgm", &bytes)).unwrap();
                let rows = &properties
                    .sections
                    .iter()
                    .find(|s| s.title == "VGM header")
                    .unwrap()
                    .rows;
                let names: Vec<_> = rows
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .filter(|name| all_names.contains(name))
                    .collect();
                assert_eq!(
                    names,
                    if chip_clock_active(raw) {
                        expected
                    } else {
                        &[]
                    },
                    "raw={raw:#x}"
                );
            }
        }
    }

    #[test]
    fn vgm_extra_clock_flags_are_shown_separately_from_main_flags() {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 3_579_545);
        builder.register_chip(Chip::Ym2151, Instance::Secondary, 3_579_545);
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![
                ChipClock::new(ChipId::Ym2151, 0x8000_0000 | 4_000_000),
                ChipClock::new(ChipId::Ym2203, 4_000_000),
            ],
            ..Default::default()
        });
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        for extension in ["vgm", "vgz"] {
            let properties = read(&write_track(dir.path(), extension, &bytes)).unwrap();
            assert_eq!(
                value(
                    &properties,
                    "VGM clock flags (main header)",
                    "YM2151 variant"
                ),
                "YM2151"
            );
            let section = properties
                .sections
                .iter()
                .find(|s| s.title == "VGM clock flags (extra header, secondary)")
                .unwrap();
            assert_eq!(section.rows, [("YM2151 variant".into(), "YM2164".into())]);
        }
    }

    #[test]
    fn vgm_extra_clock_flags_require_active_secondary_instance() {
        let dir = tempfile::tempdir().unwrap();
        for (main_clock, extra_clock, expected) in [
            (0, 0x8000_0000 | 4_000_000, false),
            (4_000_000, 0x8000_0000 | 4_000_000, false),
            (0x4000_0000 | 4_000_000, 0x8000_0000, false),
            (0x4000_0000 | 4_000_000, 0x8000_0000 | 4_000_000, true),
        ] {
            let mut builder = VgmBuilder::new();
            builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
            builder.set_extra_header(VgmExtraHeader {
                chip_clocks: vec![ChipClock::new(ChipId::Ym2151, extra_clock)],
                ..Default::default()
            });
            let mut document = builder.finalize();
            document.header.ym2151_clock = main_clock;
            let bytes = Vec::<u8>::try_from(document).unwrap();
            let properties = read(&write_track(dir.path(), "vgm", &bytes)).unwrap();
            assert_eq!(
                properties
                    .sections
                    .iter()
                    .any(|s| s.title == "VGM clock flags (extra header, secondary)"),
                expected
            );
            assert!(!value(&properties, "VGM extra header", "Ym2151 secondary clock").is_empty());
        }
    }

    #[test]
    fn vgm_properties_include_gd3_and_extra_entries_for_compressed_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut builder = VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 3_579_545);
        builder.register_chip(Chip::Ym2151, Instance::Secondary, 3_579_545);
        builder.set_gd3(Gd3 {
            track_name_origin: Some("Original".into()),
            creator: Some("Creator".into()),
            ..Default::default()
        });
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Ym2151, 4_000_000)],
            chip_volumes: vec![ChipVolume::new_relative(
                ChipId::Ym2151,
                Instance::Secondary,
                128,
            )],
            ..Default::default()
        });
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        for extension in ["vgm", "vgz"] {
            let path = write_track(dir.path(), extension, &bytes);
            let info = read(&path).unwrap();
            assert_eq!(
                value(&info, "VGM chip clocks", "YM2151 (Primary)"),
                "3579545 Hz (main header)"
            );
            assert_eq!(
                value(&info, "VGM extra header", "Ym2151 secondary clock"),
                "4000000 Hz (raw 0x003D0900)"
            );
            assert_eq!(
                value(&info, "VGM extra header", "Ym2151 Secondary volume"),
                "128 (relative, paired: false)"
            );
            assert_eq!(value(&info, "GD3 metadata", "Title (original)"), "Original");
            assert_eq!(value(&info, "GD3 metadata", "Creator"), "Creator");
        }
        assert_eq!(sample_duration(44_100 * 61 + 22_050), "1:01.500");
    }

    #[test]
    fn mdx_xgm_and_s98_properties_use_their_own_headers() {
        let dir = tempfile::tempdir().unwrap();
        let mut mdx_builder = MdxBuilder::new();
        mdx_builder
            .set_title("MDX title")
            .set_pdx_name(Some("bank"));
        let path = write_track(
            dir.path(),
            "mdx",
            &mdx_builder.finalize().unwrap().to_bytes().unwrap(),
        );
        let info = read(&path).unwrap();
        assert_eq!(
            value(&info, "MDX header (playback-normalized)", "Title"),
            "MDX title"
        );
        assert_eq!(
            value(&info, "MDX header (playback-normalized)", "PDX"),
            "bank"
        );

        let mut xgm_builder = XgmBuilder::new(XgmTiming::Pal);
        xgm_builder.set_sample(1, &[0; 256]).unwrap();
        xgm_builder.add_track(XgmTrack {
            commands: vec![XgmCommand::End],
            gd3: Some(Gd3 {
                track_name_en: Some("XGM title".into()),
                ..Default::default()
            }),
        });
        let bytes = xgm_builder.finalize().unwrap().to_bytes().unwrap();
        for extension in ["xgm", "xgz"] {
            let info = read(&write_track(dir.path(), extension, &bytes)).unwrap();
            assert_eq!(value(&info, "XGM header", "Timing"), "Pal");
            assert_eq!(
                value(&info, "XGM header", "YM2612 clock (timing)"),
                "7600489 Hz"
            );
            assert_eq!(
                value(&info, "XGM header", "Sample 1"),
                "offset 0x0, 256 bytes"
            );
            assert_eq!(
                value(&info, "Track 1 GD3 metadata", "Title (English)"),
                "XGM title"
            );
        }

        let mut s98_builder = S98Builder::new(S98Header::new(S98Version::V3));
        s98_builder.set_tag(b"[S98]title=S98 title".to_vec());
        let bytes = s98_builder.finalize().unwrap().to_bytes().unwrap();
        let info = read(&write_track(dir.path(), "s98", &bytes)).unwrap();
        assert_eq!(value(&info, "S98 header", "Version"), "V3");
        assert!(value(&info, "S98 header", "Device 1 (default)").contains("7987200 Hz"));
        assert_eq!(value(&info, "S98 tags", "Tags"), "title=S98 title");
    }

    #[test]
    fn missing_invalid_and_malformed_metadata_report_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(&dir.path().join("missing.vgm")).is_err());
        assert!(read(&write_track(dir.path(), "mdx", b"invalid")).is_err());
        let mut bytes = Vec::<u8>::try_from(VgmBuilder::new().finalize()).unwrap();
        bytes[0x14..0x18].copy_from_slice(&0xfffffff0_u32.to_le_bytes());
        let error = read(&write_track(dir.path(), "vgm", &bytes))
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("GD3 offset"), "{error}");
    }
}
