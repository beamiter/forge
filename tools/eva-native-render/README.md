# Native offscreen Eva text fixture

This tiny harness imports **the same `src/eva_companion_paint.rs`** used by Forge's GTK label. Anvil's matching source is identical. It is intentionally independent of GTK initialization, Unix sockets and a desktop display.

```sh
# From the Forge checkout, with Rust and Pango/Cairo development libraries
# installed and their pkg-config/runtime loader paths configured.
mkdir -p qa/eva-native
cargo test --locked --manifest-path tools/eva-native-render/Cargo.toml --all-targets
cargo run --quiet --locked --manifest-path tools/eva-native-render/Cargo.toml > qa/eva-native/frames.json
XDG_CACHE_HOME="$PWD/qa/eva-native/.cache" python3 tools/eva-native-render/render.py qa/eva-native/frames.json qa/eva-native
```

The native `libpango`, `libpangocairo` and `libcairo` libraries shape and draw 8 skins × 13 poses at 96, 144 and 192 DPI (100%, 150% and 200%). The JSON records measured pixel extents, provenance, seed, elapsed time, frame index and candidate, input and approval rectangles. The renderer writes a PNG for each of the 104 combinations at 96 DPI and for all 8 idle skins at 144 and 192 DPI. Git tracks the measurements and `native-contact-sheet.png` and ignores the raw frames and individual PNGs.

This verifies offscreen glyph colors, measurable bounds and non-overlapping admission examples. It does **not** verify GTK window composition, live callback timing, SIGSTOP pixel retirement, Unix IPC, real IME, a GPU, or a microphone. The live app additionally uses a GTK snapshot clip widget whose measured allocation and clip are the admitted native rectangle.

The build script extracts `safe_edge` and `safe_size` from Forge's GTK code. The geometry test replays all 312 measured extents using the same vendored `companion-protocol` implementation as Forge. It checks the admitted size, avoids the input and approval regions, and verifies that the companion stays hidden when the entire viewport is excluded. Keep the fixture's `eva-character-atlas` revision aligned with the root `Cargo.toml` when updating the artwork.
