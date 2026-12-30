#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! A fast Windows Task Scheduler front end.

#[cfg(windows)]
fn main() {
    tasksched::ui::run(std::time::Instant::now());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("tasksched only runs on Windows");
}
