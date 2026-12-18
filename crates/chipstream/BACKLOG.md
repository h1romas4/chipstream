# chipstream backlog

## Bound work for extreme chip clocks

Small VGM files can cause excessive CPU and memory use with extreme clocks.
A 623-byte VGM with YM2151 at 64 Hz (1 Hz native rate) and a normally clocked
YM2612 took about 4 seconds and 52 MiB peak process memory to render its first
256 frames at 48 kHz; the normal-clock baseline took about 4 ms and 5 MiB.
An approximately 1.07 GHz HuC6280 took about 230 ms and 100 MiB for the first
256 frames. Measurements are from a release build in a development container.
High GB and NES clocks also increase CPU work despite their fixed output rates.

- Add chip-specific maximum-clock checks where internal work grows with the
  clock, including GB and NES. Validate constructors and clock-changing APIs;
  propose `ChipError::ClockTooHigh { chip, clock, maximum }`. Preserve
  `InvalidClock` for clocks below the supported minimum.
- In VGM voice construction, validate the effective clock after header
  conversion and before calling the factory, then validate the actual native
  sample rate returned by the backend, including external factories. Propose
  `VgmSequencerError::ClockOutOfRange` and `NativeRateOutOfRange` with the
  chip, instance, actual value, and allowed range.
- Revalidate actual clocks and native rates after writes and before generating
  more samples, including dynamic OKIM clocks and ES550x rate changes. Cover
  generator sources and external backends. Conservative pre-scan bounds alone
  should not reject a valid stream without checking actual values.
- Bound native frame allocation before capture, cumulative work per render,
  and per-voice and aggregate queued output. Apply output limits while producing
  resampler frames, including final draining, before queues grow. Propose
  `VgmSequencerError::ResourceLimitExceeded` with the resource, limit, attempted
  amount, and chip/instance where applicable. Rendering errors leave the
  sequencer failed under the existing `StreamFailed` contract.
- Provide finite defaults and an explicit limits configuration available at
  construction for VGM, MDX, S98, XGM, and generators. Avoid adding fields to
  existing publicly constructible options structs without a compatibility
  plan; consider a separate limits type and constructors. Choose thresholds
  after measuring normal content and legitimate overclocked use cases.
- Add regression tests for the reproduced low and high clocks, boundary values,
  dynamic changes, multiple voices, external factories, and normal content.
  Verify error propagation through MDX and `chipstream-bevy`, including that a
  failing song does not prevent other playback from continuing.

Limits cannot interrupt a blocking external backend or generator. Isolate
untrusted implementations in a process with time and memory limits.
