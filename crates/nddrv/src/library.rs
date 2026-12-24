use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chipstream::metadata::{
    TrackMetadata, VgmMetadataLanguage, probe_mdx_bytes, probe_vgm_bytes,
    probe_vgm_bytes_with_language,
};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use soundlog::chip::Chip;
use soundlog::mdx::compat::normalize_mdx_for_playback;
use soundlog::mdx::header::MdxHeader;
use soundlog::s98::{S98Document, S98VgmGenerator};
use soundlog::vgm::header::VgmHeader;
use soundlog::xgm::XgmDocument;
use walkdir::WalkDir;

const MAX_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const FOLDER_VOLUME_MIN_DB: f32 = -12.0;
pub(crate) const FOLDER_VOLUME_MAX_DB: f32 = 12.0;

fn validate_folder_volume_db(db: f32) -> Result<()> {
    if !db.is_finite() || !(FOLDER_VOLUME_MIN_DB..=FOLDER_VOLUME_MAX_DB).contains(&db) {
        bail!("folder volume adjustment must be between -12 dB and +12 dB");
    }
    Ok(())
}

pub(crate) fn folder_volume_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

pub(crate) fn chip_clock_active(clock: u32) -> bool {
    clock & 0x3fff_ffff != 0
}

pub const SYSTEM_SEARCH_TAG_PREFIX: &str = "system:";
const YMFM_CHIPS: [Chip; 11] = [
    Chip::Ym2413,
    Chip::Ym2151,
    Chip::Ym2203,
    Chip::Ym2608,
    Chip::Ym2610b,
    Chip::Ym2612,
    Chip::Ym3526,
    Chip::Y8950,
    Chip::Ym3812,
    Chip::Ymf262,
    Chip::Ymf278b,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChipTag {
    pub name: &'static str,
    pub instances: usize,
    pub ymfm: bool,
    pub ym2149_compatible: [bool; 2],
    pub native_ay8910_compatible: [bool; 2],
    pub variant_names: [Option<&'static str>; 2],
}

const VGM_VARIANT_NAMES: [&str; 9] = [
    "T6W28", "VRC7", "YM3438", "YM2164", "YM2610", "YM2610B", "K052539", "ES5505", "ES5506",
];

pub(crate) fn vgm_variant_name(
    header: &VgmHeader,
    extra: Option<&soundlog::VgmExtraHeader>,
    chip: &Chip,
    instance: soundlog::vgm::command::Instance,
) -> Option<&'static str> {
    use soundlog::vgm::header::{ChipClockFlag, ChipId};

    let id = match chip {
        Chip::Sn76489 => ChipId::Sn76489,
        Chip::Ym2413 => ChipId::Ym2413,
        Chip::Ym2612 => ChipId::Ym2612,
        Chip::Ym2151 => ChipId::Ym2151,
        Chip::Ym2610b => ChipId::Ym2610,
        Chip::K051649 => ChipId::K051649,
        Chip::Es5505 | Chip::Es5506U8 | Chip::Es5506U16 => ChipId::Es5506,
        _ => return None,
    };
    let misc = header.misc();
    let main_clock = match chip {
        Chip::Ym2612 => misc
            .use_ym2413_clock_for_ym2612
            .unwrap_or(header.ym2612_clock),
        Chip::Ym2151 => misc
            .use_ym2413_clock_for_ym2151
            .unwrap_or(header.ym2151_clock),
        _ => header.get_chip_clock(chip),
    };
    let clock = extra
        .and_then(|extra| extra.chip_clock(id, instance))
        .unwrap_or(main_clock);
    match ChipClockFlag::from_raw(id, clock)? {
        ChipClockFlag::T6w28(true) => Some("T6W28"),
        ChipClockFlag::Vrc7(true) => Some("VRC7"),
        ChipClockFlag::Ym3438(true) => Some("YM3438"),
        ChipClockFlag::Ym2164(true) => Some("YM2164"),
        ChipClockFlag::Ym2610b(is_b) => Some(if is_b { "YM2610B" } else { "YM2610" }),
        ChipClockFlag::K052539(true) => Some("K052539"),
        ChipClockFlag::Es5506(is_5506) => Some(if is_5506 { "ES5506" } else { "ES5505" }),
        _ => None,
    }
}

fn cached_chip_name(name: &str) -> Result<&'static str> {
    YMFM_CHIPS
        .iter()
        .chain(crate::routing::SOFTWARE_CHIPS.iter())
        .chain([Chip::Sn76489, Chip::Okim6258, Chip::Ay8910].iter())
        .map(Track::chip_name)
        .find(|candidate| *candidate == name)
        .with_context(|| format!("unknown chip name: {name}"))
}

impl ChipTag {
    fn new(chip: &Chip) -> Self {
        Self {
            name: Track::chip_name(chip),
            instances: 1,
            ymfm: YMFM_CHIPS.contains(chip),
            ym2149_compatible: [false; 2],
            native_ay8910_compatible: [false; 2],
            variant_names: [None; 2],
        }
    }

    pub fn is_ymfm_name(name: &str) -> bool {
        let name = split_chip_count(name).map_or(name, |(name, _)| name);
        matches!(name, "VRC7" | "YM3438" | "YM2164" | "YM2610" | "YM2610B")
            || YMFM_CHIPS.iter().any(|chip| Track::chip_name(chip) == name)
    }

    pub fn software_supported(&self) -> bool {
        self.ymfm
            || matches!(self.name, "SN76489" | "OKIM6258")
            || crate::routing::SOFTWARE_CHIPS
                .iter()
                .any(|chip| Track::chip_name(chip) == self.name)
    }

    pub fn label(&self) -> String {
        if self.instances > 1 {
            format!("{}x{}", self.name, self.instances)
        } else {
            self.name.to_string()
        }
    }

    pub fn search_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        std::iter::once(self.name).chain(self.variant_names.iter().flatten().copied())
    }

    pub fn search_tags(&self) -> impl Iterator<Item = String> + '_ {
        self.search_names()
            .map(str::to_owned)
            .chain((self.instances > 1).then(|| self.label()))
            .chain(self.variant_names.iter().flatten().filter_map(|name| {
                let count = self
                    .variant_names
                    .iter()
                    .filter(|variant| variant.as_ref() == Some(name))
                    .count();
                (count > 1).then(|| format!("{name}x{count}"))
            }))
    }

    fn matches_search_tag(&self, query: &str) -> bool {
        if self.search_names().any(|name| name == query) {
            return true;
        }
        let Some((name, count)) = split_chip_count(query) else {
            return false;
        };
        (name == self.name && count == self.instances)
            || self
                .variant_names
                .iter()
                .filter(|variant| **variant == Some(name))
                .count()
                == count
    }
}

fn split_chip_count(name: &str) -> Option<(&str, usize)> {
    let (name, count) = name.rsplit_once('x')?;
    let count = count.parse::<usize>().ok()?;
    (count > 1).then_some((name, count))
}

#[derive(Clone, Debug)]
pub struct Track {
    pub path: PathBuf,
    pub metadata: TrackMetadata,
    original_metadata: Option<TrackMetadata>,
    pub chips: Vec<ChipTag>,
    search_fields: Vec<String>,
}

impl Track {
    fn new(path: PathBuf, metadata: TrackMetadata, chips: Vec<ChipTag>) -> Self {
        let title = metadata.title.clone().unwrap_or_else(|| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        let search_fields = vec![
            title.to_lowercase(),
            metadata
                .artist
                .as_deref()
                .unwrap_or_default()
                .to_lowercase(),
            metadata.album.as_deref().unwrap_or_default().to_lowercase(),
            metadata
                .system_name
                .as_deref()
                .unwrap_or_default()
                .to_lowercase(),
            metadata
                .release_date
                .as_deref()
                .unwrap_or_default()
                .to_lowercase(),
            metadata
                .comment
                .as_deref()
                .unwrap_or_default()
                .to_lowercase(),
            path.to_string_lossy().to_lowercase(),
        ];
        Self {
            path,
            metadata,
            original_metadata: None,
            chips,
            search_fields,
        }
    }

    fn with_original_metadata(mut self, metadata: TrackMetadata) -> Self {
        for value in [
            &metadata.title,
            &metadata.artist,
            &metadata.album,
            &metadata.system_name,
            &metadata.release_date,
        ]
        .into_iter()
        .flatten()
        {
            self.search_fields.push(value.to_lowercase());
        }
        self.original_metadata = Some(metadata);
        self
    }

    pub fn metadata_for(&self, language: MetadataLanguage) -> &TrackMetadata {
        match language {
            MetadataLanguage::English => &self.metadata,
            MetadataLanguage::Original => self.original_metadata.as_ref().unwrap_or(&self.metadata),
        }
    }

    pub fn display_title_for(&self, language: MetadataLanguage) -> String {
        Self::format_display_title(&self.path, self.metadata_for(language))
    }

    pub(crate) fn chip_name(chip: &Chip) -> &'static str {
        match chip {
            Chip::Sn76489 => "SN76489",
            Chip::Ym2413 => "YM2413",
            Chip::Ym2612 => "YM2612",
            Chip::Ym2151 => "YM2151",
            Chip::SegaPcm => "Sega PCM",
            Chip::Rf5c68 => "RF5C68",
            Chip::Ym2203 => "YM2203",
            Chip::Ym2608 => "YM2608",
            Chip::Ym2610b => "YM2610/B",
            Chip::Ym3812 => "YM3812",
            Chip::Ym3526 => "YM3526",
            Chip::Y8950 => "Y8950",
            Chip::Ymf262 => "YMF262",
            Chip::Ymf278b => "YMF278B",
            Chip::Ymf271 => "YMF271",
            Chip::Ymz280b => "YMZ280B",
            Chip::Rf5c164 => "RF5C164",
            Chip::Pwm => "PWM",
            Chip::Ay8910 => "AY8910",
            Chip::GbDmg => "Game Boy DMG",
            Chip::NesApu => "NES APU",
            Chip::MultiPcm => "MultiPCM",
            Chip::Upd7759 => "uPD7759",
            Chip::Okim6258 => "OKIM6258",
            Chip::Okim6295 => "OKIM6295",
            Chip::K051649 => "K051649",
            Chip::K054539 => "K054539",
            Chip::Huc6280 => "HuC6280",
            Chip::C140 => "C140",
            Chip::K053260 => "K053260",
            Chip::Pokey => "POKEY",
            Chip::Qsound => "QSound",
            Chip::Scsp => "SCSP",
            Chip::WonderSwan => "WonderSwan",
            Chip::Vsu => "VSU",
            Chip::Saa1099 => "SAA1099",
            Chip::Es5503 => "ES5503",
            Chip::Es5505 => "ES5505",
            Chip::Es5506U8 | Chip::Es5506U16 => "ES5506",
            Chip::X1010 => "X1-010",
            Chip::C352 => "C352",
            Chip::Ga20 => "GA20",
            Chip::Mikey => "Mikey",
        }
    }

    fn track_chips(bytes: &[u8], is_mdx: bool) -> Result<Vec<ChipTag>> {
        if is_mdx {
            let normalized = normalize_mdx_for_playback(bytes).map_err(anyhow::Error::msg)?;
            let (header, _) =
                MdxHeader::parse(normalized.as_ref()).context("invalid MDX header")?;
            let mut chips = vec![ChipTag::new(&Chip::Ym2151)];
            if header.pdx_name.is_some() {
                chips.push(ChipTag::new(&Chip::Okim6258));
            }
            Ok(chips)
        } else {
            let header = VgmHeader::from_bytes(bytes).context("invalid VGM header")?;
            let extra = header
                .extra_header_from_bytes(bytes)
                .context("invalid VGM extra header")?;
            Ok(Self::chips_from_header(&header, extra.as_ref()))
        }
    }

