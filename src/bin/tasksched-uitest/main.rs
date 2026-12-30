//! `cargo uitest`: drives the real app with mouse and keyboard input,
//! clicks through every menu, folder, list, dialog, tab, button and field,
//! runs layout checks on every screen and writes screenshots plus a report
//! to `target\uitest\<time>\`.
//!
//! It only ever changes its own throwaway tasks in `\TaskschedUITest` (see
//! `fixture.rs`) and deletes them at the end. Don't use the mouse or
//! keyboard while it runs: it sends real input.

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod checks;
#[cfg(windows)]
mod fixture;
#[cfg(windows)]
mod png;
#[cfg(windows)]
mod readme;
#[cfg(windows)]
mod record;
#[cfg(windows)]
mod sandbox;
#[cfg(windows)]
mod scenarios;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if std::env::args().any(|a| a == "--sandbox") {
        return sandbox::main(&scenarios::stamp());
    }
    if std::env::args().any(|a| a == "--readme-shot") {
        return readme::main();
    }
    scenarios::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("tasksched-uitest only runs on Windows");
}
