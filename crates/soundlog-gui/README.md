# soundlog-gui

`soundlog-gui` provides a graphical inspector for VGM, MDX, XGM, and S98 data processed
by the `soundlog` library. It contains the AST view, byte viewer, and format
source mapping used by the native GUI.

Inspect parsed VGM, MDX, XGM, and S98 structure, browse the raw bytes, and navigate
between the displayed data and its source locations.

This crate is temporarily excluded from the root workspace. Run it from the
repository root with:

```bash
cargo run --manifest-path crates/soundlog-gui/Cargo.toml --release
```

## Executables

### `soundlog-inspector`

Open an empty document, or pass a VGM, MDX, XGM/XGZ, or S98 file to inspect:

```bash
soundlog-inspector [FILE]
```

Gzipped input files are decompressed automatically.
