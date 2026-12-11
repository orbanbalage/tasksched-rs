//! Enumerates every registered task through the Task Scheduler 2.0 COM API.
//! Must be called on a thread where COM is initialised (we use MTA workers).

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::core::{BSTR, Result};

use crate::util::{ole_date, task_result};

#[derive(Clone)]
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
    /// Every folder path, sorted, starting with `\`.
    pub folders: Vec<String>,
    pub connect_time: Duration,
    pub total_time: Duration,
}

pub fn variant_i32(v: i32) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: a default VARIANT is VT_EMPTY, so the tagged struct is the
    // active union member; we set the tag and the matching `lVal` together,
    // and an I4 holds no resources, so nothing leaks or is misread.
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
    // SAFETY: the callers' worker threads initialize COM first (and if one
    // didn't, CoCreateInstance returns CO_E_NOTINITIALIZED rather than
    // misbehaving). The four empty VARIANTs mean "local machine, current
    // user" and outlive the call.
    unsafe {
        let svc: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        svc.Connect(&empty, &empty, &empty, &empty)?;
        Ok(svc)
    }
}

fn row_from(t: &IRegisteredTask, folder: &str) -> TaskRow {
    // SAFETY: `t` is a live COM interface borrowed for the whole block; the
    // getters only write to out-parameters the binding owns.
    unsafe {
        TaskRow {
            path: t
                .Path()
                .map(|b| b.display().to_string())
                .unwrap_or_default(),
            name: t
                .Name()
                .map(|b| b.display().to_string())
                .unwrap_or_default(),
            folder: folder.to_string(),
            state: t.State().map(state_name).unwrap_or("Unknown"),
            last_run: t.LastRunTime().map(ole_date).unwrap_or_default(),
            last_result: t.LastTaskResult().map(task_result).unwrap_or_default(),
            next_run: t.NextRunTime().map(ole_date).unwrap_or_default(),
        }
    }
}

fn walk(folder: &ITaskFolder, out: &mut Vec<TaskRow>, folders: &mut Vec<String>) -> Result<()> {
    // SAFETY: `folder` and the collections it returns are live COM
    // interfaces owned by this frame; indices come from their own Count()
    // and are passed as VT_I4 VARIANTs, as the API expects (1-based).
    unsafe {
        let folder_path = folder.Path()?.display().to_string();
        folders.push(folder_path.clone());
        let tasks = folder.GetTasks(TASK_ENUM_HIDDEN.0)?;
        let n = tasks.Count()?;
        out.reserve(n as usize);
        for i in 1..=n {
            // A single unreadable task (e.g. access denied) must not abort the scan.
            let Ok(t) = tasks.get_Item(&variant_i32(i)) else {
                continue;
            };
            out.push(row_from(&t, &folder_path));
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
    // SAFETY: `svc` is a connected service and the BSTR outlives the call.
    let root = unsafe { svc.GetFolder(&BSTR::from("\\"))? };
    let mut rows = Vec::new();
    let mut folders = Vec::new();
    walk(&root, &mut rows, &mut folders)?;
    rows.sort_by_key(|r| r.path.to_lowercase());
    folders.sort_by_key(|f| f.to_lowercase());
    Ok(TaskList {
        rows,
        folders,
        connect_time,
        total_time: t0.elapsed(),
    })
}

/// Splits `\\A\\B\\Task` into (`\\A\\B`, `Task`); root tasks give (`\\`, `Task`).
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('\\') {
        Some(0) | None => ("\\", path.trim_start_matches('\\')),
        Some(i) => (&path[..i], &path[i + 1..]),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Run,
    End,
    Enable,
    Disable,
    Delete,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Run => "Run",
            Action::End => "End",
            Action::Enable => "Enable",
            Action::Disable => "Disable",
            Action::Delete => "Delete",
        }
    }
}

fn get_task(svc: &ITaskService, path: &str) -> Result<IRegisteredTask> {
    let (folder, name) = split_path(path);
    // SAFETY: `svc` is a connected service; the BSTRs outlive each call.
    unsafe {
        svc.GetFolder(&BSTR::from(folder))?
            .GetTask(&BSTR::from(name))
    }
}

/// Re-reads one task, e.g. after an action. `Ok(None)` if it no longer exists.
pub fn read_task(svc: &ITaskService, path: &str) -> Result<Option<TaskRow>> {
    match get_task(svc, path) {
        Ok(t) => Ok(Some(row_from(&t, split_path(path).0))),
        // ERROR_FILE_NOT_FOUND as an HRESULT: the task was deleted.
        Err(e) if e.code().0 as u32 == 0x80070002 => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn apply(svc: &ITaskService, path: &str, action: Action) -> Result<()> {
    // SAFETY: `svc` is a connected service; every BSTR and VARIANT argument
    // is a temporary that outlives its call, and the returned interfaces are
    // owned (released on drop).
    unsafe {
        match action {
            Action::Delete => {
                let (folder, name) = split_path(path);
                svc.GetFolder(&BSTR::from(folder))?
                    .DeleteTask(&BSTR::from(name), 0)
            }
            Action::Run => get_task(svc, path)?.Run(&VARIANT::default()).map(|_| ()),
            Action::End => get_task(svc, path)?.Stop(0),
            Action::Enable => get_task(svc, path)?.SetEnabled(VARIANT_TRUE),
            Action::Disable => get_task(svc, path)?.SetEnabled(VARIANT_FALSE),
        }
    }
}
