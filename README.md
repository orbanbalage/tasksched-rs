# tasksched

A fast, non-blocking front end for the built-in Windows Task Scheduler, written in Rust with classic Win32.
This is the **read-only prototype** (step 2): it lists every task and shows History without freezing, and it measures itself so we can compare it against `taskschd.msc`.

Requires Windows 10 or 11.

## How it works

- Tasks come from the Task Scheduler COM API (`ITaskService`) on a background thread.
- History is the `Microsoft-Windows-TaskScheduler/Operational` event log. It is read newest first, 256 events per page, on a second background thread. Clicking another task cancels the old query.
- Both lists are virtual ListViews, which only draw the visible rows.
- The UI thread never waits on COM or the event log.

## Build

1. Install Rust from <https://rustup.rs> (pick the default MSVC toolchain, and let it install the Visual Studio Build Tools if asked).
2. In this folder run:

   ```
   cargo build --release
   ```

You get `target\release\tasksched.exe` (the window) and `target\release\tasksched-bench.exe` (headless timings).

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

## Known limits of this prototype

- Read-only: no run, enable, disable, or edit yet (that is step 3).
- History shows time, event ID, level and category. The full event message is not rendered yet.
- Tasks the current user isn't allowed to read are skipped.
