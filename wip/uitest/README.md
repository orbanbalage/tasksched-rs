# WIP: UI test suite (not built yet)

Unfinished pieces of `cargo uitest`, kept outside `src/bin` so the normal build is unaffected.

- `png.rs` - minimal PNG writer for screenshots (fixed-Huffman deflate).
- `win.rs` - window enumeration, SendInput clicks and keys, cross-process control memory (`Remote`), screen capture.
- `checks.rs` - automatic checks: controls outside their parent, overlapping siblings, cut-off text (labels, checkboxes, buttons, list column titles, status bar), scrollbars with nothing to scroll, label backgrounds that differ from their surroundings, pixel diff for leftover paint.

Not done: `main.rs` (the scenarios that drive the main window and the dialogs), the Cargo features it needs (Win32_System_Threading, Win32_System_Memory, Win32_System_Diagnostics_Debug, Win32_Graphics_Dwm), the `uitest` alias in `.cargo/config.toml`, the report, and a first run. None of this code has been compiled yet.
