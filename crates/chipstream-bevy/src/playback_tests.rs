use super::*;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const VGM: &[u8] = include_bytes!("../../chipstream/assets/vgm/ym2151_a4.vgm");
const MDX: &[u8] = include_bytes!("../../chipstream/assets/mdx/mdx_fm_loop.mdx");
const PDX: &[u8] = include_bytes!("../../chipstream/assets/mdx/mdx_fm_loop.pdx");

#[test]
fn renders_vgm_and_mdx_and_controls_independent_channels() {
    let mut mixer = Mixer::new().unwrap();
    let vgm = SongChannel(0);
    let mdx = SongChannel(1);
    assert!(matches!(
        mixer.apply(Command::Start(vgm, ChipSong::vgm(VGM).0, 0.25)),
        Ok(PlaybackEvent::Started(id)) if id == vgm
    ));
    assert!(matches!(
        mixer.apply(Command::Start(mdx, ChipSong::mdx(MDX, Some(Arc::from(PDX))).0, 0.25)),
        Ok(PlaybackEvent::Started(id)) if id == mdx
    ));
    assert!(mixer.tracks.contains_key(&mdx));
    assert!(mixer.tracks.contains_key(&vgm));
    let mut peak = 0.0_f32;
    for _ in 0..16 {
        let (block, events) = mixer.render().unwrap();
        assert!(
            events
                .iter()
                .all(|event| matches!(event, PlaybackEvent::Finished(_))),
            "unexpected playback event: {events:?}"
        );
        for sample in block.frames().iter().flatten() {
            peak = peak.max(sample.abs());
        }
    }
    assert!(peak > 0.001);
    assert!(matches!(
        mixer.apply(Command::Gain(vgm, 0.0, CHUNK as u32)),
        Ok(PlaybackEvent::GainChanged(id)) if id == vgm
    ));
    mixer.render().unwrap();
    assert!(matches!(
        mixer.apply(Command::Stop(vgm)),
        Ok(PlaybackEvent::Stopped(id)) if id == vgm
    ));
    assert!(mixer.apply(Command::Stop(vgm)).is_err());
}

#[test]
fn worker_reports_bad_song_and_continues_playing() {
    let (mut control, worker) = Chipstream::new();
    assert_eq!(
        control.play(&ChipSong::vgm(VGM), f32::NAN),
        Err(ControlError::InvalidGain)
    );
    let bad = control.play(&ChipSong::vgm(&b"bad"[..]), 0.5).unwrap();
    let good = control.play(&ChipSong::vgm(VGM), 0.5).unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || worker.run(tx));
    rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert!(matches!(
        control.try_event().unwrap(),
        Some(PlaybackEvent::Error { channel: Some(id), .. }) if id == bad
    ));
    assert!(matches!(
        control.try_event().unwrap(),
        Some(PlaybackEvent::Started(id)) if id == good
    ));
    drop(rx);
    handle.join().unwrap();
}

#[test]
fn command_queue_reports_full_and_disconnect() {
    let (mut control, worker) = Chipstream::new();
    for _ in 0..32 {
        control.play(&ChipSong::vgm(VGM), 1.0).unwrap();
    }
    assert_eq!(
        control.play(&ChipSong::vgm(VGM), 1.0),
        Err(ControlError::QueueFull)
    );
    drop(worker);
    assert_eq!(
        control.play(&ChipSong::vgm(VGM), 1.0),
        Err(ControlError::WorkerDisconnected)
    );
}

#[test]
fn crossfade_changes_both_gains_at_the_same_frame() {
    let mut crossfade = Mixer::new().unwrap();
    let mut baseline = Mixer::new().unwrap();
    let a = SongChannel(0);
    let b = SongChannel(1);
    crossfade
        .apply(Command::Start(a, ChipSong::vgm(VGM).0, 0.25))
        .unwrap();
    crossfade
        .apply(Command::Start(b, ChipSong::vgm(VGM).0, 0.0))
        .unwrap();
    baseline
        .apply(Command::Start(a, ChipSong::vgm(VGM).0, 0.25))
        .unwrap();
    assert!(matches!(
        crossfade.apply(Command::Crossfade(a, b, 0.25, 2 * CHUNK as u32)),
        Ok(PlaybackEvent::CrossfadeStarted { outgoing, incoming }) if outgoing == a && incoming == b
    ));
    for _ in 0..3 {
        let actual = crossfade.render().unwrap().0;
        let expected = baseline.render().unwrap().0;
        for (a, b) in actual.frames().iter().zip(expected.frames()) {
            assert!((a[0] - b[0]).abs() < 1e-6);
            assert!((a[1] - b[1]).abs() < 1e-6);
        }
    }
}
