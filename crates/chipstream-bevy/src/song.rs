//! Song assets, format-specific data, and Bevy asset loaders.

use std::sync::Arc;
#[cfg(feature = "mdx")]
use std::{error::Error, fmt, path::Path};

use bevy::asset::{AssetLoader, LoadContext, io::Reader};
#[cfg(feature = "mdx")]
use bevy::asset::{AssetPath, ReadAssetBytesError, io::AssetReaderError};
use bevy::prelude::*;
use bevy::reflect::TypePath;
#[cfg(feature = "mdx")]
use chipstream::sequencer::MdxSequencerOptions;
#[cfg(feature = "s98")]
use chipstream::sequencer::S98SequencerOptions;
use chipstream::sequencer::VgmSequencerOptions;
#[cfg(feature = "xgm")]
use chipstream::sequencer::XgmSequencerOptions;
#[cfg(feature = "mdx")]
use soundlog::mdx::{compat::normalize_mdx_for_playback, document::MdxDocument, pdx::PdxDocument};

/// Song data loaded by Bevy or supplied by the application.
///
/// Bevy's asset server loads VGM files and feature-enabled MDX, XGM, and S98 files.
///
/// With `mdx` enabled, the MDX loader resolves a named PDX next to the MDX in
/// the same asset source; see [`ChipstreamPlugin`](crate::ChipstreamPlugin) for
/// the lookup rules. Alternatively, supply PDX bytes explicitly with `ChipSong::mdx`.
#[derive(Asset, Clone, TypePath)]
pub struct ChipSong(
    /// Format-specific bytes and playback options shared by song instances.
    pub(crate) SongData,
);

/// Input data used to construct an independent sequencer for each playback.
#[derive(Clone)]
pub(crate) enum SongData {
    /// Uncompressed VGM data and sequencer options.
    Vgm {
        /// VGM file bytes.
        data: Arc<[u8]>,
        /// Options applied when constructing the sequencer.
        options: VgmSequencerOptions,
    },
    /// MDX data and its optional PDX sample bank.
    #[cfg(feature = "mdx")]
    Mdx {
        /// Original MDX file bytes.
        mdx: Arc<[u8]>,
        /// Referenced or explicitly supplied PDX bytes.
        pdx: Option<Arc<[u8]>>,
        /// Options applied when constructing the sequencer.
        options: MdxSequencerOptions,
    },
    /// XGM v1 data and sequencer options.
    #[cfg(feature = "xgm")]
    Xgm {
        /// XGM file bytes.
        data: Arc<[u8]>,
        /// Options applied when constructing the sequencer.
        options: XgmSequencerOptions,
    },
    /// S98 data and sequencer options.
    #[cfg(feature = "s98")]
    S98 {
        /// S98 file bytes.
        data: Arc<[u8]>,
        /// Options applied when constructing the sequencer.
        options: S98SequencerOptions,
    },
}

/// Failure while loading an MDX asset or resolving its PDX dependency.
#[cfg(feature = "mdx")]
#[derive(Debug)]
pub(crate) enum MdxLoadError {
    /// The MDX file could not be read.
    Io(std::io::Error),
    /// The MDX contents could not be normalized or parsed.
    InvalidMdx(String),
    /// The PDX name cannot safely identify a neighboring file.
    InvalidPdxName(String),
    /// No candidate PDX file was found.
    MissingPdx(String),
    /// A candidate PDX file could not be read.
    PdxRead {
        /// Asset path that failed to read.
        path: AssetPath<'static>,
        /// Underlying asset read error.
        source: ReadAssetBytesError,
    },
    /// The referenced PDX file was not valid.
    InvalidPdx {
        /// Path of the invalid asset.
        path: AssetPath<'static>,
        /// Parser error description.
        message: String,
    },
}

