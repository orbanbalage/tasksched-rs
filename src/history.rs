//! Task history = the `Microsoft-Windows-TaskScheduler/Operational` event log
//! channel. We read it with the Windows Event Log API, newest first, in pages,
//! so the caller can show the first page immediately and cancel at any time.

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS};
use windows::Win32::System::EventLog::*;
use windows::core::Result;

use crate::util::{filetime_local, wide};

pub const CHANNEL: &str = "Microsoft-Windows-TaskScheduler/Operational";
pub const PAGE: usize = 256;

#[derive(Clone)]
pub struct HistEvent {
    /// Event log record number; grows with every new event in the channel.
    pub record_id: u64,
    pub time: String,
    pub id: u16,
    pub level: &'static str,
    pub what: &'static str,
}

/// Short names for the common Task Scheduler event IDs (the stock UI's
/// "Task Category" column). Unknown IDs show the number only.
pub fn event_name(id: u16) -> &'static str {
    match id {
        100 => "Task started",
        101 => "Task start failed",
        102 => "Task completed",
        103 => "Action start failed",
        106 => "Task registered",
        107 => "Task triggered on scheduler",
        108 => "Task triggered on event",
        109 => "Task triggered by registration",
        110 => "Task triggered by user",
        111 => "Task terminated",
        114 => "Missed task started",
        118 => "Task triggered by computer startup",
        119 => "Task triggered on logon",
        129 => "Created task process",
        140 => "Task registration updated",
        141 => "Task registration deleted",
        142 => "Task disabled",
        200 => "Action started",
        201 => "Action completed",
        202 => "Action failed",
        203 => "Action failed to start",
        301 => "Task engine properly shut down",
        310 => "Task engine process started",
        311 => "Task engine failed to start",
        314 => "Task engine idle",
        317 => "Task engine started",
        318 => "Task engine properly shut down",
        319 => "Task engine received message to start task",
        322 => "Launch request ignored, instance already running",
        325 => "Launch request queued",
        329 => "Task stopping due to timeout reached",
        330 => "Task stopping due to user request",
        332 => "Launch condition not met, user not logged-on",
        _ => "",
    }
}

fn level_name(l: u8) -> &'static str {
    match l {
        1 => "Critical",
        2 => "Error",
        3 => "Warning",
        4 | 0 => "Information",
        5 => "Verbose",
        _ => "Other",
    }
}

/// Owns an Event Log handle and closes it exactly once.
struct Handle(EVT_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `Handle` is only built from handles the Event Log API
            // just returned to us, is not `Clone`, and nothing else closes
            // the raw handle, so this is the single close of a live handle.
            let _ = unsafe { EvtClose(self.0) };
        }
    }
}

/// XPath for one task's events (or the whole channel for `None`), optionally
/// only events newer than record `after`.
fn xpath(task_path: Option<&str>, after: Option<u64>) -> String {
    let mut conds = Vec::new();
    if let Some(n) = after {
        conds.push(format!("System[EventRecordID>{n}]"));
    }
    if let Some(p) = task_path {
        // XPath 1.0 has no escapes: pick whichever quote is not in the path.
        let q = if p.contains('\'') { '"' } else { '\'' };
        conds.push(format!("EventData[Data[@Name='TaskName']={q}{p}{q}]"));
    }
    if conds.is_empty() {
        "*".into()
    } else {
        format!("*[{}]", conds.join(" and "))
    }
}

