//! Stream one VGM through a bounded PCM queue.
//!
//! Run with `cargo run -p chipstream-bevy --example streaming -- song.vgm`.
//! Add `--render-only` to drain the worker without an audio device.
//!
//! This is an experiment, not a real-time-safe or synchronized audio engine:
//! the standard channel and block destruction have no real-time guarantees.
//! Underruns insert silence and delay the song; no game-clock correction is
//! performed. Device buffering adds latency beyond the queue.

use std::error::Error;
use std::fs;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use bevy::audio::{AddAudioSource, AudioPlugin, ChannelCount, SampleRate, Source};
use bevy::prelude::*;
use bevy::reflect::TypePath;
use chipstream::audio::StereoBlock;
use chipstream::sequencer::VgmSequencer;

const RATE: u32 = 48_000;
const CHUNK: usize = 256;
const QUEUE_BLOCKS: usize = 4;

type RenderResult = Result<StereoBlock, String>;

#[derive(Asset, TypePath)]
struct StreamingAudio(Arc<[u8]>);

#[derive(Resource)]
struct Song(Arc<[u8]>);

fn render_worker(data: Arc<[u8]>, sender: SyncSender<RenderResult>) {
    let result = (|| {
        let mut sequencer =
            VgmSequencer::from_vgm(data.as_ref().to_vec(), RATE, CHUNK, Default::default())
                .map_err(|error| error.to_string())?;
        while let Some(block) = sequencer.render().map_err(|error| error.to_string())? {
            if sender.send(Ok(block)).is_err() {
                return Ok(());
            }
        }
        Ok::<(), String>(())
    })();
    if let Err(error) = result {
        eprintln!("VGM streaming failed: {error}");
        let _ = sender.send(Err(error));
    }
}

fn spawn_worker(data: Arc<[u8]>) -> std::io::Result<(Receiver<RenderResult>, JoinHandle<()>)> {
    let (sender, receiver) = mpsc::sync_channel(QUEUE_BLOCKS);
    let handle = thread::Builder::new()
        .name("vgm-render".into())
        .spawn(move || render_worker(data, sender))?;
    Ok((receiver, handle))
}

struct StreamingDecoder {
    receiver: Receiver<RenderResult>,
    block: Option<StereoBlock>,
    frame: usize,
    right: Option<f32>,
    finished: bool,
}

impl StreamingDecoder {
    fn new(receiver: Receiver<RenderResult>) -> Self {
        Self {
            receiver,
            block: None,
            frame: 0,
            right: None,
            finished: false,
        }
    }
}

impl Iterator for StreamingDecoder {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(right) = self.right.take() {
            return Some(right);
        }
        if self.finished {
            return None;
        }
        loop {
            if let Some(block) = &self.block
                && let Some(&[left, right]) = block.frames().get(self.frame)
            {
                self.frame += 1;
                self.right = Some(right);
                return Some(left);
            }
            self.block = None;
            self.frame = 0;
            match self.receiver.try_recv() {
                Ok(Ok(block)) => self.block = Some(block),
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                    self.finished = true;
                    return None;
                }
                Err(TryRecvError::Empty) => {
                    self.right = Some(0.0);
                    return Some(0.0);
                }
            }
        }
    }
}

impl Source for StreamingDecoder {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }

    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(RATE).unwrap()
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

impl Decodable for StreamingAudio {
    type Decoder = StreamingDecoder;

    fn decoder(&self) -> Self::Decoder {
        let (receiver, _) =
            spawn_worker(Arc::clone(&self.0)).expect("failed to spawn VGM render worker");
        StreamingDecoder::new(receiver)
    }
}

fn setup(mut commands: Commands, mut assets: ResMut<Assets<StreamingAudio>>, song: Res<Song>) {
    commands.spawn((
        AudioPlayer(assets.add(StreamingAudio(Arc::clone(&song.0)))),
        PlaybackSettings::DESPAWN,
    ));
}

fn render_only(data: Arc<[u8]>) -> Result<(), Box<dyn Error>> {
    let (receiver, worker) = spawn_worker(data)?;
    let mut frames = 0_usize;
    let mut peak = 0.0_f32;
    for result in receiver {
        let block = result?;
        frames += block.frames().len();
        for sample in block.frames().iter().flatten() {
            peak = peak.max(sample.abs());
        }
    }
    worker.join().map_err(|_| "VGM render worker panicked")?;
    println!("Rendered {frames} stereo frames, peak {peak:.4}");
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("expected VGM path")?;
    let render_only_mode = match args.next().as_deref() {
        None => false,
        Some("--render-only") => true,
        Some(_) => return Err("expected --render-only or no second argument".into()),
    };
    if args.next().is_some() {
        return Err("unexpected extra argument".into());
    }
    let data: Arc<[u8]> = fs::read(path)?.into();
    if render_only_mode {
        return render_only(data);
    }
    App::new()
        .add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            AudioPlugin::default(),
        ))
        .add_audio_source::<StreamingAudio>()
        .insert_resource(Song(data))
        .add_systems(Startup, setup)
        .run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chipstream::chip::SampleRate as ChipSampleRate;

    const VGM: &[u8] = include_bytes!("../../chipstream/assets/vgm/ym2151_a4.vgm");

    #[test]
    fn decoder_keeps_silent_underruns_and_blocks_stereo_aligned() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut decoder = StreamingDecoder::new(receiver);
        assert_eq!(decoder.next(), Some(0.0));
        let block =
            StereoBlock::new(ChipSampleRate::from_hz(RATE), vec![[1.0, 2.0], [3.0, 4.0]]).unwrap();
        sender.send(Ok(block)).unwrap();
        assert_eq!(decoder.next(), Some(0.0));
        drop(sender);
        assert_eq!(
            decoder.by_ref().collect::<Vec<_>>(),
            vec![1.0, 2.0, 3.0, 4.0]
        );
        assert_eq!(decoder.next(), None);
    }

    #[test]
    fn decoder_ends_on_worker_error_after_queued_audio() {
        let (sender, receiver) = mpsc::sync_channel(2);
        let block = StereoBlock::new(ChipSampleRate::from_hz(RATE), vec![[0.5, 0.25]]).unwrap();
        sender.send(Ok(block)).unwrap();
        sender.send(Err("test error".into())).unwrap();
        let mut decoder = StreamingDecoder::new(receiver);
        assert_eq!(decoder.next(), Some(0.5));
        assert_eq!(decoder.next(), Some(0.25));
        assert_eq!(decoder.next(), None);
        assert_eq!(decoder.next(), None);
    }

    #[test]
    fn worker_stream_matches_direct_render_and_stops_when_dropped() {
        let (receiver, worker) = spawn_worker(Arc::from(VGM)).unwrap();
        let mut sequencer = VgmSequencer::from_vgm(VGM, RATE, CHUNK, Default::default()).unwrap();
        while let Some(expected) = sequencer.render().unwrap() {
            let actual = receiver.recv().unwrap().unwrap();
            assert_eq!(actual, expected);
        }
        assert!(receiver.recv().is_err());
        worker.join().unwrap();

        let (receiver, worker) = spawn_worker(Arc::from(VGM)).unwrap();
        drop(receiver);
        worker.join().unwrap();
    }

    #[test]
    fn worker_reports_invalid_input() {
        let (receiver, worker) = spawn_worker(Arc::from(&b"invalid"[..])).unwrap();
        assert!(receiver.recv().unwrap().is_err());
        assert!(receiver.recv().is_err());
        worker.join().unwrap();
    }
}
