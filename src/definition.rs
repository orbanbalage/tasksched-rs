//! Reading and writing task definitions for the Create / Properties dialog.
//!
//! The dialog edits a plain [`TaskSpec`]; only the worker thread touches COM.
//! Saving an existing task starts from its current definition and changes
//! only what the dialog shows, so settings the dialog doesn't know about
//! (repetition, event triggers, network conditions, ...) are kept.

use windows::Win32::Foundation::{VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VariantClear};
use windows::core::{BSTR, Interface, Result};

use crate::tasks::{split_path, variant_i32};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKind {
    OneTime,
    Daily,
    Weekly,
    Logon,
    Startup,
}

impl TriggerKind {
    pub const ALL: [TriggerKind; 5] = [
        TriggerKind::OneTime,
        TriggerKind::Daily,
        TriggerKind::Weekly,
        TriggerKind::Logon,
        TriggerKind::Startup,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TriggerKind::OneTime => "One time",
            TriggerKind::Daily => "Daily",
            TriggerKind::Weekly => "Weekly",
            TriggerKind::Logon => "At log on",
            TriggerKind::Startup => "At startup",
        }
    }

    pub fn has_start(self) -> bool {
        matches!(
            self,
            TriggerKind::OneTime | TriggerKind::Daily | TriggerKind::Weekly
        )
    }
}

/// Weekday bits as Task Scheduler uses them: Sunday = 1 … Saturday = 64.
pub const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Clone, Debug)]
pub struct NewTrigger {
    pub kind: TriggerKind,
    /// Local time, `YYYY-MM-DDTHH:MM:SS`.
    pub start: String,
    /// Every N days (daily) or weeks (weekly).
    pub interval: i16,
    pub days_of_week: i16,
}

#[derive(Clone, Debug)]
pub enum TriggerSpec {
    /// A trigger already in the task, kept as is (1-based index).
    Existing {
        index: i32,
        summary: String,
    },
    New(NewTrigger),
}

