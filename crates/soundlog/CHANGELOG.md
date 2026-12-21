# Changelog

## Unreleased

- Replace the VGM data-block count limit with per-block metadata accounting in
  the cumulative data-block size budget, including for empty blocks. Remove the
  count-limit setters, getter, and error variant; `total_data_block_size` now
  includes metadata.
- Limit VGM document parsing to 60 million retained commands and MDX document
  parsing to one million by default, configurable through their parse limits.
  Multi-track MDX commands count toward one shared limit.
- Remove `S98ParseLimits::max_file_bytes`; applications are responsible for
  limiting input size before reading files. Adding `VgmParseLimits::max_commands`
  and removing the S98 field change public struct literals.
- Replace wait-reset command and DAC limits with configurable burst and
  source-time-replenished work budgets for VGM, MDX, S98, and XGM, defaulting
  to a 150,000-unit burst. The removed limit fields, setters, and error
  variants are breaking API changes.
- Reject MDX tracks that re-enter an unfinished repeat, preventing unbounded
  loop-stack growth during playback and conversion.
- Avoid repeated linear searches when resolving MDX jumps and looking up tones.

## v0.22.1

- Preserve FM notes and PCM playback across rests preceded by MDX key-off
  disable (`$F7`).

## v0.22.0

### Changed

- Return `ParseError::DacStreamStepOverflow` when a DAC stream step index
  exceeds `usize::MAX`.
- Limit XGM's cumulative sample position and PCM event index to `u32`; exceeding
  their range returns `ParseError::DataInconsistency`, including during looping.
- Limit the cumulative S98 generated sample position to `u32::MAX`; exceeding
  it returns `S98PlaybackError::TimeOverflow`, including during unlimited looping.
- Limit MDX, XGM and S98 playback to 20 minutes of source time per traversal
  by default, independent of tempo or timer frequency.
- Return explicit errors if finite S98 or XGM loop counts overflow; unlimited
  playback no longer accumulates those counts.
- Return an explicit error if a tracked MDX loop count overflows.
- Return explicit errors when the VGM stream sample position or completed
  traversal count overflows instead of saturating.
- Reset source-time limits at song-loop boundaries. MDX waits until every active
  track has looped or ended; finite repeats and no-time-progress limits are unchanged.

### Breaking API Changes

- Replace MDX and S98 `max_ticks` and XGM `max_frames` with `max_duration`,
  and their limit errors with `DurationLimitExceeded`. MDX additionally offers
  a separate total processing budget, `max_steps`.
- Change `S98LoopMarker::sample()` from `Option<u64>` to `Option<u32>`.
- Change `ExecutionEvent::sample` from `u64` to `u32`; observed MDX generation
  returns `MdxConvertError::SamplePositionOverflow` beyond `u32::MAX` samples.
- Change `S98Command::Wait` from `u64` to `u32`; reject encoded waits above
  `u32::MAX` ticks.

## v0.21.0

### Breaking API Changes

- Add `Ay8910Flags::zx_stereo`; `reserved` now contains bits 5–6.
- Add chip-specific clock flags to `VgmHeaderMisc`.

### Added

- Interpret main-header VGM clock flags through `VgmHeader::misc()` and
  chip-specific clocks, including extra-header entries, through `ChipClockFlag`.

## v0.20.0

### Breaking API Changes

- `ChipClock::new` takes a chip ID and clock; extra clock entries always target the second chip.
- VGM header offset helpers now use 0x40 for pre-1.50 and zero-offset files.

### Fixed

- Start pre-1.50 and zero-offset VGM command streams at 0x40.
- Expand multi-byte DAC streams and RF5C channel-selection writes correctly;
  preserve the previous DAC start offset when 0x93 specifies -1.
- Parse short VGM extra headers and exclude them from main-header fields.
- Serialize extra-header clock IDs and overlapping header placements correctly.

## v0.19.0

### Breaking API Changes

