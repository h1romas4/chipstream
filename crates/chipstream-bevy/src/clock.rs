//! Mixer output clock observation and optional native drift correction.

use std::sync::Arc;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use bevy::audio::AudioSinkPlayback;
use bevy::prelude::*;

use crate::RATE;
#[cfg(not(target_arch = "wasm32"))]
use crate::output::OutputStream;
use crate::output::{StreamMetrics, StreamSnapshot};

/// Difference between two frames on the wrapping mixer output timeline.
///
/// The result is meaningful only when the frames are less than half the
/// `u32` range apart. A negative result means `frame` precedes `origin`.
pub fn frame_difference(frame: u32, origin: u32) -> i32 {
    frame.wrapping_sub(origin) as i32
}

/// Thread-safe decoder frame counter independent of Bevy's update schedule.
///
/// The counter wraps at `u32::MAX` and excludes device latency and silence
/// inserted for underruns. It remains at its last value after output stops.
#[derive(Clone)]
pub struct PlaybackCounter {
    metrics: Arc<StreamMetrics>,
}

impl PlaybackCounter {
    /// Total source frames delivered to the output decoder.
    pub fn output_frames(&self) -> u32 {
        self.metrics.consumed()
    }

    /// Mixer output sample rate in frames per second.
    pub fn sample_rate(&self) -> u32 {
        RATE
    }
}

/// Compares game elapsed time with PCM delivered to the decoder.
///
/// The counters wrap at `u32::MAX`. Differences are meaningful while drift
/// stays within half that range. This does not observe device playback.
#[derive(Default)]
struct ClockObserver {
    /// Virtual time of the previous observation, once output has started.
    last_game_time: Option<Duration>,
    /// Consumed frame count at the observation origin.
    origin_consumed: u32,
    /// Expected whole output frames since the origin.
    expected: u32,
    /// Fractional frame carried into the next observation.
    fraction: f32,
}

/// A comparison of virtual game time and PCM consumed by the decoder.
///
/// Counters wrap at `u32::MAX`. Drift is meaningful within half that range.
/// Decoder consumption is not a hardware playback timestamp.
#[non_exhaustive]
#[derive(Debug, Clone, Copy)]
pub struct ClockObservation {
    /// Expected frames since the first observed decoder output.
    pub game_frames: u32,
    /// PCM frames delivered to the decoder since the same observation.
    pub source_frames: u32,
    /// Game frames minus consumed source frames.
    pub drift_frames: i32,
    /// Rendered frames not yet delivered to the decoder, including a pending block.
    pub rendered_ahead: u32,
    /// Total silence frames inserted because the PCM queue was empty.
    pub underrun_frames: u32,
}

/// Experimental proportional correction based on decoder, not device, time.
#[derive(Default)]
#[cfg(not(target_arch = "wasm32"))]
struct DriftCorrection {
    /// Current speed adjustment relative to normal playback.
    speed_delta: f32,
}

#[cfg(not(target_arch = "wasm32"))]
impl DriftCorrection {
    /// Move the playback speed toward the drift-based target at a bounded rate.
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

    /// Clear the speed adjustment.
    pub fn reset(&mut self) {
        self.speed_delta = 0.0;
    }
}

impl ClockObserver {
    /// Compare elapsed virtual time with output counters after playback starts.
    pub fn observe(
        &mut self,
        game_time: Duration,
        snapshot: StreamSnapshot,
    ) -> Result<Option<ClockObservation>, &'static str> {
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
        Ok(Some(ClockObservation {
            game_frames: self.expected,
            source_frames,
            drift_frames: self.expected.wrapping_sub(source_frames) as i32,
            rendered_ahead: snapshot.generated.wrapping_sub(snapshot.consumed),
            underrun_frames: snapshot.underruns,
        }))
    }
}

/// Observes the plugin's output against Bevy virtual time.
///
/// On native targets, optional experimental correction adjusts the entire
/// output speed by at most 1%, changing pitch as well. It is disabled by
/// default and cannot guarantee screen synchronization because the hardware
/// clock is unknown. Web output supports observation only.
///
/// Observation and correction require Bevy's `Time<Virtual>` resource.
#[derive(Resource)]
pub struct PlaybackClock {
    /// Counters shared with rendering and output.
    metrics: Arc<StreamMetrics>,
    /// Accumulates elapsed virtual time relative to output.
    observer: ClockObserver,
    /// Pause transition last observed by the clock.
    pause_generation: u32,
    /// Computes native output speed adjustments.
    #[cfg(not(target_arch = "wasm32"))]
    correction: DriftCorrection,
    /// Most recent successful clock observation.
    observation: Option<ClockObservation>,
    /// Whether experimental correction is requested.
    #[cfg(not(target_arch = "wasm32"))]
    sync: bool,
    /// Whether correction has taken control of an output sink.
    #[cfg(not(target_arch = "wasm32"))]
    applied_sync: bool,
    /// Whether correction paused the sink for virtual time.
    #[cfg(not(target_arch = "wasm32"))]
    paused_by_sync: bool,
    /// Latest speed requested from the sink.
    #[cfg(not(target_arch = "wasm32"))]
    speed: f32,
}

