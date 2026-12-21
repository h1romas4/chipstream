# Changelog

## v0.8.0

### Breaking API Changes

- Update the `soundlog` dependency to 0.23.0; public MDX document types now
  come from that version.

## v0.7.0

### Breaking API Changes

- Update the `soundlog` dependency to 0.22.0; public MDX document types now
  come from that version.

### Dependencies

- Update `pest` and `pest_derive` to 2.9.7.

## v0.6.0

### Breaking API Changes

- Update the `soundlog` dependency to 0.21.0; public MDX document types now
  come from that version.

## v0.5.0

### Changed

- [x] Change: Update the soundlog dependency to 0.20.0.

## v0.4.0

### Changed

- [x] Change: Update the soundlog dependency to 0.19.0.

## v0.3.0

### Added

- [x] Add: Expand single-line MML macros in track commands, with original-source diagnostics and source maps.

### Changed

- [x] Change: Update the soundlog dependency from 0.15.0 to 0.16.0.

## v0.2.0

### Breaking API Changes

- [x] Remove: Legacy post-failure source lookup APIs and `mdx::SourcePosition`; use `mdx::frontend` with the `source-map` feature instead.
- [x] Change: `CompileError::InvalidValue.value` is now `i32` instead of `i64`.
- [x] Change: Add `RepeatDepthExceeded` variants to `ParseError` and `CompileError`; update exhaustive matches.

### Added

- [x] Add: Opt-in `source-map` frontend APIs with borrowed source snapshots, structured diagnostics, syntax ranges and finalized MDX source maps.
- [x] Add: UTF-8 source spans and optional line/UTF-16 position indexes.
- [x] Add: `mdx::MAX_REPEAT_DEPTH` exposes the shared repeat nesting limit.

### Fixed

- [x] Fix: Reject repeat nesting beyond 64 levels during parsing and compilation, including edited ASTs, instead of overflowing the stack; mapped diagnostics identify the rejected bracket.

## v0.1.0

- [x] Add: Initial MXDRV MML support, including parsing and MDX compilation.