- Change: `MdxExecutionEvent` now uses `ExecutionEvent<MdxExecutionPosition>`; access the track and command index through `event.data`.
- Change: `VgmStream::reset` returns a `Result` and rejects generator-backed streams without changing their state.
- Change: `ParseError`, `MdxConvertError`, `MdxPlaybackCheckError`, `PcmDecodeError`, and `XgmPlaybackError` are non-exhaustive; external matches must include a fallback arm.
- Change: Replace VGM document `From` serialization with validated `TryFrom`; use `try_into()` and handle `ParseError`.
- Change: `seek_to_sample` returns `VgmSeekOutcome` with the actual sample position, stops at the first loop boundary, and rejects generator-backed streams.

### Added

- Add: Optional `s98` feature with typed S98 v1–v3 documents, bounded parsing, validated serialization, and a lazy VGM generator.
- Add: Generic typed execution events and combined MDX observer and loop-marker generation.
- Add: Optional MDX execution notifications with track, command index, and generated VGM sample position.
- Add: Validated `TryFrom` serialization for owned and borrowed MDX and XGM documents.
- Add: MDX and VGM command and document validation for checked serialization.

### Improved

- Improve: Allocate callback stream chip-state trackers only when enabled, reducing stack usage.

### Fixed

- Fix: Reject unencodable MDX commands when serializing a document.
- Fix: Resolve PCM1 notes against PDX bank zero regardless of bank-selection commands; PCM8 retains per-track bank selection. PCM reference inspection follows the same rule.
- Fix: Treat `VgmCommandGenerator` returning `Ok(None)` as end of stream, not `NeedsMoreData`, even without `EndOfData`.
- Fix: Preserve chip trackers registered with `VgmCallbackStream::track_chips` across seeks.

## v0.18.0

### Compatibility

- GD3 parsing through `Gd3::try_from` and `VgmDocument::try_from` now rejects chunks larger than 16 KiB by default, including the header. Use `parse_with_limits` with `max_gd3_bytes: None` to disable the limit.

### Added

- Add: XGM v1 parsing and typed document construction with shared PCM samples, multiple tracks, and GD3 metadata (`xgm` feature).
- Add: Lazy XGM playback through `VgmCommandGenerator`, including frame timing, looping, and four-channel PCM mixing.
- Add: Configurable default XGM parsing and playback resource limits, including protection against loops without frame waits.
- Add: `XgmVgmGenerator::finished_at_loop` identifies playback ending at the configured loop boundary.
- Add: `XgmHeader` groups timing and sample definitions; `XgmDocument` derives serialized sizes and flags from its data.
- Change: XGM parsing limits sample and bank lengths and defined sample count instead of total input size, and also limits cumulative GD3 size.
- Add: Configurable GD3 size limits for VGM documents and standalone metadata parsing, defaulting to 16 KiB.
- Fix: Reject overflowing GD3 lengths and VGM GD3 offsets.

## v0.17.0

### Breaking API Changes

- Change: `Ymf271State` exposes 48 physical slot channel IDs and selects VGM ports with `set_port`; its register storage uses port-qualified `u16` addresses.
- Change: `NesApuState` exposes FDS as channel 5 and reports six channels.
- Change: `NesApuSpec::register` uses CPU offsets for FDS writes: VGM offsets `0x20..=0x3e` map to `0x80..=0x9e`, and `0x3f` maps to `0x23`. Update code that constructs or inspects those writes.
- Change: `Okim6258Flags::adpcm_3bit_select` is now true for 3-bit ADPCM and false for 4-bit ADPCM. Code that treated it as the raw VGM header bit must invert its value.
- Change: `Es5506State` tracks physical ES5505/ES5506 registers as `u32` values; VGM byte offsets must be converted to bus writes. Header chip enumeration now distinguishes `Chip::Es5505`.
- Change: `PcmRamWrite` now has an `instance` field and no inline `data` field; PCM bytes come from the referenced data bank.

### Added