/// Streams events newest-first. `on_page(events, done)` is called once per
/// page; return `false` from it to cancel. Returns the number of events read.
/// With `after`, only events with a record number above it are returned.
pub fn query(
    task_path: Option<&str>,
    after: Option<u64>,
    mut on_page: impl FnMut(Vec<HistEvent>, bool) -> bool,
) -> Result<usize> {
    let channel = wide(CHANNEL);
    let xp = wide(&xpath(task_path, after));
    // SAFETY: `channel` and `xp` are NUL-terminated UTF-16 buffers that
    // outlive the call; the session handle may be None (local machine).
    let results = Handle(unsafe {
        EvtQuery(
            None,
            windows::core::PCWSTR(channel.as_ptr()),
            windows::core::PCWSTR(xp.as_ptr()),
            EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
        )
    }?);
    // SAFETY: no value paths are passed (System context), so there are no
    // pointers for the API to read.
    let ctx = Handle(unsafe { EvtCreateRenderContext(None, EvtRenderContextSystem.0) }?);

    // EVT_VARIANT array; u64 storage keeps it 8-byte aligned.
    let mut buf: Vec<u64> = vec![0; 512];
    let mut handles = [0isize; PAGE];
    let mut total = 0usize;
    let mut page = Vec::with_capacity(PAGE);

    loop {
        let mut returned = 0u32;
        // SAFETY: `results` is a live query handle; `handles` is a writable
        // array whose length the binding passes as the capacity, and
        // `returned` is a valid out pointer.
        let next = unsafe { EvtNext(results.0, &mut handles, u32::MAX, 0, &raw mut returned) };
        let more = match next {
            Ok(()) => true,
            Err(e) if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() => false,
            Err(e) => return Err(e),
        };
        // Don't trust the OS count further than our array (FORGE pattern 3):
        // slicing panics instead of reading past the end, and every handle
        // we got is wrapped (and so closed) before anything else runs.
        let got: Vec<Handle> = handles[..returned as usize]
            .iter()
            .map(|&h| Handle(EVT_HANDLE(h)))
            .collect();
        for ev in &got {
            if let Some(e) = render(&ctx, ev, &mut buf) {
                page.push(e);
            }
        }
        drop(got);
        total += returned as usize;
        let done = !more;
        // The caller's closure runs outside any unsafe block and after all
        // handles of this page are closed, so a panic in it leaks nothing.
        if !page.is_empty() || done {
            let keep_going = on_page(std::mem::replace(&mut page, Vec::with_capacity(PAGE)), done);
            if !keep_going {
                return Ok(total);
            }
        }
        if done {
            return Ok(total);
        }
    }
}

/// Renders the System properties of one event into `buf` and decodes the
/// fields we show. Returns `None` if rendering fails or the output looks wrong.
fn render(ctx: &Handle, ev: &Handle, buf: &mut Vec<u64>) -> Option<HistEvent> {
    let mut used = 0u32;
    let mut count = 0u32;
    let call = |buf: &mut Vec<u64>, used: &mut u32, count: &mut u32| {
        let bytes = u32::try_from(buf.len() * 8).ok()?;
        // SAFETY: both handles are live (borrowed `Handle`s); `buf` is a
        // writable, 8-byte-aligned buffer of exactly `bytes` bytes, and
        // `used` / `count` are valid out pointers.
        let r = unsafe {
            EvtRender(
                Some(ctx.0),
                ev.0,
                EvtRenderEventValues.0,
                bytes,
                Some(buf.as_mut_ptr().cast()),
                used,
                count,
            )
        };
        Some(r)
    };
    let mut r = call(buf, &mut used, &mut count)?;
    if let Err(e) = &r
        && e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult()
    {
        buf.resize((used as usize).div_ceil(8), 0);
        r = call(buf, &mut used, &mut count)?;
    }
    r.ok()?;

    // Validate what the OS reported before building a slice from it
    // (FORGE pattern 3): the variants must fit inside both the bytes it says
    // it wrote and our buffer.
    let n = count as usize;
    let need = n.checked_mul(size_of::<EVT_VARIANT>())?;
    if need > used as usize || need > buf.len() * 8 {
        return None;
    }
    // SAFETY: `buf` is 8-byte aligned (u64 storage), holds at least `need`
    // initialized bytes (zero-filled, then written by EvtRender), and
    // EVT_VARIANT is plain data for which any bit pattern is valid. The slice
    // borrows `buf`, so it can't outlive or alias a later write.
    let vals = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<EVT_VARIANT>(), n) };
    // Read a union field only when the variant says that is what it holds
    // (FORGE pattern 2: validate instead of trusting the shape of the data).
    let typed = |id: EVT_SYSTEM_PROPERTY_ID, ty: EVT_VARIANT_TYPE| {
        vals.get(id.0 as usize).filter(|v| v.Type == ty.0 as u32)
    };
    let id = typed(EvtSystemEventID, EvtVarTypeUInt16)
        // SAFETY: `typed` checked that this variant holds a UInt16.
        .map(|v| unsafe { v.Anonymous.UInt16Val })
        .unwrap_or(0);
    let level = typed(EvtSystemLevel, EvtVarTypeByte)
        // SAFETY: `typed` checked that this variant holds a Byte.
        .map(|v| unsafe { v.Anonymous.ByteVal })
        .unwrap_or(0);
    let ft = typed(EvtSystemTimeCreated, EvtVarTypeFileTime)
        // SAFETY: `typed` checked that this variant holds a FileTime.
        .map(|v| unsafe { v.Anonymous.FileTimeVal })
        .unwrap_or(0);
    let record_id = typed(EvtSystemEventRecordId, EvtVarTypeUInt64)
        // SAFETY: `typed` checked that this variant holds a UInt64.
        .map(|v| unsafe { v.Anonymous.UInt64Val })
        .unwrap_or(0);
    Some(HistEvent {
        record_id,
        time: filetime_local(ft),
        id,
        level: level_name(level),
        what: event_name(id),
    })
}
