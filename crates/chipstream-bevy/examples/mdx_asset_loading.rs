//! Load an MDX and its referenced PDX with Bevy's asset server.
//!
//! `cargo run -p chipstream-bevy --example mdx_asset_loading -- music/song.mdx`
//! The path is relative to Bevy's `assets/` directory, or may use a named
//! asset source. The referenced PDX must be beside the MDX.

use std::{error::Error, num::NonZeroUsize};

use bevy::asset::LoadState;
use bevy::audio::AudioPlugin;
use bevy::prelude::*;
use chipstream_bevy::{ChipSong, Chipstream, ChipstreamPlugin, NativeOutputConfig};

#[derive(Resource)]
struct PendingSong {
    path: String,
    handle: Option<Handle<ChipSong>>,
    finished: bool,
}

fn load_song(server: Res<AssetServer>, mut pending: ResMut<PendingSong>) {
    pending.handle = Some(server.load(pending.path.clone()));
}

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

fn events(audio: Res<Chipstream>) {
    loop {
        match audio.try_event() {
            Ok(Some(event)) => println!("{event:?}"),
            Ok(None) => break,
            Err(error) => {
                eprintln!("audio worker unavailable: {error}");
                break;
            }
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected an MDX asset path")?;
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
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
