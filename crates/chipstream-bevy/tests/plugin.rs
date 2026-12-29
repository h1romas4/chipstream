use bevy::asset::AssetPlugin;
use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin, OutputControl, PlaybackClock};
use std::time::{Duration, Instant};

#[test]
fn plugin_registers_vgm_loader_and_audio_controls() {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin {
            file_path: format!("{}/assets", env!("CARGO_MANIFEST_DIR")),
            ..Default::default()
        },
        AudioPlugin::default(),
    ))
    .add_plugins(ChipstreamPlugin);
    app.finish();
    app.cleanup();
    assert!(!app.world().resource::<PlaybackClock>().sync_enabled());
    assert!(!app.world().resource::<OutputControl>().is_paused());
    let server = app.world().resource::<AssetServer>();
    for extension in ["mdx", "MDX"] {
        let loader = bevy::tasks::block_on(server.get_asset_loader_with_extension(extension));
        assert_eq!(loader.is_ok(), cfg!(feature = "mdx"));
    }
    let handle: Handle<ChipSong> = app
        .world()
        .resource::<AssetServer>()
        .load("vgm/ym2151_a4.vgm");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.update();
        if app
            .world()
            .resource::<Assets<ChipSong>>()
            .get(&handle)
            .is_some()
        {
            break;
        }
        assert!(Instant::now() < deadline, "VGM asset did not load");
        std::thread::sleep(Duration::from_millis(5));
    }
    let song = app
        .world()
        .resource::<Assets<ChipSong>>()
        .get(&handle)
        .unwrap()
        .clone();
    assert!(
        app.world_mut()
            .resource_mut::<Chipstream>()
            .play(&song, 0.25)
            .is_ok()
    );
    let mut query = app.world_mut().query::<&PlaybackSettings>();
    assert_eq!(query.iter(app.world()).count(), 1);
}
