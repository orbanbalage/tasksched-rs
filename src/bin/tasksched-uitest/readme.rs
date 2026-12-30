//! `cargo uitest-sandbox --readme-shot`: takes the README's screenshot of
//! the main window, `main-window.png`.
//!
//! It turns on task History and registers a few sample tasks without
//! cleaning up, and a real PC's own tasks would be in the picture. So it only
//! runs on a throwaway machine: Windows Sandbox or a GitHub Actions runner.

use std::process::{Command, ExitCode};
use std::time::Duration;

use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BSTR, w};

use crate::{app, fixture, png, scenarios, win};
use tasksched::tasks::connect;

const FOLDER: &str = "Home";
/// The task whose History the picture shows.
const SELECTED: &str = "Back up documents";
const HISTORY: &str = "Microsoft-Windows-TaskScheduler/Operational";

/// Name, trigger XML, `cmd /c` command, how often to run it before the picture.
const SAMPLES: [(&str, &str, &str, usize); 6] = [
    (
        SELECTED,
        "<ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay>",
        "exit 0",
        3,
    ),
    ("Clean up downloads", WEEKLY, "exit 0", 1),
    ("Export calendar", WEEKLY, "exit 1", 1),
    ("Refresh photo index", WEEKLY, "ping -n 120 127.0.0.1", 1),
    ("Sync music to NAS", WEEKLY, "exit 0", 1),
    ("Update dev tools", WEEKLY, "exit 0", 1),
];
const WEEKLY: &str = "<ScheduleByWeek><WeeksInterval>1</WeeksInterval><DaysOfWeek><Sunday/></DaysOfWeek></ScheduleByWeek>";

fn throwaway_machine() -> bool {
    let is = |k: &str, v: &str| std::env::var(k).is_ok_and(|x| x.eq_ignore_ascii_case(v));
    // The account Windows Sandbox always signs in with, or a hosted runner.
    is("USERNAME", "WDAGUtilityAccount")
        || (is("GITHUB_ACTIONS", "true") && is("RUNNER_ENVIRONMENT", "github-hosted"))
}

fn xml(i: usize, schedule: &str, command: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><CalendarTrigger><StartBoundary>2026-01-04T{:02}:{:02}:00</StartBoundary><Enabled>true</Enabled>{schedule}</CalendarTrigger></Triggers>
  <Settings>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author"><Exec><Command>cmd.exe</Command><Arguments>/c {command}</Arguments></Exec></Actions>
</Task>"#,
        2 + i * 3,
        (i * 15) % 60,
    )
}

fn add_samples() -> windows::core::Result<()> {
    let svc = connect()?;
    let empty = VARIANT::default();
    // SAFETY: `svc` is connected, every interface used here is live, and the
    // BSTR and VARIANT arguments outlive the calls.
    unsafe {
        let root = svc.GetFolder(&BSTR::from("\\"))?;
        let folder = root.CreateFolder(&BSTR::from(FOLDER), &empty)?;
        for (i, (name, schedule, command, runs)) in SAMPLES.into_iter().enumerate() {
            let task = folder.RegisterTask(
                &BSTR::from(name),
                &BSTR::from(xml(i, schedule, command)),
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )?;
            for _ in 0..runs {
                task.Run(&empty)?;
                win::sleep(1500);
            }
        }
    }
    Ok(())
}

/// Covers the screen in white, so nothing else shows through the window's
/// see-through border and round corners.
fn white_backdrop() -> Result<(), String> {
    let r = win::screen_rect();
    const SS_WHITERECT: u32 = 6;
    // SAFETY: a plain system-class window owned by this thread; it lives
    // until the process ends, right after the picture.
    unsafe {
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            None,
            WS_POPUP | WS_VISIBLE | WINDOW_STYLE(SS_WHITERECT),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            None,
            None,
        )
        .map_err(|e| format!("backdrop: {e}"))?;
        // Paints it now: this thread runs no message loop.
        let _ = UpdateWindow(h);
    }
    Ok(())
}

fn shoot(pid: u32, file: &std::path::Path) -> Result<(), String> {
    let wait = Duration::from_secs(15);
    let main = win::wait_for(wait, || {
        win::windows_of_class(pid, "TaskSchedMain").first().cloned()
    })
    .ok_or("the main window did not appear")?
    .hwnd;
    let kids = win::children(main);
    let find = |id: i32| {
        kids.iter()
            .find(|w| app::ctrl_id(w.hwnd) == id)
            .map(|w| w.hwnd)
            .ok_or(format!("control {id} not found"))
    };
    let (tasks, hist, tree) = (find(101)?, find(102)?, find(104)?);

    let folder = win::wait_for(wait, || {
        app::tree_items(tree)
            .into_iter()
            .find(|(_, text, depth)| text == FOLDER && *depth == 1)
    })
    .ok_or("the sample folder is not in the tree")?;
    win::activate(main);
    app::tree_click(tree, folder.0);
    let row = win::wait_for(wait, || app::list_find(tasks, SELECTED))
        .ok_or("the sample task is not in the list")?;
    app::list_click(tasks, row);
    win::wait_for(wait, || (app::list_count(hist) >= 6).then_some(()))
        .ok_or("the sample task has no History")?;
    // Let the next background refresh settle.
    win::sleep(6000);
    white_backdrop()?;
    win::activate(main);
    win::park_mouse(main);
    win::sleep(500);
    let shot = win::capture(win::frame_of(main)).ok_or("the screen could not be read")?;
    png::save(file, shot.w, shot.h, &shot.bgra).map_err(|e| e.to_string())
}

pub fn main() -> ExitCode {
    if !throwaway_machine() {
        eprintln!(
            "--readme-shot changes this PC, so it only runs in Windows Sandbox:\n  cargo uitest-sandbox --readme-shot"
        );
        return ExitCode::FAILURE;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("no screenshot: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    fixture::com_init();
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let bin = me.parent().ok_or("can't find my own folder")?;
    // Same place as the UI test's report, so --sandbox copies it back.
    let dir = bin
        .parent()
        .unwrap_or(bin)
        .join("uitest")
        .join(scenarios::stamp());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let on = Command::new("wevtutil")
        .args(["sl", HISTORY, "/e:true"])
        .status()
        .is_ok_and(|s| s.success());
    if !on {
        return Err("could not turn on task History".into());
    }
    add_samples().map_err(|e| format!("sample tasks: {e}"))?;

    let mut child = Command::new(bin.join("tasksched.exe"))
        .spawn()
        .map_err(|e| format!("can't start tasksched.exe: {e}"))?;
    let file = dir.join("main-window.png");
    let result = shoot(child.id(), &file);
    let _ = child.kill();
    result?;
    println!("Saved {}", file.display());
    Ok(())
}
