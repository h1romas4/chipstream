use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rtrb::Consumer;

use crate::output::StreamMetrics;

pub(crate) struct WebDecoder {
    frames: Consumer<[f32; 2]>,
    metrics: Arc<StreamMetrics>,
    worker_stopped: Arc<AtomicBool>,
}

impl WebDecoder {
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

    pub fn fill(&mut self, output: &mut [f32]) {
        output.fill(0.0);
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
    use super::*;
    use rtrb::RingBuffer;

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