- Add: `NesApuState` tracks the FDS register-controlled pitch as channel 5.
- Add: `VgmStream::last_stream_write_id` identifies the DAC stream that generated the most recent write, distinguishing it from direct chip writes.
- Add: `VgmStream::pcm_bank_range` reads ranges across compressed and uncompressed PCM blocks.

### Fixed

- Fix: Track YMF271 FM key events, synchronization modes and signed-block frequency correctly; correct `OpxSpec` frequency conversion.
- Fix: Encode and decode MultiPCM VGM bank offsets in little-endian byte order.
- Fix: Interpret the VGM OKIM6258 ADPCM select bit correctly (set = 4-bit, clear = 3-bit).
- Fix: Track ES550x bus writes, page selection, and chip variants correctly; detect the variant from the ES550x clock rather than the ES5503 clock.
- Fix: Parse and serialize VGM PCM RAM copies with fixed length, little-endian offsets, and the correct chip instance.
- Fix: Preserve RAM write block timing in `VgmBuilder`, and correct RF5C68/164 memory address byte order and secondary register selection.
- Fix: Map Game Boy VGM wave RAM and unused register offsets to their actual I/O addresses for state tracking.
- Fix: Track WonderSwan wavetable frequencies, channel enables, volume and tone modes correctly, including simultaneous channel changes.
- Fix: Track VSU global stop and zero-valued frequencies correctly.
- Fix: Track simultaneous SAA1099 channel changes, SCC waveform writes, and HuC6280/POKEY non-tonal modes correctly.
- Fix: Use the configured Game Boy clock and correct the SAA1099 tone frequency.

## v0.16.0

### Breaking API Changes

- Change: Change `MdxPlaybackCheckLimits::max_ticks` and `max_commands` from `u64` to `u32`; update typed values and check that they fit the new range.

### Added

- Add: Optionally emit DAC stream start and stop commands, query their configured targets with `DacStreamSelector`, and stop streams by `DacStreamTarget`.
- Add: Configure callback-stream tracking with a caller-provided state through `VgmCallbackStream::track_state_with` and configure SN76489 clock-divider and zero-period behavior with `Sn76489State::with_config`.
- Add: Expose VGM fadeout and initial-timestamp state, and an MDX streaming loop-boundary marker for audio players.
- Add: `mdx::compat::normalize_mdx_for_playback` decodes optional LZ-compressed MDX bodies before normalizing MXDRV16y track stubs.
- Add: Parse VGM extra headers independently and scan commands without copying data blocks.

### Fixed

- Fix: Track AY8910 tone key transitions using mixer, volume, and envelope selection rather than mixer alone.
- Fix: Track SN76489 latch-only pitch changes.
- Fix: Apply the reset volume LFO level before MDX key-on when an LFO delay is configured.
- Fix: Preserve DAC stream timing and fractional phase across frequency changes.
- Fix: Honor forward MDX jumps when a finite loop count is configured.
- Fix: Resolve VGM document loop positions correctly when an extra header is present.
- Fix: Write the raw MDX noise-control operand (`0xed`) to YM2151 register `0x0f`, including the noise-enable bit.
- Fix: Use the correct dual-chip and chip-variant flags in VGM header clocks, and preserve the flags when setting clocks.
- Fix: Parse and serialize SegaPCM addresses in little-endian order and use the correct byte for secondary-chip selection.
- Fix: Read the VGM volume modifier for version 1.50 and later when header space is available.

## v0.15.0

### Breaking API Changes

- [x] Change: Replace integer-to-`Instance` `From` with `TryFrom`; VGM builder methods now require a typed `Instance`.
- [x] Change: MDX serialization and source-map APIs now return `Result`; replace `try_to_bytes` with `to_bytes`.
- [x] Change: `ParseError` no longer implements `Clone`; UTF-16 errors are stored directly, and `ParseError::MdxConversion` is replaced by `GeneratorError`. Library errors use specific variants instead of `Other`, preserving `Error::source` chains.
- [x] Change: Add `max_ticks`, `max_commands_per_tick`, `max_output_commands`, and `max_decoded_pcm_samples` to `MdxToVgmOptions`. Update struct literals or use `..Default::default()`.