    fn chips_from_header(
        header: &VgmHeader,
        extra: Option<&soundlog::VgmExtraHeader>,
    ) -> Vec<ChipTag> {
        let mut chips: Vec<ChipTag> = Vec::new();
        for (instance, chip, _) in header.chip_instances() {
            let mut tag = ChipTag::new(&chip);
            tag.variant_names[instance as usize] = vgm_variant_name(header, extra, &chip, instance);
            if chip == Chip::Ay8910 {
                use soundlog::vgm::header::ChipId;
                let clock = extra
                    .and_then(|extra| extra.chip_clock(ChipId::Ay8910, instance))
                    .map_or(header.ay8910_clock & 0x3fff_ffff, |clock| {
                        clock & 0x3fff_ffff
                    });
                let settings = chipstream::sequencer::Ay8910Settings::from(header);
                tag.ym2149_compatible[instance as usize] =
                    settings.ym2149_clock_divider().is_some_and(|divided| {
                        chipstream::chip::YmfmChip::validate_ym2149_clock(clock, divided).is_ok()
                    });
                tag.native_ay8910_compatible[instance as usize] =
                    settings.supports_native_ay8910() && clock >= 8;
            }
            if let Some(existing) = chips.iter_mut().find(|existing| existing.name == tag.name) {
                existing.instances += 1;
                existing.ym2149_compatible[instance as usize] =
                    tag.ym2149_compatible[instance as usize];
                existing.native_ay8910_compatible[instance as usize] =
                    tag.native_ay8910_compatible[instance as usize];
                existing.variant_names[instance as usize] = tag.variant_names[instance as usize];
            } else {
                chips.push(tag);
            }
        }
        chips
    }

    #[cfg(test)]
    pub fn display_title(&self) -> String {
        Self::format_display_title(&self.path, &self.metadata)
    }

    pub fn display_title_parts<'a>(
        path: &Path,
        metadata: &'a TrackMetadata,
    ) -> (Option<&'a str>, String) {
        let title = metadata.title.clone().unwrap_or_else(|| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        let game = metadata
            .album
            .as_deref()
            .map(str::trim)
            .filter(|game| !game.is_empty());
        (game, title)
    }

    pub fn format_display_title(path: &Path, metadata: &TrackMetadata) -> String {
        let (game, title) = Self::display_title_parts(path, metadata);
        match game {
            Some(game) => format!("{game} - {title}"),
            None => title,
        }
    }

    fn matches_normalized(&self, query: &str) -> bool {
        query.is_empty() || self.search_fields.iter().any(|value| value.contains(query))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGroupMetadata {
    pub title: String,
    pub system_name: Option<String>,
    pub release_date: Option<String>,
}

fn consistent_folder_value<'a>(
    tracks: &'a [Track],
    directory: &Path,
    value: impl Fn(&'a Track) -> Option<&'a str>,
) -> Option<String> {
    let mut result: Option<String> = None;
    for track in tracks
        .iter()
        .filter(|track| track.path.parent() == Some(directory))
    {
        let Some(candidate) = value(track)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        if result
            .as_deref()
            .is_some_and(|result| !result.eq_ignore_ascii_case(candidate))
        {
            return None;
        }
        result.get_or_insert_with(|| candidate.to_owned());
    }
    result
}

pub fn folder_group_metadata(
    tracks: &[Track],
    directory: &Path,
    language: MetadataLanguage,
) -> FolderGroupMetadata {
    let title = consistent_folder_value(tracks, directory, |track| {
        track.metadata_for(language).album.as_deref()
    })
    .unwrap_or_else(|| {
        directory
            .file_name()
            .unwrap_or(directory.as_os_str())
            .to_string_lossy()
            .into_owned()
    });
    let system_name = consistent_folder_value(tracks, directory, |track| {
        track
            .metadata_for(MetadataLanguage::English)
            .system_name
            .as_deref()
    });
    let release_date = consistent_folder_value(tracks, directory, |track| {
        track.metadata.release_date.as_deref()
    });
    FolderGroupMetadata {
        title,
        system_name,
        release_date,
    }
}

pub fn filter_indices(tracks: &[Track], query: &str, directory: Option<&Path>) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    tracks
        .iter()
        .enumerate()
        .filter_map(|(index, track)| {
            (directory.is_none_or(|directory| track.path.starts_with(directory))
                && track.matches_normalized(&query))
            .then_some(index)
        })
        .collect()
}

pub fn filter_indices_with_chips(
    tracks: &[Track],
    query: &str,
    directory: Option<&Path>,
    chips: &[String],
) -> Vec<usize> {
    let mut indices = filter_indices(tracks, query, directory);
    if !chips.is_empty() {
        indices.retain(|&index| {
            chips.iter().all(|chip| {
                tracks[index]
                    .chips
                    .iter()
                    .any(|tag| tag.matches_search_tag(chip))
            })
        });
    }
    indices
}

pub fn track_format(path: &Path) -> &'static str {
    match extension(path).as_str() {
        "mdx" => "MDX",
        "s98" => "S98",
        "xgm" | "xgz" => "XGM",
        _ => "VGM",
    }
}

pub fn filter_indices_with_tags(
    tracks: &[Track],
    query: &str,
    directory: Option<&Path>,
    tags: &[String],
) -> Vec<usize> {
    let (formats, other_tags): (Vec<_>, Vec<_>) = tags
        .iter()
        .cloned()
        .partition(|tag| matches!(tag.as_str(), "MDX" | "VGM" | "XGM" | "S98"));
    let (systems, chips): (Vec<_>, Vec<_>) = other_tags
        .into_iter()
        .partition(|tag| system_search_tag_value(tag).is_some());
    let mut indices = filter_indices_with_chips(tracks, query, directory, &chips);
    if !systems.is_empty() {
        indices.retain(|&index| {
            systems.iter().all(|tag| {
                let Some(system) = system_search_tag_value(tag) else {
                    return false;
                };
                tracks[index]
                    .metadata
                    .system_name
                    .as_deref()
                    .is_some_and(|value| value.eq_ignore_ascii_case(system))
            })
        });
    }
    if !formats.is_empty() {
        indices.retain(|&index| {
            formats
                .iter()
                .any(|format| format == track_format(&tracks[index].path))
        });
    }
    indices
}

fn system_search_tag_value(tag: &str) -> Option<&str> {
    tag.get(..SYSTEM_SEARCH_TAG_PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(SYSTEM_SEARCH_TAG_PREFIX))?;
    tag.get(SYSTEM_SEARCH_TAG_PREFIX.len()..)
}

pub fn filter_indices_for_music(
    tracks: &[Track],
    query: &str,
    directory: Option<&Path>,
    tags: &[String],
    nanodrive_chips: &HashSet<&'static str>,
) -> Vec<usize> {
    let nanodrive = tags.iter().any(|tag| tag == "NanoDrive");
    let other_tags: Vec<_> = tags
        .iter()
        .filter(|tag| tag.as_str() != "NanoDrive")
        .cloned()
        .collect();
    let mut indices = filter_indices_with_tags(tracks, query, directory, &other_tags);
    if nanodrive {
        indices.retain(|&index| {
            tracks[index]
                .chips
                .iter()
                .any(|tag| tag.instances > 0 && nanodrive_chips.contains(tag.name))
        });
    }
    indices
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub path: PathBuf,
    pub root: PathBuf,
    pub depth: usize,
    pub has_children: bool,
    pub track_count: usize,
}

pub struct ScanResult {
    pub tracks: Vec<Track>,
    pub directories: Vec<DirectoryEntry>,
    pub errors: Vec<String>,
    pub cacheable: bool,
}

#[derive(Serialize, Deserialize)]
struct CachedMetadata {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    system_name: Option<String>,
    release_date: Option<String>,
    comment: Option<String>,
}

impl From<TrackMetadata> for CachedMetadata {
    fn from(value: TrackMetadata) -> Self {
        Self {
            title: value.title,
            artist: value.artist,
            album: value.album,
            system_name: value.system_name,
            release_date: value.release_date,
            comment: value.comment,
        }
    }
}

