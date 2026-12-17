//! Load an MDX and its referenced PDX with Bevy's asset server.
//!
//! `cargo run --release -p chipstream-bevy --features mdx --example mdx_asset_loading -- music/song.mdx`
//! The path is relative to Bevy's `assets/` directory, or may use a named
//! asset source. The referenced PDX must be beside the MDX.

use std::{error::Error, num::NonZeroUsize};

use bevy::asset::LoadState;
use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin, NativeOutputConfig, PlaybackEvent};

/// Load an MDX asset and play it after Bevy resolves its PDX dependency.
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected an MDX asset path")?;
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    // Install the asset and audio plugins before registering the MDX loader.
    App::new()
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        // A larger queue reduces underruns, at the cost of control latency.
        .insert_resource(NativeOutputConfig {
            buffer_blocks: NonZeroUsize::new(16).expect("16 is nonzero"),
        })
        .add_plugins(ChipstreamPlugin)
        .insert_resource(PendingSong {
            path,
            handle: None,
            finished: false,
        })
        .add_systems(Startup, load_song)
        .add_systems(Update, (play_when_loaded, events))
        .run();
    Ok(())
}

/// Tracks an asynchronous MDX load until playback is queued or loading fails.
#[derive(Resource)]
struct PendingSong {
    /// Path within Bevy's asset source.
    path: String,
    /// Handle returned when the load is requested.
    handle: Option<Handle<ChipSong>>,
    /// Whether this example has handled the load result.
    finished: bool,
}

/// Request the MDX asset; its loader resolves the referenced PDX as needed.
fn load_song(server: Res<AssetServer>, mut pending: ResMut<PendingSong>) {
    // AssetServer returns immediately while the file is loaded in the background.
    pending.handle = Some(server.load(pending.path.clone()));
}

/// Queue playback once loading succeeds, or report a load failure.
fn play_when_loaded(
    server: Res<AssetServer>,
    songs: Res<Assets<ChipSong>>,
    mut audio: ResMut<Chipstream>,
    mut pending: ResMut<PendingSong>,
) {
    if pending.finished {
        return;
    }
    let Some(handle) = &pending.handle else {
        return;
    };
    if let Some(song) = songs.get(handle) {
        // The returned channel identifies a queued song instance.
        match audio.play(song, 0.25) {
            Ok(channel) => println!("queued song {channel:?}"),
            Err(error) => eprintln!("could not queue song: {error}"),
        }
        pending.finished = true;
    } else if let Some(LoadState::Failed(error)) = server.get_load_state(handle.id()) {
        eprintln!("could not load MDX: {error}");
        pending.finished = true;
    }
}

/// Print asynchronous playback results and errors.
fn events(mut events: MessageReader<PlaybackEvent>) {
    for event in events.read() {
        println!("{event:?}");
    }
}
