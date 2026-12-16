#![cfg(feature = "mdx")]

use std::path::Path;
use std::time::{Duration, Instant};

use bevy::asset::{
    AssetApp, AssetPlugin, LoadState,
    io::{
        AssetReader, AssetReaderError, AssetSourceBuilder, PathStream, Reader,
        memory::{Dir, MemoryAssetReader},
    },
};
use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{ChipSong, ChipstreamPlugin};
use soundlog::mdx::command::MdxVolumeUp;
use soundlog::mdx::document::MdxBuilder;

const PDX: &[u8] = include_bytes!("../../chipstream/assets/mdx/mdx_fm_loop.pdx");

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

fn mdx(name: &str) -> Vec<u8> {
    let mut builder = MdxBuilder::new();
    builder
        .set_pdx_name(Some(name))
        .add_mdx_command(0, MdxVolumeUp);
    builder.finalize().unwrap().to_bytes().unwrap()
}

#[test]
fn missing_invalid_or_unsafe_pdx_references_fail_asset_loading() {
    let named = Dir::default();
    let named_reader = named.clone();
    let mut app = App::new();
    app.register_asset_source(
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
    .add_plugins(ChipstreamPlugin);
    app.finish();
    app.cleanup();

    named.insert_asset(Path::new("music/missing.mdx"), mdx("missing.pdx"));
    named.insert_asset(Path::new("music/invalid.mdx"), mdx("invalid.pdx"));
    named.insert_asset(Path::new("music/invalid.pdx"), b"bad".to_vec());
    named.insert_asset(Path::new("music/exact.mdx"), mdx("exact"));
    named.insert_asset(Path::new("music/exact"), b"bad".to_vec());
    named.insert_asset(Path::new("music/exact.pdx"), PDX.to_vec());
    named.insert_asset(Path::new("music/denied.mdx"), mdx("permission"));
    named.insert_asset(Path::new("music/permission.pdx"), PDX.to_vec());
    named.insert_asset(Path::new("music/meta.mdx"), mdx("meta"));
    named.insert_asset(Path::new("music/meta.pdx"), PDX.to_vec());
    named.insert_asset(Path::new("music/unsafe.mdx"), mdx("../.."));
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
        let handle: Handle<ChipSong> = app.world().resource::<AssetServer>().load(path);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.update();
            assert!(
                app.world()
                    .resource::<Assets<ChipSong>>()
                    .get(&handle)
                    .is_none(),
                "{path} unexpectedly loaded"
            );
            if let Some(LoadState::Failed(error)) = app
                .world()
                .resource::<AssetServer>()
                .get_load_state(handle.id())
            {
                assert!(error.to_string().contains(expected), "{error}");
                break;
            }
            assert!(Instant::now() < deadline, "asset did not load: {path}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
