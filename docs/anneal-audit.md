# Auditing `unsafe` with Anneal

[Anneal](https://github.com/google/anneal) is Google's alpha formal verifier
for Rust. You give it your program, a specification written in Lean 4, and a
proof; it checks them against the compiler's MIR and issues a receipt of what
is proven and what is assumed. It is not a linter: it does not scan for bugs on
its own.

## Why `cargo anneal verify` can't run on tasksched yet

Anneal `0.2.0-alpha` (pinned here at `ab2f533`) refuses this crate before
verification starts, for several independent reasons:

- **Dependencies.** It only verifies crates with no normal dependencies. We
  depend on `windows`.
- **Target.** It only supports `x86_64-unknown-linux-gnu`. On Linux our
  `lib.rs` is `#![cfg(windows)]`, so the crate is empty there.
- **Manifest.** `[profile.release]` in `Cargo.toml` is refused, and so are
  multi-target packages (we have a lib and two bins).
- **FFI.** Code outside the Rust abstract machine (every Win32/COM call) is
  unchecked by design and has to be axiomatized by hand in Lean.
- **Supported subset.** Profile v1 covers pointer-free scalar code; raw
  pointers, unions, closures, `thread_local!`, `Drop` impls and calls to
  `unsafe fn` are refused or only partly modeled in the experimental Profile v2.

## What we can run: Anneal's coverage scanner

`tools/anneal-scan.sh` runs Anneal's own `anneal-corpus-scan` driver over the
crate (type-checked for `x86_64-pc-windows-msvc`, so it runs on Linux or WSL
and needs no Windows machine). It reports, per function, which constructs and
unsafe operations keep it out of Anneal's verifiable subset. Re-run it when
Anneal's supported subset grows, or after refactoring unsafe code.

```sh
tools/anneal-scan.sh            # JSON report in target/anneal-scan/
```

## Results (2026-12-09)

| | |
| --- | --- |
| Functions scanned | 133 |
| Lines scanned | 1,527 |
| Lines with no direct blocker | 54 (6 trivial safe functions in `tasks.rs` / `history.rs`) |
| Functions Anneal could verify end to end | **0** |

Unsafe operations found, all reported as `unsupported`:

| Count | Kind | Where |
| ---: | --- | --- |
| 188 | FFI call (`unsafe fn` from `windows`) | everywhere |
| 37 | raw pointer dereference | `ui::{on_notify, wndproc, run, layout, ...}`, `history::render`, `util::filetime_local` |
| 33 | pointer/integer cast | `HWND`/`LPARAM` round-trips in `ui.rs` |
| 7 | union field read | `history::render` (`EVT_VARIANT`), `tasks::variant_i32` (`VARIANT`), `ui::build_tree` |
| 2 | thread-local access | `ui::STATE` |

## Manual follow-ups from the non-FFI hot spots

Anneal can't prove these, so they are worth a human look:

1. **`ui::post<T>` / `wndproc`.** `post` is generic over `T`, and `wndproc`
   picks the type to `Box::from_raw` by message id. The pairs match today
   (`WM_APP_TASKS`/`TasksMsg`, `WM_APP_ACTION`/`ActionMsg`,
   `WM_APP_HIST`/`HistMsg`), but nothing enforces it. A typed `post_tasks`,
   `post_action`, `post_hist` (or a single enum payload) would make a
   mismatch a compile error. Messages still queued when the window is
   destroyed leak, which is harmless at exit.
2. **`history::render`.** It reads `EVT_VARIANT` union fields without checking
   each value's `Type`. The buffer is zero-initialized so this is not UB, but
   a `EvtVarTypeNull` property silently becomes 0. Checking `Type` first would
   make that explicit.
3. **`ui::on_notify`.** It casts `lparam` to `NMLVDISPINFOW` and other `NM*`
   structs. It already matches on both `idFrom` and `code`, which is what keeps
   those casts sound; keep it that way when adding controls.