### Added

- [x] Add: Configurable, default-enabled limits for VGM data blocks, command runs and DAC expansion, and for MDX playback duration, command execution, output size and PCM caches.
- [x] Add: Tuple conversions from MDX packages and options into VGM documents, streams and command generators.
- [x] Add: Decoded PDX bank-table and sample-data source ranges.
- [x] Add: `Display` and `Error` implementations for `FNumberError`.

### Fixed

- [x] Fix: Prevent stack overflows during VGM stream processing and improve chunked-input performance.
- [x] Fix: Include decompressed VGM data in cumulative data block size limits.
- [x] Fix: Preserve the configured VGM fadeout duration with active DAC streams.
- [x] Fix: Improve mixed MDX PCM fadeout and avoid duplicate decoding of shared PDX samples.
- [x] Fix: Return errors for invalid byte ranges, compression parameters, F-number configurations, MDX pitches and jump layouts instead of panicking or producing invalid results.
- [x] Doc: Clarify that VGM playback defaults to one playthrough (`Some(1)`); use `set_loop_count(None)` for infinite looping.

## v0.14.0

- [x] Add: Initial MDX format support (`mdx` feature).
- [x] Add: Support streaming MDX playback with `VgmStream::from_generator`.
- [x] Fix: Correct YM2151 state tracking.

## v0.13.0

- [x] Fix: `VgmStream` no longer parses GD3 or trailing metadata as VGM commands after the final `EndOfData` during fadeout processing.
- [x] Fix: VGM files without a loop point ignore loop count and fadeout settings and stop at the first `EndOfData`.
- [x] Test: Added a builder-based regression test covering PCM DataBlock, loop point, GD3 metadata, loop count 2, and an 88200-sample fadeout.

## v0.12.0

- [x] Add: re-export VgmStreamResult.
- [x] Change: Changed the type of `chip_instance` in `Ay8910StereoMask` from `u8` to `Instance`. 
- [x] Fix: `vgm::parser` (`parse_vgm_command`) — fixed a panic (`range end index 3 out of range for slice of length 2`) in `VgmStream::push_chunk` when a dual-chip-#2 register-write command was split across chunk boundaries.

## v0.11.0

- [x] Add: `ChipVolume` now exposes a `relative` flag (decoded from bit 15 of the on-disk volume word) and a `volume_multiplier()` method returning the effective `f32` multiplier (`volume / 0x0100`) for relative entries, or `None` for absolute ones.
- [x] Fix: Fixed an issue where the start position for writing the DAC Stream register for Ym2612Port0Address2AWriteAndWaitN was incorrect in some cases.
- [x] Fix: Fixed an issue where the internal representation of `WaitNSample(n)` was pre-expanded to `n + 1`.

## v0.10.4

- [x] Refactor: `VgmStream` DAC stream — replaced the step-by-step mutable state machine with a purely computational model (`StreamSnapshot`); playback position and write timing are now derived from a `stream_start_sample` anchor and a `last_emitted_step` counter using integer arithmetic, eliminating `current_data_pos`, `next_write_sample`, `sample_fraction`, `remaining_commands`, and `stream_end_sample` from `StreamState`. Also fixed `LengthMode::Ignore` to match the VGM spec ("just change current data position" — no chip writes generated).
- [x] Fix: `VgmExtraHeader` (`parser`, `to_bytes`) — corrected `chip_clock_offset` and `chip_vol_offset` to be relative to their own field positions within the extra header (per VGM spec), rather than relative to the start of the extra header. 
- [x] Fix: Fixed an issue where the opcodes of the SN76489 and GG secondary chips were being treated as identical.

## v0.10.3

