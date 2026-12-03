use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use chipstream::sequencer::{Chip, Instance};
use soundlog::chip::state::Ym2151State;

use crate::effect::tests as beep;

const VGM: &[u8] = include_bytes!("../../../chipstream/assets/vgm/ym2151_a4.vgm");
const MDX: &[u8] = include_bytes!("../../../chipstream/assets/mdx/mdx_fm_loop.mdx");
const PDX: &[u8] = include_bytes!("../../../chipstream/assets/mdx/mdx_fm_loop.pdx");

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
    assert_eq!(
        control.with_sequencer(SongChannel(0), |_| Ok(())),
        Err(ControlError::QueueFull)
    );
    drop(worker);
    assert_eq!(
        control.play(&ChipSong::vgm(VGM), 1.0),
        Err(ControlError::WorkerDisconnected)
    );
}

#[test]
fn runtime_sequencer_operation_changes_chip_gain() {
    let mut mixer = Mixer::new().unwrap();
    let song = SongChannel(0);
    mixer
        .apply(Command::Start(song, ChipSong::vgm(VGM).0, 1.0))
        .unwrap();
    let mut peak = 0.0_f32;
    for _ in 0..8 {
        for sample in mixer.render().unwrap().0.frames().iter().flatten() {
            peak = peak.max(sample.abs());
        }
    }
    assert!(peak > 0.001);
    assert!(matches!(
        mixer.apply(Command::SequencerOperation(
            song,
            SequencerOperationId(0),
            Box::new(|sequencer| sequencer.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.0)),
        )),
        Ok(PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. })
    ));
    for _ in 0..8 {
        assert!(
            mixer
                .render()
                .unwrap()
                .0
                .frames()
                .iter()
                .flatten()
                .all(|sample| sample.abs() < 0.00001)
        );
    }
}

#[test]
fn runtime_operation_replaces_write_filter_for_later_key_ons() {
    use soundlog::vgm::{VgmBuilder, command::WaitSamples};

    let mut builder = VgmBuilder::new();
    builder.register_chip(Chip::Ym2151, Instance::Primary, 4_000_000);
    for _ in 0..2 {
        builder.add_chip_write(
            Instance::Primary,
            Ym2151Spec {
                register: 8,
                value: 0x78,
            },
        );
        builder.add_vgm_command(WaitSamples(4_410));
    }
    let bytes = Vec::<u8>::try_from(builder.finalize()).unwrap();
    let mut mixer = Mixer::new().unwrap();
    let song = SongChannel(0);
    let (tx, rx) = mpsc::channel();
    let first_tx = tx.clone();
    mixer
        .apply(Command::StartConfigured(
            song,
            ChipSong::vgm(bytes).0,
            1.0,
            Box::new(move |sequencer| {
                sequencer.filter_write(move |_, write: Ym2151Spec, _| {
                    if write.register == 8 {
                        first_tx.send(write.value).unwrap();
                    }
                    write
                });
                Ok(())
            }),
        ))
        .unwrap();
    mixer.render().unwrap();
    assert_eq!(rx.try_recv().unwrap(), 0x78);
    assert!(matches!(
        mixer.apply(Command::SequencerOperation(
            song,
            SequencerOperationId(0),
            Box::new(move |sequencer| {
                sequencer.filter_write(move |_, mut write: Ym2151Spec, _| {
                    if write.register == 8 {
                        write.value &= 7;
                        tx.send(write.value).unwrap();
                    }
                    write
                });
                Ok(())
            }),
        )),
        Ok(PlaybackEvent::SequencerOperationFinished { result: Ok(()), .. })
    ));
    for _ in 0..24 {
        mixer.render().unwrap();
    }
    assert_eq!(rx.try_recv().unwrap(), 0);
}

