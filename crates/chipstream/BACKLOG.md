# chipstream backlog

## Prepare songs for on-demand playback

Consider a `chipstream-bevy` API for preparing a song before its start time is
known. This would support game transitions such as switching to a bonus theme
on an item pickup without initializing the next song at the transition.

- Reuse the existing scheduled-song preparation path where practical, while
  representing notification-waiting separately from a scheduled frame. Keep
  the current `schedule` API and its fixed-frame behavior intact.
- Consider `prepare` and `start_prepared` operations with asynchronous
  preparation success and failure events. A prepared song must not advance
  before it is started, and it must be possible to cancel and release it.
- Define whether starting consumes the prepared instance and how to restart a
  previously played song, including checkpoint support and fallback behavior.
- Consider an operation that starts a prepared song and crossfades at the same
  mixer frame. Define gain, pause, stop, and error behavior for waiting songs.
- Bound or otherwise manage the resources held by multiple prepared songs.
  Preparation and playback remain subject to existing parsing and work limits.
- Test preparation, cancellation, failure, first-sample preservation,
  transitions, and resource release across supported formats and output paths.

Preparation may allocate and run on the shared render worker. VGM commands are
normally parsed during playback rather than fully parsed during preparation.
Already queued audio, device latency, and underruns can still delay audible
output after a start request.