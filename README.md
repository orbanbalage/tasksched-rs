# tasksched

A fast, non-blocking front end for the built-in Windows Task Scheduler, written in Rust with classic Win32.
It browses every task folder, runs, ends, enables, disables and deletes tasks, and shows filterable History, all without freezing. It also measures itself so we can compare it against `taskschd.msc`.

Requires Windows 10 or 11.

## How it works

- Tasks come from the Task Scheduler COM API (`ITaskService`) on a background thread.
- History is the `Microsoft-Windows-TaskScheduler/Operational` event log. It is read newest first, 256 events per page, on a second background thread. Clicking another task cancels the old query.
- Run, end, enable, disable and delete also run on the background Task Scheduler thread; the row updates when the service answers.
- The task list refreshes itself every 5 seconds in the background, keeping your selection and scroll position.
- History refreshes every 5 seconds too. It only asks the event log for events newer than the newest one shown, so a refresh costs almost nothing, and new events appear on top without moving the rows you are looking at.
- The History filter runs over the rows already loaded, so it updates as you type.
- Both lists are virtual ListViews, which only draw the visible rows.
- The UI thread never waits on COM or the event log.

## Build

1. Install Rust from <https://rustup.rs> (pick the default MSVC toolchain, and let it install the Visual Studio Build Tools if asked).
2. In this folder run:

   ```
   cargo build --release
   ```

You get `target\release\tasksched.exe` (the window) and `target\release\tasksched-bench.exe` (headless timings).

The app icon (`assets/tasksched.ico`) is original artwork made by `assets/make_icon.py` ("rs" set in Alfa Slab One, SIL OFL, in `assets/fonts/`), and `build.rs` embeds it with the Windows SDK's `rc.exe`.

## Measure (please send me the results)

Run these from an **administrator** terminal, so all tasks and the full history are visible. Make sure History is enabled (in taskschd.msc: Action > Enable All Tasks History) and has been on for a while.

1. **Log size:** `wevtutil gli Microsoft-Windows-TaskScheduler/Operational` (note `numberOfLogRecords` and `fileSize`).
2. **Headless timings:** `target\release\tasksched-bench.exe`. It prints the results and saves them to `bench.txt`.
3. **The prototype window:** start `target\release\tasksched.exe`. The status bar shows how long the task list and History took. Click through several tasks quickly and check that the window stays responsive.
4. **The stock tool, for comparison** (a phone stopwatch is fine):
   - time from starting `taskschd.msc` until the task list in Task Scheduler Library appears
   - pick a task, open its History tab, and time until events appear
   - click 5 different tasks quickly with the History tab open, and note whether it freezes and for how long

Send `bench.txt`, the status bar text (a screenshot is fine), and your stopwatch numbers.

## Using it

- Pick a folder on the left. Selecting a folder shows the History of all tasks; selecting a task shows its own History.
- **Action** menu, or right-click a task: Create Task, Properties, Import Task, Export, Run, End, Enable, Disable, Delete, Refresh.
- **Create Task** (Ctrl+N) and **Properties** (double-click a task) open a dialog with General, Triggers, Actions and Settings tabs. Editing keeps any settings the dialog doesn't show (repetition, event triggers, network conditions and so on). Triggers you can add and edit: one time, daily, weekly, at log on, at startup. To edit one, select it, change the fields below the list and press **Update selected**; its other settings (repetition, expiry, time zone and so on) stay, even if you change its type. Only a delay is dropped when you switch between a timed trigger and a log on or startup one. Triggers of other kinds are kept and can be deleted.
- **Import Task…** reads an exported task XML file (UTF-16 or UTF-8) and opens it in the Create Task dialog, named after the file, so you can rename it or give the account password before it is registered in the selected folder. **Export…** saves the selected task as UTF-16 XML, the same format `taskschd.msc` and `schtasks /xml` use.
- Keyboard: **Enter** runs and **Del** deletes the selected task (with a confirmation), **Ctrl+N** creates a task, **F5** refreshes, **Tab** moves between panes.
- Changing tasks in system folders needs an administrator terminal; otherwise you get an "access denied" message.

## Known limits

- The dialog can't yet add or edit monthly, event or idle triggers, or change the account a task runs as.
- An installer is still to come (rest of step 4).
- History shows time, event ID, level and category. The full event message is not rendered yet.
- Tasks the current user isn't allowed to read are skipped.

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
- Not covered there: your own tasks and their History (the sandbox has a fresh Task Scheduler with only Windows' own tasks) and your own display scale (the sandbox runs at 100 %).

```
$env:SBX = "C:\path\to\sandbox-mcp\sbx.cmd"   # where you unpacked the ZIP
cargo uitest-sandbox --quick
```

## Icon test

`tests/icon_ui.rs` checks the app icon the way Windows shows it: inside `tasksched.exe`, as Explorer draws it at every view size (Small to Extra large, at 100 to 200 % display scale), and on the running window's title bar and taskbar. It is not part of a normal `cargo test`. Run it after a build:

```
cargo test --release --test icon_ui -- --ignored --nocapture
```

It starts the app for a few seconds but never clicks. Every image it checked is saved under `target\tmp\icon_ui\`.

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