impl PlaybackClock {
    /// Obtain a frame counter that can be read independently of Bevy updates.
    pub fn counter(&self) -> PlaybackCounter {
        PlaybackCounter {
            metrics: Arc::clone(&self.metrics),
        }
    }

    /// Create a clock backed by the worker's shared output counters.
    pub(crate) fn new(metrics: Arc<StreamMetrics>) -> Self {
        Self {
            metrics,
            observer: ClockObserver::default(),
            pause_generation: 0,
            #[cfg(not(target_arch = "wasm32"))]
            correction: DriftCorrection::default(),
            observation: None,
            #[cfg(not(target_arch = "wasm32"))]
            sync: false,
            #[cfg(not(target_arch = "wasm32"))]
            applied_sync: false,
            #[cfg(not(target_arch = "wasm32"))]
            paused_by_sync: false,
            #[cfg(not(target_arch = "wasm32"))]
            speed: 1.0,
        }
    }

    /// Enable or disable experimental game-time speed correction.
    ///
    /// While enabled, pausing virtual time also pauses this plugin's output.
    /// Disabling restores normal speed and releases any pause made by sync.
    /// This is not available for the browser AudioWorklet output.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_sync_enabled(&mut self, enabled: bool) {
        self.sync = enabled;
    }

    /// Whether experimental correction is enabled.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn sync_enabled(&self) -> bool {
        self.sync
    }

    /// The latest observation, or `None` before playback starts and while
    /// re-anchoring after an [`crate::OutputControl`] pause.
    pub fn observation(&self) -> Option<ClockObservation> {
        self.observation
    }

    /// Total source frames delivered to the output, including silence rendered
    /// by the mixer but excluding decoder underruns and output pauses.
    ///
    /// This counter wraps at `u32::MAX` and does not include device latency.
    pub fn output_frames(&self) -> u32 {
        self.metrics.consumed()
    }

    /// Sample rate of the mixer output timeline, in frames per second.
    pub fn sample_rate(&self) -> u32 {
        RATE
    }

    /// The latest playback speed requested by correction.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Do not treat virtual time spent paused as a growing audio lag.
    fn observe(&mut self, elapsed: Duration) -> Result<Option<ClockObservation>, &'static str> {
        let (paused, generation) = self.metrics.pause_state();
        if paused || generation != self.pause_generation {
            self.observer = ClockObserver::default();
            self.pause_generation = generation;
        }
        if paused {
            return Ok(None);
        }
        self.observer.observe(elapsed, self.metrics.snapshot())
    }

    /// Restore normal sink speed and undo any pause applied by correction.
    #[cfg(not(target_arch = "wasm32"))]
    fn release_control(&mut self, sink: Option<&AudioSink>) {
        if self.applied_sync
            && let Some(sink) = sink
        {
            sink.set_speed(1.0);
            if self.paused_by_sync {
                sink.play();
            }
        }
        self.paused_by_sync = false;
        self.applied_sync = false;
        self.correction.reset();
        self.speed = 1.0;
    }
}