#[cfg(feature = "mdx")]
impl fmt::Display for MdxLoadError {
    /// Format an asset-loading failure for diagnostics.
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

#[cfg(feature = "mdx")]
impl Error for MdxLoadError {
    /// Return the underlying I/O error when one is available.
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::PdxRead { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Loads MDX assets and resolves their neighboring PDX dependencies.
#[cfg(feature = "mdx")]
#[derive(Default, TypePath)]
pub(crate) struct MdxLoader;

#[cfg(feature = "mdx")]
impl AssetLoader for MdxLoader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = MdxLoadError;

    /// Read MDX bytes and validate any referenced PDX asset.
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

    /// Return the supported MDX filename extensions.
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
    /// Initialization failures are reported through playback event messages.
    pub fn vgm_with_options(bytes: impl Into<Arc<[u8]>>, options: VgmSequencerOptions) -> Self {
        Self(SongData::Vgm {
            data: bytes.into(),
            options,
        })
    }

    /// Create an MDX song with optional explicitly supplied PDX bytes.
    ///
    /// `None` disables PCM even when the MDX names a PDX.
    #[cfg(feature = "mdx")]
    pub fn mdx(mdx: impl Into<Arc<[u8]>>, pdx: Option<Arc<[u8]>>) -> Self {
        Self::mdx_with_options(mdx, pdx, MdxSequencerOptions::default())
    }

    /// Create an MDX song with options applied to each playback instance.
    ///
    /// `None` for PDX disables PCM even when the MDX names a PDX.
    /// Initialization failures are reported through playback event messages.
    #[cfg(feature = "mdx")]
    pub fn mdx_with_options(
        mdx: impl Into<Arc<[u8]>>,
        pdx: Option<Arc<[u8]>>,
        options: MdxSequencerOptions,
    ) -> Self {
        Self(SongData::Mdx {
            mdx: mdx.into(),
            pdx,
            options,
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

/// Loads uncompressed VGM assets.
#[derive(Default, TypePath)]
pub(crate) struct VgmLoader;

impl AssetLoader for VgmLoader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = std::io::Error;

    /// Read VGM bytes into a song asset.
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

    /// Return the supported VGM filename extension.
    fn extensions(&self) -> &[&str] {
        &["vgm"]
    }
}

/// Loads XGM v1 song assets.
#[cfg(feature = "xgm")]
#[derive(Default, TypePath)]
pub(crate) struct XgmLoader;

#[cfg(feature = "xgm")]
impl AssetLoader for XgmLoader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = std::io::Error;

    /// Read XGM bytes into a song asset.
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

    /// Return the supported XGM filename extensions.
    fn extensions(&self) -> &[&str] {
        &["xgm", "XGM"]
    }
}

/// Loads S98 song assets.
#[cfg(feature = "s98")]
#[derive(Default, TypePath)]
pub(crate) struct S98Loader;

#[cfg(feature = "s98")]
impl AssetLoader for S98Loader {
    type Asset = ChipSong;
    type Settings = ();
    type Error = std::io::Error;

    /// Read S98 bytes into a song asset.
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

    /// Return the supported S98 filename extensions.
    fn extensions(&self) -> &[&str] {
        &["s98", "S98"]
    }
}

#[cfg(all(test, any(feature = "mdx", feature = "xgm", feature = "s98")))]
pub(crate) mod tests {
    //! Song loader tests and shared song fixtures.

    use super::*;
    use bevy::asset::{
        AssetApp, AssetPlugin, LoadState,
        io::{
            AssetSourceBuilder, AssetSourceId,
            memory::{Dir, MemoryAssetReader},
        },
    };
    use bevy::audio::AudioPlugin;
    #[cfg(feature = "mdx")]
    use soundlog::mdx::command::{MdxAdpcmOrNoiseFrequency, MdxNote, MdxPan, MdxVolumeUp};
    #[cfg(feature = "mdx")]
    use soundlog::mdx::document::MdxBuilder;
    #[cfg(feature = "mdx")]
    use soundlog::mdx::pdx::PdxBuilder;
    use std::path::Path;
    use std::time::{Duration, Instant};

    #[cfg(feature = "mdx")]
    const MDX: &[u8] = include_bytes!("../../chipstream/assets/mdx/mdx_fm_loop.mdx");
    #[cfg(feature = "mdx")]
    const PDX: &[u8] = include_bytes!("../../chipstream/assets/mdx/mdx_fm_loop.pdx");

    #[cfg(feature = "xgm")]
    pub(crate) fn xgm_fixture() -> Vec<u8> {
        use soundlog::xgm::{XgmBuilder, XgmCommand, XgmTiming, XgmTrack};

        let mut builder = XgmBuilder::new(XgmTiming::Ntsc);
        builder.add_track(XgmTrack {
            commands: vec![
                XgmCommand::Psg(vec![0x84, 0x10, 0x90]),
                XgmCommand::Frame,
                XgmCommand::Frame,
                XgmCommand::End,
            ],
            gd3: None,
        });
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    #[cfg(feature = "s98")]
    pub(crate) fn s98_fixture() -> Vec<u8> {
        use soundlog::s98::{
            S98Builder, S98Command, S98Device, S98DeviceType, S98Header, S98Port, S98Version,
        };

        let mut header = S98Header::new(S98Version::V3);
        header
            .devices
            .push(S98Device::new(S98DeviceType::Ym2151, 3_579_545));
        let mut builder = S98Builder::new(header);
        for (offset, write) in crate::effect::tests::beep(0x4a) {
            if offset == 0 {
                builder.push(S98Command::Write {
                    device: 0,
                    port: S98Port::Normal,
                    register: write.register,
                    value: write.value,
                });
            }
        }
        builder.push(S98Command::Wait(100));
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    #[cfg(feature = "mdx")]
    pub(super) fn mdx(name: Option<&str>, compressed: bool) -> Vec<u8> {
        let mut builder = MdxBuilder::new();
        builder
            .set_pdx_name(name)
            .set_lz_compressed(compressed)
            .add_mdx_command(0, MdxVolumeUp);
        builder.finalize().unwrap().to_bytes().unwrap()
    }

    fn app_with_sources() -> (App, Dir, Dir) {
        let mut app = App::new();
        let default = Dir::default();
        let named = Dir::default();
        let default_reader = default.clone();
        let named_reader = named.clone();
        app.register_asset_source(
            AssetSourceId::Default,
            AssetSourceBuilder::new(move || {
                Box::new(MemoryAssetReader {
                    root: default_reader.clone(),
                })
            }),
        )
        .register_asset_source(
            "named",
            AssetSourceBuilder::new(move || {
                Box::new(MemoryAssetReader {
                    root: named_reader.clone(),
                })
            }),
        )
        .add_plugins((
            MinimalPlugins,
            AssetPlugin {
                watch_for_changes_override: Some(false),
                ..Default::default()
            },
            AudioPlugin::default(),
        ))
        .add_plugins(crate::ChipstreamPlugin);
        app.finish();
        app.cleanup();
        (app, default, named)
    }

    pub(super) fn load(app: &mut App, path: &'static str) -> Result<ChipSong, String> {
        let handle: Handle<ChipSong> = app.world().resource::<AssetServer>().load(path);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.update();
            if let Some(song) = app.world().resource::<Assets<ChipSong>>().get(&handle) {
                return Ok(song.clone());
            }
            if let Some(LoadState::Failed(error)) = app
                .world()
                .resource::<AssetServer>()
                .get_load_state(handle.id())
            {
                return Err(error.to_string());
            }
            assert!(Instant::now() < deadline, "asset did not load: {path}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(feature = "xgm")]
    #[test]
    fn loads_xgm_assets_from_named_sources() {
        let (mut app, _, named) = app_with_sources();
        let bytes = xgm_fixture();
        for path in ["music/song.xgm", "music/song.XGM"] {
            named.insert_asset(Path::new(path), bytes.clone());
        }
        for path in ["named://music/song.xgm", "named://music/song.XGM"] {
            match load(&mut app, path).unwrap().0 {
                SongData::Xgm { data, .. } => assert_eq!(&*data, bytes),
                _ => panic!("wrong song format"),
            }
        }
    }

    #[cfg(feature = "s98")]
    #[test]
    fn loads_s98_assets_from_named_sources() {
        let (mut app, _, named) = app_with_sources();
        let bytes = s98_fixture();
        for path in ["music/song.s98", "music/song.S98"] {
            named.insert_asset(Path::new(path), bytes.clone());
        }
        for path in ["named://music/song.s98", "named://music/song.S98"] {
            match load(&mut app, path).unwrap().0 {
                SongData::S98 { data, .. } => assert_eq!(&*data, bytes),
                _ => panic!("wrong song format"),
            }
        }
    }

    #[cfg(feature = "mdx")]
    #[test]
    fn loads_mdx_and_pdx_from_the_same_asset_source() {
        let (mut app, default, named) = app_with_sources();
        named.insert_asset(Path::new("music/song.mdx"), MDX.to_vec());
        named.insert_asset(Path::new("music/mdx_fm_loop.pdx"), PDX.to_vec());
        default.insert_asset(Path::new("music/mdx_fm_loop.pdx"), vec![0; 768]);
        let song = load(&mut app, "named://music/song.mdx").unwrap();
        match &song.0 {
            SongData::Mdx {
                mdx,
                pdx: Some(pdx),
                ..
            } => {
                assert_eq!(mdx.as_ref(), MDX);
                assert_eq!(pdx.as_ref(), PDX);
            }
            _ => panic!("expected MDX and PDX"),
        }
        let (mut control, worker) = crate::Chipstream::new();
        let channel = control.play(&song, 0.25).unwrap();
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let handle = std::thread::spawn(move || worker.run(sender));
        let mut expected = chipstream::sequencer::MdxSequencer::from_mdx(
            MDX.to_vec(),
            Some(PDX.to_vec()),
            crate::RATE,
            crate::CHUNK,
            Default::default(),
        )
        .unwrap();
        let mut compared = 0;
        for _ in 0..16 {
            let Some(reference) = expected.render().unwrap() else {
                break;
            };
            let block = receiver
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(block.frames().len(), crate::CHUNK);
            for (actual, expected) in block.frames().iter().zip(reference.frames()) {
                assert_eq!(actual[0], expected[0] * 0.25);
                assert_eq!(actual[1], expected[1] * 0.25);
            }
            assert!(
                block.frames()[reference.frames().len()..]
                    .iter()
                    .all(|frame| *frame == [0.0; 2])
            );
            compared += 1;
        }
        assert!(compared > 0);
        assert!(
            matches!(control.try_event().unwrap(), Some(crate::PlaybackEvent::Started { channel: id, .. }) if id == channel)
        );
        drop(receiver);
        handle.join().unwrap();
    }

    #[cfg(feature = "mdx")]
    pub(super) fn pcm_test_inputs() -> (Vec<u8>, Vec<u8>) {
        let mut mdx = MdxBuilder::new();
        mdx.set_pdx_name(Some("pcm.pdx"))
            .add_mdx_command(8, MdxAdpcmOrNoiseFrequency { value: 4 })
            .add_mdx_command(8, MdxPan::Center)
            .add_mdx_command(
                8,
                MdxNote {
                    note: 0x80,
                    length: 16,
                },
            );
        let mut pdx = PdxBuilder::new();
        pdx.set_sample(0, 0, vec![0x71; 300]).unwrap();
        (
            mdx.finalize().unwrap().to_bytes().unwrap(),
            pdx.finalize().to_bytes(),
        )
    }

    #[cfg(feature = "mdx")]
    pub(super) fn assert_pcm_output(song: &ChipSong) {
        let (mut control, worker) = crate::Chipstream::new();
        let channel = control.play(song, 0.25).unwrap();
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let handle = std::thread::spawn(move || worker.run(sender));
        let mut peak = 0.0_f32;
        for _ in 0..16 {
            let block = receiver
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            for sample in block.frames().iter().flatten() {
                peak = peak.max(sample.abs());
            }
        }
        assert!(
            matches!(control.try_event().unwrap(), Some(crate::PlaybackEvent::Started { channel: id, .. }) if id == channel)
        );
        assert!(peak > 0.001, "PCM output was silent");
        drop(receiver);
        handle.join().unwrap();
    }

    #[cfg(feature = "mdx")]
    #[test]
    fn loaded_mdx_plays_pcm_from_its_named_pdx() {
        let (mut app, _, named) = app_with_sources();
        let (mdx, pdx) = pcm_test_inputs();
        named.insert_asset(Path::new("music/pcm.mdx"), mdx);
        named.insert_asset(Path::new("music/pcm.pdx"), pdx);
        let song = load(&mut app, "named://music/pcm.mdx").unwrap();
        assert_pcm_output(&song);
    }

    #[cfg(feature = "mdx")]
    #[test]
    fn resolves_basename_and_extension_and_loads_compressed_and_fm_only_mdx() {
        let (mut app, _, named) = app_with_sources();
        named.insert_asset(Path::new("music/sample.PDX"), PDX.to_vec());
        named.insert_asset(
            Path::new("music/path.mdx"),
            mdx(Some("C:\\old\\sample"), false),
        );
        named.insert_asset(
            Path::new("music/compressed.mdx"),
            mdx(Some("sample.PDX"), true),
        );
        named.insert_asset(
            Path::new("music/uppercase.MDX"),
            mdx(Some("sample.PDX"), false),
        );
        named.insert_asset(Path::new("music/fm.mdx"), mdx(None, false));
        for path in [
            "named://music/path.mdx",
            "named://music/compressed.mdx",
            "named://music/uppercase.MDX",
        ] {
            assert!(
                matches!(load(&mut app, path).unwrap().0, SongData::Mdx { pdx: Some(pdx), .. } if pdx.as_ref() == PDX)
            );
        }
        assert!(matches!(
            load(&mut app, "named://music/fm.mdx").unwrap().0,
            SongData::Mdx { pdx: None, .. }
        ));
    }
}

#[cfg(all(test, feature = "mdx"))]
mod processed_tests {
    //! Processed MDX and PDX asset loading tests.

    use super::tests::{assert_pcm_output, load, mdx, pcm_test_inputs};
    use super::*;
    use bevy::asset::{
        AssetApp, AssetMode, AssetPlugin,
        io::{
            AssetSourceBuilder, AssetSourceId,
            memory::{Dir, MemoryAssetReader, MemoryAssetWriter},
        },
        processor::{
            AssetProcessor, LogEntry, ProcessorTransactionLog, ProcessorTransactionLogFactory,
        },
    };
    use bevy::audio::AudioPlugin;
    use bevy::ecs::error::BevyError;
    use bevy::tasks::BoxedFuture;

    const PDX: &[u8] = include_bytes!("../../chipstream/assets/mdx/mdx_fm_loop.pdx");

    struct TestLog;

    impl ProcessorTransactionLog for TestLog {
        fn begin_processing<'a>(
            &'a mut self,
            _: &'a AssetPath<'_>,
        ) -> BoxedFuture<'a, Result<(), BevyError>> {
            Box::pin(async { Ok(()) })
        }

        fn end_processing<'a>(
            &'a mut self,
            _: &'a AssetPath<'_>,
        ) -> BoxedFuture<'a, Result<(), BevyError>> {
            Box::pin(async { Ok(()) })
        }

        fn unrecoverable(&mut self) -> BoxedFuture<'_, Result<(), BevyError>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct TestLogFactory;

    impl ProcessorTransactionLogFactory for TestLogFactory {
        fn read(&self) -> BoxedFuture<'_, Result<Vec<LogEntry>, BevyError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn create_new_log(
            &self,
        ) -> BoxedFuture<'_, Result<Box<dyn ProcessorTransactionLog>, BevyError>> {
            Box::pin(async { Ok(Box::new(TestLog) as Box<dyn ProcessorTransactionLog>) })
        }
    }

    fn memory_source(source: Dir, processed: Dir) -> AssetSourceBuilder {
        let source_reader = source.clone();
        let source_writer = source.clone();
        let processed_reader = processed.clone();
        let processed_writer = processed.clone();
        AssetSourceBuilder::new(move || {
            Box::new(MemoryAssetReader {
                root: source_reader.clone(),
            })
        })
        .with_writer(move |_| {
            Some(Box::new(MemoryAssetWriter {
                root: source_writer.clone(),
            }))
        })
        .with_processed_reader(move || {
            Box::new(MemoryAssetReader {
                root: processed_reader.clone(),
            })
        })
        .with_processed_writer(move |_| {
            Some(Box::new(MemoryAssetWriter {
                root: processed_writer.clone(),
            }))
        })
    }

    fn processed_app() -> (App, Dir, Dir, Dir, Dir) {
        let mut app = App::new();
        let source = Dir::default();
        let processed = Dir::default();
        let named_source = Dir::default();
        let named_processed = Dir::default();
        app.register_asset_source(
            AssetSourceId::Default,
            memory_source(source.clone(), processed.clone()),
        )
        .register_asset_source(
            "named",
            memory_source(named_source.clone(), named_processed.clone()),
        )
        .add_plugins((
            MinimalPlugins,
            AssetPlugin {
                mode: AssetMode::Processed,
                use_asset_processor_override: Some(true),
                watch_for_changes_override: Some(false),
                ..Default::default()
            },
            AudioPlugin::default(),
        ))
        .add_plugins(crate::ChipstreamPlugin);
        app.world()
            .resource::<AssetProcessor>()
            .data()
            .set_log_factory(Box::new(TestLogFactory))
            .unwrap();
        app.finish();
        app.cleanup();
        (app, source, processed, named_source, named_processed)
    }

    #[test]
    fn asset_processor_copies_mdx_and_referenced_pdx() {
        let (mut app, source, processed, named_source, named_processed) = processed_app();
        source.insert_asset(Path::new("music/song.mdx"), mdx(Some("sample"), false));
        source.insert_asset(Path::new("music/sample.pdx"), PDX.to_vec());
        source.insert_asset(Path::new("music/uppercase.mdx"), mdx(Some("upper"), true));
        source.insert_asset(Path::new("music/upper.PDX"), PDX.to_vec());
        source.insert_asset(
            Path::new("music/extensionless.mdx"),
            mdx(Some("raw"), false),
        );
        source.insert_asset(Path::new("music/raw"), PDX.to_vec());
        source.insert_asset(Path::new("music/missing.mdx"), mdx(Some("absent"), false));
        source.insert_asset(
            Path::new("music/invalid.mdx"),
            mdx(Some("invalid.pdx"), false),
        );
        source.insert_asset(Path::new("music/invalid.pdx"), vec![1, 2, 3]);
        source.insert_asset(Path::new("music/fm.mdx"), mdx(None, false));
        named_source.insert_asset(Path::new("music/song.mdx"), mdx(Some("sample.pdx"), false));
        named_source.insert_asset(Path::new("music/sample.pdx"), vec![1, 2, 3]);
        let (pcm_mdx, pcm_pdx) = pcm_test_inputs();
        named_source.insert_asset(Path::new("music/pcm.mdx"), pcm_mdx);
        named_source.insert_asset(Path::new("music/pcm.pdx"), pcm_pdx);
        let song = load(&mut app, "music/song.mdx").unwrap();
        assert!(matches!(song.0, SongData::Mdx { pdx: Some(bytes), .. } if bytes.as_ref() == PDX));
        let song = load(&mut app, "music/uppercase.mdx").unwrap();
        assert!(matches!(song.0, SongData::Mdx { pdx: Some(bytes), .. } if bytes.as_ref() == PDX));
        let song = load(&mut app, "music/extensionless.mdx").unwrap();
        assert!(matches!(song.0, SongData::Mdx { pdx: Some(bytes), .. } if bytes.as_ref() == PDX));
        assert!(matches!(
            load(&mut app, "music/fm.mdx").unwrap().0,
            SongData::Mdx { pdx: None, .. }
        ));
        assert!(
            load(&mut app, "music/missing.mdx")
                .err()
                .unwrap()
                .contains("PDX file")
        );
        assert!(
            load(&mut app, "music/invalid.mdx")
                .err()
                .unwrap()
                .contains("invalid PDX")
        );
        assert!(
            load(&mut app, "named://music/song.mdx")
                .err()
                .unwrap()
                .contains("invalid PDX")
        );
        let song = load(&mut app, "named://music/pcm.mdx").unwrap();
        assert_pcm_output(&song);
        assert!(processed.get_asset(Path::new("music/song.mdx")).is_some());
        assert!(processed.get_asset(Path::new("music/sample.pdx")).is_some());
        assert!(
            named_processed
                .get_asset(Path::new("music/sample.pdx"))
                .is_some()
        );

        drop(app);
        let mut runtime = App::new();
        runtime
            .register_asset_source(
                AssetSourceId::Default,
                memory_source(Dir::default(), processed),
            )
            .register_asset_source("named", memory_source(Dir::default(), named_processed))
            .add_plugins((
                MinimalPlugins,
                AssetPlugin {
                    mode: AssetMode::Processed,
                    use_asset_processor_override: Some(false),
                    watch_for_changes_override: Some(false),
                    ..Default::default()
                },
                AudioPlugin::default(),
            ))
            .add_plugins(crate::ChipstreamPlugin);
        runtime.finish();
        runtime.cleanup();
        for path in [
            "music/song.mdx",
            "music/uppercase.mdx",
            "music/extensionless.mdx",
        ] {
            let song = load(&mut runtime, path).unwrap();
            assert!(
                matches!(song.0, SongData::Mdx { pdx: Some(bytes), .. } if bytes.as_ref() == PDX)
            );
        }
        assert!(
            load(&mut runtime, "named://music/song.mdx")
                .err()
                .unwrap()
                .contains("invalid PDX")
        );
        let song = load(&mut runtime, "named://music/pcm.mdx").unwrap();
        assert_pcm_output(&song);
    }
}
