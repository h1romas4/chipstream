# chipstream backlog

## Bound work for extreme chip clocks

Small VGM files can cause excessive CPU and memory use with extreme clocks.
A 623-byte VGM with YM2151 at 64 Hz (1 Hz native rate) and a normally clocked
YM2612 took about 4 seconds and 52 MiB peak process memory to render its first
256 frames at 48 kHz; the normal-clock baseline took about 4 ms and 5 MiB.
An approximately 1.07 GHz HuC6280 took about 230 ms and 100 MiB for the first
256 frames. Measurements are from a release build in a development container.
High GB and NES clocks also increase CPU work despite their fixed output rates.

### Clock survey

A survey of the 46 VGM/VGZ files under the `vgm` asset directories of
`soundlog`, `chipstream`, `chipstream-bevy`, and `chipstream-web` found 23 chip
types in primary headers. It read clock fields only before the VGM data offset,
masked the two flag bits, and ignored zero fields. The files are VGM 1.61 or
1.72. All rates below are in Hz.

| Chips | Observed clocks |
| --- | --- |
| AY8910, NES APU | 1,789,773 |
| POKEY | 1,789,790 |
| OKIM6295 | 2,000,000 |
| WonderSwan | 3,072,000 |
| HuC6280, K051649, SN76489, Y8950, YM2413, YM3526, YM3812 | 3,579,545 |
| YM2151 | 3,579,545; 4,000,000 |
| YM2203 | 4,000,000 |
| GB DMG | 4,194,304 |
| VSU | 5,000,000 |
| YM2612 | 7,670,454 |
| SAA1099, YM2608, YM2610 | 8,000,000 |
| YMF262 | 14,318,180 |
| YMF271 | 16,934,400 |
| YMF278B | 33,868,800 |

These are observed header values, not supported bounds. The survey does not
include extra-header clocks, runtime clock changes, non-VGM formats, or
representative overclocked material; some supported chips are absent entirely.
Use additional content and workload measurements before selecting defaults.

An additional collection contained 3,671 readable VGM headers. In particular,
it contained C140 clocks of 21,333-44,100 and K054539 clocks of 48,000: these
are legacy sample-rate representations, not effective input clocks. Of the
extra headers examined in that collection, none declared clock overrides.
This survey did not scan runtime clock changes or establish safe upper bounds.

For an initial compatibility check, 54 files were selected from that collection
using the minimum and maximum observed header clock for each of 40 chip types.
At 48 kHz with 256-frame output blocks, 51 produced a first block matching the
pre-change release build bit-for-bit. Two failed with the same chip errors as
the baseline, and one was excluded by a 32 MiB decompression limit in the
test harness. This does not validate entire songs or dynamic clock changes.

### Synthetic render measurements

On an x86-64 development machine, a release build rendered 20 blocks of 256
frames at 48 kHz, using one VGM voice. The table shows median render time in
milliseconds over three separate runs; construction is excluded. GB, NES, and
HuC6280 used a simple active channel, while YM2151 had no key-on writes.

| Chip | Base clock (Hz) | Base | 4x base | 16x base |
| --- | ---: | ---: | ---: | ---: |
| GB DMG | 4,194,304 | 12.1 | 25.9 | 74.1 |
| NES APU | 1,789,773 | 9.7 | 14.9 | 22.6 |
| HuC6280 | 3,579,545 | 18.0 | 68.9 | 282.1 |
| YM2151 | 3,579,545 | 6.4 | 10.2 | 18.8 |

These are not worst-case or real-time guarantees: measurements varied between
runs, and the test did not cover all chips, complex writes, multiple voices,
or memory usage. Clock limits alone cannot bound the aggregate workload.

### Remaining work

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
- Review clock-dependent internal work in other chip implementations. Native
  sample and queue limits bound capture allocation and queued PCM across voices,
  and a clock-tick budget covers GB and NES, but these do not bound backend
  execution time.
- Validate the current finite render defaults against more normal and
  overclocked content. `VgmRenderLimits` is configured after construction and
  before playback; construction itself is not covered.
- Add regression tests for the reproduced low and high clocks, boundary values,
  dynamic changes, multiple voices, external factories, and normal content.
  Verify error propagation through MDX and `chipstream-bevy`, including that a
  failing song does not prevent other playback from continuing.

Limits cannot interrupt a blocking external backend or generator. Isolate
untrusted implementations in a process with time and memory limits.
