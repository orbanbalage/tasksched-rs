//! Saves tasks for different accounts, runs them and checks who they ran as.
//!
//! Not part of a normal `cargo test`: it needs administrator rights and a
//! throwaway local account, named in TASKSCHED_TEST_USER with its password in
//! TASKSCHED_TEST_PASSWORD. The "Run-as test" workflow makes one on a GitHub
//! runner. It only touches its own tasks in `\TaskschedRunAsTest`.
#![cfg(windows)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tasksched::account::{LogonMode, Password};
use tasksched::definition::{ActionSpec, Saved, TaskSpec, load, new_spec, save};
use tasksched::tasks::{Action, apply, connect};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::TaskScheduler::ITaskService;
use windows::Win32::System::Variant::VARIANT;
use windows::core::BSTR;

const FOLDER: &str = "TaskschedRunAsTest";
const TASK: &str = "Run-as test";

/// Deletes the test's task and folder, also when a check fails.
struct Cleanup<'a>(&'a ITaskService);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        // SAFETY: COM calls on a connected service with owned arguments.
        unsafe {
            if let Ok(f) = self.0.GetFolder(&BSTR::from(format!("\\{FOLDER}"))) {
                let _ = f.DeleteTask(&BSTR::from(TASK), 0);
            }
            if let Ok(root) = self.0.GetFolder(&BSTR::from("\\")) {
                let _ = root.DeleteFolder(&BSTR::from(FOLDER), 0);
            }
        }
    }
}

fn xml(svc: &ITaskService) -> String {
    // SAFETY: COM calls on a connected service with owned arguments.
    unsafe {
        svc.GetFolder(&BSTR::from(format!("\\{FOLDER}")))
            .and_then(|f| f.GetTask(&BSTR::from(TASK)))
            .and_then(|t| t.Xml())
            .expect("the saved task")
            .display()
            .to_string()
    }
}

/// Where the task writes who it runs as; every account may write there.
fn out_file() -> PathBuf {
    PathBuf::from(r"C:\Users\Public\tasksched-run-as.txt")
}

/// Runs the task and returns what `whoami` said in it, in lower case.
///
/// An account's very first start is slow, because Windows makes its profile
/// first, so `wait` has to be generous where the task is expected to run.
fn run_for(svc: &ITaskService, wait: Duration) -> String {
    let _ = std::fs::remove_file(out_file());
    apply(svc, &format!("\\{FOLDER}\\{TASK}"), Action::Run).expect("run");
    let start = Instant::now();
    while start.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(250));
        if let Ok(s) = std::fs::read_to_string(out_file())
            && !s.trim().is_empty()
        {
            println!("     ran after {:.1} s", start.elapsed().as_secs_f32());
            // Let it finish before the next save or run.
            std::thread::sleep(Duration::from_millis(500));
            let _ = std::fs::remove_file(out_file());
            return s.trim().to_lowercase();
        }
    }
    // SAFETY: COM calls on a connected service with owned arguments.
    let why = unsafe {
        svc.GetFolder(&BSTR::from(format!("\\{FOLDER}")))
            .and_then(|f| f.GetTask(&BSTR::from(TASK)))
            .and_then(|t| Ok((t.State()?, t.LastTaskResult()?)))
    };
    format!("(did not run: {why:x?})")
}

fn run(svc: &ITaskService) -> String {
    run_for(svc, Duration::from_secs(90))
}

