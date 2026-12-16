//! Browser AudioWorklet lifecycle and render-worker integration.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender};
use rtrb::{Consumer, RingBuffer};
use web_time::{Duration, Instant};

use crate::output::StreamMetrics;
use crate::playback::Worker;
use crate::web_output::WebDecoder;
use crate::{CHUNK, RATE};

/// Main-thread state shared by clones of the browser output handle.
struct WebAudioState {
    /// PCM consumer awaiting attachment to an output stream.
    frames: Option<Consumer<[f32; 2]>>,
    /// Counters shared with the worker and decoder.
    metrics: Option<Arc<StreamMetrics>>,
    /// Active AudioWorklet stream, if started.
    stream: Option<cpal::Stream>,
    /// Receiver for asynchronous output failures.
    errors: Receiver<String>,
    /// Sender captured by the AudioWorklet error callback.
    error_sender: Sender<String>,
    /// Flag indicating that the render producer disconnected.
    worker_stopped: Arc<AtomicBool>,
    /// Whether the worker stop has already been reported.
    worker_stop_reported: bool,
    /// Shutdown flag shared with the render worker.
    shutdown: Option<Arc<AtomicBool>>,
    /// Previous generated and requested frame counts for stall detection.
    last_progress: Option<(u32, u32)>,
    /// Time at which output requests stopped receiving new frames.
    stalled_since: Option<Instant>,
    /// Whether the current stall has already been reported.
    stall_reported: bool,
    /// Whether a plugin has attached its worker.
    attached: bool,
    /// Whether this handle has been permanently shut down.
    closed: bool,
}

/// Main-thread handle for the browser's AudioWorklet output.
///
/// Insert a clone as a non-send resource before adding `ChipstreamPlugin`.
/// Call `start` directly from a browser user-gesture handler and retain this
/// handle for as long as playback is needed.
#[derive(Clone)]
pub struct WebAudio(
    /// State shared by handles on the browser main thread.
    Rc<RefCell<WebAudioState>>,
);

impl Default for WebAudio {
    /// Create an unattached browser output handle.
    fn default() -> Self {
        Self::new()
    }
}

impl WebAudio {
    /// Create an output handle. The plugin attaches its render worker to it.
    pub fn new() -> Self {
        let (error_sender, errors) = crossbeam_channel::unbounded();
        Self(Rc::new(RefCell::new(WebAudioState {
            frames: None,
            metrics: None,
            stream: None,
            errors,
            error_sender,
            worker_stopped: Arc::new(AtomicBool::new(false)),
            worker_stop_reported: false,
            shutdown: None,
            last_progress: None,
            stalled_since: None,
            stall_reported: false,
            attached: false,
            closed: false,
        })))
    }

    /// Start the render worker and attach its PCM queue to this handle.
    pub(crate) fn attach(&self, worker: Worker, metrics: Arc<StreamMetrics>) -> Result<(), String> {
        let mut state = self.0.borrow_mut();
        if state.attached || state.closed {
            return Err("WebAudio is already attached or shut down".into());
        }
        let (producer, consumer) = RingBuffer::new(CHUNK * 4);
        let shutdown = worker.shutdown_flag();
        wasm_thread::Builder::new()
            .name("chipstream-render".into())
            .spawn(move || worker.run_web(producer))
            .map_err(|error| format!("cannot start render worker: {error}"))?;
        state.frames = Some(consumer);
        state.metrics = Some(metrics);
        state.shutdown = Some(shutdown);
        state.attached = true;
        Ok(())
    }

    /// Start or resume output. Call this inside a browser user-gesture handler.
    ///
    /// Worklet initialization is asynchronous; also drain [`Self::try_error`].
    pub fn start(&self) -> Result<(), String> {
        let mut state = self.0.borrow_mut();
        if state.closed {
            return Err("WebAudio is shut down and cannot be restarted".into());
        }
        if let Some(stream) = &state.stream {
            return stream.play().map_err(|error| error.to_string());
        }
        if !state.attached {
            return Err("WebAudio is not attached to ChipstreamPlugin".into());
        }
        if state.frames.is_none() {
            return Err("WebAudio output has stopped and cannot be restarted".into());
        }
        let host = cpal::host_from_id(cpal::HostId::AudioWorklet)
            .map_err(|error| format!("AudioWorklet unavailable: {error}"))?;
        let device = host
            .default_output_device()
            .ok_or("no AudioWorklet output device available")?;
        let mut config: cpal::StreamConfig = device
            .default_output_config()
            .map_err(|error| format!("cannot get output configuration: {error}"))?
            .into();
        config.channels = 2;
        config.sample_rate = RATE;

        let frames = state.frames.take().expect("checked above");
        let metrics = state
            .metrics
            .as_ref()
            .expect("attached with metrics")
            .clone();
        let mut decoder = WebDecoder::new(frames, metrics, state.worker_stopped.clone());
        let errors = state.error_sender.clone();
        let stream = device
            .build_output_stream(
                config,
                move |output: &mut [f32], _| decoder.fill(output),
                move |error| {
                    let _ = errors.send(format!("AudioWorklet error: {error}"));
                },
                None,
            )
            .map_err(|error| {
                state
                    .shutdown
                    .as_ref()
                    .unwrap()
                    .store(true, Ordering::Release);
                state.closed = true;
                format!("cannot create AudioWorklet stream: {error}")
            })?;
        if let Err(error) = stream.play() {
            state
                .shutdown
                .as_ref()
                .unwrap()
                .store(true, Ordering::Release);
            state.closed = true;
            return Err(format!("cannot start AudioWorklet stream: {error}"));
        }
        state.stream = Some(stream);
        Ok(())
    }

    /// Pause output without discarding queued audio.
    pub fn pause(&self) -> Result<(), String> {
        let state = self.0.borrow();
        state
            .stream
            .as_ref()
            .ok_or("WebAudio has not started")?
            .pause()
            .map_err(|error| format!("cannot pause AudioWorklet stream: {error}"))
    }

    /// Permanently stop this output and its render worker without blocking.
    ///
    /// Create a new application and handle to start again.
    pub fn shutdown(&self) {
        let mut state = self.0.borrow_mut();
        if let Some(shutdown) = &state.shutdown {
            shutdown.store(true, Ordering::Release);
        }
        state.worker_stop_reported = true;
        state.closed = true;
        state.frames.take();
        state.stream.take();
    }

    /// Take an asynchronous worklet or render-worker failure, if any.
    pub fn try_error(&self) -> Option<String> {
        let mut state = self.0.borrow_mut();
        if let Ok(error) = state.errors.try_recv() {
            return Some(error);
        }
        if state.worker_stopped.load(Ordering::Acquire) && !state.worker_stop_reported {
            state.worker_stop_reported = true;
            return Some("chipstream render worker stopped".into());
        }
        if state.stream.is_some() {
            let snapshot = state
                .metrics
                .as_ref()
                .expect("attached with metrics")
                .snapshot();
            let progress = (
                snapshot.generated,
                snapshot.consumed.wrapping_add(snapshot.underruns),
            );
            if let Some((generated, requested)) = state.last_progress {
                if generated != progress.0 || requested == progress.1 {
                    state.stalled_since = None;
                    state.stall_reported = false;
                } else if let Some(since) = state.stalled_since {
                    if since.elapsed() >= Duration::from_secs(5) && !state.stall_reported {
                        state.stall_reported = true;
                        return Some("chipstream render worker has stopped producing audio".into());
                    }
                } else {
                    state.stalled_since = Some(Instant::now());
                }
            }
            state.last_progress = Some(progress);
        }
        None
    }
}