impl From<CachedMetadata> for TrackMetadata {
    fn from(value: CachedMetadata) -> Self {
        Self {
            title: value.title,
            artist: value.artist,
            album: value.album,
            system_name: value.system_name,
            release_date: value.release_date,
            comment: value.comment,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CachedTrack {
    path: PathBuf,
    metadata: CachedMetadata,
    original_metadata: Option<CachedMetadata>,
    chips: Vec<CachedChip>,
}

#[derive(Serialize, Deserialize)]
struct CachedChip {
    name: String,
    instances: usize,
    ymfm: bool,
    ym2149_compatible: [bool; 2],
    native_ay8910_compatible: [bool; 2],
    #[serde(default)]
    variant_names: [Option<String>; 2],
}

impl From<&ChipTag> for CachedChip {
    fn from(chip: &ChipTag) -> Self {
        Self {
            name: chip.name.to_owned(),
            instances: chip.instances,
            ymfm: chip.ymfm,
            ym2149_compatible: chip.ym2149_compatible,
            native_ay8910_compatible: chip.native_ay8910_compatible,
            variant_names: chip.variant_names.map(|name| name.map(str::to_owned)),
        }
    }
}

impl TryFrom<CachedChip> for ChipTag {
    type Error = anyhow::Error;

    fn try_from(chip: CachedChip) -> Result<Self> {
        let [primary, secondary] = chip.variant_names;
        let resolve_variant = |name: Option<String>| {
            name.map(|name| {
                VGM_VARIANT_NAMES
                    .iter()
                    .copied()
                    .find(|candidate| *candidate == name)
                    .with_context(|| format!("unknown chip variant: {name}"))
            })
            .transpose()
        };
        Ok(Self {
            name: cached_chip_name(&chip.name)?,
            instances: chip.instances,
            ymfm: chip.ymfm,
            ym2149_compatible: chip.ym2149_compatible,
            native_ay8910_compatible: chip.native_ay8910_compatible,
            variant_names: [resolve_variant(primary)?, resolve_variant(secondary)?],
        })
    }
}

#[derive(Serialize, Deserialize)]
struct LibraryCache {
    version: u32,
    roots: Vec<PathBuf>,
    tracks: Vec<CachedTrack>,
    directories: Vec<DirectoryEntry>,
}

const LIBRARY_CACHE_VERSION: u32 = 3;

pub fn load_library_cache(path: &Path, roots: &[PathBuf]) -> Result<Option<ScanResult>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("failed to open library cache"),
    };
    let decoder = GzDecoder::new(BufReader::new(file));
    let cache: LibraryCache =
        serde_json::from_reader(BufReader::new(decoder)).context("invalid library cache")?;
    if cache.version != LIBRARY_CACHE_VERSION || cache.roots != roots {
        return Ok(None);
    }
    let tracks = cache
        .tracks
        .into_iter()
        .map(|cached| -> Result<Track> {
            let chips = cached
                .chips
                .into_iter()
                .map(ChipTag::try_from)
                .collect::<Result<_>>()?;
            let track = Track::new(cached.path, cached.metadata.into(), chips);
            Ok(match cached.original_metadata {
                Some(metadata) => track.with_original_metadata(metadata.into()),
                None => track,
            })
        })
        .collect::<Result<_>>()
        .context("invalid library cache")?;
    Ok(Some(ScanResult {
        tracks,
        directories: cache.directories,
        errors: Vec::new(),
        cacheable: true,
    }))
}

pub fn prepare_library_cache(
    path: &Path,
    roots: &[PathBuf],
    result: &ScanResult,
) -> Result<tempfile::NamedTempFile> {
    let parent = path.parent().context("library cache path has no parent")?;
    fs::create_dir_all(parent).context("failed to create library cache directory")?;
    let cache = LibraryCache {
        version: LIBRARY_CACHE_VERSION,
        roots: roots.to_vec(),
        tracks: result
            .tracks
            .iter()
            .map(|track| CachedTrack {
                path: track.path.clone(),
                metadata: track.metadata.clone().into(),
                original_metadata: track.original_metadata.clone().map(Into::into),
                chips: track.chips.iter().map(CachedChip::from).collect(),
            })
            .collect(),
        directories: result
            .directories
            .iter()
            .map(|directory| DirectoryEntry {
                path: directory.path.clone(),
                root: directory.root.clone(),
                depth: directory.depth,
                has_children: directory.has_children,
                track_count: directory.track_count,
            })
            .collect(),
    };
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .context("failed to create temporary library cache")?;
    let writer = BufWriter::new(temporary.as_file_mut());
    let encoder = GzEncoder::new(writer, Compression::default());
    let mut writer = BufWriter::new(encoder);
    serde_json::to_writer(&mut writer, &cache).context("failed to write library cache")?;
    let encoder = writer
        .into_inner()
        .map_err(|error| error.into_error())
        .context("failed to flush library cache")?;
    let mut writer = encoder
        .finish()
        .context("failed to finish library cache compression")?;
    writer.flush().context("failed to flush library cache")?;
    drop(writer);
    temporary
        .as_file()
        .sync_all()
        .context("failed to flush library cache")?;
    Ok(temporary)
}

pub fn publish_library_cache(temporary: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .context("failed to replace library cache")?;
    Ok(())
}

pub fn visible_directories(
    directories: &[DirectoryEntry],
    expanded: &HashMap<PathBuf, HashSet<PathBuf>>,
) -> Vec<usize> {
    let mut hidden_below = None;
    let mut visible = Vec::new();
    for (index, directory) in directories.iter().enumerate() {
        if hidden_below.is_some_and(|depth| directory.depth > depth) {
            continue;
        }
        hidden_below = None;
        visible.push(index);
        if directory.has_children
            && !expanded
                .get(&directory.root)
                .is_some_and(|paths| paths.contains(&directory.path))
        {
            hidden_below = Some(directory.depth);
        }
    }
    visible
}

pub const DEFAULT_LIBRARY_WIDTH: f32 = 312.;
pub const MIN_PANEL_WIDTH: f32 = 180.;
pub const MAX_PANEL_WIDTH: f32 = 1600.;

fn default_library_width() -> f32 {
    DEFAULT_LIBRARY_WIDTH
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataLanguage {
    #[default]
    English,
    Original,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralSettings {
    pub vgm_metadata_language: MetadataLanguage,
    pub ym2608_rhythm_rom: Option<PathBuf>,
    pub mame_home: Option<PathBuf>,
    pub disable_update_check: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VgmSettings {
    pub ay8910_ym2149: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PlaybackSettings {
    pub loop_count: u32,
    pub fadeout_millis: u32,
    pub start_delay_millis: u32,
}

impl PlaybackSettings {
    pub fn validate(self) -> Result<()> {
        if !(1..=99).contains(&self.loop_count) {
            bail!("playback loop count must be between 1 and 99");
        }
        if self.fadeout_millis > 600_000 {
            bail!("playback fadeout must be between 0 and 600000 milliseconds");
        }
        if self.start_delay_millis > 600_000 {
            bail!("playback start delay must be between 0 and 600000 milliseconds");
        }
        Ok(())
    }

    pub fn fadeout_samples(self) -> u32 {
        u32::try_from((u64::from(self.fadeout_millis) * 44_100 + 500) / 1000)
            .expect("validated fadeout fits in VGM samples")
    }

    pub fn start_delay_frames(self, rate: u32) -> u64 {
        (u64::from(self.start_delay_millis) * u64::from(rate) + 500) / 1000
    }
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            loop_count: 2,
            fadeout_millis: 2000,
            start_delay_millis: 0,
        }
    }
}

impl<'de> Deserialize<'de> for PlaybackSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct StoredPlaybackSettings {
            loop_count: Option<u32>,
            fadeout_millis: Option<u32>,
            start_delay_millis: Option<u32>,
            fadeout_seconds: Option<u32>,
            start_delay_seconds: Option<u32>,
        }

        fn duration<E: serde::de::Error>(
            millis: Option<u32>,
            seconds: Option<u32>,
            default: u32,
        ) -> Result<u32, E> {
            match (millis, seconds) {
                (Some(_), Some(_)) => Err(E::custom(
                    "duration specified in both milliseconds and seconds",
                )),
                (Some(millis), None) => Ok(millis),
                (None, Some(seconds)) => seconds
                    .checked_mul(1000)
                    .ok_or_else(|| E::custom("duration in seconds is too large")),
                (None, None) => Ok(default),
            }
        }

        let stored = StoredPlaybackSettings::deserialize(deserializer)?;
        let default = Self::default();
        Ok(Self {
            loop_count: stored.loop_count.unwrap_or(default.loop_count),
            fadeout_millis: duration(
                stored.fadeout_millis,
                stored.fadeout_seconds,
                default.fadeout_millis,
            )?,
            start_delay_millis: duration(
                stored.start_delay_millis,
                stored.start_delay_seconds,
                default.start_delay_millis,
            )?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingSettings {
    pub enabled: bool,
    pub input_device: Option<String>,
    pub sample_rate: Option<u32>,
    pub output_directory: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowSettings {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl WindowSettings {
    fn validate(self) -> Result<()> {
        if !self.width.is_finite()
            || !self.height.is_finite()
            || !(1.0..=65_536.0).contains(&self.width)
            || !(1.0..=65_536.0).contains(&self.height)
        {
            bail!("window width and height must be between 1 and 65536");
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FolderProperties {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_db: Option<f32>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    pub directories: Vec<PathBuf>,
    pub playlist: Vec<PathBuf>,
    #[serde(default = "default_library_width")]
    pub library_width: f32,
    #[serde(default)]
    pub playlist_width: Option<f32>,
    #[serde(default)]
    pub routing: crate::routing::RoutingConfig,
    #[serde(default)]
    pub playback: PlaybackSettings,
    #[serde(default)]
    pub recording: RecordingSettings,
    #[serde(default)]
    pub audio_output_device: Option<String>,
    #[serde(default)]
    pub audio_sample_rate: Option<u32>,
    #[serde(default)]
    pub general: GeneralSettings,
    #[serde(default)]
    pub vgm: VgmSettings,
    #[serde(default)]
    pub window: Option<WindowSettings>,
    #[serde(default)]
    pub music_search: Option<serde_json::Value>,
    #[serde(default)]
    pub advanced_search: crate::advanced_search::AdvancedSearch,
    #[serde(default)]
    pub selected_library_directory: Option<PathBuf>,
    #[serde(default)]
    pub music_all_albums_collapsed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_properties: Vec<FolderProperties>,
}

impl Config {
    pub(crate) fn folder_volume(&self, directory: &Path) -> f32 {
        self.folder_properties
            .iter()
            .find(|properties| properties.path == directory)
            .and_then(|properties| properties.volume_db)
            .unwrap_or(0.0)
    }

    pub(crate) fn set_folder_volume(&mut self, directory: &Path, db: f32) -> Result<()> {
        validate_folder_volume_db(db)?;
        if let Some(index) = self
            .folder_properties
            .iter()
            .position(|p| p.path == directory)
        {
            if db == 0.0 {
                self.folder_properties.remove(index);
            } else {
                self.folder_properties[index].volume_db = Some(db);
            }
        } else if db != 0.0 {
            self.folder_properties.push(FolderProperties {
                path: directory.to_path_buf(),
                volume_db: Some(db),
            });
        }
        Ok(())
    }

    fn validate_folder_properties(&self) -> Result<()> {
        let mut paths = HashSet::new();
        for properties in &self.folder_properties {
            if !paths.insert(&properties.path) {
                bail!("duplicate folder properties: {}", properties.path.display());
            }
            if let Some(db) = properties.volume_db {
                validate_folder_volume_db(db)?;
            }
        }
        Ok(())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            directories: Vec::new(),
            playlist: Vec::new(),
            library_width: DEFAULT_LIBRARY_WIDTH,
            playlist_width: None,
            routing: crate::routing::RoutingConfig::default(),
            playback: PlaybackSettings::default(),
            recording: RecordingSettings::default(),
            audio_output_device: None,
            audio_sample_rate: None,
            general: GeneralSettings::default(),
            vgm: VgmSettings::default(),
            window: None,
            music_search: None,
            advanced_search: crate::advanced_search::AdvancedSearch::default(),
            selected_library_directory: None,
            music_all_albums_collapsed: false,
            folder_properties: Vec::new(),
        }
    }
}

pub fn config_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "nddrv")
        .context("could not determine the application configuration directory")?;
    Ok(dirs.config_dir().join("library.json"))
}

pub fn load_config(path: &Path) -> Result<Config> {
    match File::open(path) {
        Ok(file) => {
            let bytes = read_bounded(file).context("failed to read library configuration")?;
            let config: Config =
                serde_json::from_slice(&bytes).context("invalid library configuration")?;
            config
                .routing
                .validate()
                .context("invalid routing configuration")?;
            config
                .playback
                .validate()
                .context("invalid playback configuration")?;
            config
                .validate_folder_properties()
                .context("invalid folder properties")?;
            if let Some(window) = config.window {
                window.validate().context("invalid window configuration")?;
            }
            for (name, width) in [
                ("library_width", Some(config.library_width)),
                ("playlist_width", config.playlist_width),
            ] {
                let Some(width) = width else { continue };
                if !width.is_finite() || !(MIN_PANEL_WIDTH..=MAX_PANEL_WIDTH).contains(&width) {
                    bail!(
                        "invalid library configuration: {name} must be between {MIN_PANEL_WIDTH} and {MAX_PANEL_WIDTH}"
                    );
                }
            }
            Ok(config)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error).context("failed to read library configuration"),
    }
}

pub fn save_config(path: &Path, config: &Config) -> Result<()> {
    config
        .validate_folder_properties()
        .context("invalid folder properties")?;
    config
        .playback
        .validate()
        .context("invalid playback configuration")?;
    config
        .routing
        .validate()
        .context("invalid routing configuration")?;
    if let Some(window) = config.window {
        window.validate().context("invalid window configuration")?;
    }
    let parent = path.parent().context("configuration path has no parent")?;
    fs::create_dir_all(parent).context("failed to create configuration directory")?;
    let bytes = serde_json::to_vec_pretty(config)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .context("failed to create temporary configuration")?;
    temporary
        .write_all(&bytes)
        .context("failed to write configuration")?;
    temporary
        .as_file()
        .sync_all()
        .context("failed to flush configuration")?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .context("failed to replace configuration")?;
    Ok(())
}

pub fn read_bounded(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        bail!("file exceeds {} MiB", MAX_BYTES / 1024 / 1024);
    }
    Ok(bytes)
}

pub(crate) fn read_track_file(path: &Path) -> Result<Vec<u8>> {
    read_bounded(File::open(path).with_context(|| format!("open {}", path.display()))?)
}

pub(crate) fn decode_track(path: &Path, bytes: Vec<u8>) -> Result<Vec<u8>> {
    if matches!(extension(path).as_str(), "vgz" | "xgz") || bytes.starts_with(&[0x1f, 0x8b]) {
        read_bounded(GzDecoder::new(Cursor::new(bytes))).context("decompress gzip input")
    } else {
        Ok(bytes)
    }
}

pub fn read_track(path: &Path) -> Result<Vec<u8>> {
    decode_track(path, read_track_file(path)?)
}

pub fn read_track_info(path: &Path) -> Result<Track> {
    let bytes = read_track(path)?;
    parse_track_info(path, &bytes)
}

fn parse_track_info(path: &Path, bytes: &[u8]) -> Result<Track> {
    if track_format(path) == "S98" {
        let document = S98Document::parse(bytes).context("invalid S98")?;
        let metadata = TrackMetadata::from_s98(&document).context("invalid S98 metadata")?;
        let generator = S98VgmGenerator::new(document, Default::default())
            .context("unsupported S98 playback configuration")?;
        let chips = Track::chips_from_header(generator.vgm_header(), None);
        return Ok(Track::new(path.to_path_buf(), metadata, chips));
    }
    if track_format(path) == "XGM" {
        let document = XgmDocument::parse(bytes).context("invalid XGM")?;
        let gd3 = document.tracks[0].gd3.as_ref();
        let metadata = gd3
            .map(|gd3| TrackMetadata::from_gd3(gd3, VgmMetadataLanguage::English))
            .unwrap_or_default();
        let original = gd3
            .map(|gd3| TrackMetadata::from_gd3(gd3, VgmMetadataLanguage::Original))
            .unwrap_or_default();
        let chips = document
            .header
            .timing
            .vgm_header()
            .chip_instances()
            .iter()
            .map(|(_, chip, _)| ChipTag::new(chip))
            .collect();
        return Ok(Track::new(path.to_path_buf(), metadata, chips).with_original_metadata(original));
    }
    let is_mdx = extension(path) == "mdx";
    let metadata = if is_mdx {
        probe_mdx_bytes(bytes).context("invalid MDX")
    } else {
        probe_vgm_bytes(bytes).context("invalid VGM")
    }?;
    let chips = Track::track_chips(bytes, is_mdx)?;
    let track = Track::new(path.to_path_buf(), metadata, chips);
    if is_mdx {
        Ok(track)
    } else {
        let original = probe_vgm_bytes_with_language(bytes, VgmMetadataLanguage::Original)
            .context("invalid VGM")?;
        Ok(track.with_original_metadata(original))
    }
}

/// Find artwork in the track's directory without scanning subdirectories.
pub fn find_artwork(path: &Path) -> Result<Option<PathBuf>> {
    let directory = path
        .parent()
        .context("track file has no parent directory")?;
    let directory = if directory.as_os_str().is_empty() {
        Path::new(".")
    } else {
        directory
    };
    let mut images = Vec::new();
    for entry in fs::read_dir(directory).context("read artwork directory")? {
        let entry = entry.context("read artwork directory entry")?;
        if !entry
            .file_type()
            .context("read artwork file type")?
            .is_file()
        {
            continue;
        }
        let path = entry.path();
        if !matches!(
            extension(&path).as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "tif"
                | "tiff"
                | "ico"
                | "tga"
                | "dds"
                | "exr"
                | "ff"
                | "hdr"
                | "pnm"
                | "pbm"
                | "pgm"
                | "ppm"
                | "pam"
                | "qoi"
        ) {
            continue;
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let priority = match stem.to_ascii_lowercase().as_str() {
            "cover" => 0,
            "folder" => 1,
            "front" => 2,
            _ => 3,
        };
        let name = entry.file_name().to_string_lossy().to_lowercase();
        images.push((priority, name, path));
    }
    images.sort();
    Ok(images.into_iter().next().map(|(_, _, path)| path))
}

pub fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub files: usize,
    pub errors: usize,
}

#[cfg(test)]
fn scan(directories: &[PathBuf]) -> ScanResult {
    scan_with_progress(directories, |_| {})
}

pub fn scan_with_progress(
    directories: &[PathBuf],
    mut report: impl FnMut(ScanProgress),
) -> ScanResult {
    let mut tracks = Vec::new();
    let mut tree = Vec::<DirectoryEntry>::new();
    let mut errors = Vec::new();
    let mut cacheable = true;
    let mut seen = HashSet::new();
    let mut files = 0;
    for directory in directories {
        let canonical_root = match directory.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                cacheable = false;
                tree.push(DirectoryEntry {
                    path: directory.clone(),
                    root: directory.clone(),
                    depth: 0,
                    has_children: false,
                    track_count: 0,
                });
                errors.push(format!("{}: {error}", directory.display()));
                report(ScanProgress {
                    files,
                    errors: errors.len(),
                });
                continue;
            }
        };
        let root_error = match fs::metadata(&canonical_root) {
            Ok(metadata) if metadata.is_dir() => None,
            Ok(_) => Some("not a directory".to_string()),
            Err(error) => Some(error.to_string()),
        };
        if let Some(error) = root_error {
            cacheable = false;
            tree.push(DirectoryEntry {
                path: canonical_root,
                root: directory.clone(),
                depth: 0,
                has_children: false,
                track_count: 0,
            });
            errors.push(format!("{}: {error}", directory.display()));
            report(ScanProgress {
                files,
                errors: errors.len(),
            });
            continue;
        }
        let mut parents: Vec<usize> = Vec::new();
        for item in WalkDir::new(&canonical_root)
            .follow_links(false)
            .sort_by_file_name()
        {
            let entry = match item {
                Ok(entry) => entry,
                Err(error) => {
                    cacheable = false;
                    errors.push(error.to_string());
                    report(ScanProgress {
                        files,
                        errors: errors.len(),
                    });
                    continue;
                }
            };
            if entry.file_type().is_dir() {
                let depth = entry.depth();
                parents.truncate(depth);
                if let Some(&parent) = parents.last() {
                    tree[parent].has_children = true;
                }
                parents.push(tree.len());
                tree.push(DirectoryEntry {
                    path: entry.path().to_path_buf(),
                    root: directory.clone(),
                    depth,
                    has_children: false,
                    track_count: 0,
                });
                continue;
            }
            if !entry.file_type().is_file()
                || !matches!(
                    extension(entry.path()).as_str(),
                    "vgm" | "vgz" | "mdx" | "xgm" | "xgz" | "s98"
                )
            {
                continue;
            }
            let path = match entry.path().canonicalize() {
                Ok(path) => path,
                Err(error) => {
                    cacheable = false;
                    files += 1;
                    errors.push(format!("{}: {error}", entry.path().display()));
                    report(ScanProgress {
                        files,
                        errors: errors.len(),
                    });
                    continue;
                }
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            files += 1;
            let result = match read_track_file(&path) {
                Ok(bytes) => {
                    decode_track(&path, bytes).and_then(|bytes| parse_track_info(&path, &bytes))
                }
                Err(error) => {
                    if error.chain().any(|cause| cause.is::<std::io::Error>()) {
                        cacheable = false;
                    }
                    Err(error)
                }
            };
            match result {
                Ok(track) => tracks.push(track),
                Err(error) => errors.push(format!("{}: {error:#}", path.display())),
            }
            report(ScanProgress {
                files,
                errors: errors.len(),
            });
        }
    }
    tracks.sort_unstable_by(|a, b| {
        a.path
            .parent()
            .cmp(&b.path.parent())
            .then_with(|| a.path.file_name().cmp(&b.path.file_name()))
    });
    let track_directories: HashSet<_> = tracks
        .iter()
        .flat_map(|track| track.path.ancestors().skip(1))
        .collect();
    tree.retain(|entry| track_directories.contains(entry.path.as_path()));
    let mut track_counts = HashMap::<PathBuf, usize>::new();
    for track in &tracks {
        for directory in track.path.ancestors().skip(1) {
            *track_counts.entry(directory.to_path_buf()).or_default() += 1;
        }
    }
    for index in 0..tree.len() {
        tree[index].track_count = track_counts
            .get(&tree[index].path)
            .copied()
            .unwrap_or_default();
        tree[index].has_children = tree
            .get(index + 1)
            .is_some_and(|next| next.depth > tree[index].depth);
    }
    ScanResult {
        tracks,
        directories: tree,
        errors,
        cacheable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_properties_round_trip_and_remove_default() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("library.json");
        let album = dir.path().join("album");
        let other = dir.path().join("other");
        let mut config: Config =
            serde_json::from_str(r#"{"directories":[],"playlist":[]}"#).unwrap();
        assert_eq!(config.folder_volume(&album), 0.0);
        assert!(
            serde_json::to_value(&config)
                .unwrap()
                .get("folder_properties")
                .is_none()
        );

        config.set_folder_volume(&album, -12.0).unwrap();
        config.set_folder_volume(&other, 12.0).unwrap();
        for db in [-12.1, 12.1, f32::NAN] {
            assert!(config.set_folder_volume(&album, db).is_err());
        }
        save_config(&config_path, &config).unwrap();
        let mut restored = load_config(&config_path).unwrap();
        assert_eq!(restored.folder_volume(&album), -12.0);
        assert_eq!(restored.folder_volume(&other), 12.0);
        assert_eq!(restored.folder_volume(&album.join("child")), 0.0);
        restored.set_folder_volume(&album, 0.0).unwrap();
        assert_eq!(restored.folder_properties.len(), 1);
        restored.set_folder_volume(&other, 0.0).unwrap();
        save_config(&config_path, &restored).unwrap();
        let stored: serde_json::Value =
            serde_json::from_slice(&fs::read(config_path).unwrap()).unwrap();
        assert!(stored.get("folder_properties").is_none());
    }

    #[test]
    fn invalid_folder_properties_are_rejected_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        for properties in [
            r#"[{"path":"/music","volume_db":-12.1}]"#,
            r#"[{"path":"/music","volume_db":12.1}]"#,
            r#"[{"path":"/music","volume_db":5},{"path":"/music","volume_db":-5}]"#,
        ] {
            fs::write(
                &path,
                format!(r#"{{"directories":[],"playlist":[],"folder_properties":{properties}}}"#),
            )
            .unwrap();
            assert!(load_config(&path).is_err());
        }
    }

    #[test]
    fn folder_volume_decibels_map_to_linear_gain() {
        assert_eq!(folder_volume_gain(0.0), 1.0);
        assert!((folder_volume_gain(-12.0) - 0.25118864).abs() < 0.000001);
        assert!((folder_volume_gain(12.0) - 3.9810717).abs() < 0.000001);
    }

    fn save_library_cache(path: &Path, roots: &[PathBuf], result: &ScanResult) -> Result<()> {
        publish_library_cache(prepare_library_cache(path, roots, result)?, path)
    }

    #[test]
    fn library_cache_restores_tracks_tree_and_search_then_can_be_refreshed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("music");
        let nested = root.join("album");
        fs::create_dir_all(&nested).unwrap();
        let track_path = nested.join("song.vgm");
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.set_gd3(soundlog::meta::Gd3 {
            track_name_en: Some("English".into()),
            track_name_origin: Some("Original".into()),
            ..Default::default()
        });
        fs::write(
            &track_path,
            Vec::<u8>::try_from(builder.finalize()).unwrap(),
        )
        .unwrap();
        let roots = vec![root];
        let cache = dir.path().join("library-cache.json.gz");
        assert!(load_library_cache(&cache, &roots).unwrap().is_none());
        let mut scanned = scan(&roots);
        assert!(scanned.errors.is_empty());
        scanned.tracks[0].chips.push(ChipTag::new(&Chip::Ym2151));
        scanned.tracks[0].chips[0].variant_names[0] = Some("YM2164");
        let mut ay = ChipTag::new(&Chip::Ay8910);
        ay.instances = 2;
        ay.ym2149_compatible = [true, false];
        ay.native_ay8910_compatible = [false, true];
        scanned.tracks[0].chips.push(ay);
        save_library_cache(&cache, &roots, &scanned).unwrap();
        assert!(fs::read(&cache).unwrap().starts_with(&[0x1f, 0x8b]));
        fs::remove_file(&track_path).unwrap();

        let restored = load_library_cache(&cache, &roots).unwrap().unwrap();
        assert_eq!(restored.tracks.len(), 1);
        assert_eq!(restored.tracks[0].metadata, scanned.tracks[0].metadata);
        assert_eq!(
            restored.tracks[0].original_metadata,
            scanned.tracks[0].original_metadata
        );
        assert_eq!(restored.tracks[0].chips, scanned.tracks[0].chips);
        assert_eq!(filter_indices(&restored.tracks, "original", None), vec![0]);
        assert_eq!(
            filter_indices_with_tags(&restored.tracks, "", None, &["AY8910x2".into()]),
            [0]
        );
        assert!(
            restored.tracks[0].chips[1]
                .search_tags()
                .any(|tag| tag == "AY8910x2")
        );
        assert_eq!(restored.directories.len(), scanned.directories.len());
        for (actual, expected) in restored.directories.iter().zip(&scanned.directories) {
            assert_eq!(
                (
                    &actual.path,
                    &actual.root,
                    actual.depth,
                    actual.has_children,
                    actual.track_count
                ),
                (
                    &expected.path,
                    &expected.root,
                    expected.depth,
                    expected.has_children,
                    expected.track_count
                )
            );
        }
        let rescanned = scan(&roots);
        assert!(rescanned.errors.is_empty());
        save_library_cache(&cache, &roots, &rescanned).unwrap();
        assert!(
            load_library_cache(&cache, &roots)
                .unwrap()
                .unwrap()
                .tracks
                .is_empty()
        );
        assert!(
            load_library_cache(&cache, &[dir.path().to_path_buf()])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn library_cache_rejects_corruption_and_unknown_chips() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("library-cache.json.gz");
        fs::write(&cache, "{").unwrap();
        assert!(load_library_cache(&cache, &[]).is_err());
        assert!(cached_chip_name("unknown").is_err());
    }

    #[test]
    fn library_cache_rejects_pre_zx_stereo_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old-cache.json.gz");
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(br#"{"version":1,"roots":[],"tracks":[],"directories":[]}"#)
            .unwrap();
        fs::write(&path, encoder.finish().unwrap()).unwrap();
        assert!(load_library_cache(&path, &[]).unwrap().is_none());
    }

    #[test]
    fn library_cache_rejects_previous_schema_with_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old-cache.json.gz");
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(br#"{"version":2,"roots":[],"tracks":[{"path":"song.vgm","metadata":{"title":null,"artist":null,"album":null,"system_name":null,"release_date":null,"comment":null},"original_metadata":null,"chips":[{"name":"YM2151","instances":1,"ymfm":true,"ym2149_compatible":[false,false],"native_ay8910_compatible":[false,false]}]}],"directories":[]}"#).unwrap();
        fs::write(&path, encoder.finish().unwrap()).unwrap();
        assert!(load_library_cache(&path, &[]).unwrap().is_none());
    }

    #[test]
    fn library_cache_rejects_unknown_variant_names() {
        let cached = CachedChip {
            name: "YM2151".into(),
            instances: 1,
            ymfm: true,
            ym2149_compatible: [false; 2],
            native_ay8910_compatible: [false; 2],
            variant_names: [Some("unknown".into()), None],
        };
        assert!(ChipTag::try_from(cached).is_err());
    }

    #[test]
    fn vgm_emulation_defaults_off_for_existing_config() {
        let config: Config = serde_json::from_str(r#"{"directories":[],"playlist":[]}"#).unwrap();
        assert!(!config.vgm.ay8910_ym2149);
        assert!(!Config::default().vgm.ay8910_ym2149);
    }

    #[test]
    fn display_title_uses_game_and_falls_back_to_filename() {
        let path = PathBuf::from("music/song.vgm");
        let track = Track::new(
            path.clone(),
            TrackMetadata {
                title: Some("Metal Zone".into()),
                album: Some("Sonic".into()),
                ..Default::default()
            },
            vec![],
        );
        assert_eq!(track.display_title(), "Sonic - Metal Zone");
        assert_eq!(
            Track::display_title_parts(&path, &track.metadata),
            (Some("Sonic"), "Metal Zone".into())
        );
        let missing_title = Track::new(
            path.clone(),
            TrackMetadata {
                album: Some("Sonic".into()),
                ..Default::default()
            },
            vec![],
        );
        assert_eq!(missing_title.display_title(), "Sonic - song.vgm");
        assert_eq!(
            Track::display_title_parts(&path, &missing_title.metadata),
            (Some("Sonic"), "song.vgm".into())
        );
        let missing_game = Track::new(
            path,
            TrackMetadata {
                title: Some("Metal Zone".into()),
                album: Some("   ".into()),
                ..Default::default()
            },
            vec![],
        );
        assert_eq!(missing_game.display_title(), "Metal Zone");
        assert_eq!(
            Track::display_title_parts(&missing_game.path, &missing_game.metadata),
            (None, "Metal Zone".into())
        );
    }

    #[test]
    fn folder_group_metadata_uses_consistent_values_and_folder_fallback() {
        let directory = PathBuf::from("/music/sonic");
        let tracks = vec![
            Track::new(
                directory.join("one.vgm"),
                TrackMetadata {
                    album: Some("Sonic".into()),
                    system_name: Some("Mega Drive".into()),
                    release_date: Some("1991".into()),
                    ..Default::default()
                },
                vec![],
            )
            .with_original_metadata(TrackMetadata {
                album: Some("ソニック".into()),
                system_name: Some("メガドライブ".into()),
                ..Default::default()
            }),
            Track::new(
                directory.join("two.vgm"),
                TrackMetadata {
                    album: Some("Sonic".into()),
                    system_name: Some("mega drive".into()),
                    release_date: Some("1991".into()),
                    ..Default::default()
                },
                vec![],
            )
            .with_original_metadata(TrackMetadata {
                album: Some("ソニック".into()),
                system_name: Some("メガドライブ".into()),
                ..Default::default()
            }),
        ];
        let english = folder_group_metadata(&tracks, &directory, MetadataLanguage::English);
        assert_eq!(english.title, "Sonic");
        assert_eq!(english.system_name.as_deref(), Some("Mega Drive"));
        assert_eq!(english.release_date.as_deref(), Some("1991"));
        let original = folder_group_metadata(&tracks, &directory, MetadataLanguage::Original);
        assert_eq!(original.title, "ソニック");
        assert_eq!(original.system_name.as_deref(), Some("Mega Drive"));
        assert_eq!(original.release_date.as_deref(), Some("1991"));

        let inconsistent = vec![
            tracks[0].clone(),
            Track::new(
                directory.join("two.vgm"),
                TrackMetadata {
                    album: Some("Another game".into()),
                    system_name: Some("Other platform".into()),
                    release_date: Some("1992".into()),
                    ..Default::default()
                },
                vec![],
            ),
        ];
        let fallback = folder_group_metadata(&inconsistent, &directory, MetadataLanguage::English);
        assert_eq!(fallback.title, "sonic");
        assert_eq!(fallback.system_name, None);
        assert_eq!(fallback.release_date, None);
    }

    #[test]
    fn scan_orders_by_directory_then_filename_not_metadata_title() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        for (path, title) in [
            (root.join("b.vgm"), "Alpha"),
            (root.join("a.vgm"), "Zulu"),
            (sub.join("a.vgm"), "Earlier"),
        ] {
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.set_gd3(soundlog::meta::Gd3 {
                track_name_en: Some(title.into()),
                ..Default::default()
            });
            fs::write(path, Vec::<u8>::try_from(builder.finalize()).unwrap()).unwrap();
        }
        let result = scan(&[root.to_path_buf()]);
        assert!(result.errors.is_empty());
        let paths: Vec<_> = result
            .tracks
            .iter()
            .map(|track| track.path.strip_prefix(root).unwrap())
            .collect();
        assert_eq!(
            paths,
            [
                Path::new("a.vgm"),
                Path::new("b.vgm"),
                Path::new("sub/a.vgm")
            ]
        );
        assert_eq!(
            filter_indices(&result.tracks, "", Some(root)),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn legacy_config_defaults_widths_and_invalid_width_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        fs::write(&path, r#"{"directories":[],"playlist":[]}"#).unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.library_width, 312.);
        assert_eq!(config.playlist_width, None);
        assert_eq!(config.playback, PlaybackSettings::default());
        assert_eq!(config.recording, RecordingSettings::default());
        assert_eq!(config.audio_output_device, None);
        assert_eq!(config.audio_sample_rate, None);
        assert_eq!(config.general, GeneralSettings::default());
        assert!(!config.general.disable_update_check);
        assert_eq!(config.window, None);
        assert_eq!(config.music_search, None);
        fs::write(
            &path,
            r#"{"directories":[],"playlist":[],"library_width":-1}"#,
        )
        .unwrap();
        assert!(
            load_config(&path)
                .unwrap_err()
                .to_string()
                .contains("library_width")
        );
    }

    #[test]
    fn update_check_setting_defaults_and_round_trips() {
        let legacy: GeneralSettings = serde_json::from_str("{}").unwrap();
        assert!(!legacy.disable_update_check);

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        let mut config = Config::default();
        config.general.disable_update_check = true;
        save_config(&path, &config).unwrap();
        assert!(load_config(&path).unwrap().general.disable_update_check);
    }

    #[test]
    fn music_search_round_trips_without_affecting_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let search = serde_json::json!({
            "text": "game VGM",
            "tokens": [{"start": 5, "end": 8, "id": "VGM"}]
        });
        let config = Config {
            music_search: Some(search.clone()),
            directories: vec![PathBuf::from("/music")],
            selected_library_directory: Some(PathBuf::from("/music/album")),
            music_all_albums_collapsed: true,
            ..Config::default()
        };
        save_config(&path, &config).unwrap();
        let restored = load_config(&path).unwrap();
        assert_eq!(restored.music_search, Some(search));
        assert_eq!(restored.directories, config.directories);
        assert_eq!(
            restored.selected_library_directory,
            config.selected_library_directory
        );
        assert_eq!(
            restored.music_all_albums_collapsed,
            config.music_all_albums_collapsed
        );

        let legacy: Config = serde_json::from_value(serde_json::json!({
            "directories": [],
            "playlist": []
        }))
        .unwrap();
        assert_eq!(legacy.selected_library_directory, None);
        assert!(!legacy.music_all_albums_collapsed);
    }

    #[test]
    fn window_settings_round_trip_and_reject_invalid_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let mut config = Config {
            window: Some(WindowSettings {
                width: 1234.,
                height: 765.,
                maximized: true,
            }),
            ..Config::default()
        };
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap().window, config.window);
        for (width, height) in [(0., 600.), (800., -1.), (65_537., 600.)] {
            config.window = Some(WindowSettings {
                width,
                height,
                maximized: false,
            });
            assert!(save_config(&path, &config).is_err());
            fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
            assert!(
                format!("{:#}", load_config(&path).unwrap_err())
                    .contains("invalid window configuration")
            );
        }
    }

    #[test]
    fn playback_settings_validate_on_load_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        for playback in [
            PlaybackSettings {
                loop_count: 0,
                fadeout_millis: 2000,
                start_delay_millis: 0,
            },
            PlaybackSettings {
                loop_count: 100,
                fadeout_millis: 2000,
                start_delay_millis: 0,
            },
            PlaybackSettings {
                loop_count: 2,
                fadeout_millis: 600_001,
                start_delay_millis: 0,
            },
            PlaybackSettings {
                loop_count: 2,
                fadeout_millis: 2000,
                start_delay_millis: 600_001,
            },
        ] {
            let config = Config {
                playback,
                ..Config::default()
            };
            assert!(save_config(&path, &config).is_err());
            fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
            assert!(load_config(&path).is_err());
        }
        let config = Config {
            playback: PlaybackSettings {
                loop_count: 1,
                fadeout_millis: 125,
                start_delay_millis: 375,
            },
            ..Config::default()
        };
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap().playback, config.playback);
        let config = Config {
            playback: PlaybackSettings {
                start_delay_millis: 600_000,
                ..PlaybackSettings::default()
            },
            ..Config::default()
        };
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap().playback, config.playback);
        fs::write(
            &path,
            r#"{"directories":[],"playlist":[],"playback":{"loop_count":3,"fadeout_seconds":4,"start_delay_seconds":3}}"#,
        )
        .unwrap();
        let migrated = load_config(&path).unwrap().playback;
        assert_eq!(migrated.fadeout_millis, 4000);
        assert_eq!(migrated.start_delay_millis, 3000);
        save_config(&path, &load_config(&path).unwrap()).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("\"fadeout_millis\""));
        assert!(!saved.contains("\"fadeout_seconds\""));
        assert_eq!(load_config(&path).unwrap().playback, migrated);

        fs::write(&path, r#"{"playback":{"fadeout_seconds":4294967295}}"#).unwrap();
        assert!(load_config(&path).is_err());
        fs::write(
            &path,
            r#"{"playback":{"fadeout_seconds":1,"fadeout_millis":1000}}"#,
        )
        .unwrap();
        assert!(load_config(&path).is_err());
    }

    #[test]
    fn playback_milliseconds_convert_to_rounded_frames() {
        let settings = PlaybackSettings {
            fadeout_millis: 125,
            start_delay_millis: 125,
            ..PlaybackSettings::default()
        };
        assert_eq!(settings.fadeout_samples(), 5513);
        assert_eq!(settings.start_delay_frames(44_100), 5513);
        assert_eq!(settings.start_delay_frames(48_000), 6000);
        assert_eq!(settings.start_delay_frames(0), 0);
        let one_ms = PlaybackSettings {
            fadeout_millis: 1,
            start_delay_millis: 1,
            ..settings
        };
        assert_eq!(one_ms.fadeout_samples(), 44);
        assert_eq!(one_ms.start_delay_frames(44_100), 44);
        assert_eq!(one_ms.start_delay_frames(48_000), 48);
        let maximum = PlaybackSettings {
            fadeout_millis: 600_000,
            start_delay_millis: 600_000,
            ..settings
        };
        assert_eq!(maximum.fadeout_samples(), 26_460_000);
        assert_eq!(maximum.start_delay_frames(48_000), 28_800_000);
    }

    #[test]
    fn recording_settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let config = Config {
            recording: RecordingSettings {
                enabled: true,
                input_device: Some("input-device".into()),
                sample_rate: Some(48_000),
                output_directory: Some(dir.path().to_path_buf()),
            },
            ..Config::default()
        };
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap().recording, config.recording);
    }

