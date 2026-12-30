# Development

## Build

Install Rust from <https://rustup.rs> with the default MSVC toolchain, and let it install the Visual Studio Build Tools if asked. Then:

```
cargo build --release
cargo test
```

You get `target\release\tasksched.exe` (the window) and `target\release\tasksched-bench.exe` (timings without a window, printed and saved to `bench.txt`).

## Compare with taskschd.msc

`scripts\compare-schedulers.ps1` times tasksched and the built-in Task Scheduler side by side; the README's speed chart comes from it. Run it as administrator after a release build. It turns task History on, runs its own test task many times to fill the log, and deletes the task at the end. The events stay in the log.

## README pictures

- **Screenshot:** `cargo uitest-sandbox --readme-shot` takes `main-window.png` in Windows Sandbox with a few sample tasks, so nothing from your PC is in it. Copy it to `docs\images`. The "Readme numbers" workflow on GitHub also takes one, and runs the comparison above.
- **Header:** `python3 assets/make_header.py <Inter Bold font file>` draws `docs/images/header-*.svg`.

## Releases

Raise `version` in `Cargo.toml` and `Cargo.lock` and merge that to `main`. The Release workflow then tests, builds and publishes `tasksched.exe` as a GitHub release. Pull requests that change `Cargo.toml` do the same without publishing.

Raise the version in the pull request itself: a new feature is a minor bump (0.1.0 to 0.2.0), a fix alone is a patch bump (0.2.0 to 0.2.1), and docs or tests alone need none.

## UI test (slow, opt-in)

`cargo uitest` starts the real app and clicks through everything a user can click: every menu, every folder in the tree, both lists and their column headers, the History filter, the right-click menu, Run/End/Enable/Disable/Delete, and the Create Task and Properties dialogs (every tab, button, check box, trigger type, the date picker and Browse). Each screen gets automatic checks for cut-off text, overlapping controls, controls sticking out of their parent, scroll bars with nothing to scroll, label backgrounds that don't match, and leftover paint (after a repaint, a resize, or switching tabs). It also notices hangs, crashes and the keyboard focus getting lost or stuck.

- It is never built by `cargo build`, `cargo test` or `cargo run` (it needs the `uitest` feature).
- It only changes its own throwaway tasks in a `\TaskschedUITest` folder and deletes them at the end.
- It sends real mouse and keyboard input, so don't touch the PC while it runs. A full run takes about 4 minutes.
- Screenshots and `report.md` go to `target\uitest\<date-time>\`. The exit code is non-zero if anything was found.

```
cargo uitest                  # everything
cargo uitest --quick          # only the first few folders of the tree (about 2 minutes)
cargo uitest --only=create    # just the steps whose name contains "create"
```

### In Windows Sandbox

`cargo uitest-sandbox` runs the same test inside a fresh Windows Sandbox, so its mouse and keyboard input stays in there and you can keep using the PC. It builds both exes, starts a sandbox with no network, copies the exes in, runs the test, copies the report back to `target\uitest\sandbox-<date-time>\` and always destroys the sandbox. `--quick` and `--only=` work as above.

- Needs Windows 11 Pro, Enterprise or Education 24H2 or later with Windows Sandbox turned on, and the [sandbox-mcp](https://github.com/shanselman/sandbox-mcp/releases) CLI: unpack its portable ZIP and set `SBX` to the full path of its `sbx.cmd` (or put that folder on the PATH). `sbx doctor` checks the PC.
- The sandbox window may be minimized or covered while it runs. Starting the sandbox adds about 25 seconds: a quick run takes about 3½ minutes, a full one about 4½.
- Only there, the test also makes a local account and saves tasks for it and for SYSTEM.
- Not covered there: your own tasks and their History (the sandbox has a fresh Task Scheduler with only Windows' own tasks) and your own display scale (the sandbox runs at 100 %).

```
$env:SBX = "C:\path\to\sandbox-mcp\sbx.cmd"   # where you unpacked the ZIP
cargo uitest-sandbox --quick
```

## Run-as test

`tests/run_as.rs` saves a task as SYSTEM, another user, a group and so on, runs it and checks who it ran as. It needs administrator rights and a throwaway account, so it is skipped by `cargo test` and runs on GitHub ("Run-as test") when a pull request changes that code. The same workflow clicks through the run-as fields and keeps the screenshots.

## Icon test

`tests/icon_ui.rs` checks the app icon the way Windows shows it: inside `tasksched.exe`, as Explorer draws it at every view size (Small to Extra large, at 100 to 200 % display scale), and on the running window's title bar and taskbar. It is not part of a normal `cargo test`. Run it after a build:

```
cargo test --release --test icon_ui -- --ignored --nocapture
```

It starts the app for a few seconds but never clicks. Every image it checked is saved under `target\tmp\icon_ui\`.

## App icon

`assets/tasksched.ico` is original artwork made by `assets/make_icon.py` ("rs" set in Alfa Slab One, SIL OFL, in `assets/fonts/`). `build.rs` embeds it with the Windows SDK's `rc.exe`.

## Unsafe code policy

Nearly all `unsafe` here is Win32/COM FFI. Clippy enforces the rules (see `[lints]` in `Cargo.toml` and `clippy.toml`):

- Every `unsafe` block needs a `// SAFETY:` comment saying why it is sound, and every `unsafe fn` a `# Safety` section.
- APIs tied to real Rust memory-safety bugs in Microsoft's FORGE lab report (Nov 2026) are banned: unchecked UTF-8 and slice access, `Vec::set_len`, `mem::zeroed`/`transmute`, `env::set_var`, and `process::exit`. A justified use needs `#[expect(clippy::disallowed_methods, reason = "...")]`.
- Never pass pointers through window messages: any process on the desktop can post to our window. Workers queue results in `INBOX` and post a bare wake-up.
- Validate sizes and union tags the OS hands back before reading them (see `history::render`).

Run the same check as CI from any OS:

```sh
rustup target add x86_64-pc-windows-msvc
cargo clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings
```