- [x] Fix: `VgmStream` DAC stream — `PlayUntilEnd` + `looped` via `StartStream`: end-of-bank was not detected when `block_end_pos` is `None` (now falls back to `data_bank_end`); removed spurious immediate re-read after natural-end loop restart so the post-wrap write is deferred to the next tick, matching libvgm `daccontrol_update` behaviour.
- [x] Fix: `vgm::command` (`spec_to_vgm_bytes`) — corrected dual-chip (secondary instance) encoding for all chip families: AY8910 secondary now sets bit 7 of the register byte instead of modifying the opcode; SegaPCM secondary now sets bit 7 of the address high byte; PSG secondary uses opcode `0x30`; YM-family secondary maps `0x5n` → `0xAn`; all other dual-chip-capable chips set bit 7 of the first parameter byte. Also fixed `MultiPcmBankSpec` opcode (`0xC3`).
- [x] Fix: `vgm::parser` (`parse_vgm_command`) — corrected dual-chip (secondary instance) decoding to match the encoding above: AY8910 (`0xA0`) now detects secondary via bit 7 of the register byte and strips the bit before building the spec; SegaPCM secondary detection uses bit 7 of the address high byte; YM-family `0xAn` opcodes are mapped back to their primary counterparts with `Instance::Secondary`; other dual-chip-capable chips derive instance from bit 7 of the first parameter byte.

## v0.10.2

- [x] Fix: `VgmStream` (Buffer source) — fixed a `ParseError` occurring on the second and subsequent loop iterations (`loop_count >= Some(2)`). `jump_to_loop_point()` now clears the internal buffer so stale bytes after `EndOfData` are not re-parsed as commands.

## v0.10.1

- [x] Fix: `README.md` - `VgmStream` — feeding raw byte chunks

## v0.10.0

- [x] Add: `VgmStream::seek_to_sample(target)` — rewinds to the loop point and fast-forwards to the given sample position within the current loop iteration.
- [x] Add: `VgmCallbackStream::seek_to_sample(target)` — same as `VgmStream::seek_to_sample` but also rebuilds chip state trackers correctly; user callbacks are suppressed during fast-forward.
- [x] Change: Reduce `VgmCommand` / `StreamResult` size from 40 to 24 bytes by boxing the `DataBlock` and `PcmRamWrite` variants.
  - Migration: `parse_data_block` continues to accept an owned `DataBlock`. When matching on `VgmCommand::DataBlock(db)`, `db` is now `Box<DataBlock>`; deref to pass it to `parse_data_block`:
    - Before: `parse_data_block(db)`
    - After: `parse_data_block(*db)` (or `parse_data_block(*db.clone())` if you need to keep the box)

## v0.9.3

- [x] Internal: Aggregation of VgmHeader Offset Position Calculation.
- [x] Fix: Setting an infinite loop using `set_loop_count`.

## v0.9.2

- [x] Change: `set_loop_count`: Normalise `Some(0)` to `Some(1)` and documented.

## v0.9.1

- [x] Change: Changed the parts where u64 was mistakenly used to usize.
- [x] Fix: Fixed an infinite loop occurring when loop_count reached saturation.

## v0.9.0

- [x] Change: `VgmHeader`: improve type-safety.
- [x] Add: `VgmHeaderMisc` struct. Expresses various other determinations made by VgmHeader.
- [x] Add: `VgmStream`: `from_vgm`, which uses raw VGM as storage.
- [x] Fix: `VgmStream`: respect VGM loop modifier.
- [x] Fix: `VgmStream`: respect DAC stream `LengthMode`(`Milliseconds`, `reverse`, `looped`).

## v0.8.0