#[test]
fn configured_sequencers_can_filter_writes_before_first_render() {
    let mut muted = Mixer::new().unwrap();
    let mut baseline = Mixer::new().unwrap();
    let song = SongChannel(0);
    let writes = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&writes);
    muted
        .apply(Command::StartConfigured(
            song,
            ChipSong::vgm(VGM).0,
            1.0,
            Box::new(move |sequencer| {
                assert!(
                    sequencer
                        .chip_instances()
                        .contains(&(Chip::Ym2151, Instance::Primary))
                );
                assert_eq!(sequencer.track_state_with_voice_clocks::<Ym2151State>()?, 1);
                sequencer.on_write(move |_, _: Ym2151Spec, _, _| {
                    observed.fetch_add(1, Ordering::Relaxed);
                })?;
                sequencer.filter_write(|_, mut write: Ym2151Spec, _| {
                    if write.register == 0x08 {
                        write.value &= 7;
                    }
                    write
                });
                Ok(())
            }),
        ))
        .unwrap();
    baseline
        .apply(Command::Start(song, ChipSong::vgm(VGM).0, 1.0))
        .unwrap();
    let mut baseline_peak = 0.0_f32;
    let mut muted_peak = 0.0_f32;
    for _ in 0..16 {
        for sample in muted.render().unwrap().0.frames().iter().flatten() {
            muted_peak = muted_peak.max(sample.abs());
        }
        for sample in baseline.render().unwrap().0.frames().iter().flatten() {
            baseline_peak = baseline_peak.max(sample.abs());
        }
    }
    assert!(writes.load(Ordering::Relaxed) > 0);
    assert!(baseline_peak > 0.001);
    assert!(muted_peak < 0.00001);
}

#[test]
fn worker_reports_sequencer_operations_and_keeps_playing_after_errors() {
    let (mut control, worker) = Chipstream::new();
    let invalid = control
        .play_configured(&ChipSong::vgm(VGM), 1.0, |_| Err("setup failed".into()))
        .unwrap();
    let (info_tx, info_rx) = mpsc::channel();
    let writes = Arc::new(AtomicUsize::new(0));
    let filtered = Arc::clone(&writes);
    let mdx = control
        .play_configured(&ChipSong::mdx(MDX, Some(Arc::from(PDX))), 1.0, move |s| {
            info_tx.send(s.chip_instances())?;
            s.filter_write(move |_, write: Ym2151Spec, _| {
                filtered.fetch_add(1, Ordering::Relaxed);
                write
            });
            Ok(())
        })
        .unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || worker.run(tx));
    rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert!(matches!(
        control.try_event().unwrap(),
        Some(PlaybackEvent::Error { channel: Some(id), message }) if id == invalid && message == "setup failed"
    ));
    assert!(matches!(control.try_event().unwrap(), Some(PlaybackEvent::Started(id)) if id == mdx));
    assert!(
        info_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .contains(&(Chip::Ym2151, Instance::Primary))
    );
    assert!(writes.load(Ordering::Relaxed) > 0);

    let late = control
        .with_sequencer(mdx, |s| {
            s.on_write(|_, _: Ym2151Spec, _, _| {})?;
            Ok(())
        })
        .unwrap();
    let missing = control.with_sequencer(invalid, |_| Ok(())).unwrap();
    let good = control
        .with_sequencer(mdx, |s| {
            s.set_chip_gain(Chip::Ym2151, Instance::Primary, 0.5)
        })
        .unwrap();
    let (position_tx, position_rx) = mpsc::channel();
    let position = control
        .with_sequencer(mdx, move |s| {
            position_tx.send(s.position_frames())?;
            Ok(())
        })
        .unwrap();
    let mut completed = Vec::new();
    for _ in 0..4 {
        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        while let Some(event) = control.try_event().unwrap() {
            if let PlaybackEvent::SequencerOperationFinished {
                channel,
                operation,
                result,
            } = event
            {
                assert!(channel == mdx || channel == invalid);
                completed.push((operation, result));
            }
        }
        if completed.len() == 4 {
            break;
        }
    }
    assert_eq!(completed.len(), 4);
    assert_eq!(completed[0].0, late);
    assert!(
        completed[0]
            .1
            .as_ref()
            .unwrap_err()
            .contains("before rendering")
    );
    assert_eq!(completed[1].0, missing);
    assert!(completed[1].1.as_ref().unwrap_err().contains("not playing"));
    assert_eq!(completed[2], (good, Ok(())));
    assert_eq!(completed[3], (position, Ok(())));
    assert!(position_rx.recv_timeout(Duration::from_secs(5)).unwrap() > 0);
    drop(rx);
    handle.join().unwrap();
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
        crossfade.apply(Command::Crossfade(a, b, 0.25, 2 * CHUNK as u32, false)),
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

