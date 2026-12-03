use std::time::Duration;

use super::decoder::{RATE, StreamSnapshot};

/// Compares game elapsed time with PCM delivered to the decoder.
///
/// The counters wrap at `u32::MAX`. Differences are meaningful while drift
/// stays within half that range. This does not observe device playback.
#[derive(Default)]
pub struct ClockObserver {
    last_game_time: Option<Duration>,
    origin_consumed: u32,
    expected: u32,
    fraction: f32,
}

#[derive(Debug)]
pub struct Observation {
    pub game_frames: u32,
    pub source_frames: u32,
    pub drift_frames: i32,
    pub rendered_ahead: u32,
    pub underrun_frames: u32,
}

/// Experimental proportional correction based on decoder, not device, time.
#[derive(Default)]
pub struct DriftCorrection {
    speed_delta: f32,
}

impl DriftCorrection {
    pub fn step(&mut self, drift_frames: i32, delta_secs: f32) -> f32 {
        const DEADBAND: i32 = (RATE / 200) as i32;
        const MAX_OFFSET: f32 = 0.01;
        const MAX_SLEW_PER_SECOND: f32 = 0.002;
        let target = if drift_frames.unsigned_abs() <= DEADBAND as u32 {
            0.0
        } else {
            (drift_frames as f32 / RATE as f32 * 0.1).clamp(-MAX_OFFSET, MAX_OFFSET)
        };
        let max_change = MAX_SLEW_PER_SECOND * delta_secs.max(0.0);
        self.speed_delta += (target - self.speed_delta).clamp(-max_change, max_change);
        1.0 + self.speed_delta
    }

    pub fn reset(&mut self) {
        self.speed_delta = 0.0;
    }
}

impl ClockObserver {
    pub fn observe(
        &mut self,
        game_time: Duration,
        snapshot: StreamSnapshot,
    ) -> Result<Option<Observation>, &'static str> {
        let Some(last) = self.last_game_time else {
            if snapshot.started {
                self.last_game_time = Some(game_time);
                self.origin_consumed = snapshot.consumed;
            }
            return Ok(None);
        };
        let delta = game_time
            .checked_sub(last)
            .ok_or("game time moved backwards")?;
        self.last_game_time = Some(game_time);
        let subsecond = delta.subsec_nanos() as f32 * (RATE as f32 / 1_000_000_000.0);
        let fractional_frames = self.fraction + subsecond;
        let whole = fractional_frames as u32;
        self.fraction = fractional_frames - whole as f32;
        self.expected = self
            .expected
            .wrapping_add((delta.as_secs() as u32).wrapping_mul(RATE))
            .wrapping_add(whole);
        let source_frames = snapshot.consumed.wrapping_sub(self.origin_consumed);
        Ok(Some(Observation {
            game_frames: self.expected,
            source_frames,
            drift_frames: self.expected.wrapping_sub(source_frames) as i32,
            rendered_ahead: snapshot.generated.wrapping_sub(snapshot.consumed),
            underrun_frames: snapshot.underruns,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(generated: u32, consumed: u32, underruns: u32, started: bool) -> StreamSnapshot {
        StreamSnapshot {
            generated,
            consumed,
            underruns,
            started,
        }
    }

    #[test]
    fn anchors_after_source_starts_and_observes_drift_and_pause() {
        let mut clock = ClockObserver::default();
        assert!(
            clock
                .observe(Duration::ZERO, snapshot(256, 0, 100, false))
                .unwrap()
                .is_none()
        );
        assert!(
            clock
                .observe(Duration::from_secs(1), snapshot(512, 10, 100, true))
                .unwrap()
                .is_none()
        );
        let observed = clock
            .observe(Duration::from_millis(1010), snapshot(1024, 250, 340, true))
            .unwrap()
            .unwrap();
        assert_eq!(observed.game_frames, 480);
        assert_eq!(observed.source_frames, 240);
        assert_eq!(observed.drift_frames, 240);
        assert_eq!(observed.rendered_ahead, 774);
        assert_eq!(observed.underrun_frames, 340);

        let paused = clock
            .observe(Duration::from_millis(1010), snapshot(1024, 298, 340, true))
            .unwrap()
            .unwrap();
        assert_eq!(paused.game_frames, 480);
        assert_eq!(paused.drift_frames, 192);
        assert!(
            clock
                .observe(Duration::ZERO, snapshot(1024, 298, 340, true))
                .is_err()
        );
    }

    #[test]
    fn handles_counter_wrap_and_fractional_game_frames() {
        let mut clock = ClockObserver::default();
        clock
            .observe(
                Duration::ZERO,
                snapshot(u32::MAX - 2, u32::MAX - 5, 0, true),
            )
            .unwrap();
        let mut observed = None;
        for tick in 1..=10 {
            observed = clock
                .observe(
                    Duration::from_micros(tick * 125),
                    snapshot(100, 54, 0, true),
                )
                .unwrap();
        }
        let observed = observed.unwrap();
        assert_eq!(observed.game_frames, 60);
        assert_eq!(observed.source_frames, 60);
        assert_eq!(observed.drift_frames, 0);
        assert_eq!(observed.rendered_ahead, 46);
    }

    #[test]
    fn correction_recovers_from_lead_and_lag_with_bounded_slew() {
        for initial in [-4_800.0_f32, 4_800.0] {
            let mut correction = DriftCorrection::default();
            let mut drift = initial;
            let mut last_speed = 1.0_f32;
            for _ in 0..3_000 {
                let speed = correction.step(drift.round() as i32, 0.02);
                assert!((0.99..=1.01).contains(&speed));
                assert!((speed - last_speed).abs() <= 0.000_041);
                drift -= (speed - 1.0) * RATE as f32 * 0.02;
                last_speed = speed;
            }
            assert!(drift.abs() < 260.0, "remaining drift: {drift}");
            assert!((last_speed - 1.0).abs() < 0.0001);
        }
    }
}
