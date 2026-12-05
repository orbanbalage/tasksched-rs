//! Enumerates every registered task through the Task Scheduler 2.0 COM API.
//! Must be called on a thread where COM is initialised (we use MTA workers).

use std::time::{Duration, Instant};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::core::{BSTR, Result};

use crate::util::{ole_date, task_result};

pub struct TaskRow {
    /// Full path, e.g. `\Microsoft\Windows\Defrag\ScheduledDefrag`. This is
    /// also the `TaskName` value used in history events.
    pub path: String,
    pub name: String,
    pub folder: String,
    pub state: &'static str,
    pub last_run: String,
    pub last_result: String,
    pub next_run: String,
}

pub struct TaskList {
    pub rows: Vec<TaskRow>,
    pub folders: usize,
    pub connect_time: Duration,
    pub total_time: Duration,
}

fn variant_i32(v: i32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = v;
    }
    var
}

fn state_name(s: TASK_STATE) -> &'static str {
    match s {
        TASK_STATE_DISABLED => "Disabled",
        TASK_STATE_QUEUED => "Queued",
        TASK_STATE_READY => "Ready",
        TASK_STATE_RUNNING => "Running",
        _ => "Unknown",
    }
}

pub fn connect() -> Result<ITaskService> {
    unsafe {
        let svc: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        svc.Connect(&empty, &empty, &empty, &empty)?;
        Ok(svc)
    }
}

fn walk(folder: &ITaskFolder, out: &mut Vec<TaskRow>, folders: &mut usize) -> Result<()> {
    unsafe {
        *folders += 1;
        let folder_path = folder.Path()?.display().to_string();
        let tasks = folder.GetTasks(TASK_ENUM_HIDDEN.0)?;
        let n = tasks.Count()?;
        out.reserve(n as usize);
        for i in 1..=n {
            // A single unreadable task (e.g. access denied) must not abort the scan.
            let Ok(t) = tasks.get_Item(&variant_i32(i)) else {
                continue;
            };
            out.push(TaskRow {
                path: t
                    .Path()
                    .map(|b| b.display().to_string())
                    .unwrap_or_default(),
                name: t
                    .Name()
                    .map(|b| b.display().to_string())
                    .unwrap_or_default(),
                folder: folder_path.clone(),
                state: t.State().map(state_name).unwrap_or("Unknown"),
                last_run: t.LastRunTime().map(ole_date).unwrap_or_default(),
                last_result: t.LastTaskResult().map(task_result).unwrap_or_default(),
                next_run: t.NextRunTime().map(ole_date).unwrap_or_default(),
            });
        }
        let subs = folder.GetFolders(0)?;
        for i in 1..=subs.Count()? {
            if let Ok(sub) = subs.get_Item(&variant_i32(i)) {
                let _ = walk(&sub, out, folders);
            }
        }
    }
    Ok(())
}

pub fn list_all() -> Result<TaskList> {
    let t0 = Instant::now();
    let svc = connect()?;
    let connect_time = t0.elapsed();
    let root = unsafe { svc.GetFolder(&BSTR::from("\\"))? };
    let mut rows = Vec::new();
    let mut folders = 0;
    walk(&root, &mut rows, &mut folders)?;
    rows.sort_by_key(|r| r.path.to_lowercase());
    Ok(TaskList {
        rows,
        folders,
        connect_time,
        total_time: t0.elapsed(),
    })
}