#[test]
fn crossfade_can_stop_outgoing_after_rounded_fade_duration() {
    let mut mixer = Mixer::new().unwrap();
    let a = SongChannel(0);
    let b = SongChannel(1);
    mixer
        .apply(Command::Start(a, ChipSong::vgm(VGM).0, 0.25))
        .unwrap();
    mixer
        .apply(Command::Start(b, ChipSong::vgm(VGM).0, 0.0))
        .unwrap();
    mixer
        .apply(Command::Crossfade(a, b, 0.25, 2 * CHUNK as u32 + 1, true))
        .unwrap();
    for _ in 0..2 {
        assert!(mixer.render().unwrap().1.is_empty());
        assert!(mixer.tracks.contains_key(&a));
    }
    let events = mixer.render().unwrap().1;
    assert!(matches!(events.as_slice(), [PlaybackEvent::Stopped(id)] if *id == a));
    assert!(!mixer.tracks.contains_key(&a));
    assert!(mixer.tracks.contains_key(&b));
}

#[test]
fn mixes_music_and_independent_effects_with_timed_writes() {
    let mut all = Mixer::new().unwrap();
    let mut music = Mixer::new().unwrap();
    let mut first = Mixer::new().unwrap();
    let mut second = Mixer::new().unwrap();
    let song = SongChannel(0);
    let a = EffectChannel(0);
    let b = EffectChannel(1);
    for mixer in [&mut all, &mut music] {
        mixer
            .apply(Command::Start(song, ChipSong::vgm(VGM).0, 0.25))
            .unwrap();
    }
    for (id, mixer) in [(a, &mut first), (b, &mut second)] {
        all.apply(Command::StartEffect(id, 0.25)).unwrap();
        mixer.apply(Command::StartEffect(id, 0.25)).unwrap();
    }
    let delayed: Vec<_> = beep::beep(0x51)
        .into_iter()
        .map(|(offset, write)| (offset + 64, write))
        .collect();
    for mixer in [&mut all, &mut first] {
        mixer
            .apply(Command::EffectWrites(a, beep::beep(0x4a)))
            .unwrap();
    }
    for mixer in [&mut all, &mut second] {
        mixer
            .apply(Command::EffectWrites(b, delayed.clone()))
            .unwrap();
    }
    let mut peaks = [0.0_f32; 2];
    for block_index in 0..12 {
        let mixed = all.render().unwrap().0;
        let music = music.render().unwrap().0;
        let first = first.render().unwrap().0;
        let second = second.render().unwrap().0;
        if block_index == 0 {
            assert!(second.frames()[..64].iter().all(|f| *f == [0.0; 2]));
        }
        for (((mixed, music), a), b) in mixed
            .frames()
            .iter()
            .zip(music.frames())
            .zip(first.frames())
            .zip(second.frames())
        {
            for side in 0..2 {
                peaks[0] = peaks[0].max(a[side].abs());
                peaks[1] = peaks[1].max(b[side].abs());
                assert!((mixed[side] - music[side] - a[side] - b[side]).abs() < 1e-6);
            }
        }
    }
    assert!(peaks.iter().all(|peak| *peak > 0.001));
    assert!(
        matches!(all.apply(Command::EffectGain(a, 0.0, 0)), Ok(PlaybackEvent::EffectGainChanged(id)) if id == a)
    );
    assert!(
        matches!(all.apply(Command::StopEffect(b)), Ok(PlaybackEvent::EffectStopped(id)) if id == b)
    );
    let muted = all.render().unwrap().0;
    let music = music.render().unwrap().0;
    assert_eq!(muted.frames(), music.frames());
    assert!(all.apply(Command::EffectWrites(b, Vec::new())).is_err());
}

