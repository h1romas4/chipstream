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

const PDX: &[u8] = include_bytes!("../../../chipstream/assets/mdx/mdx_fm_loop.pdx");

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
        assert!(matches!(song.0, SongData::Mdx { pdx: Some(bytes), .. } if bytes.as_ref() == PDX));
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
