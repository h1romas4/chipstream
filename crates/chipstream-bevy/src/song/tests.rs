use super::*;
use bevy::asset::{
    AssetApp, AssetPlugin, LoadState,
    io::{
        AssetReader, AssetReaderError, AssetSourceBuilder, AssetSourceId, PathStream, Reader,
        memory::{Dir, MemoryAssetReader},
    },
};
use bevy::audio::AudioPlugin;
use soundlog::mdx::command::{MdxAdpcmOrNoiseFrequency, MdxNote, MdxPan, MdxVolumeUp};
use soundlog::mdx::document::MdxBuilder;
use soundlog::mdx::pdx::PdxBuilder;
use std::time::{Duration, Instant};

const MDX: &[u8] = include_bytes!("../../../chipstream/assets/mdx/mdx_fm_loop.mdx");
const PDX: &[u8] = include_bytes!("../../../chipstream/assets/mdx/mdx_fm_loop.pdx");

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

struct TestReader(MemoryAssetReader);

impl AssetReader for TestReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        if path == Path::new("music/permission") {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into());
        }
        if path == Path::new("music/meta") {
            return Err(AssetReaderError::NotFound("music/meta.meta".into()));
        }
        self.0.read(path).await
    }

    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        self.0.read_meta(path).await
    }

    async fn read_directory<'a>(
        &'a self,
        path: &'a Path,
    ) -> Result<Box<PathStream>, AssetReaderError> {
        self.0.read_directory(path).await
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        self.0.is_directory(path).await
    }
}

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
            Box::new(TestReader(MemoryAssetReader {
                root: named_reader.clone(),
            }))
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
        } => {
            assert_eq!(mdx.as_ref(), MDX);
            assert_eq!(pdx.as_ref(), PDX);
        }
        _ => panic!("expected MDX and PDX"),
    }
    let (mut control, worker) = crate::Chipstream::new();
    let channel = control.play(&song, 0.25).unwrap();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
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

pub(super) fn assert_pcm_output(song: &ChipSong) {
    let (mut control, worker) = crate::Chipstream::new();
    let channel = control.play(song, 0.25).unwrap();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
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

#[test]
fn loaded_mdx_plays_pcm_from_its_named_pdx() {
    let (mut app, _, named) = app_with_sources();
    let (mdx, pdx) = pcm_test_inputs();
    named.insert_asset(Path::new("music/pcm.mdx"), mdx);
    named.insert_asset(Path::new("music/pcm.pdx"), pdx);
    let song = load(&mut app, "named://music/pcm.mdx").unwrap();
    assert_pcm_output(&song);
}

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

#[test]
fn missing_invalid_or_unsafe_pdx_references_fail_asset_loading() {
    let (mut app, _, named) = app_with_sources();
    named.insert_asset(
        Path::new("music/missing.mdx"),
        mdx(Some("missing.pdx"), false),
    );
    named.insert_asset(
        Path::new("music/invalid.mdx"),
        mdx(Some("invalid.pdx"), false),
    );
    named.insert_asset(Path::new("music/invalid.pdx"), b"bad".to_vec());
    named.insert_asset(Path::new("music/exact.mdx"), mdx(Some("exact"), false));
    named.insert_asset(Path::new("music/exact"), b"bad".to_vec());
    named.insert_asset(Path::new("music/exact.pdx"), PDX.to_vec());
    named.insert_asset(
        Path::new("music/denied.mdx"),
        mdx(Some("permission"), false),
    );
    named.insert_asset(Path::new("music/permission.pdx"), PDX.to_vec());
    named.insert_asset(Path::new("music/meta.mdx"), mdx(Some("meta"), false));
    named.insert_asset(Path::new("music/meta.pdx"), PDX.to_vec());
    named.insert_asset(Path::new("music/unsafe.mdx"), mdx(Some("../.."), false));
    named.insert_asset(Path::new("music/broken.mdx"), b"bad".to_vec());
    for (path, expected) in [
        ("named://music/missing.mdx", "PDX file"),
        ("named://music/invalid.mdx", "invalid PDX"),
        ("named://music/exact.mdx", "invalid PDX"),
        ("named://music/denied.mdx", "failed to read PDX"),
        ("named://music/meta.mdx", "failed to read PDX"),
        ("named://music/unsafe.mdx", "invalid PDX filename"),
        ("named://music/broken.mdx", "invalid MDX"),
    ] {
        let error = match load(&mut app, path) {
            Ok(_) => panic!("{path} unexpectedly loaded"),
            Err(error) => error,
        };
        assert!(error.contains(expected), "{error}");
    }
}
