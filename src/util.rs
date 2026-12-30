//! Small helpers: wide strings and time formatting.

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};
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

/// `YYYY-MM-DDTHH:MM:SS`, the way Task Scheduler writes trigger times.
fn boundary(st: &SYSTEMTIME) -> String {
    fmt_st(st).replace(' ', "T")
}

/// Splits a trigger's start time into its date and time fields and its UTC
/// offset in minutes. No offset means local time. Fractions of a second are
/// dropped.
fn parse_boundary(s: &str) -> Option<(SYSTEMTIME, Option<i32>)> {
    let b = s.as_bytes();
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')];
    if separators.iter().any(|&(i, c)| b.get(i) != Some(&c)) {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<u16> {
        let part = s.get(from..to)?;
        part.bytes().all(|c| c.is_ascii_digit()).then_some(())?;
        part.parse().ok()
    };
    let st = SYSTEMTIME {
        wYear: num(0, 4)?,
        wMonth: num(5, 7)?,
        wDay: num(8, 10)?,
        wHour: num(11, 13)?,
        wMinute: num(14, 16)?,
        wSecond: num(17, 19)?,
        ..Default::default()
    };
    let mut zone = s.get(19..)?;
    if let Some(fraction) = zone.strip_prefix('.') {
        zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match zone {
        "" => None,
        "Z" => Some(0),
        _ => {
            let sign = match zone.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (h, m) = zone.get(1..)?.split_once(':')?;
            Some(sign * (h.parse::<i32>().ok()? * 60 + m.parse::<i32>().ok()?))
        }
    };
    Some((st, offset))
}

/// The date and time fields of a trigger's start time, as written.
pub fn boundary_fields(s: &str) -> Option<SYSTEMTIME> {
    parse_boundary(s).map(|(st, _)| st)
}

/// A trigger's start time as local time without an offset, and whether it
/// had one ("Synchronize across time zones" in taskschd.msc).
pub fn boundary_to_local(s: &str) -> Option<(String, bool)> {
    let (st, offset) = parse_boundary(s)?;
    let mut ft = FILETIME::default();
    // SAFETY: `st` is readable and `ft` writable, both locals that outlive
    // the call, which also rejects impossible dates.
    unsafe { SystemTimeToFileTime(&raw const st, &raw mut ft) }.ok()?;
    let Some(minutes) = offset else {
        return Some((boundary(&st), false));
    };
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    let utc = ticks.checked_add_signed(-i64::from(minutes) * 60 * 10_000_000)?;
    let local = filetime_local(utc);
    (!local.is_empty()).then(|| (local.replace(' ', "T"), true))
}

/// The reverse of [`boundary_to_local`] for a time that had an offset:
/// local time to UTC, ending in `Z`.
pub fn local_to_utc_boundary(s: &str) -> Option<String> {
    let (local, _) = parse_boundary(s)?;
    let mut utc = SYSTEMTIME::default();
    // SAFETY: None selects the current time zone; `local` is readable and
    // `utc` writable, both locals that outlive the call.
    unsafe { TzSpecificLocalTimeToSystemTime(None, &raw const local, &raw mut utc) }.ok()?;
    Some(boundary(&utc) + "Z")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundaries() {
        let local = |s: &str| boundary_to_local(s);
        assert_eq!(
            local("2026-12-06T19:00:05"),
            Some(("2026-12-06T19:00:05".into(), false))
        );
        assert_eq!(
            local("2026-12-06T19:00:05.1234567"),
            Some(("2026-12-06T19:00:05".into(), false))
        );
        for bad in [
            "",
            "2026-12-06",
            "2026-13-06T19:00:00",
            "2026-12-06T19:00:00x",
        ] {
            assert_eq!(local(bad), None, "{bad}");
        }
        // The same moment written three ways, whatever this PC's time zone.
        let z = local("2026-12-06T19:00:00Z").unwrap();
        assert!(z.1);
        assert_eq!(local("2026-12-06T21:30:00+02:30").unwrap(), z);
        assert_eq!(local("2026-12-06T14:00:00-05:00").unwrap(), z);
        assert_eq!(
            local_to_utc_boundary(&z.0).as_deref(),
            Some("2026-12-06T19:00:00Z")
        );
    }
}