- Add: `VgmBuilder::attach_data_block` helper (generic) for ergonomic DataBlock construction and addition.
- Change: `VgmBuilder::finalize()` relocates all `DataBlock` commands (VGM opcode `0x67`) to the start of the finalized command stream. In addition, DecompressionTable DataBlocks (those with `data_type == 0x7F`) are promoted ahead of other DataBlocks. The `loop_index` set as before is correctly tracked.
- Change: `VgmBuilder::set_loop_offset` behavior updated — the method now treats its argument as the Nth non-DataBlock command (0-based). This lets callers specify loop points without accounting for DataBlock commands that the builder relocates to the start of the finalized document.
  - Note / Migration: The prior behavior (specifying a loop by an index into the raw `VgmDocument::commands` vector, including DataBlock entries) is preserved under `VgmBuilder::set_loop_index`. However, as `finalize` may cause DataBlock movement, the use of `set_loop_offset` is recommended.
- Fix: When `loop_offset` is set, the correct `loop_samples` is now configured during `finalize`.

## v0.7.0

- Improve `DataBlock` type-safety.
  - New function: `soundlog::vgm::detail::build_data_block(data_block_type: &DataBlockType) -> DataBlock` — constructs the on-disk `DataBlock` bytes from a parsed `DataBlockType`.
  - Public API Change: The DAC Stream command now has type-safe `LengthMode`, `StreamChipType`, `DacStreamChipType` and `StartStreamFastCallFlags`.
- Extra header (v1.70+): introduce typed, round-trip-safe handling for extra-header entries by adding `soundlog::vgm::header::ChipClock` and `soundlog::vgm::header::ChipVolume`.
- Refactor (Gd3): Rename locale-specific field suffix `_jp` to `_origin` to match the new Gd3 specification.
  - Public API change: `Gd3` struct field names (and any serde keys or helper accessors) that ended with `_jp` have been renamed to end with `_origin`. Update downstream code that referenced the old `_jp` names.

## v0.6.0

- Enable runtime ChipState tracking for a variety of sound chips and add unit/integration tests to validate state and event behavior (e.g. frequency/key events, VGM parsing).
  - ay8910.rs
  - gamegear.rs
  - gb_dmg.rs
  - huc6280.rs
  - k051649.rs
  - nes_apu.rs
  - pokey.rs
  - saa1099.rs
  - sn76489.rs
  - vsu.rs
  - wonderswan.rs
  - y8950.rs
  - ym2151.rs
  - ym2203.rs
  - ym2413.rs
  - ym2608.rs
  - ym2610b.rs
  - ym2612.rs
  - ym3526.rs
  - ym3812.rs
  - ymf262.rs
  - ymf271.rs (NOT WORKING)
  - ymf278b.rs

## v0.5.0

- **Change (Builder)**: `VgmBuilder::finalize()` now ensures a finalized document contains an explicit end marker. If the assembled command stream does not already include an `EndOfData` command, `finalize()` appends one to the end of `commands`. This makes documents constructed via the builder safe to serialize and stream without requiring callers to remember to add an explicit terminator.
  - Note: `VgmDocument::to_bytes()` still intentionally does not append `EndOfData` automatically. The builder's behavior is a convenience for programmatic construction flows; manually-assembled `VgmDocument` values continue to require explicit termination by the caller.
  - Added unit tests covering finalize behavior: `test_finalize_appends_end_of_data_when_missing` and `test_finalize_does_not_duplicate_end_of_data`.
