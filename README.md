<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/header-dark.svg">
  <img src="docs/images/header-light.svg" width="520" alt="tasksched-rs">
</picture>

**The Windows Task Scheduler, without the wait.**<br>
A native front end for the tasks already on your PC, written in Rust. Click a task and its History is there.

[![clippy](https://github.com/orbanbalage/tasksched-rs/actions/workflows/clippy.yml/badge.svg?branch=main)](https://github.com/orbanbalage/tasksched-rs/actions/workflows/clippy.yml)
[![Latest release](https://img.shields.io/github/v/release/orbanbalage/tasksched-rs)](https://github.com/orbanbalage/tasksched-rs/releases/latest)
![Windows 10 and later](https://img.shields.io/badge/Windows-10%2B-0078D4)
![Built with Rust](https://img.shields.io/badge/built_with-Rust-D34516?logo=rust)
[![License: MIT](https://img.shields.io/badge/license-MIT-3f8ae6)](LICENSE)

<a href="https://buymeacoffee.com/orbanbalage"><img src="https://img.buymeacoffee.com/button-api/?text=Buy+me+a+coffee&amp;emoji=&amp;slug=orbanbalage&amp;button_colour=FFDD00&amp;font_colour=000000&amp;font_family=Cookie&amp;outline_colour=000000&amp;coffee_colour=ffffff" height="44" alt="Buy me a coffee"></a>

[Get it](#get-it) · [What it does](#what-it-does) · [Shortcuts](#shortcuts) · [How it stays fast](#how-it-stays-fast) · [Development](docs/development.md)

<img src="docs/images/main-window.png" width="900" alt="The main window: folders on the left, a folder's tasks at the top right, and the selected task's History with a filter box below">

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/speed-dark.svg">
  <img src="docs/images/speed-light.svg" width="800" alt="Open a task's History: tasksched-rs 0.05 s, built-in Task Scheduler 3.9 s. Launch to task list: tasksched-rs 0.37 s, built-in Task Scheduler 2.3 s">
</picture>

[Measured on 30 December 2026](https://github.com/orbanbalage/tasksched-rs/actions/runs/52650628489), from outside and in the same way for both. History is timed until the first events appear. Run it on your own PC with `scripts\compare-schedulers.ps1`.

## Get it

**[Download tasksched.exe](https://github.com/orbanbalage/tasksched-rs/releases/latest/download/tasksched.exe)** for 64-bit Windows 10 or later. It's a single file with nothing to install. Older versions are on the [releases page](https://github.com/orbanbalage/tasksched-rs/releases).

The .exe isn't code-signed, so Windows may show "Windows protected your PC" the first time. Choose **More info**, then **Run anyway**.

<details>
<summary><b>Build it yourself</b></summary>
<br>

You need Rust from [rustup.rs](https://rustup.rs) with the default MSVC toolchain.

```
git clone https://github.com/orbanbalage/tasksched-rs
cd tasksched-rs
cargo build --release
target\release\tasksched.exe
```

</details>

Run it as administrator to see every task and to change the ones in system folders. History is off by default in Windows. To turn it on, run this once as administrator:

```
wevtutil sl Microsoft-Windows-TaskScheduler/Operational /e:true
```

## What it does

- **Your existing tasks.** It talks to the Task Scheduler service built into Windows, so there is nothing to migrate and you can switch back any time.
- **History you can use.** Pick a task to see its events, or a folder to see everyone's. Filter by date, event ID, level or category as you type.
- **Run, end, enable, disable, delete.** From the menu, a right-click or the keyboard.
- **Create and edit tasks.** General, Triggers, Actions and Settings tabs. Run a task as any account, also while nobody is logged on. Whatever the dialog doesn't show, such as repetition or network conditions, is kept as it was.
- **Import and export.** The same XML format as `taskschd.msc` and `schtasks /xml`.
- **Always current.** Tasks and History refresh every 5 seconds without losing your place.

<details>
<summary><b>How does it compare with the built-in Task Scheduler?</b></summary>
<br>

| | tasksched-rs | Built-in Task Scheduler |
|---|:---:|:---:|
| Open a task's History (4,776 events) | 0.05 s | 3.9 s |
| Launch to task list | 0.37 s | 2.3 s |
| Run, end, enable, disable, delete | ✅ | ✅ |
| Create and edit tasks, XML import and export | ✅ | ✅ |
| Filter History as you type | ✅ | ❌ |
| Change an existing trigger | ✅ | ✅ |
| Add or change monthly, on-event and on-idle triggers | ❌ existing ones are kept | ✅ |
| Change the account a task runs as | ✅ | ✅ |
| Full text of a History event | ❌ | ✅ |
| Other computers | ❌ | ✅ |

</details>

## Shortcuts

| Key | Does |
|---|---|
| <kbd>Enter</kbd> | Run the selected task |
| <kbd>Del</kbd> | Delete it, after asking |
| Double-click | Open its Properties |
| <kbd>Ctrl</kbd>+<kbd>N</kbd> | Create a task |
| <kbd>F5</kbd> | Refresh now |
| <kbd>Tab</kbd> | Move between folders, tasks, filter and History |

## How it stays fast

The window never waits for Windows. One background thread talks to the Task Scheduler service and another reads the event log, newest events first, 256 at a time. Click another task and the old read is dropped.

```mermaid
flowchart LR
    UI["Window<br>draws only visible rows"] -- "list, run, save" --> T["Task thread"]
    UI -- "show History" --> H["History thread<br>256 events at a time"]
    T --> S[("Task Scheduler<br>service")]
    H --> L[("Windows<br>event log")]
    T -- "rows ready" --> UI
    H -- "page ready" --> UI
```

A refresh only asks the log for events newer than the newest one on screen, so it costs next to nothing.

## Contributing

[docs/development.md](docs/development.md) covers building, the click-through UI test that runs in Windows Sandbox, the speed comparison, releases, and the rules for `unsafe` code. Licensed under [MIT](LICENSE).

## Support

If tasksched-rs saves you time, you can [buy me a coffee](https://buymeacoffee.com/orbanbalage).
