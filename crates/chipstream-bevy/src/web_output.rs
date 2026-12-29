//! AudioWorklet PCM decoding and underrun accounting.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rtrb::Consumer;

use crate::output::StreamMetrics;

/// Fills browser output buffers from the render worker's stereo queue.
pub(crate) struct WebDecoder {
    /// Lock-free queue of rendered stereo frames.
    frames: Consumer<[f32; 2]>,
    /// Shared output and underrun counters.
    metrics: Arc<StreamMetrics>,
    /// Flag set when the producer has disconnected.
    worker_stopped: Arc<AtomicBool>,
}

impl WebDecoder {
    /// Create a decoder for a worker queue and its shared state.
    pub fn new(
        frames: Consumer<[f32; 2]>,
        metrics: Arc<StreamMetrics>,
        worker_stopped: Arc<AtomicBool>,
    ) -> Self {
        Self {
            frames,
            metrics,
            worker_stopped,
        }
    }

    /// Fill interleaved stereo output, substituting silence on underrun.
    pub fn fill(&mut self, output: &mut [f32]) {
        output.fill(0.0);
        if self.metrics.is_paused() {
            if self.frames.is_abandoned() {
                self.worker_stopped.store(true, Ordering::Release);
            }
            return;
        }
        let mut consumed = 0;
        let mut underruns = 0;
        for frame in output.chunks_exact_mut(2) {
            match self.frames.pop() {
                Ok([left, right]) => {
                    frame[0] = left;
                    frame[1] = right;
                    consumed += 1;
                }
                Err(_) => {
                    underruns += 1;
                    if self.frames.is_abandoned() {
                        self.worker_stopped.store(true, Ordering::Release);
                    }
                }
            }
        }
        self.metrics.record_output(consumed, underruns);
    }
}

#[cfg(test)]
mod tests {
    //! Browser output decoder and underrun tests.

    use super::*;
    use rtrb::RingBuffer;

    #[test]
    fn pause_preserves_queued_pcm_without_starting_clock_or_counting_underruns() {
        let (mut producer, consumer) = RingBuffer::new(1);
        let metrics = Arc::new(StreamMetrics::default());
        let control = crate::OutputControl(metrics.clone());
        let stopped = Arc::new(AtomicBool::new(false));
        let mut decoder = WebDecoder::new(consumer, metrics.clone(), stopped.clone());
        producer.push([0.25, -0.5]).unwrap();
        control.pause();
        let mut output = [1.0; 4];
        decoder.fill(&mut output);
        assert_eq!(output, [0.0; 4]);
        assert!(!metrics.snapshot().started);
        assert_eq!(metrics.snapshot().underruns, 0);
        assert_eq!(metrics.consumed(), 0);
        control.resume();
        decoder.fill(&mut output[..2]);
        assert_eq!(output[..2], [0.25, -0.5]);
        assert_eq!(metrics.consumed(), 1);
        control.pause();
        drop(producer);
        decoder.fill(&mut output);
        assert!(stopped.load(Ordering::Acquire));
        assert_eq!(metrics.snapshot().underruns, 0);
    }

    #[test]
    fn consumes_stereo_frames_and_reports_underrun_and_worker_exit() {
        let (mut producer, consumer) = RingBuffer::new(4);
        let metrics = Arc::new(StreamMetrics::default());
        let stopped = Arc::new(AtomicBool::new(false));
        let mut decoder = WebDecoder::new(consumer, metrics.clone(), stopped.clone());
        producer.push([0.25, -0.5]).unwrap();
        let mut output = [1.0; 6];
        decoder.fill(&mut output);
        assert_eq!(output, [0.25, -0.5, 0.0, 0.0, 0.0, 0.0]);
        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.consumed, 1);
        assert_eq!(snapshot.underruns, 2);
        assert!(snapshot.started);
        assert!(!stopped.load(Ordering::Acquire));

        drop(producer);
        decoder.fill(&mut output);
        assert!(stopped.load(Ordering::Acquire));
        assert_eq!(metrics.snapshot().underruns, 5);
    }
}