#[test]
fn effect_commands_report_results_and_unknown_channels_without_stopping_worker() {
    let (mut control, worker) = Chipstream::new();
    assert_eq!(
        control.create_ym2151(f32::NAN),
        Err(ControlError::InvalidGain)
    );
    let effect = control.create_ym2151(0.25).unwrap();
    control.write_ym2151(effect, beep::beep(0x4a)).unwrap();
    control.stop_effect(effect).unwrap();
    control.write_ym2151(effect, Vec::new()).unwrap();
    let other = control.create_ym2151(0.25).unwrap();
    control.replace_ym2151(other, beep::beep(0x51)).unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || worker.run(tx));
    let block = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert!(
        block
            .frames()
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.001)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStarted(id)) if id == effect)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectWritesScheduled(id)) if id == effect)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStopped(id)) if id == effect)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectError { channel, .. }) if channel == effect)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectStarted(id)) if id == other)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::EffectWritesScheduled(id)) if id == other)
    );
    drop(rx);
    handle.join().unwrap();
}

#[test]
fn worker_populates_metrics_consumed_by_the_output_decoder() {
    use crate::output::MixerDecoder;
    use std::time::Instant;

    let (mut control, worker) = Chipstream::new();
    control.play(&ChipSong::vgm(VGM), 0.25).unwrap();
    let metrics = worker.metrics();
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || worker.run(tx));
    let mut decoder = MixerDecoder::new(rx, Arc::clone(&metrics));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !metrics.snapshot().started {
        assert!(
            Instant::now() < deadline,
            "decoder did not receive worker PCM"
        );
        assert!(decoder.next().is_some());
        assert!(decoder.next().is_some());
        thread::sleep(Duration::from_millis(1));
    }
    let snapshot = metrics.snapshot();
    assert!(snapshot.consumed > 0);
    assert!(snapshot.generated.wrapping_sub(snapshot.consumed) <= 3 * CHUNK as u32);
    drop(decoder);
    handle.join().unwrap();
}

#[test]
fn crossfade_and_stop_is_queued_and_reports_completion() {
    let (mut control, worker) = Chipstream::new();
    let outgoing = control.play(&ChipSong::vgm(VGM), 0.25).unwrap();
    let incoming = control.play(&ChipSong::vgm(VGM), 0.0).unwrap();
    control
        .crossfade_and_stop(outgoing, incoming, 0.25, CHUNK as u32 + 1)
        .unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || worker.run(tx));
    rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::Started(id)) if id == outgoing)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::Started(id)) if id == incoming)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::CrossfadeStarted { outgoing: a, incoming: b }) if a == outgoing && b == incoming)
    );
    assert!(
        matches!(control.try_event().unwrap(), Some(PlaybackEvent::Stopped(id)) if id == outgoing)
    );
    drop(rx);
    handle.join().unwrap();
}

#[test]
fn retrigger_replaces_pending_key_off_without_resetting_chip() {
    let mut actual = Mixer::new().unwrap();
    let mut expected = Mixer::new().unwrap();
    let id = EffectChannel(0);
    for mixer in [&mut actual, &mut expected] {
        mixer.apply(Command::StartEffect(id, 0.25)).unwrap();
    }
    let original = beep::beep(0x4a);
    actual
        .apply(Command::EffectWrites(id, original.clone()))
        .unwrap();
    expected
        .apply(Command::EffectWrites(
            id,
            original
                .into_iter()
                .filter(|(offset, _)| *offset == 0)
                .collect(),
        ))
        .unwrap();
    assert_eq!(
        actual.render().unwrap().0.frames(),
        expected.render().unwrap().0.frames()
    );
    actual
        .apply(Command::ReplaceEffectWrites(id, beep::beep(0x51)))
        .unwrap();
    expected
        .apply(Command::EffectWrites(id, beep::beep(0x51)))
        .unwrap();
    for _ in 0..20 {
        assert_eq!(
            actual.render().unwrap().0.frames(),
            expected.render().unwrap().0.frames()
        );
    }
}