impl TriggerSpec {
    pub fn summary(&self) -> String {
        match self {
            TriggerSpec::Existing { summary, .. } => summary.clone(),
            TriggerSpec::New(t) => describe(t.kind, &t.start, t.interval, t.days_of_week),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ActionSpec {
    /// 1-based index of the action in the task, `None` for a new one.
    pub existing: Option<i32>,
    /// Only "Start a program" actions can be edited; others are kept as is.
    pub exec: bool,
    pub path: String,
    pub args: String,
    pub dir: String,
    /// Text for non-program actions.
    pub other: String,
}

impl ActionSpec {
    pub fn summary(&self) -> String {
        if !self.exec {
            return self.other.clone();
        }
        let mut s = format!("Start a program: {}", self.path);
        if !self.args.is_empty() {
            s.push(' ');
            s.push_str(&self.args);
        }
        s
    }
}

#[derive(Clone, Debug)]
pub struct TaskSpec {
    /// Full path of the task being edited, `None` when creating.
    pub path: Option<String>,
    /// For an imported task: its full XML, which saving starts from so that
    /// everything the dialog doesn't show is kept.
    pub import_xml: Option<String>,
    pub folder: String,
    pub name: String,
    pub description: String,
    pub user: String,
    pub logon_label: String,
    /// "Run whether user is logged on or not" tasks need the password to save.
    pub needs_password: bool,
    pub password: String,
    pub enabled: bool,
    pub highest: bool,
    pub hidden: bool,
    pub triggers: Vec<TriggerSpec>,
    pub actions: Vec<ActionSpec>,
    pub allow_demand: bool,
    pub start_when_available: bool,
    /// Stop the task after this many hours; `None` = no limit.
    pub limit_hours: Option<u32>,
    limit_loaded: Option<u32>,
    pub ac_only: bool,
    pub stop_on_battery: bool,
    pub wake: bool,
}

fn get_bstr(f: impl FnOnce(*mut BSTR) -> Result<()>) -> String {
    let mut b = BSTR::new();
    match f(&raw mut b) {
        Ok(()) => b.display().to_string(),
        Err(_) => String::new(),
    }
}

fn get_bool(f: impl FnOnce(*mut VARIANT_BOOL) -> Result<()>) -> bool {
    let mut v = VARIANT_BOOL(0);
    f(&raw mut v).is_ok() && v.0 != 0
}

fn vb(b: bool) -> VARIANT_BOOL {
    if b { VARIANT_TRUE } else { VARIANT_FALSE }
}

/// Owns a VT_BSTR VARIANT and frees it.
struct BstrVariant(VARIANT);
impl BstrVariant {
    fn new(s: &str) -> Self {
        let mut v = VARIANT::default();
        if !s.is_empty() {
            // SAFETY: a defaulted VARIANT is VT_EMPTY; we set the tag and its matching BSTR field together, and Drop frees it with VariantClear.
            unsafe {
                let inner = &mut *v.Anonymous.Anonymous;
                inner.vt = VT_BSTR;
                inner.Anonymous.bstrVal = core::mem::ManuallyDrop::new(BSTR::from(s));
            }
        }
        Self(v)
    }
}
impl Drop for BstrVariant {
    fn drop(&mut self) {
        // SAFETY: `self.0` is either VT_EMPTY or the VT_BSTR we built in `new`, so VariantClear frees exactly what we own.
        unsafe {
            let _ = VariantClear(&raw mut self.0);
        }
    }
}

/// Hours from an ISO 8601 duration such as `PT72H`, `P3D` or `PT0S`.
/// `None` means no limit (zero or empty).
fn parse_hours(d: &str) -> Option<u32> {
    let mut hours = 0u32;
    let mut num = 0u32;
    let mut in_time = false;
    for c in d.chars() {
        match c {
            '0'..='9' => num = num * 10 + c.to_digit(10).unwrap_or(0),
            'T' => in_time = true,
            'D' => {
                hours += num * 24;
                num = 0;
            }
            'H' => {
                hours += num;
                num = 0;
            }
            'M' if in_time => {
                hours += num.div_ceil(60);
                num = 0;
            }
            _ => num = 0,
        }
    }
    (hours > 0).then_some(hours)
}

fn days_text(mask: i16) -> String {
    let days: Vec<&str> = (0..7)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| WEEKDAYS[i])
        .collect();
    if days.is_empty() {
        "no days".into()
    } else {
        days.join(", ")
    }
}

fn describe(kind: TriggerKind, start: &str, interval: i16, days: i16) -> String {
    let at = start.replace('T', " ").chars().take(16).collect::<String>();
    match kind {
        TriggerKind::OneTime => format!("One time at {at}"),
        TriggerKind::Daily if interval <= 1 => {
            format!("Daily at {}, from {at}", at.get(11..).unwrap_or(""))
        }
        TriggerKind::Daily => format!(
            "Every {interval} days at {}, from {at}",
            at.get(11..).unwrap_or("")
        ),
        TriggerKind::Weekly => {
            let every = if interval <= 1 {
                "Weekly".to_string()
            } else {
                format!("Every {interval} weeks")
            };
            format!(
                "{every} on {} at {}, from {at}",
                days_text(days),
                at.get(11..).unwrap_or("")
            )
        }
        TriggerKind::Logon => "At log on".into(),
        TriggerKind::Startup => "At startup".into(),
    }
}

fn summarize_trigger(t: &ITrigger) -> String {
    // SAFETY: COM calls on a live ITrigger; out-params are locals that outlive each call, and cast() checks the interface before use.
    unsafe {
        let mut ty = TASK_TRIGGER_TYPE2::default();
        let _ = t.Type(&raw mut ty);
        let start = get_bstr(|p| t.StartBoundary(p));
        let mut s = match ty {
            TASK_TRIGGER_TIME => describe(TriggerKind::OneTime, &start, 1, 0),
            TASK_TRIGGER_DAILY => {
                let mut n = 1i16;
                if let Ok(d) = t.cast::<IDailyTrigger>() {
                    let _ = d.DaysInterval(&raw mut n);
                }
                describe(TriggerKind::Daily, &start, n, 0)
            }
            TASK_TRIGGER_WEEKLY => {
                let (mut n, mut days) = (1i16, 0i16);
                if let Ok(w) = t.cast::<IWeeklyTrigger>() {
                    let _ = w.WeeksInterval(&raw mut n);
                    let _ = w.DaysOfWeek(&raw mut days);
                }
                describe(TriggerKind::Weekly, &start, n, days)
            }
            TASK_TRIGGER_LOGON => {
                let user = t
                    .cast::<ILogonTrigger>()
                    .map(|l| get_bstr(|p| l.UserId(p)))
                    .unwrap_or_default();
                if user.is_empty() {
                    "At log on of any user".into()
                } else {
                    format!("At log on of {user}")
                }
            }
            TASK_TRIGGER_BOOT => "At startup".into(),
            TASK_TRIGGER_MONTHLY | TASK_TRIGGER_MONTHLYDOW => {
                format!("Monthly, from {}", start.replace('T', " "))
            }
            TASK_TRIGGER_EVENT => "On an event".into(),
            TASK_TRIGGER_IDLE => "On idle".into(),
            TASK_TRIGGER_REGISTRATION => "At task creation/modification".into(),
            TASK_TRIGGER_SESSION_STATE_CHANGE => "On session connect/disconnect/lock/unlock".into(),
            _ => "Custom trigger".into(),
        };
        if !get_bool(|p| t.Enabled(p)) {
            s.push_str(" (disabled)");
        }
        s
    }
}

fn logon_label(t: TASK_LOGON_TYPE) -> &'static str {
    match t {
        TASK_LOGON_INTERACTIVE_TOKEN => "only when user is logged on",
        TASK_LOGON_PASSWORD | TASK_LOGON_INTERACTIVE_TOKEN_OR_PASSWORD => {
            "whether user is logged on or not"
        }
        TASK_LOGON_S4U => "whether user is logged on or not, without password",
        TASK_LOGON_SERVICE_ACCOUNT => "as a service account",
        _ => "group",
    }
}

fn current_user(svc: &ITaskService) -> String {
    // SAFETY: plain getters on a connected ITaskService; the returned BSTRs are owned.
    unsafe {
        let domain = svc
            .ConnectedDomain()
            .map(|b| b.display().to_string())
            .unwrap_or_default();
        let user = svc
            .ConnectedUser()
            .map(|b| b.display().to_string())
            .unwrap_or_default();
        if domain.is_empty() {
            user
        } else {
            format!("{domain}\\{user}")
        }
    }
}

/// Defaults for a new task, matching taskschd.msc.
pub fn new_spec(svc: &ITaskService, folder: &str) -> TaskSpec {
    TaskSpec {
        path: None,
        import_xml: None,
        folder: folder.to_string(),
        name: String::new(),
        description: String::new(),
        user: current_user(svc),
        logon_label: logon_label(TASK_LOGON_INTERACTIVE_TOKEN).into(),
        needs_password: false,
        password: String::new(),
        enabled: true,
        highest: false,
        hidden: false,
        triggers: Vec::new(),
        actions: Vec::new(),
        allow_demand: true,
        start_when_available: false,
        limit_hours: Some(72),
        limit_loaded: None,
        ac_only: true,
        stop_on_battery: true,
        wake: false,
    }
}

fn get_definition(svc: &ITaskService, path: &str) -> Result<ITaskDefinition> {
    let (folder, name) = split_path(path);
    // SAFETY: COM calls on a connected ITaskService with owned BSTR arguments.
    unsafe {
        svc.GetFolder(&BSTR::from(folder))?
            .GetTask(&BSTR::from(name))?
            .Definition()
    }
}

pub fn load(svc: &ITaskService, path: &str) -> Result<TaskSpec> {
    let def = get_definition(svc, path)?;
    let (folder, name) = split_path(path);
    spec_from_definition(&def, Some(path), folder, name)
}

/// Builds a task from an exported XML file, the way taskschd.msc's
/// "Import Task..." does: the result opens in the Create Task dialog, where
/// the user picks the name (and gives the password, if the task needs one)
/// before anything is registered.
pub fn import(svc: &ITaskService, folder: &str, name: &str, xml: &str) -> Result<TaskSpec> {
    // SAFETY: COM calls on a connected ITaskService and the new definition it
    // returned, on this worker thread only; BSTR arguments are owned
    // temporaries and every out-param is a local that outlives its call.
    unsafe {
        let def = svc.NewTask(0)?;
        def.SetXmlText(&BSTR::from(xml))?;
        // A task with no account at all would be registered under whoever
        // saves it; say so up front, as taskschd.msc does.
        let pr = def.Principal()?;
        if get_bstr(|p| pr.UserId(p)).is_empty() && get_bstr(|p| pr.GroupId(p)).is_empty() {
            pr.SetUserId(&BSTR::from(current_user(svc)))?;
            pr.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        }
        let mut text = BSTR::new();
        def.XmlText(&raw mut text)?;
        let mut spec = spec_from_definition(&def, None, folder, name)?;
        spec.import_xml = Some(text.display().to_string());
        Ok(spec)
    }
}

fn spec_from_definition(
    def: &ITaskDefinition,
    path: Option<&str>,
    folder: &str,
    name: &str,
) -> Result<TaskSpec> {
    // SAFETY: COM getters on a live ITaskDefinition; every out-param is a local that outlives its call, and cast() checks each interface.
    unsafe {
        let reg = def.RegistrationInfo()?;
        let pr = def.Principal()?;
        let st = def.Settings()?;
        let mut logon = TASK_LOGON_TYPE::default();
        let _ = pr.LogonType(&raw mut logon);
        let mut level = TASK_RUNLEVEL_TYPE::default();
        let _ = pr.RunLevel(&raw mut level);
        let mut user = get_bstr(|p| pr.UserId(p));
        if user.is_empty() {
            user = get_bstr(|p| pr.GroupId(p));
        }

        let mut triggers = Vec::new();
        let tc = def.Triggers()?;
        let mut n = 0;
        tc.Count(&raw mut n)?;
        for i in 1..=n {
            if let Ok(t) = tc.get_Item(i) {
                triggers.push(TriggerSpec::Existing {
                    index: i,
                    summary: summarize_trigger(&t),
                });
            }
        }

        let mut actions = Vec::new();
        let ac = def.Actions()?;
        let mut n = 0;
        ac.Count(&raw mut n)?;
        for i in 1..=n {
            let Ok(a) = ac.get_Item(i) else { continue };
            let mut spec = ActionSpec {
                existing: Some(i),
                ..Default::default()
            };
            if let Ok(e) = a.cast::<IExecAction>() {
                spec.exec = true;
                spec.path = get_bstr(|p| e.Path(p));
                spec.args = get_bstr(|p| e.Arguments(p));
                spec.dir = get_bstr(|p| e.WorkingDirectory(p));
            } else {
                let mut ty = TASK_ACTION_TYPE::default();
                let _ = a.Type(&raw mut ty);
                spec.other = match ty {
                    TASK_ACTION_COM_HANDLER => "Custom handler (COM), kept as is".into(),
                    TASK_ACTION_SEND_EMAIL => "Send an e-mail (deprecated), kept as is".into(),
                    TASK_ACTION_SHOW_MESSAGE => "Display a message (deprecated), kept as is".into(),
                    _ => "Other action, kept as is".into(),
                };
            }
            actions.push(spec);
        }

        let limit = parse_hours(&get_bstr(|p| st.ExecutionTimeLimit(p)));
        Ok(TaskSpec {
            path: path.map(str::to_string),
            import_xml: None,
            folder: folder.to_string(),
            name: name.to_string(),
            description: get_bstr(|p| reg.Description(p)),
            user,
            logon_label: logon_label(logon).into(),
            needs_password: logon == TASK_LOGON_PASSWORD,
            password: String::new(),
            enabled: get_bool(|p| st.Enabled(p)),
            highest: level == TASK_RUNLEVEL_HIGHEST,
            hidden: get_bool(|p| st.Hidden(p)),
            triggers,
            actions,
            allow_demand: get_bool(|p| st.AllowDemandStart(p)),
            start_when_available: get_bool(|p| st.StartWhenAvailable(p)),
            limit_hours: limit,
            limit_loaded: limit,
            ac_only: get_bool(|p| st.DisallowStartIfOnBatteries(p)),
            stop_on_battery: get_bool(|p| st.StopIfGoingOnBatteries(p)),
            wake: get_bool(|p| st.WakeToRun(p)),
        })
    }
}

/// Saves the spec and returns the task's full path.
pub fn save(svc: &ITaskService, spec: &TaskSpec) -> Result<String> {
    // SAFETY: COM calls on a connected ITaskService and the definition it returned, on this worker thread only; BSTR/VARIANT arguments are owned locals that outlive each call.
    unsafe {
        let def = match (&spec.path, &spec.import_xml) {
            (Some(p), _) => get_definition(svc, p)?,
            (None, Some(xml)) => {
                let def = svc.NewTask(0)?;
                def.SetXmlText(&BSTR::from(xml.as_str()))?;
                def
            }
            (None, None) => svc.NewTask(0)?,
        };
        let reg = def.RegistrationInfo()?;
        reg.SetDescription(&BSTR::from(spec.description.as_str()))?;
        let pr = def.Principal()?;
        if spec.path.is_none() && spec.import_xml.is_none() {
            reg.SetAuthor(&BSTR::from(spec.user.as_str()))?;
            pr.SetUserId(&BSTR::from(spec.user.as_str()))?;
            pr.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        }
        pr.SetRunLevel(if spec.highest {
            TASK_RUNLEVEL_HIGHEST
        } else {
            TASK_RUNLEVEL_LUA
        })?;

        let st = def.Settings()?;
        st.SetEnabled(vb(spec.enabled))?;
        st.SetHidden(vb(spec.hidden))?;
        st.SetAllowDemandStart(vb(spec.allow_demand))?;
        st.SetStartWhenAvailable(vb(spec.start_when_available))?;
        st.SetDisallowStartIfOnBatteries(vb(spec.ac_only))?;
        st.SetStopIfGoingOnBatteries(vb(spec.stop_on_battery))?;
        st.SetWakeToRun(vb(spec.wake))?;
        if spec.path.is_none() || spec.limit_hours != spec.limit_loaded {
            let limit = match spec.limit_hours {
                Some(h) => format!("PT{h}H"),
                None => "PT0S".into(),
            };
            st.SetExecutionTimeLimit(&BSTR::from(limit))?;
        }

        // Triggers: drop removed ones (highest index first), then add new.
        let tc = def.Triggers()?;
        let mut n = 0;
        tc.Count(&raw mut n)?;
        let keep: Vec<i32> = spec
            .triggers
            .iter()
            .filter_map(|t| match t {
                TriggerSpec::Existing { index, .. } => Some(*index),
                _ => None,
            })
            .collect();
        for i in (1..=n).rev() {
            if !keep.contains(&i) {
                tc.Remove(&variant_i32(i))?;
            }
        }
        for t in &spec.triggers {
            let TriggerSpec::New(t) = t else { continue };
            let ty = match t.kind {
                TriggerKind::OneTime => TASK_TRIGGER_TIME,
                TriggerKind::Daily => TASK_TRIGGER_DAILY,
                TriggerKind::Weekly => TASK_TRIGGER_WEEKLY,
                TriggerKind::Logon => TASK_TRIGGER_LOGON,
                TriggerKind::Startup => TASK_TRIGGER_BOOT,
            };
            let trig = tc.Create(ty)?;
            if t.kind.has_start() {
                trig.SetStartBoundary(&BSTR::from(t.start.as_str()))?;
            }
            match t.kind {
                TriggerKind::Daily => trig
                    .cast::<IDailyTrigger>()?
                    .SetDaysInterval(t.interval.max(1))?,
                TriggerKind::Weekly => {
                    let w = trig.cast::<IWeeklyTrigger>()?;
                    w.SetWeeksInterval(t.interval.max(1))?;
                    w.SetDaysOfWeek(if t.days_of_week == 0 {
                        2
                    } else {
                        t.days_of_week
                    })?;
                }
                // "At log on of <this user>" works without admin rights;
                // "any user" needs them.
                TriggerKind::Logon if !spec.user.is_empty() => trig
                    .cast::<ILogonTrigger>()?
                    .SetUserId(&BSTR::from(spec.user.as_str()))?,
                _ => {}
            }
        }

        // Actions: update edited ones first (indexes shift once we remove).
        let ac = def.Actions()?;
        for a in spec.actions.iter().filter(|a| a.exec) {
            if let Some(i) = a.existing {
                let e = ac.get_Item(i)?.cast::<IExecAction>()?;
                e.SetPath(&BSTR::from(a.path.as_str()))?;
                e.SetArguments(&BSTR::from(a.args.as_str()))?;
                e.SetWorkingDirectory(&BSTR::from(a.dir.as_str()))?;
            }
        }
        let mut n = 0;
        ac.Count(&raw mut n)?;
        let keep: Vec<i32> = spec.actions.iter().filter_map(|a| a.existing).collect();
        for i in (1..=n).rev() {
            if !keep.contains(&i) {
                ac.Remove(&variant_i32(i))?;
            }
        }
        for a in spec
            .actions
            .iter()
            .filter(|a| a.existing.is_none() && a.exec)
        {
            let e = ac.Create(TASK_ACTION_EXEC)?.cast::<IExecAction>()?;
            e.SetPath(&BSTR::from(a.path.as_str()))?;
            e.SetArguments(&BSTR::from(a.args.as_str()))?;
            e.SetWorkingDirectory(&BSTR::from(a.dir.as_str()))?;
        }

        // Register under the principal's own account and logon type.
        let mut logon = TASK_LOGON_TYPE::default();
        let _ = pr.LogonType(&raw mut logon);
        let mut user = get_bstr(|p| pr.UserId(p));
        if user.is_empty() && logon == TASK_LOGON_GROUP {
            user = get_bstr(|p| pr.GroupId(p));
        }
        let user_v = BstrVariant::new(&user);
        let pass_v = BstrVariant::new(if spec.needs_password {
            &spec.password
        } else {
            ""
        });
        let name = match &spec.path {
            Some(p) => split_path(p).1.to_string(),
            None => spec.name.clone(),
        };
        let folder = svc.GetFolder(&BSTR::from(spec.folder.as_str()))?;
        let task = folder.RegisterTaskDefinition(
            &BSTR::from(name.as_str()),
            &def,
            TASK_CREATE_OR_UPDATE.0,
            &user_v.0,
            &pass_v.0,
            logon,
            &VARIANT::default(),
        )?;
        Ok(task.Path().map(|b| b.display().to_string()).unwrap_or(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours() {
        assert_eq!(parse_hours("PT72H"), Some(72));
        assert_eq!(parse_hours("P3D"), Some(72));
        assert_eq!(parse_hours("PT0S"), None);
        assert_eq!(parse_hours(""), None);
        assert_eq!(parse_hours("P1DT2H"), Some(26));
        assert_eq!(parse_hours("PT30M"), Some(1));
    }

    #[test]
    fn summaries() {
        assert_eq!(
            describe(TriggerKind::Daily, "2026-12-06T19:00:00", 1, 0),
            "Daily at 19:00, from 2026-12-06 19:00"
        );
        assert_eq!(
            describe(TriggerKind::Weekly, "2026-12-06T08:30:00", 2, 2 | 32),
            "Every 2 weeks on Mon, Fri at 08:30, from 2026-12-06 08:30"
        );
    }
}