/// Observe virtual time and apply optional correction to the native sink.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn update_clock(
    time: Option<Res<Time<Virtual>>>,
    sinks: Query<&AudioSink, With<OutputStream>>,
    mut clock: ResMut<PlaybackClock>,
    mut missing_time_reported: Local<bool>,
) {
    let sink = sinks.iter().next();
    let Some(time) = time else {
        if !*missing_time_reported {
            eprintln!("chipstream clock unavailable: Bevy Time<Virtual> is missing");
            *missing_time_reported = true;
        }
        clock.release_control(sink);
        clock.observer = ClockObserver::default();
        clock.observation = None;
        return;
    };
    *missing_time_reported = false;
    if clock.sync {
        if let Some(sink) = sink {
            clock.applied_sync = true;
            if time.is_paused() {
                if !sink.is_paused() {
                    sink.pause();
                    clock.paused_by_sync = true;
                }
                clock.correction.reset();
                clock.speed = 1.0;
                sink.set_speed(1.0);
            } else if clock.paused_by_sync {
                sink.play();
                clock.paused_by_sync = false;
            }
        }
    } else if clock.applied_sync {
        clock.release_control(sink);
    }

    match clock.observe(time.elapsed()) {
        Ok(observation) => {
            clock.observation = observation;
            if clock.sync
                && !time.is_paused()
                && let Some(sink) = sink
            {
                if let Some(observation) = observation {
                    let speed = clock
                        .correction
                        .step(observation.drift_frames, time.delta_secs());
                    clock.speed = speed;
                    sink.set_speed(speed);
                } else if clock.speed != 1.0 {
                    clock.correction.reset();
                    clock.speed = 1.0;
                    sink.set_speed(1.0);
                }
            }
        }
        Err(error) => {
            eprintln!("chipstream clock observation failed: {error}");
            clock.observer = ClockObserver::default();
            clock.observation = None;
            clock.correction.reset();
            clock.speed = 1.0;
            if clock.sync
                && let Some(sink) = sink
            {
                sink.set_speed(1.0);
            }
        }
    }
}