- **Docs**: README updated to document the builder's EndOfData append behavior and to clarify differences between `VgmBuilder::finalize()` and `VgmDocument::to_bytes()` semantics.
- **Breaking change (streaming)**: `VgmStream::push_chunk()` no longer parses or strips the VGM header from provided bytes and treats pushed input as command/data bytes only. When using `push_chunk()` you must supply only the serialized command/data region starting at the header's `data_offset` (i.e. begin at offset `0x34 + header.data_offset`). Supplying the full file including the header will not be interpreted as expected. If you already have a parsed `VgmDocument`, prefer `VgmStream::from_document()` which handles header/commands automatically. The README includes guidance about this usage.
- Internal change (chip state API): `ChipState::read_register` no longer has a default implementation that returned `None`. Implementors must now provide an explicit `read_register` implementation. This avoids accidental always-None semantics and makes register-read behavior explicit for each chip state implementation. Update any custom `ChipState` implementations accordingly.
- **Breaking change (floating-point types / MCU compatibility)**: Many internal and public APIs that previously used `f64` have been migrated to `f32` to improve performance and reduce binary size on MCU targets (for example, ESP32-S3) which typically lack a hardware `f64` FPU. This is a breaking change for some public types and signatures — for example, the clock field in `VgmHeader::ChipInstances` is now `f32`, and some `track_state` / callback signatures that accepted `f64` now use `f32`. Update downstream code that relied on `f64` parameters or tuple element types accordingly.
- **Fix (VgmCallbackStream)**: Treat Game Gear PSG writes as SN76489/PSG hardware by initializing the SN76489 state tracker for `GameGearPsg` instances. This ensures Game Gear PSG register writes are tracked and reported consistently with SN76489 behavior.
- **Fix (Pwm state tracking)**: Add `PwmState` to track PWM (Sega 32X) register writes. `PwmState` stores register values using `ArrayStorage<u32, 256>` and masks written values to the lower 24 bits to match the PWM spec. PWM writes are exposed via callbacks (`on_pwm_write`) and tracked by `VgmCallbackStream`.
- **Fix (extra header parsing/serialization)**: Make parsing of VGM `extra_header` more tolerant of real-world files that contain invalid or non-canonical offsets. The parser now safely falls back when `chip_clock_offset` or `chip_vol_offset` point inside the header area, reads the actual data where present, and normalizes `header_size` and the offset fields after parsing so subsequent serialization does not corrupt header bytes.
- **Docs (storage)**: Expanded rustdoc for storage implementations to clarify `SparseStorage<R,V>` memory behavior and capacity bounds. In particular, the effective maximum number of distinct entries is bounded by the register address type `R` (for example, `u8` → 256 entries, `u16` → 65,536 entries). `ArrayStorage` and `CompactStorage` continue to provide fixed bounds; `SparseStorage` uses a `HashMap` and thus its potential memory usage should be considered when using wider address types.
- **Tests**: Added unit tests for the new finalize behavior and ensured existing test suite passes. This release includes several additional test improvements around VGM parsing/serialization.

## v0.4.0

- **New**: Add `VgmCallbackStream`, a wrapper around `VgmStream` that provides callback support for chip register writes with automatic state tracking and event detection. Register callbacks using `on_write()` with chip-specific spec types (e.g., `Ym2612Spec`, `Sn76489Spec`) to receive notifications with optional `StateEvent` information for key-on/off, tone changes, and other notable events.
  - Add `track_state<S: ChipState>()` method to enable state tracking for specific chip instances with clock frequency information.
  - Add `track_chips()` method to automatically enable state tracking for all chips defined in `ChipInstances`.
  - Callbacks receive `Instance`, chip-specific spec, sample count, and optional `Vec<StateEvent>` when notable state changes occur.
- **New**: Add `chip::event` module (moved from `chip::state::event`) with `StateEvent` enum that represents notable chip state changes including `KeyOn`, `KeyOff`, `ToneChange`, `VolumeChange`, `TimbreChange`, and chip-specific events.
- **Breaking change**: `VgmHeader::chip_instances()` now returns `ChipInstances` (a newtype wrapping `Vec<(Instance, Chip, f64)>`) instead of `Vec<(Instance, Chip)>`. The new type includes clock frequency information for each chip instance. Use `ChipInstances::iter()` or iterate over the inner `Vec` to access the tuples.

## v0.3.0

