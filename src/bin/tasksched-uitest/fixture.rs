//! The throwaway task the UI test is allowed to touch, in its own folder.
//! Nothing else in the Task Scheduler is ever changed by the test.

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::VARIANT;
use windows::core::BSTR;

use tasksched::tasks::connect;

/// Folder the test creates (under the root) for its own tasks.
pub const FOLDER: &str = "TaskschedUITest";
/// The task created before the run.
pub const TASK: &str = "UITest throwaway";
/// The task the test creates through the Create Task dialog.
pub const CREATED: &str = "UITest created";
/// The task the test imports from an exported XML file.
pub const IMPORTED: &str = "UITest imported";
/// The task the test makes for other accounts.
pub const RUN_AS: &str = "UITest run as";

/// Where the test's tasks live: `\TaskschedUITest`, or the root folder if
/// this account may not create folders there.
pub struct Fixture {
    pub folder: String,
}

const XML: &str = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Created by cargo uitest. Safe to delete.</Description></RegistrationInfo>
  <Triggers><TimeTrigger><Repetition><Interval>PT5M</Interval><Duration>PT1H</Duration></Repetition><StartBoundary>2099-01-01T23:59:00</StartBoundary><Enabled>true</Enabled></TimeTrigger></Triggers>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT1H</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author"><Exec><Command>cmd.exe</Command><Arguments>/c ping -n 30 127.0.0.1</Arguments></Exec></Actions>
</Task>"#;

pub fn com_init() {
    // SAFETY: called once on the main thread before any COM use; failure
    // (already initialised) is harmless.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

fn folder_obj(svc: &ITaskService, path: &str) -> Option<ITaskFolder> {
    // SAFETY: `svc` is connected and the BSTR outlives the call.
    unsafe { svc.GetFolder(&BSTR::from(path)).ok() }
}

/// Full path of a task in `folder`.
pub fn path_in(folder: &str, name: &str) -> String {
    if folder == "\\" {
        format!("\\{name}")
    } else {
        format!("{folder}\\{name}")
    }
}

impl Fixture {
    /// Removes leftovers of an earlier run, then creates the test task.
    pub fn create() -> Result<Fixture, String> {
        let svc = connect().map_err(|e| format!("Task Scheduler: {e}"))?;
        remove_all(&svc);
        let root = folder_obj(&svc, "\\").ok_or("can't open the root folder")?;
        // SAFETY: `root` is a live folder; the BSTR and VARIANT outlive the call.
        let made = unsafe { root.CreateFolder(&BSTR::from(FOLDER), &VARIANT::default()) };
        let folder = match made {
            Ok(_) => format!("\\{FOLDER}"),
            Err(e) => {
                eprintln!("note: can't create \\{FOLDER} ({e}); using the root folder");
                "\\".to_string()
            }
        };
        let f = folder_obj(&svc, &folder).ok_or("can't open the test folder")?;
        let empty = VARIANT::default();
        // SAFETY: `f` is a live folder; every argument outlives the call.
        unsafe {
            f.RegisterTask(
                &BSTR::from(TASK),
                &BSTR::from(XML),
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )
        }
        .map_err(|e| format!("can't create the test task: {e}"))?;
        Ok(Fixture { folder })
    }

    pub fn task_path(&self) -> String {
        path_in(&self.folder, TASK)
    }

    /// True if `name` is a task this test is allowed to change.
    pub fn owns(name: &str) -> bool {
        name == TASK || name == CREATED || name == IMPORTED || name == RUN_AS
    }

    /// The test task's current XML, as the service has it.
    pub fn task_xml(&self) -> Option<String> {
        self.xml_of(TASK)
    }

    pub fn xml_of(&self, name: &str) -> Option<String> {
        let folder = folder_obj(&connect().ok()?, &self.folder)?;
        // SAFETY: `folder` is live and the BSTR outlives the call.
        let xml = unsafe { folder.GetTask(&BSTR::from(name)).ok()?.Xml().ok()? };
        Some(xml.display().to_string())
    }

    /// Whether a task with this name still exists in the test folder.
    pub fn exists(&self, name: &str) -> bool {
        let Ok(svc) = connect() else { return false };
        folder_obj(&svc, &self.folder)
            // SAFETY: `f` is a live folder and the BSTR outlives the call.
            .map(|f| unsafe { f.GetTask(&BSTR::from(name)) }.is_ok())
            .unwrap_or(false)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(svc) = connect() {
            remove_all(&svc);
        }
    }
}

/// True if any test task or the test folder is still registered.
pub fn leftovers() -> bool {
    let Ok(svc) = connect() else { return false };
    if folder_obj(&svc, &format!("\\{FOLDER}")).is_some() {
        return true;
    }
    folder_obj(&svc, "\\").is_some_and(|f| {
        [TASK, CREATED, IMPORTED, RUN_AS]
            .iter()
            // SAFETY: `f` is a live folder and the BSTR outlives the call.
            .any(|n| unsafe { f.GetTask(&BSTR::from(*n)) }.is_ok())
    })
}

/// Deletes the test tasks (in the test folder and in the root) and the test
/// folder. Never touches any other task.
fn remove_all(svc: &ITaskService) {
    for folder in [format!("\\{FOLDER}"), "\\".to_string()] {
        if let Some(f) = folder_obj(svc, &folder) {
            for name in [TASK, CREATED, IMPORTED, RUN_AS] {
                // SAFETY: `f` is live; stopping first lets the delete succeed.
                unsafe {
                    if let Ok(t) = f.GetTask(&BSTR::from(name)) {
                        let _ = t.Stop(0);
                        let _ = f.DeleteTask(&BSTR::from(name), 0);
                    }
                }
            }
        }
    }
    if let Some(root) = folder_obj(svc, "\\") {
        // SAFETY: `root` is live; deleting a folder fails if it isn't empty,
        // so this can only remove our own (now empty) folder.
        let _ = unsafe { root.DeleteFolder(&BSTR::from(FOLDER), 0) };
    }
}
