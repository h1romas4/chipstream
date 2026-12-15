use std::error::Error;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use bevy::asset::{
    AssetLoader, AssetPath, LoadContext, ReadAssetBytesError,
    io::{AssetReaderError, Reader},
};
use bevy::prelude::*;
use bevy::reflect::TypePath;
#[cfg(feature = "s98")]
use chipstream::sequencer::S98SequencerOptions;
use chipstream::sequencer::VgmSequencerOptions;
#[cfg(feature = "xgm")]
use chipstream::sequencer::XgmSequencerOptions;
use soundlog::mdx::compat::normalize_mdx_for_playback;
use soundlog::mdx::document::MdxDocument;
use soundlog::mdx::pdx::PdxDocument;

/// Song data loaded by Bevy or supplied by the application.
///
/// VGM and MDX files, and feature-enabled XGM and S98 files, can be loaded by
/// Bevy's asset server. An MDX loader
/// resolves a named PDX next to the MDX in the same asset source. See
/// [`ChipstreamPlugin`](crate::ChipstreamPlugin) for the lookup rules.
/// Alternatively, use [`Self::mdx`] to supply PDX bytes explicitly.
#[derive(Asset, Clone, TypePath)]
pub struct ChipSong(pub(crate) SongData);

#[derive(Clone)]
pub(crate) enum SongData {
    Vgm {
        data: Arc<[u8]>,
        options: VgmSequencerOptions,
    },
    Mdx {
        mdx: Arc<[u8]>,
        pdx: Option<Arc<[u8]>>,
    },
    #[cfg(feature = "xgm")]
    Xgm {
        data: Arc<[u8]>,
        options: XgmSequencerOptions,
    },
    #[cfg(feature = "s98")]
    S98 {
        data: Arc<[u8]>,
        options: S98SequencerOptions,
    },
}

#[derive(Debug)]
pub(crate) enum MdxLoadError {
    Io(std::io::Error),
    InvalidMdx(String),
    InvalidPdxName(String),
    MissingPdx(String),
    PdxRead {
        path: AssetPath<'static>,
        source: ReadAssetBytesError,
    },
    InvalidPdx {
        path: AssetPath<'static>,
        message: String,
    },
}

impl fmt::Display for MdxLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "failed to read MDX: {error}"),
            Self::InvalidMdx(error) => write!(f, "invalid MDX: {error}"),
            Self::InvalidPdxName(name) => write!(f, "invalid PDX filename: {name:?}"),
            Self::MissingPdx(name) => write!(f, "PDX file {name:?} was not found next to the MDX"),
            Self::PdxRead { path, source } => write!(f, "failed to read PDX {path}: {source}"),
            Self::InvalidPdx { path, message } => write!(f, "invalid PDX {path}: {message}"),
        }
    }
}

impl Error for MdxLoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::PdxRead { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Default, TypePath)]
pub(crate) struct MdxLoader;

impl AssetLoader for MdxLoader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = MdxLoadError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _: &(),
        context: &mut LoadContext<'_>,
    ) -> Result<ChipSong, Self::Error> {
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .await
            .map_err(MdxLoadError::Io)?;
        let normalized = normalize_mdx_for_playback(&bytes).map_err(MdxLoadError::InvalidMdx)?;
        let document = MdxDocument::parse(normalized.as_ref())
            .map_err(|error| MdxLoadError::InvalidMdx(error.to_string()))?;
        let Some(name) = document.header.pdx_name else {
            return Ok(ChipSong::mdx(bytes, None));
        };
        let basename = name.rsplit(['/', '\\']).next().unwrap_or("");
        if basename.is_empty() || basename == "." || basename == ".." || basename.contains(':') {
            return Err(MdxLoadError::InvalidPdxName(name));
        }
        let mut names = vec![basename.to_owned()];
        if Path::new(basename).extension().is_none() {
            names.push(format!("{basename}.pdx"));
            names.push(format!("{basename}.PDX"));
        }
        let asset_path = context.path();
        let parent = asset_path.path().parent().unwrap_or_else(|| Path::new(""));
        let source = asset_path.source().clone_owned();
        let paths: Vec<_> = names
            .into_iter()
            .map(|name| AssetPath::from(parent.join(name)).with_source(source.clone()))
            .collect();
        for path in paths {
            match context.read_asset_bytes(path.clone()).await {
                Ok(pdx) => {
                    PdxDocument::parse(&pdx).map_err(|error| MdxLoadError::InvalidPdx {
                        path: path.clone(),
                        message: error.to_string(),
                    })?;
                    return Ok(ChipSong::mdx(bytes, Some(pdx.into())));
                }
                Err(ReadAssetBytesError::AssetReaderError(AssetReaderError::NotFound(missing)))
                    if missing.ends_with(path.path()) => {}
                Err(source) => return Err(MdxLoadError::PdxRead { path, source }),
            }
        }
        Err(MdxLoadError::MissingPdx(name))
    }

    fn extensions(&self) -> &[&str] {
        &["mdx", "MDX"]
    }
}