    #[test]
    fn directory_tree_and_filter_include_descendants_without_prefix_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let album = root.join("album");
        let nested = album.join("disc");
        let sibling = root.join("album-extra");
        let empty = root.join("empty");
        for path in [&nested, &sibling, &empty] {
            fs::create_dir_all(path).unwrap();
        }
        fs::create_dir(sibling.join("empty-child")).unwrap();
        let bytes = Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap();
        for path in [
            root.join("root.vgm"),
            album.join("a.vgm"),
            nested.join("b.vgm"),
            sibling.join("c.vgm"),
        ] {
            fs::write(path, &bytes).unwrap();
        }
        let result = scan(&[root.clone(), nested.clone()]);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.tracks.len(), 4);
        assert_eq!(result.directories.len(), 5);
        assert_eq!(
            result
                .directories
                .iter()
                .map(|entry| (entry.path.clone(), entry.track_count))
                .collect::<HashMap<_, _>>(),
            HashMap::from([
                (root.clone(), 4),
                (album.clone(), 2),
                (nested.clone(), 1),
                (sibling.clone(), 1),
            ])
        );
        assert!(!result.directories.iter().any(|entry| entry.path == empty));
        assert!(
            result
                .directories
                .iter()
                .any(|entry| { entry.path == sibling && !entry.has_children })
        );
        let selected: Vec<_> = filter_indices(&result.tracks, "", Some(&album))
            .into_iter()
            .map(|index| result.tracks[index].path.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(selected, ["a.vgm", "b.vgm"]);
        assert_eq!(
            filter_indices(&result.tracks, "b.vgm", Some(&album)).len(),
            1
        );
        assert!(filter_indices(&result.tracks, "c.vgm", Some(&album)).is_empty());
        assert!(filter_indices(&result.tracks, "", Some(&empty)).is_empty());

        let mut expanded = HashMap::from([
            (root.clone(), HashSet::from([root.clone()])),
            (nested.clone(), HashSet::from([nested.clone()])),
        ]);
        let visible = visible_directories(&result.directories, &expanded);
        let paths: Vec<_> = visible
            .iter()
            .map(|&index| &result.directories[index].path)
            .collect();
        assert_eq!(paths, [&root, &album, &sibling, &nested]);
        expanded.get_mut(&root).unwrap().insert(album.clone());
        let visible = visible_directories(&result.directories, &expanded);
        let paths: Vec<_> = visible
            .iter()
            .map(|&index| &result.directories[index].path)
            .collect();
        assert_eq!(paths, [&root, &album, &nested, &sibling, &nested]);
    }

    #[test]
    fn empty_root_and_invalid_tracks_are_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        let invalid = dir.path().join("invalid");
        fs::create_dir_all(empty.join("nested")).unwrap();
        fs::create_dir(&invalid).unwrap();
        fs::write(invalid.join("broken.vgm"), b"not a vgm").unwrap();

        let result = scan(&[empty, invalid]);
        assert!(result.tracks.is_empty());
        assert!(result.directories.is_empty());
        assert_eq!(result.errors.len(), 1);
    }

    #[test]
    fn missing_or_non_directory_roots_report_errors_without_tree_entries() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let file = dir.path().join("file");
        fs::write(&file, b"data").unwrap();
        let result = scan(&[missing.clone(), file.clone()]);
        assert_eq!(result.errors.len(), 2);
        assert!(result.directories.is_empty());
        assert!(result.tracks.is_empty());
    }

    #[test]
    fn artwork_prefers_named_images_then_sorts_and_stays_in_directory() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("song.vgm");
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("cover.png"), b"image").unwrap();
        fs::write(dir.path().join("notes.txt"), b"not an image").unwrap();
        assert_eq!(find_artwork(&track).unwrap(), None);
        fs::write(dir.path().join("z.JPG"), b"image").unwrap();
        fs::write(dir.path().join("A.png"), b"image").unwrap();
        assert_eq!(
            find_artwork(&track).unwrap(),
            Some(dir.path().join("A.png"))
        );
        fs::write(dir.path().join("Front.webp"), b"image").unwrap();
        assert_eq!(
            find_artwork(&track).unwrap(),
            Some(dir.path().join("Front.webp"))
        );
        fs::write(dir.path().join("FOLDER.gif"), b"image").unwrap();
        assert_eq!(
            find_artwork(&track).unwrap(),
            Some(dir.path().join("FOLDER.gif"))
        );
        fs::write(dir.path().join("cover.PNG"), b"image").unwrap();
        fs::write(dir.path().join("cover.jpg"), b"image").unwrap();
        assert_eq!(
            find_artwork(&track).unwrap(),
            Some(dir.path().join("cover.jpg"))
        );
        assert!(find_artwork(&nested.join("missing").join("song.vgm")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_follow_directory_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("music");
        let outside = dir.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        let bytes = Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap();
        fs::write(outside.join("song.vgm"), bytes).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let result = scan(&[root]);
        assert!(result.errors.is_empty());
        assert!(result.tracks.is_empty());
        assert!(result.directories.is_empty());
    }

    #[test]
    fn filtering_preserves_order_and_searches_each_field() {
        let tracks = vec![
            Track::new(
                PathBuf::from("/music/first.mdx"),
                TrackMetadata {
                    title: Some("Opening".into()),
                    artist: Some("Composer".into()),
                    album: Some("Album".into()),
                    system_name: Some("Mega Drive".into()),
                    release_date: Some("1991".into()),
                    comment: Some("Loop notes".into()),
                },
                vec![],
            ),
            Track::new(
                PathBuf::from("/music/second.mdx"),
                TrackMetadata {
                    artist: Some("COMPOSER".into()),
                    ..Default::default()
                },
                vec![],
            ),
        ];
        assert_eq!(filter_indices(&tracks, " ", None), vec![0, 1]);
        assert_eq!(filter_indices(&tracks, " cOmPoSeR ", None), vec![0, 1]);
        assert_eq!(filter_indices(&tracks, "opening", None), vec![0]);
        assert_eq!(filter_indices(&tracks, "album", None), vec![0]);
        assert_eq!(filter_indices(&tracks, "mega drive", None), vec![0]);
        assert_eq!(filter_indices(&tracks, "1991", None), vec![0]);
        assert_eq!(filter_indices(&tracks, "notes", None), vec![0]);
        assert_eq!(filter_indices(&tracks, "SECOND.MDX", None), vec![1]);
        assert!(filter_indices(&tracks, "openingcomposer", None).is_empty());
        assert!(filter_indices(&tracks, "no match", None).is_empty());
    }

    #[test]
    fn chip_filter_requires_every_chip_and_combines_with_text_and_directory() {
        let tracks = vec![
            Track::new(
                PathBuf::from("/music/one/a.vgm"),
                TrackMetadata {
                    title: Some("Opening".into()),
                    ..Default::default()
                },
                vec![ChipTag::new(&Chip::Ym2151), ChipTag::new(&Chip::Okim6258)],
            ),
            Track::new(
                PathBuf::from("/music/one/b.vgm"),
                TrackMetadata {
                    title: Some("Opening".into()),
                    ..Default::default()
                },
                vec![ChipTag::new(&Chip::Ym2151)],
            ),
            Track::new(
                PathBuf::from("/music/two/c.vgm"),
                TrackMetadata {
                    title: Some("Ending".into()),
                    ..Default::default()
                },
                vec![ChipTag::new(&Chip::Ym2151), ChipTag::new(&Chip::Okim6258)],
            ),
        ];
        let chips = vec!["YM2151".into(), "OKIM6258".into()];
        assert_eq!(
            filter_indices_with_chips(&tracks, "", None, &chips),
            vec![0, 2]
        );
        assert_eq!(
            filter_indices_with_chips(&tracks, "opening", None, &chips),
            vec![0]
        );
        assert_eq!(
            filter_indices_with_chips(&tracks, "", Some(Path::new("/music/two")), &chips),
            vec![2]
        );
        assert!(filter_indices_with_chips(&tracks, "", None, &["YM2612".into()]).is_empty());
    }

    #[test]
    fn chip_count_tags_filter_base_and_matching_variants() {
        use soundlog::vgm::command::Instance;

        let make_track =
            |path, chip| Track::new(PathBuf::from(path), TrackMetadata::default(), vec![chip]);
        let single = ChipTag::new(&Chip::Ym2203);
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ym2203, Instance::Primary, 4_000_000);
        builder.register_chip(Chip::Ym2203, Instance::Secondary, 4_000_000);
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let dual = Track::track_chips(&bytes, false).unwrap().remove(0);
        assert_eq!(dual.instances, 2);
        let mut mixed = ChipTag::new(&Chip::Ym2612);
        mixed.instances = 2;
        mixed.variant_names = [Some("YM3438"), None];
        let mut dual_variant = mixed.clone();
        dual_variant.variant_names = [Some("YM3438"), Some("YM3438")];
        let mut overlapping_name = ChipTag::new(&Chip::Es5506U8);
        overlapping_name.instances = 2;
        overlapping_name.variant_names = [Some("ES5506"), Some("ES5505")];

        assert!(!single.search_tags().any(|tag| tag == "YM2203x2"));
        assert!(dual.search_tags().any(|tag| tag == "YM2203x2"));
        assert!(!mixed.search_tags().any(|tag| tag == "YM3438x2"));
        assert!(dual_variant.search_tags().any(|tag| tag == "YM3438x2"));
        let tracks = vec![
            make_track("/music/single.vgm", single),
            make_track("/music/dual.vgm", dual),
            make_track("/music/mixed.vgm", mixed),
            make_track("/music/variants.vgm", dual_variant),
            make_track("/music/overlap.vgm", overlapping_name),
        ];
        let search = |tag: &str| filter_indices_with_tags(&tracks, "", None, &[tag.into()]);
        assert_eq!(search("YM2203"), [0, 1]);
        assert_eq!(search("YM2203x2"), [1]);
        assert!(search("YM2203x1").is_empty());
        assert_eq!(search("YM2612x2"), [2, 3]);
        assert_eq!(search("YM3438"), [2, 3]);
        assert_eq!(search("YM3438x2"), [3]);
        assert_eq!(search("ES5506x2"), [4]);
        assert!(search("ES5505x2").is_empty());
        assert!(ChipTag::is_ymfm_name("YM2203x2"));
        assert!(!ChipTag::is_ymfm_name("SN76489x2"));
    }

    #[test]
    fn format_filters_combine_with_chips_text_and_directory() {
        let tracks: Vec<_> = [
            ("/music/one/a.vgm", "Opening", Chip::Ym2151),
            ("/music/one/b.VGZ", "Opening", Chip::Ym2151),
            ("/music/one/c.MDX", "Opening", Chip::Ym2151),
            ("/music/two/d.mdx", "Ending", Chip::Okim6258),
        ]
        .into_iter()
        .map(|(path, title, chip)| {
            Track::new(
                PathBuf::from(path),
                TrackMetadata {
                    title: Some(title.into()),
                    system_name: Some(
                        if path.to_ascii_lowercase().ends_with(".mdx") {
                            "Sharp X68000"
                        } else {
                            "Mega Drive"
                        }
                        .into(),
                    ),
                    ..Default::default()
                },
                vec![ChipTag::new(&chip)],
            )
        })
        .collect();
        assert_eq!(
            filter_indices_with_tags(&tracks, "", None, &["VGM".into()]),
            [0, 1]
        );
        assert_eq!(
            filter_indices_with_tags(&tracks, "", None, &["MDX".into()]),
            [2, 3]
        );
        assert_eq!(
            filter_indices_with_tags(&tracks, "", None, &["VGM".into(), "MDX".into()]),
            [0, 1, 2, 3]
        );
        assert_eq!(
            filter_indices_with_tags(
                &tracks,
                "opening",
                Some(Path::new("/music/one")),
                &["MDX".into(), "YM2151".into()]
            ),
            [2]
        );
        assert_eq!(
            filter_indices_with_tags(&tracks, "", None, &["system:sharp x68000".into()]),
            [2, 3]
        );
        assert_eq!(
            filter_indices_with_tags(
                &tracks,
                "",
                None,
                &["MDX".into(), "system:Sharp X68000".into()]
            ),
            [2, 3]
        );
        assert!(
            filter_indices_with_tags(&tracks, "", None, &["VGM".into(), "OKIM6258".into()])
                .is_empty()
        );
    }

    #[test]
    fn nanodrive_filter_combines_with_existing_filters_and_matches_any_chip() {
        let tracks: Vec<_> = [
            (
                "/music/one/a.vgm",
                "Opening",
                vec![Chip::Ym2151, Chip::Okim6258],
            ),
            ("/music/one/b.mdx", "Opening", vec![Chip::Ym2151]),
            ("/music/two/c.vgm", "Ending", vec![Chip::Ay8910]),
            ("/music/one/d.vgm", "Opening", vec![Chip::Okim6258]),
        ]
        .into_iter()
        .map(|(path, title, chips)| {
            Track::new(
                PathBuf::from(path),
                TrackMetadata {
                    title: Some(title.into()),
                    ..Default::default()
                },
                chips.iter().map(ChipTag::new).collect(),
            )
        })
        .collect();
        let supported = HashSet::from(["YM2151", "AY8910"]);
        let tags = vec!["NanoDrive".into()];
        assert_eq!(
            filter_indices_for_music(&tracks, "", None, &tags, &supported),
            [0, 1, 2]
        );
        assert!(filter_indices_for_music(&tracks, "", None, &tags, &HashSet::new()).is_empty());
        assert_eq!(
            filter_indices_for_music(
                &tracks,
                "opening",
                Some(Path::new("/music/one")),
                &["NanoDrive".into(), "VGM".into(), "OKIM6258".into()],
                &supported
            ),
            [0]
        );
        assert_eq!(
            filter_indices_for_music(&tracks, "", None, &["VGM".into()], &HashSet::new()),
            [0, 2, 3]
        );
        assert_eq!(
            filter_indices_for_music(&tracks, "", None, &tags, &HashSet::from(["AY8910"])),
            [2]
        );
    }

    #[test]
    fn filtering_large_library_returns_original_track_indices() {
        let tracks: Vec<_> = (0..10_000)
            .map(|index| {
                Track::new(
                    PathBuf::from(format!("/music/song-{index:05}.mdx")),
                    TrackMetadata::default(),
                    vec![],
                )
            })
            .collect();
        let all = filter_indices(&tracks, "", None);
        assert_eq!(all.len(), 10_000);
        assert_eq!(all[0], 0);
        assert_eq!(all[9_999], 9_999);
        assert_eq!(filter_indices(&tracks, "song-09999.mdx", None), vec![9_999]);
        assert!(filter_indices(&tracks, "not present", None).is_empty());
    }

    #[test]
    fn ymfm_names_match_chip_tag_classification() {
        for chip in YMFM_CHIPS {
            let tag = ChipTag::new(&chip);
            assert!(tag.ymfm);
            assert!(ChipTag::is_ymfm_name(tag.name), "{}", tag.name);
        }
        for chip in [Chip::Sn76489, Chip::Okim6258, Chip::Ymf271, Chip::Ymz280b] {
            let tag = ChipTag::new(&chip);
            assert!(!tag.ymfm);
            assert!(!ChipTag::is_ymfm_name(tag.name), "{}", tag.name);
        }
        assert!(!ChipTag::is_ymfm_name("unknown"));
    }

    #[test]
    fn chip_tags_identify_software_backend_support() {
        for chip in YMFM_CHIPS
            .into_iter()
            .chain(crate::routing::SOFTWARE_CHIPS)
            .chain([Chip::Sn76489, Chip::Okim6258])
        {
            assert!(ChipTag::new(&chip).software_supported(), "{chip:?}");
        }
        assert!(!ChipTag::new(&Chip::Ay8910).software_supported());
    }

    #[test]
    fn vgm_header_marks_unsupported_chips_in_mixed_tracks() {
        use soundlog::vgm::command::Instance;

        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
        builder.register_chip(Chip::Ay8910, Instance::Primary, 4_000_000);
        let tags =
            Track::track_chips(&Vec::<u8>::try_from(builder.finalize()).unwrap(), false).unwrap();
        let unsupported: Vec<_> = tags
            .iter()
            .filter(|tag| !tag.software_supported())
            .map(|tag| tag.name)
            .collect();
        assert_eq!(unsupported, ["AY8910"]);
    }

    #[test]
    fn playlist_track_info_loads_chip_support_from_vgm_and_vgz() {
        use flate2::{Compression, write::GzEncoder};
        use soundlog::vgm::command::Instance;

        let directory = tempfile::tempdir().unwrap();
        for (extension, unsupported) in [("vgm", false), ("vgz", true)] {
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
            if unsupported {
                builder.register_chip(Chip::Ay8910, Instance::Primary, 4_000_000);
            }
            let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
            let path = directory.path().join(format!("track.{extension}"));
            if extension == "vgz" {
                let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&bytes).unwrap();
                fs::write(&path, encoder.finish().unwrap()).unwrap();
            } else {
                fs::write(&path, bytes).unwrap();
            }
            let track = read_track_info(&path).unwrap();
            let labels: Vec<_> = track
                .chips
                .iter()
                .filter(|chip| !chip.software_supported())
                .map(ChipTag::label)
                .collect();
            assert_eq!(labels, if unsupported { vec!["AY8910"] } else { vec![] });
        }
    }

    #[test]
    fn vgm_metadata_languages_are_available_for_display_and_search() {
        use flate2::{Compression, write::GzEncoder};

        let directory = tempfile::tempdir().unwrap();
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.set_gd3(soundlog::meta::Gd3 {
            track_name_en: Some("English Title".into()),
            track_name_origin: Some("Original Title".into()),
            game_name_en: Some("English Game".into()),
            game_name_origin: Some("Original Game".into()),
            author_name_en: Some("English Composer".into()),
            author_name_origin: Some("Original Composer".into()),
            notes: Some("Notes".into()),
            ..Default::default()
        });
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        for extension in ["vgm", "vgz"] {
            let path = directory.path().join(format!("track.{extension}"));
            let data = if extension == "vgz" {
                let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&bytes).unwrap();
                encoder.finish().unwrap()
            } else {
                bytes.clone()
            };
            fs::write(&path, data).unwrap();
            let track = read_track_info(&path).unwrap();
            assert_eq!(
                track.display_title_for(MetadataLanguage::English),
                "English Game - English Title"
            );
            assert_eq!(
                track.display_title_for(MetadataLanguage::Original),
                "Original Game - Original Title"
            );
            assert_eq!(
                track
                    .metadata_for(MetadataLanguage::Original)
                    .artist
                    .as_deref(),
                Some("Original Composer")
            );
            assert_eq!(
                track
                    .metadata_for(MetadataLanguage::Original)
                    .comment
                    .as_deref(),
                Some("Notes")
            );
            for query in [
                "english title",
                "original title",
                "original composer",
                "original game",
            ] {
                assert_eq!(
                    filter_indices(std::slice::from_ref(&track), query, None),
                    vec![0]
                );
            }
        }

        let mut builder = soundlog::mdx::document::MdxBuilder::new();
        builder.set_title("MDX Title");
        let path = directory.path().join("track.mdx");
        fs::write(&path, builder.finalize().unwrap().to_bytes().unwrap()).unwrap();
        let mdx = read_track_info(&path).unwrap();
        assert_eq!(
            mdx.display_title_for(MetadataLanguage::English),
            "MDX Title"
        );
        assert_eq!(
            mdx.display_title_for(MetadataLanguage::Original),
            "MDX Title"
        );
    }

    #[test]
    fn ym2149_track_compatibility_uses_variant_flags_and_instance_clocks() {
        use soundlog::vgm::command::Instance;
        use soundlog::vgm::header::{
            Ay8910ChipType, Ay8910Flags, ChipClock, ChipId, VgmExtraHeader,
        };

        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ay8910, Instance::Primary, 1_792_000);
        builder.register_chip(Chip::Ay8910, Instance::Secondary, 1_792_000);
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Ay8910, 7)],
            ..Default::default()
        });
        let mut document = builder.finalize();
        let compatibility = |document: &soundlog::vgm::VgmDocument| {
            let bytes = Vec::<u8>::try_from(document).unwrap();
            let tags = Track::track_chips(&bytes, false).unwrap();
            assert_eq!(tags.len(), 1);
            assert_eq!(tags[0].instances, 2);
            tags[0].ym2149_compatible
        };

        for chip_type in [
            Ay8910ChipType::Ay8910,
            Ay8910ChipType::Ay8912,
            Ay8910ChipType::Ay8913,
            Ay8910ChipType::Ym2149,
            Ay8910ChipType::Ym3439,
            Ay8910ChipType::Ymz284,
            Ay8910ChipType::Ymz294,
        ] {
            document.header.ay_chip_type = chip_type;
            assert_eq!(compatibility(&document), [true, false], "{chip_type:?}");
        }
        for chip_type in [
            Ay8910ChipType::Ay8930,
            Ay8910ChipType::Ay8914,
            Ay8910ChipType::Unknown(0xff),
        ] {
            document.header.ay_chip_type = chip_type;
            assert_eq!(compatibility(&document), [false, false], "{chip_type:?}");
        }
        document.header.ay_chip_type = Ay8910ChipType::Ym2149;
        for flags in [4, 8, 32] {
            document.header.ay8910_flags = Ay8910Flags::from(flags);
            assert_eq!(compatibility(&document), [false, false], "flags={flags}");
        }
        document.header.ay8910_flags = Ay8910Flags::from(0x10);
        document.header.ay8910_clock = 15 | 0x4000_0000;
        assert_eq!(compatibility(&document), [false, false]);
        document.header.ay8910_clock = 16 | 0x4000_0000;
        assert_eq!(compatibility(&document), [true, false]);
        document.header.ay8910_flags = Ay8910Flags::from(0);
        document.header.ay8910_clock = 536_870_912 | 0x4000_0000;
        assert_eq!(compatibility(&document), [false, false]);
        document.header.ay8910_clock = 1_792_000 | 0x4000_0000;
        document.header.ay8910_flags = Ay8910Flags::from(0x80);
        assert_eq!(compatibility(&document), [true, false]);
    }

    #[test]
    fn native_ay_track_compatibility_checks_models_flags_and_clocks() {
        use soundlog::vgm::command::Instance;
        use soundlog::vgm::header::{
            Ay8910ChipType, Ay8910Flags, ChipClock, ChipId, VgmExtraHeader,
        };

        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ay8910, Instance::Primary, 1_792_000);
        builder.register_chip(Chip::Ay8910, Instance::Secondary, 1_792_000);
        builder.set_extra_header(VgmExtraHeader {
            chip_clocks: vec![ChipClock::new(ChipId::Ay8910, 7)],
            ..Default::default()
        });
        let mut document = builder.finalize();
        let compatibility = |document: &soundlog::vgm::VgmDocument| {
            Track::track_chips(&Vec::<u8>::try_from(document).unwrap(), false).unwrap()[0]
                .native_ay8910_compatible
        };
        for variant in [
            Ay8910ChipType::Ay8910,
            Ay8910ChipType::Ay8912,
            Ay8910ChipType::Ay8913,
        ] {
            document.header.ay_chip_type = variant;
            assert_eq!(compatibility(&document), [true, false]);
        }
        for variant in [Ay8910ChipType::Ay8930, Ay8910ChipType::Ym2149] {
            document.header.ay_chip_type = variant;
            assert_eq!(compatibility(&document), [false, false]);
        }
        document.header.ay_chip_type = Ay8910ChipType::Ay8910;
        for flags in [4, 8, 32] {
            document.header.ay8910_flags = Ay8910Flags::from(flags);
            assert_eq!(compatibility(&document), [false, false]);
        }
        document.header.ay8910_flags = Ay8910Flags::from(0x80);
        assert_eq!(compatibility(&document), [true, false]);
    }

    #[test]
    fn chip_labels_cover_vgm_instances_and_mdx_pdx_declarations() {
        use soundlog::vgm::command::Instance;

        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(Chip::Ym2612, Instance::Primary, 7_670_454);
        builder.register_chip(Chip::Ym2612, Instance::Secondary, 7_670_454);
        builder.register_chip(Chip::Ym2203, Instance::Primary, 4_000_000);
        builder.register_chip(Chip::Ym2203, Instance::Secondary, 4_000_000);
        builder.register_chip(Chip::Sn76489, Instance::Primary, 3_579_545);
        let vgm = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let tags = Track::track_chips(&vgm, false).unwrap();
        assert_eq!(
            tags.iter().map(ChipTag::label).collect::<Vec<_>>(),
            ["SN76489", "YM2612x2", "YM2203x2"]
        );
        assert!(!tags[0].ymfm);
        assert!(tags[1].ymfm);
        assert!(tags[2].ymfm);
        let track = Track::new(PathBuf::from("music.vgm"), TrackMetadata::default(), tags);
        assert_eq!(
            filter_indices_with_chips(&[track], "", None, &["YM2203".into()]),
            [0]
        );
        let empty_vgm = Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap();
        assert!(Track::track_chips(&empty_vgm, false).unwrap().is_empty());

        let mdx = include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx");
        assert_eq!(
            Track::track_chips(mdx, true).unwrap(),
            vec![ChipTag::new(&Chip::Ym2151), ChipTag::new(&Chip::Okim6258)]
        );
        let (header, _) = MdxHeader::parse(mdx).unwrap();
        let mut no_pdx = mdx.to_vec();
        let title_end = header.title_byte_len() + 3;
        no_pdx.drain(title_end..title_end + header.pdx_name_byte_len());
        assert_eq!(
            Track::track_chips(&no_pdx, true).unwrap(),
            vec![ChipTag::new(&Chip::Ym2151)]
        );
        assert!(Track::track_chips(b"broken", true).is_err());
        assert!(Track::track_chips(b"broken", false).is_err());
    }

    #[test]
    fn variant_tags_match_effective_clocks_without_losing_base_names() {
        use soundlog::vgm::command::Instance;
        use soundlog::vgm::header::{ChipClock, ChipId};

        for (chip, id, flag_name, clear_name) in [
            (Chip::Sn76489, ChipId::Sn76489, "T6W28", None),
            (Chip::Ym2413, ChipId::Ym2413, "VRC7", None),
            (Chip::Ym2612, ChipId::Ym2612, "YM3438", None),
            (Chip::Ym2151, ChipId::Ym2151, "YM2164", None),
            (Chip::Ym2610b, ChipId::Ym2610, "YM2610B", Some("YM2610")),
            (Chip::K051649, ChipId::K051649, "K052539", None),
            (Chip::Es5506U8, ChipId::Es5506, "ES5506", Some("ES5505")),
        ] {
            let clock = 4_000_000;
            let mut builder = soundlog::vgm::VgmBuilder::new();
            builder.register_chip(chip.clone(), Instance::Primary, clock);
            builder.register_chip(chip.clone(), Instance::Secondary, clock);
            builder.set_extra_header(soundlog::VgmExtraHeader {
                chip_clocks: vec![ChipClock::new(id, clock)],
                ..Default::default()
            });
            let mut document = builder.finalize();
            document
                .header
                .set_chip_clock(chip.clone(), Instance::Primary, clock | 0x8000_0000);
            let bytes = Vec::<u8>::try_from(document).unwrap();
            let tags = Track::track_chips(&bytes, false).unwrap();
            assert_eq!(tags.len(), 1, "{chip:?}");
            let tag = &tags[0];
            assert_eq!(tag.variant_names, [Some(flag_name), clear_name], "{chip:?}");
            let track = Track::new(PathBuf::from("music.vgm"), TrackMetadata::default(), tags);
            for name in [Some(Track::chip_name(&chip)), Some(flag_name), clear_name]
                .into_iter()
                .flatten()
            {
                assert_eq!(
                    filter_indices_with_chips(
                        std::slice::from_ref(&track),
                        "",
                        None,
                        &[name.into()]
                    ),
                    [0],
                    "{chip:?}: {name}"
                );
            }

            let mut document = soundlog::vgm::VgmDocument::parse(&bytes).unwrap();
            let main_clock = match chip {
                Chip::Sn76489 => &mut document.header.sn76489_clock,
                Chip::Ym2413 => &mut document.header.ym2413_clock,
                Chip::Ym2612 => &mut document.header.ym2612_clock,
                Chip::Ym2151 => &mut document.header.ym2151_clock,
                Chip::Ym2610b => &mut document.header.ym2610b_clock,
                Chip::K051649 => &mut document.header.k051649_clock,
                Chip::Es5506U8 => &mut document.header.es5506_clock,
                _ => unreachable!(),
            };
            *main_clock &= !0x8000_0000;
            document.extra_header.as_mut().unwrap().chip_clocks =
                vec![ChipClock::new(id, clock | 0x8000_0000)];
            let bytes = Vec::<u8>::try_from(document).unwrap();
            let tags = Track::track_chips(&bytes, false).unwrap();
            assert_eq!(
                tags[0].variant_names,
                [clear_name, Some(flag_name)],
                "{chip:?}"
            );
        }
    }

    #[test]
    fn scan_progress_counts_files_and_reports_all_errors() {
        let dir = tempfile::tempdir().unwrap();
        let good = Vec::<u8>::try_from(soundlog::vgm::VgmBuilder::new().finalize()).unwrap();
        fs::write(dir.path().join("good.vgm"), good).unwrap();
        fs::write(dir.path().join("bad.vgm"), b"broken").unwrap();
        let mut updates = Vec::new();
        let result = scan_with_progress(
            &[dir.path().to_path_buf(), dir.path().join("missing")],
            |progress| updates.push(progress),
        );
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.errors.len(), 2);
        assert_eq!(
            updates.last(),
            Some(&ScanProgress {
                files: 2,
                errors: 2
            })
        );
        assert!(
            updates
                .windows(2)
                .all(|pair| { pair[0].files <= pair[1].files && pair[0].errors <= pair[1].errors })
        );
    }

    #[test]
    fn scan_nested_tracks_and_persist_paths() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.set_gd3(soundlog::meta::Gd3 {
            track_name_en: Some("Test song".into()),
            author_name_en: Some("Composer".into()),
            game_name_en: Some("Test game".into()),
            ..Default::default()
        });
        fs::write(
            nested.join("song.vgm"),
            Vec::<u8>::try_from(builder.finalize()).unwrap(),
        )
        .unwrap();
        let ScanResult { tracks, errors, .. } = scan(&[dir.path().to_path_buf(), nested]);
        assert!(errors.is_empty());
        assert_eq!(tracks.len(), 1);
        assert_eq!(
            read_track_info(&tracks[0].path).unwrap().metadata,
            tracks[0].metadata
        );
        assert_eq!(tracks[0].display_title(), "Test game - Test song");
        assert_eq!(filter_indices(&tracks, "composer", None), vec![0]);
        assert!(filter_indices(&tracks, "not found", None).is_empty());
        let config = Config {
            directories: vec![dir.path().to_path_buf()],
            playlist: vec![tracks[0].path.clone()],
            library_width: 410.,
            playlist_width: Some(380.),
            routing: crate::routing::RoutingConfig::default(),
            playback: PlaybackSettings {
                loop_count: 3,
                fadeout_millis: 5000,
                start_delay_millis: 4000,
            },
            recording: RecordingSettings::default(),
            audio_output_device: Some("alsa:device-test".into()),
            audio_sample_rate: Some(44_100),
            general: GeneralSettings {
                vgm_metadata_language: MetadataLanguage::Original,
                ym2608_rhythm_rom: Some(dir.path().join("rhythm.rom")),
                mame_home: Some(dir.path().join("mame")),
                disable_update_check: true,
            },
            vgm: VgmSettings {
                ay8910_ym2149: true,
            },
            window: None,
            music_search: None,
            advanced_search: Default::default(),
            selected_library_directory: None,
            music_all_albums_collapsed: false,
            folder_properties: Vec::new(),
        };
        let path = dir.path().join("config/config.json");
        save_config(&path, &config).unwrap();
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.directories, config.directories);
        assert_eq!(loaded.playlist, config.playlist);
        assert_eq!(loaded.library_width, 410.);
        assert_eq!(loaded.playlist_width, Some(380.));
        assert_eq!(loaded.playback, config.playback);
        assert_eq!(loaded.audio_output_device, config.audio_output_device);
        assert_eq!(loaded.audio_sample_rate, config.audio_sample_rate);
        assert_eq!(loaded.general, config.general);
        assert_eq!(loaded.vgm, config.vgm);
    }

    #[test]
    fn malformed_input_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("bad.vgz"), b"broken").unwrap();
        let ScanResult { tracks, errors, .. } = scan(&[dir.path().to_path_buf()]);
        assert!(tracks.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(read_track_info(&dir.path().join("bad.vgz")).is_err());
    }

    #[test]
    fn routing_configuration_is_saved_and_invalid_devices_are_reported() {
        use crate::routing::Device;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let mut config = Config::default();
        config.routing.devices.push(Device {
            id: 1,
            name: "NanoDrive".into(),
            port: "serial-port".into(),
            baud_rate: 115_200,
        });
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap().routing, config.routing);
        config
            .routing
            .devices
            .push(config.routing.devices[0].clone());
        assert!(format!("{:#}", save_config(&path, &config).unwrap_err()).contains("duplicate"));
        assert_eq!(load_config(&path).unwrap().routing.devices.len(), 1);
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        assert!(format!("{:#}", load_config(&path).unwrap_err()).contains("duplicate"));
    }

    #[test]
    fn scan_supports_vgz_and_mdx() {
        use flate2::{Compression, write::GzEncoder};

        let dir = tempfile::tempdir().unwrap();
        let mut builder = soundlog::vgm::VgmBuilder::new();
        builder.register_chip(
            Chip::Ym2151,
            soundlog::vgm::command::Instance::Primary,
            4_000_000,
        );
        let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&bytes).unwrap();
        fs::write(dir.path().join("song.VGZ"), encoder.finish().unwrap()).unwrap();
        fs::write(
            dir.path().join("song.MDX"),
            include_bytes!("../../soundlog/assets/mdx/mdx_fm_loop.mdx"),
        )
        .unwrap();
        let ScanResult { tracks, errors, .. } = scan(&[dir.path().to_path_buf()]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(tracks.len(), 2);
        for track in &tracks {
            assert_eq!(
                read_track_info(&track.path).unwrap().metadata,
                track.metadata
            );
        }
        assert_eq!(
            tracks
                .iter()
                .find(|track| extension(&track.path) == "vgz")
                .unwrap()
                .chips,
            vec![ChipTag::new(&Chip::Ym2151)]
        );
        assert_eq!(
            tracks
                .iter()
                .find(|track| extension(&track.path) == "mdx")
                .unwrap()
                .chips,
            vec![ChipTag::new(&Chip::Ym2151), ChipTag::new(&Chip::Okim6258)]
        );
    }

    #[test]
    fn scan_supports_xgm_and_xgz_metadata_and_format_tags() {
        use flate2::{Compression, write::GzEncoder};
        use soundlog::meta::Gd3;
        use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

        let dir = tempfile::tempdir().unwrap();
        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        for title in ["First", "Second"] {
            builder.add_track(XgmTrack {
                commands: vec![XgmCommand::Frame, XgmCommand::End],
                gd3: Some(Gd3 {
                    track_name_en: Some(title.into()),
                    track_name_origin: Some(format!("{title} original")),
                    ..Default::default()
                }),
            });
        }
        let bytes = builder.finalize().unwrap().to_bytes().unwrap();
        fs::write(dir.path().join("song.xgm"), &bytes).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&bytes).unwrap();
        fs::write(dir.path().join("song.XGZ"), encoder.finish().unwrap()).unwrap();
        fs::write(dir.path().join("bad.xgz"), b"broken").unwrap();
        let ScanResult { tracks, errors, .. } = scan(&[dir.path().to_path_buf()]);
        assert_eq!(errors.len(), 1);
        assert_eq!(tracks.len(), 2);
        for track in &tracks {
            assert_eq!(track_format(&track.path), "XGM");
            assert_eq!(track.metadata.title.as_deref(), Some("First"));
            assert_eq!(
                track
                    .metadata_for(MetadataLanguage::Original)
                    .title
                    .as_deref(),
                Some("First original")
            );
            assert_eq!(
                track.chips,
                vec![ChipTag::new(&Chip::Sn76489), ChipTag::new(&Chip::Ym2612)]
            );
        }
        assert_eq!(
            filter_indices_with_tags(&tracks, "", None, &["XGM".into()]).len(),
            2
        );
        assert!(filter_indices_with_tags(&tracks, "", None, &["VGM".into()]).is_empty());
        assert_eq!(filter_indices(&tracks, "first original", None).len(), 2);
    }

    #[test]
    fn scan_supports_s98_metadata_chips_and_format_filter() {
        use soundlog::s98::{S98Builder, S98Command, S98Header, S98Version};
        let dir = tempfile::tempdir().unwrap();
        let mut builder = S98Builder::new(S98Header::new(S98Version::V3));
        builder.set_tag(b"[S98]\xef\xbb\xbftitle=Test\nartist=Composer".to_vec());
        builder.push(S98Command::Wait(1));
        fs::write(
            dir.path().join("song.S98"),
            builder.finalize().unwrap().to_bytes().unwrap(),
        )
        .unwrap();
        fs::write(dir.path().join("bad.s98"), b"broken").unwrap();
        let ScanResult { tracks, errors, .. } = scan(&[dir.path().to_path_buf()]);
        assert_eq!(errors.len(), 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].metadata.title.as_deref(), Some("Test"));
        assert_eq!(tracks[0].metadata.artist.as_deref(), Some("Composer"));
        assert_eq!(tracks[0].chips, vec![ChipTag::new(&Chip::Ym2608)]);
        assert_eq!(
            filter_indices_with_tags(&tracks, "", None, &["S98".into()]).len(),
            1
        );
        assert!(filter_indices_with_tags(&tracks, "", None, &["VGM".into()]).is_empty());
    }
}