- **New**: Add `VgmStream`, an iterator-based, low-memory VGM stream processor that accepts raw VGM bytes (`push_chunk`) or a pre-parsed `VgmDocument` (`from_document`) and emits `VgmCommand` values incrementally. `VgmStream` handles DAC stream control, DataBlock storage/decompression, and automatically expands stream-generated chip writes during `Wait` periods.
  - `VgmStream` includes configurable memory limits for accumulated data blocks (default 32 MiB). Use `set_max_data_block_size()` to adjust the limit, and `max_data_block_size()` / `total_data_block_size()` to query current limits and usage. When the limit is exceeded, `ParseError::DataBlockSizeExceeded` is returned.
  - **Security**: `push_chunk()` now enforces a configurable maximum buffer size limit (default 64 MiB) to prevent unbounded memory growth from untrusted input. Returns `Result<(), ParseError>` instead of being infallible. Use `set_max_buffer_size()` / `max_buffer_size()` to configure and query the limit.
  - **Security**: Added comprehensive documentation warnings about infinite loop behavior when `loop_count` is not set. Users processing untrusted VGM files should always call `set_loop_count(Some(n))` to prevent infinite loops.
  - Add `set_loop_count()` / `current_loop_count()` to control loop iteration limits.
  - Add `set_fadeout_samples()` / `fadeout_samples()` to configure fadeout grace period after loop end.
  - Add `reset()` to clear parser state and buffers.
  - Add `get_uncompressed_stream()` and `get_decompression_table()` to inspect stored stream data.
- **New**: Add `VgmHeader::from_bytes(&[u8])` helper function to parse VGM headers from byte slices with detailed error reporting (`HeaderTooShort`, `InvalidIdent`, `OffsetOutOfRange`). `TryFrom<&[u8]>` for `VgmHeader` is implemented using this helper.
- **New**: Add `DacStreamChipType` enum to provide type-safe chip type values for DAC stream control commands.
- **Breaking change**: `VgmStream::push_chunk()` now returns `Result<(), ParseError>` instead of being infallible, to support buffer size limit enforcement and proper error handling.
- **Breaking change**: `Ay8910StereoMask` is now a regular struct with fields (`chip_instance`, `is_ym2203`, `left_ch1`, `right_ch1`, etc.) instead of a tuple struct wrapping `u8`. Access fields directly via `mask.chip_instance`, `mask.left_ch1`, etc. `Ay8910StereoMaskDetail` has been removed (merged into `Ay8910StereoMask`). The `parse_ay8910_stereo_mask()` function has been removed as it's no longer needed—use `Ay8910StereoMask::from_mask()` to parse from a byte.
- **Fix**: VGM header parsing updated to follow the VGM specification. Main-header fields are only read when defined by the file's declared VGM version; `data_offset` is used only for VGM >= 1.50; extra-header (v1.70+) offsets are interpreted relative to the extra-header start. Serialization was adjusted for round-trip compatibility and unit tests were added to cover these cases.

## v0.2.0

- Add `VgmDocument::sourcemap` to produce absolute file offsets for each command, so callers can map commands back to their byte ranges in the serialized VGM (respects header/data layout, extra-header placement and GD3 offsets).
- Fix encoding/decoding of `Instance::Secondary` opcodes: implement symmetric writer/parser mapping (PSG special-case 0x50↔0x30/0x3F, YM-family 0x5n↔0xAn, and other chips using the high-bit (0x80) to indicate the second instance), improving round-trip and historical opcode compatibility.
- Add `vgm::detail` module with `parse_data_block()` function to parse VGM data blocks (command 0x67) into detailed types including uncompressed/compressed streams, ROM/RAM dumps, decompression tables, and RAM writes with chip-specific type information.
- Add `BitPackingCompression::decompress()` and `DpcmCompression::decompress()` methods that decompress data in-place (modifying `self.data`) instead of returning a new `Vec<u8>`, improving memory efficiency.
- Add `Ay8910StereoMaskDetail` structure and `parse_ay8910_stereo_mask()` function to parse AY8910 stereo mask bytes into detailed channel/speaker configuration with individual boolean fields for left/right channels 1-3, chip instance, and YM2203/AY8910 selection.

## v0.1.0 — Initial release

- First public release of `soundlog`.
- Provides a VGM builder and parser, GD3 metadata handling, extra-header support, and a typed `vgm::command` API.
- See README and crate documentation for usage examples and migration notes.