impl ChipSong {
    /// Create a song from uncompressed VGM bytes.
    pub fn vgm(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self::vgm_with_options(bytes, VgmSequencerOptions::default())
    }

    /// Create a song from uncompressed VGM bytes with sequencer options.
    ///
    /// The options are applied independently to each playback instance.
    /// Initialization failures are reported through the playback event queue.
    pub fn vgm_with_options(bytes: impl Into<Arc<[u8]>>, options: VgmSequencerOptions) -> Self {
        Self(SongData::Vgm {
            data: bytes.into(),
            options,
        })
    }

    /// Create an MDX song with optional explicitly supplied PDX bytes.
    ///
    /// `None` disables PCM even when the MDX names a PDX.
    pub fn mdx(mdx: impl Into<Arc<[u8]>>, pdx: Option<Arc<[u8]>>) -> Self {
        Self(SongData::Mdx {
            mdx: mdx.into(),
            pdx,
        })
    }

    /// Create an XGM v1 song with default sequencer options.
    #[cfg(feature = "xgm")]
    pub fn xgm(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self::xgm_with_options(bytes, XgmSequencerOptions::default())
    }

    /// Create an XGM v1 song with options applied to each playback instance.
    #[cfg(feature = "xgm")]
    pub fn xgm_with_options(bytes: impl Into<Arc<[u8]>>, options: XgmSequencerOptions) -> Self {
        Self(SongData::Xgm {
            data: bytes.into(),
            options,
        })
    }

    /// Create an S98 song with default sequencer options.
    #[cfg(feature = "s98")]
    pub fn s98(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self::s98_with_options(bytes, S98SequencerOptions::default())
    }

    /// Create an S98 song with options applied to each playback instance.
    #[cfg(feature = "s98")]
    pub fn s98_with_options(bytes: impl Into<Arc<[u8]>>, options: S98SequencerOptions) -> Self {
        Self(SongData::S98 {
            data: bytes.into(),
            options,
        })
    }
}

#[derive(Default, TypePath)]
pub(crate) struct VgmLoader;

impl AssetLoader for VgmLoader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = std::io::Error;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _: &(),
        _: &mut LoadContext<'_>,
    ) -> Result<ChipSong, Self::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        Ok(ChipSong::vgm(bytes))
    }

    fn extensions(&self) -> &[&str] {
        &["vgm"]
    }
}

#[cfg(feature = "xgm")]
#[derive(Default, TypePath)]
pub(crate) struct XgmLoader;

#[cfg(feature = "xgm")]
impl AssetLoader for XgmLoader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = std::io::Error;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _: &(),
        _: &mut LoadContext<'_>,
    ) -> Result<ChipSong, Self::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        Ok(ChipSong::xgm(bytes))
    }

    fn extensions(&self) -> &[&str] {
        &["xgm", "XGM"]
    }
}

#[cfg(feature = "s98")]
#[derive(Default, TypePath)]
pub(crate) struct S98Loader;

#[cfg(feature = "s98")]
impl AssetLoader for S98Loader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = std::io::Error;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _: &(),
        _: &mut LoadContext<'_>,
    ) -> Result<ChipSong, Self::Error> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await?;
        Ok(ChipSong::s98(bytes))
    }

    fn extensions(&self) -> &[&str] {
        &["s98", "S98"]
    }
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod processed_tests;
