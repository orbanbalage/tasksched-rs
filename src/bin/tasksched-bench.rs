//! Headless timings for the prototype: `tasksched-bench.exe`.

use std::process::ExitCode;

#[cfg(windows)]
fn main() -> ExitCode {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    // SAFETY: first call on this thread, before any COM use; the reserved
    // pointer must be None.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // Return instead of calling process::exit, so destructors and
    // thread-local teardown run normally.
    match tasksched::bench::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bench failed: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("tasksched-bench only runs on Windows");
    ExitCode::FAILURE
}
