//! Headless timings for the prototype: `tasksched-bench.exe`.

#[cfg(windows)]
fn main() {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    if let Err(e) = tasksched::bench::run() {
        eprintln!("bench failed: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("tasksched-bench only runs on Windows");
}