#[test]
#[ignore = "needs administrator rights and a throwaway account"]
fn run_as() {
    let user = std::env::var("TASKSCHED_TEST_USER").expect("TASKSCHED_TEST_USER");
    let password = std::env::var("TASKSCHED_TEST_PASSWORD").expect("TASKSCHED_TEST_PASSWORD");
    // SAFETY: first COM call on this thread.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let svc = connect().expect("Task Scheduler");
    let _cleanup = Cleanup(&svc);
    // SAFETY: COM calls on a connected service with owned arguments.
    unsafe {
        let root = svc.GetFolder(&BSTR::from("\\")).expect("root");
        root.CreateFolder(&BSTR::from(FOLDER), &VARIANT::default())
            .expect("test folder");
    }
    let path = format!("\\{FOLDER}\\{TASK}");
    let try_as = |user: &str, mode: LogonMode, pass: &str| -> Result<Saved, String> {
        let mut spec: TaskSpec = match load(&svc, &path) {
            Ok(s) => s,
            Err(_) => {
                let mut s = new_spec(&svc, &format!("\\{FOLDER}"));
                s.name = TASK.into();
                s.ac_only = false;
                s.actions.push(ActionSpec {
                    exec: true,
                    path: "cmd.exe".into(),
                    args: format!("/c whoami > {}", out_file().display()),
                    ..Default::default()
                });
                s
            }
        };
        spec.run_as.user = user.into();
        spec.run_as.mode = mode;
        spec.run_as.password = Password::new(pass.into());
        save(&svc, &spec)
    };
    let mut bad = Vec::new();
    let mut check = |what: &str, ok: bool, got: String| {
        println!("{} {what}: {got}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            bad.push(what.to_string());
        }
    };

    // Each account replaces the one before it on the same task, so this also
    // covers changing a task from a user to a service, a group and back.
    let own = new_spec(&svc, "\\").run_as.user;
    for (name, who) in [
        ("SYSTEM", "nt authority\\system"),
        ("LOCAL SERVICE", "nt authority\\local service"),
        ("NETWORK SERVICE", "nt authority\\network service"),
    ] {
        match try_as(name, LogonMode::LoggedOn, "") {
            Ok(_) => {
                let got = run(&svc);
                check(name, got == who, got);
            }
            Err(e) => check(name, false, e),
        }
    }

    match try_as(&user, LogonMode::StoredPassword, &password) {
        Ok(s) => {
            let x = xml(&svc);
            check(
                "password logon type",
                x.contains("<LogonType>Password</LogonType>"),
                String::new(),
            );
            check(
                "password not in the task",
                !x.contains(&password),
                String::new(),
            );
            // Without the batch right it can't run, and then we must say so.
            let got = run_for(&svc, Duration::from_secs(15));
            let ran = got.ends_with(&format!("\\{}", user.to_lowercase()));
            check(
                "another user, with password",
                ran != s.warning.is_some(),
                format!("{got}, warning: {}", s.warning.is_some()),
            );
        }
        Err(e) => check("another user, with password", false, e),
    }
    // Backup Operators may start background tasks, so now it must run.
    let added = std::process::Command::new("net")
        .args(["localgroup", "Backup Operators", &user, "/add"])
        .status()
        .is_ok_and(|s| s.success());
    check("the account gets the batch right", added, String::new());
    for (what, mode, name) in [
        (
            "stored password, allowed",
            LogonMode::StoredPassword,
            user.clone(),
        ),
        (
            "password not stored, allowed",
            LogonMode::NoPassword,
            format!(".\\{user}"),
        ),
    ] {
        match try_as(&name, mode, &password) {
            Ok(s) => {
                let got = run(&svc);
                check(
                    what,
                    got.ends_with(&format!("\\{}", user.to_lowercase())) && s.warning.is_none(),
                    format!("{got}, warning: {}", s.warning.is_some()),
                );
            }
            Err(e) => check(what, false, e),
        }
    }
    let e = try_as(&user, LogonMode::StoredPassword, "wrong-Password-1");
    check(
        "wrong password is refused",
        e.as_ref().is_err_and(|e| e.contains("password")),
        format!("{e:?}"),
    );
    let e = try_as("no such account", LogonMode::LoggedOn, "");
    check(
        "unknown account is refused",
        e.as_ref().is_err_and(|e| e.contains("can't find")),
        format!("{e:?}"),
    );
    let e = try_as("Users", LogonMode::NoPassword, "");
    check(
        "a group in the background is refused",
        e.as_ref().is_err_and(|e| e.contains("group")),
        format!("{e:?}"),
    );
    match try_as("Users", LogonMode::LoggedOn, "") {
        Ok(_) => {
            let x = xml(&svc);
            check(
                "group",
                x.contains("<GroupId>") && !x.contains("<UserId>"),
                String::new(),
            );
        }
        Err(e) => check("group", false, e),
    }
    match try_as(&own, LogonMode::NoPassword, "") {
        Ok(s) => {
            check(
                "no password logon type",
                xml(&svc).contains("<LogonType>S4U</LogonType>"),
                String::new(),
            );
            let got = run(&svc);
            check(
                "own account, no password",
                got == own.to_lowercase(),
                format!("{got}, warning: {}", s.warning.is_some()),
            );
        }
        Err(e) => check("own account, no password", false, e),
    }
    match try_as(&own, LogonMode::LoggedOn, "") {
        Ok(_) => check(
            "back to only when logged on",
            xml(&svc).contains("<LogonType>InteractiveToken</LogonType>"),
            String::new(),
        ),
        Err(e) => check("back to only when logged on", false, e),
    }
    assert!(bad.is_empty(), "failed: {bad:?}");
}
