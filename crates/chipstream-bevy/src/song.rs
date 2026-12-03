use std::sync::Arc;

use bevy::asset::{AssetLoader, LoadContext, io::Reader};
use bevy::prelude::*;
use bevy::reflect::TypePath;

/// Song data loaded by Bevy or supplied by the application.
///
/// VGM files can be loaded by Bevy's asset server. Construct MDX assets with
/// [`Self::mdx`] and explicitly supply PDX bytes when PCM is required.
#[derive(Asset, Clone, TypePath)]
pub struct ChipSong(pub(crate) SongData);

#[derive(Clone)]
pub(crate) enum SongData {
    Vgm(Arc<[u8]>),
    Mdx {
        mdx: Arc<[u8]>,
        pdx: Option<Arc<[u8]>>,
    },
}

impl ChipSong {
    /// Create a song from uncompressed VGM bytes.
    pub fn vgm(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self(SongData::Vgm(bytes.into()))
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
