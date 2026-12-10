//! Small helpers: wide strings and time formatting.

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::System::Variant::VariantTimeToSystemTime;

/// UTF-16, NUL-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fmt_st(st: &SYSTEMTIME) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// OLE automation DATE (already local time, as Task Scheduler returns it).
/// Task Scheduler uses 0 for "never".
pub fn ole_date(d: f64) -> String {
    if d <= 0.0 {
        return String::new();
    }
    let mut st = SYSTEMTIME::default();
    // SAFETY: `st` is a valid, writable SYSTEMTIME for the duration of the call.
    if unsafe { VariantTimeToSystemTime(d, &raw mut st) } == 0 {
        return String::new();
    }
    // Task Scheduler reports 1899-12-30 for tasks that never ran.
    if st.wYear < 1980 {
        return String::new();
    }
    fmt_st(&st)
}

/// UTC FILETIME (100 ns ticks since 1601) to a local-time string.
pub fn filetime_local(ft: u64) -> String {
    let ft = FILETIME {
        dwLowDateTime: ft as u32,
        dwHighDateTime: (ft >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: `ft` is a readable FILETIME and `utc` a writable SYSTEMTIME,
    // both locals that outlive the call.
    if unsafe { FileTimeToSystemTime(&raw const ft, &raw mut utc) }.is_err() {
        return String::new();
    }
    // SAFETY: None selects the current time zone; `utc` is readable and
    // `local` writable, both locals that outlive the call.
    if unsafe { SystemTimeToTzSpecificLocalTime(None, &raw const utc, &raw mut local) }.is_err() {
        return fmt_st(&utc);
    }
    fmt_st(&local)
}

/// Task "last result" in the same style as taskschd.msc.
pub fn task_result(code: i32) -> String {
    match code as u32 {
        0 => "The operation completed successfully. (0x0)".into(),
        0x41300 => "Ready to run (0x41300)".into(),
        0x41301 => "Currently running (0x41301)".into(),
        0x41303 => "Has not yet run (0x41303)".into(),
        0x41306 => "Terminated by user (0x41306)".into(),
        0x8004131F => "Already running (0x8004131F)".into(),
        c => format!("0x{c:X}"),
    }
}