/// Observe virtual time without speed correction on Web output.
#[cfg(target_arch = "wasm32")]
pub(crate) fn update_clock(
    time: Option<Res<Time<Virtual>>>,
    mut clock: ResMut<PlaybackClock>,
    mut missing_time_reported: Local<bool>,
) {
    let Some(time) = time else {
        if !*missing_time_reported {
            eprintln!("chipstream clock unavailable: Bevy Time<Virtual> is missing");
            *missing_time_reported = true;
        }
        clock.observer = ClockObserver::default();
        clock.observation = None;
        return;
    };
    *missing_time_reported = false;
    match clock.observe(time.elapsed()) {
        Ok(observation) => clock.observation = observation,
        Err(error) => {
            eprintln!("chipstream clock observation failed: {error}");
            clock.observer = ClockObserver::default();
            clock.observation = None;
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    //! Clock observation and native correction tests.

    use super::*;
    use crate::output::MixerDecoder;
    use chipstream::audio::StereoBlock;
    use chipstream::chip::SampleRate as ChipRate;

    fn snapshot(generated: u32, consumed: u32, underruns: u32, started: bool) -> StreamSnapshot {
        StreamSnapshot {
            generated,
            consumed,
            underruns,
            started,
        }
    }

    #[test]
    fn frame_difference_handles_wrap_in_both_directions() {
        assert_eq!(frame_difference(3, u32::MAX - 1), 5);
        assert_eq!(frame_difference(u32::MAX - 1, 3), -5);
        assert_eq!(frame_difference(3, 3), 0);
    }

    #[test]
    fn counter_observes_decoder_progress_without_bevy_updates() {
        let metrics = Arc::new(StreamMetrics::default());
        let counter = PlaybackClock::new(Arc::clone(&metrics)).counter();
        let initial = counter.clone();
        let reader = std::thread::spawn(move || initial.output_frames());
        assert_eq!(reader.join().unwrap(), 0);
        metrics.record_output(256, 64);
        assert_eq!(
            std::thread::spawn(move || counter.output_frames())
                .join()
                .unwrap(),
            256
        );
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

    #[test]
    fn observation_tracks_decoder_underrun_against_game_time() {
        let metrics = Arc::new(StreamMetrics::default());
        let (sender, receiver) = crossbeam_channel::bounded(1);
        metrics.generated(256);
        sender
            .send(Ok(StereoBlock::new(
                ChipRate::from_hz(RATE),
                vec![[0.5; 2]; 256],
            )
            .unwrap()))
            .unwrap();
        let mut decoder = MixerDecoder::new(receiver, Arc::clone(&metrics));
        assert_eq!(decoder.next(), Some(0.5));
        assert_eq!(decoder.next(), Some(0.5));
        let mut clock = ClockObserver::default();
        assert!(
            clock
                .observe(Duration::ZERO, metrics.snapshot())
                .unwrap()
                .is_none()
        );
        for _ in 0..960 {
            assert!(decoder.next().is_some());
        }
        let observed = clock
            .observe(Duration::from_millis(10), metrics.snapshot())
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                observed.game_frames,
                observed.source_frames,
                observed.drift_frames
            ),
            (480, 255, 225)
        );
        assert_eq!(
            (observed.underrun_frames, observed.rendered_ahead),
            (225, 0)
        );
    }

    #[test]
    fn correction_reduces_lead_and_lag_through_rodio_mixer() {
        for initial_drift in [-4_800_i32, 4_800] {
            let metrics = Arc::new(StreamMetrics::default());
            let (sender, receiver) = crossbeam_channel::bounded(1);
            let frames = RATE * 42;
            metrics.generated(frames);
            sender
                .send(Ok(StereoBlock::new(
                    ChipRate::from_hz(RATE),
                    vec![[0.25, -0.25]; frames as usize],
                )
                .unwrap()))
                .unwrap();
            let decoder = MixerDecoder::new(receiver, Arc::clone(&metrics));
            let (mixer, mut output) = rodio::mixer::mixer(
                bevy::audio::ChannelCount::new(2).unwrap(),
                bevy::audio::SampleRate::new(RATE).unwrap(),
            );
            let player = rodio::Player::connect_new(&mixer);
            player.append(decoder);
            let mut correction = DriftCorrection::default();
            let mut drift = initial_drift;
            for tick in 1..=2_000 {
                player.set_speed(correction.step(drift, 0.02));
                for _ in 0..1_920 {
                    assert!(output.next().is_some());
                }
                drift = initial_drift + tick * 960 - metrics.snapshot().consumed as i32;
            }
            assert!(drift.abs() < 500, "remaining Rodio drift: {drift}");
            assert_eq!(metrics.snapshot().underruns, 0);
        }
    }

    #[test]
    fn sync_mode_pauses_only_its_own_sink_and_releases_it_when_disabled() {
        let (mixer, _output) = rodio::mixer::mixer(
            bevy::audio::ChannelCount::new(2).unwrap(),
            bevy::audio::SampleRate::new(RATE).unwrap(),
        );
        let mut app = App::new();
        app.insert_resource(Time::<Virtual>::default());
        let mut clock = PlaybackClock::new(Arc::new(StreamMetrics::default()));
        clock.set_sync_enabled(true);
        app.insert_resource(clock);
        let entity = app
            .world_mut()
            .spawn((
                OutputStream,
                AudioSink::new(rodio::Player::connect_new(&mixer)),
            ))
            .id();
        app.add_systems(Update, update_clock);
        app.world_mut().resource_mut::<Time<Virtual>>().pause();
        app.update();
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        app.world_mut().resource_mut::<Time<Virtual>>().unpause();
        app.update();
        assert!(!app.world().get::<AudioSink>(entity).unwrap().is_paused());

        app.world_mut().resource_mut::<Time<Virtual>>().pause();
        app.update();
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        app.world_mut()
            .resource_mut::<PlaybackClock>()
            .set_sync_enabled(false);
        app.update();
        assert!(!app.world().get::<AudioSink>(entity).unwrap().is_paused());

        app.world().get::<AudioSink>(entity).unwrap().pause();
        app.world_mut()
            .resource_mut::<PlaybackClock>()
            .set_sync_enabled(true);
        app.update();
        app.world_mut().resource_mut::<Time<Virtual>>().unpause();
        app.update();
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
    }

    #[test]
    fn missing_virtual_time_releases_sync_pause_without_panicking() {
        let (mixer, _output) = rodio::mixer::mixer(
            bevy::audio::ChannelCount::new(2).unwrap(),
            bevy::audio::SampleRate::new(RATE).unwrap(),
        );
        let mut app = App::new();
        let mut time = Time::<Virtual>::default();
        time.pause();
        app.insert_resource(time);
        let mut clock = PlaybackClock::new(Arc::new(StreamMetrics::default()));
        clock.set_sync_enabled(true);
        app.insert_resource(clock);
        let entity = app
            .world_mut()
            .spawn((
                OutputStream,
                AudioSink::new(rodio::Player::connect_new(&mixer)),
            ))
            .id();
        app.add_systems(Update, update_clock);
        app.update();
        assert!(app.world().get::<AudioSink>(entity).unwrap().is_paused());
        app.world_mut().remove_resource::<Time<Virtual>>();
        app.update();
        assert!(!app.world().get::<AudioSink>(entity).unwrap().is_paused());
        assert!(
            app.world()
                .resource::<PlaybackClock>()
                .observation()
                .is_none()
        );
    }

    #[test]
    fn output_pause_excludes_elapsed_virtual_time_from_drift() {
        let metrics = Arc::new(StreamMetrics::default());
        let control = crate::OutputControl(metrics.clone());
        let mut clock = PlaybackClock::new(metrics.clone());
        metrics.record_output(1, 0);
        clock.observe(Duration::ZERO).unwrap();
        control.pause();
        assert!(clock.observe(Duration::from_secs(10)).unwrap().is_none());
        control.resume();
        clock.observe(Duration::from_secs(11)).unwrap();
        metrics.record_output(RATE, 0);
        let resumed = clock.observe(Duration::from_secs(12)).unwrap().unwrap();
        assert_eq!(resumed.drift_frames, 0);
        assert_eq!(clock.output_frames(), RATE + 1);
    }

    #[test]
    fn pause_and_resume_between_observations_reanchors_clock() {
        let metrics = Arc::new(StreamMetrics::default());
        let control = crate::OutputControl(metrics.clone());
        let mut clock = PlaybackClock::new(metrics.clone());
        metrics.record_output(1, 0);
        assert!(clock.observe(Duration::ZERO).unwrap().is_none());
        metrics.record_output(RATE, 0);
        assert_eq!(
            clock
                .observe(Duration::from_secs(1))
                .unwrap()
                .unwrap()
                .drift_frames,
            0
        );

        control.pause();
        control.pause();
        control.resume();
        assert!(clock.observe(Duration::from_secs(11)).unwrap().is_none());
        metrics.record_output(RATE, 0);
        control.resume();
        assert_eq!(
            clock
                .observe(Duration::from_secs(12))
                .unwrap()
                .unwrap()
                .drift_frames,
            0
        );
    }

    #[test]
    fn clock_system_applies_correction_to_the_plugin_decoder_sink() {
        let metrics = Arc::new(StreamMetrics::default());
        let (sender, receiver) = crossbeam_channel::bounded(1);
        metrics.generated(RATE);
        sender
            .send(Ok(StereoBlock::new(
                ChipRate::from_hz(RATE),
                vec![[0.25, -0.25]; RATE as usize],
            )
            .unwrap()))
            .unwrap();
        let (mixer, mut output) = rodio::mixer::mixer(
            bevy::audio::ChannelCount::new(2).unwrap(),
            bevy::audio::SampleRate::new(RATE).unwrap(),
        );
        let player = rodio::Player::connect_new(&mixer);
        player.append(MixerDecoder::new(receiver, Arc::clone(&metrics)));
        let mut app = App::new();
        app.insert_resource(Time::<Virtual>::default());
        let control = crate::OutputControl(metrics.clone());
        let mut clock = PlaybackClock::new(metrics);
        clock.set_sync_enabled(true);
        app.insert_resource(clock);
        let entity = app
            .world_mut()
            .spawn((OutputStream, AudioSink::new(player)))
            .id();
        app.add_systems(Update, update_clock);
        for _ in 0..8_192 {
            assert!(output.next().is_some());
        }
        app.update();
        app.world_mut()
            .resource_mut::<Time<Virtual>>()
            .advance_by(Duration::from_millis(100));
        app.update();
        let clock = app.world().resource::<PlaybackClock>();
        assert_eq!(clock.observation().unwrap().drift_frames, 4_800);
        assert!(clock.speed() > 1.0);
        assert_eq!(
            app.world().get::<AudioSink>(entity).unwrap().speed(),
            clock.speed()
        );
        control.pause();
        control.resume();
        app.update();
        let clock = app.world().resource::<PlaybackClock>();
        assert!(clock.observation().is_none());
        assert_eq!(clock.speed(), 1.0);
        assert_eq!(app.world().get::<AudioSink>(entity).unwrap().speed(), 1.0);
    }

    #[test]
    fn speed_correction_keeps_sine_continuous_across_spans() {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let frames: Vec<_> = (0..RATE * 2)
            .map(|index| {
                let sample = (std::f32::consts::TAU * 440.0 * index as f32 / RATE as f32).sin();
                [sample, sample]
            })
            .collect();
        sender
            .send(Ok(
                StereoBlock::new(ChipRate::from_hz(RATE), frames).unwrap()
            ))
            .unwrap();
        let decoder = MixerDecoder::new(receiver, Arc::new(StreamMetrics::default()));
        let (mixer, mut output) = rodio::mixer::mixer(
            bevy::audio::ChannelCount::new(2).unwrap(),
            bevy::audio::SampleRate::new(RATE).unwrap(),
        );
        let player = rodio::Player::connect_new(&mixer);
        player.set_speed(1.01);
        player.append(decoder);
        let mut previous = output.next().unwrap();
        output.next().unwrap();
        let mut largest_jump = 0.0_f32;
        for _ in 1..RATE {
            let left = output.next().unwrap();
            output.next().unwrap();
            largest_jump = largest_jump.max((left - previous).abs());
            previous = left;
        }
        assert!(largest_jump < 0.13, "largest sample jump: {largest_jump}");
    }
}
