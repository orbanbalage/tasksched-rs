//! Reading and writing task definitions for the Create / Properties dialog.
//!
//! The dialog edits a plain [`TaskSpec`]; only the worker thread touches COM.
//! Saving an existing task starts from its current definition and changes
//! only what the dialog shows, so settings the dialog doesn't know about
//! (repetition, event triggers, network conditions, ...) are kept.

use windows::Win32::Foundation::{
    SCHED_S_BATCH_LOGON_PROBLEM, VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE,
};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VariantClear};
use windows::core::{BSTR, Interface, Result};

use crate::account::{self, RunAs};
use crate::tasks::{split_path, variant_i32};
use crate::util::{boundary_to_local, local_to_utc_boundary};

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

/// The parts of a trigger that the dialog can edit.
#[derive(Clone, Debug)]
pub struct Trigger {
    pub kind: TriggerKind,
    /// Local time, `YYYY-MM-DDTHH:MM:SS`.
    pub start: String,
    /// Every N days (daily) or weeks (weekly).
    pub interval: i16,
    pub days_of_week: i16,
}

impl Trigger {
    fn summary(&self) -> String {
        describe(self.kind, &self.start, self.interval, self.days_of_week)
    }

    /// Whether both mean the same, ignoring fields their type doesn't use.
    fn same_as(&self, other: &Trigger) -> bool {
        self.kind == other.kind
            && (!self.kind.has_start() || self.start == other.start)
            && match self.kind {
                TriggerKind::Daily => self.interval == other.interval,
                TriggerKind::Weekly => {
                    self.interval == other.interval && self.days_of_week == other.days_of_week
                }
                _ => true,
            }
    }
}

#[derive(Clone, Debug)]
pub struct ExistingTrigger {
    /// 1-based index of the trigger in the task.
    pub index: i32,
    summary: String,
    enabled: bool,
    /// `None` for types the dialog can't edit (monthly, on an event, ...).
    fields: Option<Trigger>,
    /// Whether `fields` was changed; if not, saving leaves it alone.
    edited: bool,
}

#[derive(Clone, Debug)]
pub enum TriggerSpec {
    /// A trigger already in the task.
    Existing(ExistingTrigger),
    New(Trigger),
}

impl TriggerSpec {
    pub fn summary(&self) -> String {
        match self {
            TriggerSpec::Existing(e) => e.summary.clone(),
            TriggerSpec::New(t) => t.summary(),
        }
    }

    /// The editable fields, or `None` if this type can't be edited.
    pub fn fields(&self) -> Option<&Trigger> {
        match self {
            TriggerSpec::Existing(e) => e.fields.as_ref(),
            TriggerSpec::New(t) => Some(t),
        }
    }

    /// Replaces the editable fields. Returns false if this type can't be
    /// edited.
    pub fn update(&mut self, new: Trigger) -> bool {
        match self {
            TriggerSpec::New(t) => *t = new,
            TriggerSpec::Existing(e) => {
                let Some(old) = &mut e.fields else {
                    return false;
                };
                if !old.same_as(&new) {
                    e.summary = new.summary();
                    if !e.enabled {
                        e.summary.push_str(DISABLED);
                    }
                    *old = new;
                    e.edited = true;
                }
            }
        }
        true
    }
}

const DISABLED: &str = " (disabled)";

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
    pub run_as: RunAs,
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

/// Reads the fields the dialog can edit, or `None` if it can't edit this
/// trigger.
fn read_trigger(t: &ITrigger) -> Option<Trigger> {
    // SAFETY: COM calls on a live ITrigger; out-params are locals that outlive each call, and cast() checks the interface before use.
    unsafe {
        let mut ty = TASK_TRIGGER_TYPE2::default();
        t.Type(&raw mut ty).ok()?;
        let kind = match ty {
            TASK_TRIGGER_TIME => TriggerKind::OneTime,
            TASK_TRIGGER_DAILY => TriggerKind::Daily,
            TASK_TRIGGER_WEEKLY => TriggerKind::Weekly,
            TASK_TRIGGER_LOGON => TriggerKind::Logon,
            TASK_TRIGGER_BOOT => TriggerKind::Startup,
            _ => return None,
        };
        let start = if kind.has_start() {
            boundary_to_local(&get_bstr(|p| t.StartBoundary(p)))?.0
        } else {
            String::new()
        };
        let (mut interval, mut days_of_week) = (1i16, 0i16);
        if kind == TriggerKind::Daily {
            let d = t.cast::<IDailyTrigger>().ok()?;
            d.DaysInterval(&raw mut interval).ok()?;
        } else if kind == TriggerKind::Weekly {
            let w = t.cast::<IWeeklyTrigger>().ok()?;
            w.WeeksInterval(&raw mut interval).ok()?;
            w.DaysOfWeek(&raw mut days_of_week).ok()?;
        }
        Some(Trigger {
            kind,
            start,
            interval,
            days_of_week,
        })
    }
}

fn existing_trigger(index: i32, t: &ITrigger) -> ExistingTrigger {
    let fields = read_trigger(t);
    // SAFETY: COM calls on a live ITrigger; out-params are locals that outlive each call, and cast() checks the interface before use.
    let (mut summary, enabled) = unsafe {
        let mut ty = TASK_TRIGGER_TYPE2::default();
        let _ = t.Type(&raw mut ty);
        let start = get_bstr(|p| t.StartBoundary(p));
        let summary = match (ty, &fields) {
            (TASK_TRIGGER_LOGON, _) => {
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
            (_, Some(f)) => f.summary(),
            (TASK_TRIGGER_MONTHLY | TASK_TRIGGER_MONTHLYDOW, _) => {
                format!("Monthly, from {}", start.replace('T', " "))
            }
            (TASK_TRIGGER_EVENT, _) => "On an event".into(),
            (TASK_TRIGGER_IDLE, _) => "On idle".into(),
            (TASK_TRIGGER_REGISTRATION, _) => "At task creation/modification".into(),
            (TASK_TRIGGER_SESSION_STATE_CHANGE, _) => {
                "On session connect/disconnect/lock/unlock".into()
            }
            _ => "Custom trigger".into(),
        };
        (summary, get_bool(|p| t.Enabled(p)))
    };
    if !enabled {
        summary.push_str(DISABLED);
    }
    ExistingTrigger {
        index,
        summary,
        enabled,
        fields,
        edited: false,
    }
}

/// Writes the edited fields to a trigger of the same type. Values that didn't
/// change are left exactly as they were.
fn write_trigger(trig: &ITrigger, t: &Trigger, utc: bool) -> Result<()> {
    let old = read_trigger(trig);
    let old = old.as_ref();
    // SAFETY: COM calls on a live ITrigger with owned BSTR arguments; cast() checks each interface.
    unsafe {
        if t.kind.has_start() && old.is_none_or(|o| o.start != t.start) {
            let start = utc
                .then(|| local_to_utc_boundary(&t.start))
                .flatten()
                .unwrap_or_else(|| t.start.clone());
            trig.SetStartBoundary(&BSTR::from(start))?;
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
            _ => {}
        }
    }
    Ok(())
}

fn create_trigger(tc: &ITriggerCollection, t: &Trigger, utc: bool, user: &str) -> Result<ITrigger> {
    let ty = match t.kind {
        TriggerKind::OneTime => TASK_TRIGGER_TIME,
        TriggerKind::Daily => TASK_TRIGGER_DAILY,
        TriggerKind::Weekly => TASK_TRIGGER_WEEKLY,
        TriggerKind::Logon => TASK_TRIGGER_LOGON,
        TriggerKind::Startup => TASK_TRIGGER_BOOT,
    };
    // SAFETY: COM calls on a live collection and the trigger it returned, with owned BSTR arguments; cast() checks the interface.
    unsafe {
        let trig = tc.Create(ty)?;
        write_trigger(&trig, t, utc)?;
        // "At log on of <this user>" works without admin rights; "any user"
        // needs them.
        if t.kind == TriggerKind::Logon && !user.is_empty() {
            trig.cast::<ILogonTrigger>()?.SetUserId(&BSTR::from(user))?;
        }
        Ok(trig)
    }
}

/// The random delay of a trigger with a start time, or the fixed delay of
/// an "at log on" or "at startup" trigger.
fn delay(t: &ITrigger) -> String {
    // SAFETY: COM getters on interfaces that cast() checked; get_bstr's out-param outlives each call.
    unsafe {
        if let Ok(t) = t.cast::<ITimeTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<IDailyTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<IWeeklyTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<ILogonTrigger>() {
            get_bstr(|p| t.Delay(p))
        } else if let Ok(t) = t.cast::<IBootTrigger>() {
            get_bstr(|p| t.Delay(p))
        } else {
            String::new()
        }
    }
}

/// Carries over what the dialog doesn't show when an edit changes a
/// trigger's type, which needs a new trigger object.
fn copy_hidden_settings(from: &ITrigger, to: &ITrigger, same_delay: bool) -> Result<()> {
    // SAFETY: COM calls on two live triggers with owned BSTR arguments; get_bstr's and get_bool's out-params outlive each call.
    unsafe {
        to.SetEnabled(vb(get_bool(|p| from.Enabled(p))))?;
        let id = get_bstr(|p| from.Id(p));
        if !id.is_empty() {
            to.SetId(&BSTR::from(id))?;
        }
        let end = get_bstr(|p| from.EndBoundary(p));
        if !end.is_empty() {
            to.SetEndBoundary(&BSTR::from(end))?;
        }
        let limit = get_bstr(|p| from.ExecutionTimeLimit(p));
        if !limit.is_empty() {
            to.SetExecutionTimeLimit(&BSTR::from(limit))?;
        }
        let old = from.Repetition()?;
        let interval = get_bstr(|p| old.Interval(p));
        if !interval.is_empty() {
            let new = to.Repetition()?;
            new.SetInterval(&BSTR::from(interval))?;
            let duration = get_bstr(|p| old.Duration(p));
            if !duration.is_empty() {
                new.SetDuration(&BSTR::from(duration))?;
            }
            new.SetStopAtDurationEnd(vb(get_bool(|p| old.StopAtDurationEnd(p))))?;
        }
        let d = delay(from);
        if same_delay && !d.is_empty() {
            let d = BSTR::from(d);
            if let Ok(t) = to.cast::<ITimeTrigger>() {
                t.SetRandomDelay(&d)?;
            } else if let Ok(t) = to.cast::<IDailyTrigger>() {
                t.SetRandomDelay(&d)?;
            } else if let Ok(t) = to.cast::<IWeeklyTrigger>() {
                t.SetRandomDelay(&d)?;
            } else if let Ok(t) = to.cast::<ILogonTrigger>() {
                t.SetDelay(&d)?;
            } else if let Ok(t) = to.cast::<IBootTrigger>() {
                t.SetDelay(&d)?;
            }
        }
    }
    Ok(())
}

/// Makes the definition's triggers match the dialog's list.
fn save_triggers(def: &ITaskDefinition, triggers: &[TriggerSpec], user: &str) -> Result<()> {
    // SAFETY: COM calls on a live definition and its own trigger collection; out-params and arguments are locals that outlive each call.
    unsafe {
        let tc = def.Triggers()?;
        let mut n = 0;
        tc.Count(&raw mut n)?;
        // Edit and add first: new triggers go to the end of the collection,
        // so the existing ones keep their indexes until we remove some.
        let mut keep = Vec::new();
        for spec in triggers {
            let e = match spec {
                TriggerSpec::New(t) => {
                    create_trigger(&tc, t, false, user)?;
                    continue;
                }
                TriggerSpec::Existing(e) => e,
            };
            let (true, Some(new)) = (e.edited, &e.fields) else {
                keep.push(e.index);
                continue;
            };
            let trig = tc.get_Item(e.index)?;
            let start = get_bstr(|p| trig.StartBoundary(p));
            let utc = boundary_to_local(&start).is_some_and(|(_, zoned)| zoned);
            let old_kind = read_trigger(&trig).map(|t| t.kind);
            if old_kind == Some(new.kind) {
                write_trigger(&trig, new, utc)?;
                keep.push(e.index);
            } else {
                let replacement = create_trigger(&tc, new, utc, user)?;
                let same_delay = old_kind.is_some_and(|k| k.has_start() == new.kind.has_start());
                copy_hidden_settings(&trig, &replacement, same_delay)?;
            }
        }
        for i in (1..=n).rev() {
            if !keep.contains(&i) {
                tc.Remove(&variant_i32(i))?;
            }
        }
    }
    Ok(())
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
        run_as: RunAs::new(current_user(svc)),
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
    spec_from_definition(&def, Some(path), folder, name, current_user(svc))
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
        let mut spec = spec_from_definition(&def, None, folder, name, current_user(svc))?;
        spec.import_xml = Some(text.display().to_string());
        Ok(spec)
    }
}

fn spec_from_definition(
    def: &ITaskDefinition,
    path: Option<&str>,
    folder: &str,
    name: &str,
    me: String,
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
        let group = user.is_empty();
        if group {
            user = get_bstr(|p| pr.GroupId(p));
        }

        let mut triggers = Vec::new();
        let tc = def.Triggers()?;
        let mut n = 0;
        tc.Count(&raw mut n)?;
        for i in 1..=n {
            if let Ok(t) = tc.get_Item(i) {
                triggers.push(TriggerSpec::Existing(existing_trigger(i, &t)));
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
            run_as: RunAs::existing(user, logon, group, me),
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

/// A saved task: its full path, and anything the user must still do.
#[derive(Clone, Debug)]
pub struct Saved {
    pub path: String,
    pub warning: Option<&'static str>,
}

/// Why a task wasn't saved, ready to show.
struct SaveError(String);

impl From<windows::core::Error> for SaveError {
    fn from(e: windows::core::Error) -> Self {
        Self(account::explain(e.code(), &e.message().to_string()))
    }
}

impl From<String> for SaveError {
    fn from(e: String) -> Self {
        Self(e)
    }
}

/// Saves the spec as a task. The error is a message for the user.
pub fn save(svc: &ITaskService, spec: &TaskSpec) -> std::result::Result<Saved, String> {
    try_save(svc, spec).map_err(|e| e.0)
}

fn try_save(svc: &ITaskService, spec: &TaskSpec) -> std::result::Result<Saved, SaveError> {
    let me = current_user(svc);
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
            reg.SetAuthor(&BSTR::from(me.as_str()))?;
        }
        spec.run_as.apply(&pr)?;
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

        save_triggers(&def, &spec.triggers, spec.run_as.logon_trigger_user(&me))?;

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
        let pass_v = BstrVariant::new(if spec.run_as.needs_password() {
            spec.run_as.password.reveal()
        } else {
            ""
        });
        let name = match &spec.path {
            Some(p) => split_path(p).1.to_string(),
            None => spec.name.clone(),
        };
        let folder = svc.GetFolder(&BSTR::from(spec.folder.as_str()))?;
        let name_b = BSTR::from(name.as_str());
        // Through the vtable, because the wrapper drops success codes, and
        // one of them says that the account may not start the task.
        // The VARIANTs go by value as bit copies; the callee doesn't free its
        // arguments, so `user_v` and `pass_v` still own the strings.
        let mut task = std::ptr::null_mut();
        let hr = (Interface::vtable(&folder).RegisterTaskDefinition)(
            Interface::as_raw(&folder),
            name_b.as_ptr().cast_mut().cast(),
            Interface::as_raw(&def),
            TASK_CREATE_OR_UPDATE.0,
            std::ptr::read(&raw const user_v.0),
            std::ptr::read(&raw const pass_v.0),
            logon,
            VARIANT::default(),
            &raw mut task,
        );
        // Takes over the reference the call returned, so it is released.
        let task = (!task.is_null()).then(|| IRegisteredTask::from_raw(task));
        hr.ok()?;
        Ok(Saved {
            path: task
                .and_then(|t| t.Path().ok())
                .map(|b| b.display().to_string())
                .unwrap_or(name),
            warning: (hr == SCHED_S_BATCH_LOGON_PROBLEM).then_some(account::BATCH_RIGHT_WARNING),
        })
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

    const HIDDEN: &str = "<Repetition><Interval>PT5M</Interval><Duration>PT1H</Duration>\
        <StopAtDurationEnd>true</StopAtDurationEnd></Repetition>";

    /// Loads `triggers` into a definition, runs `edit` on what the dialog
    /// would hold, and returns the resulting XML. Nothing is registered.
    fn edit_triggers(triggers: &str, edit: impl FnOnce(&mut Vec<TriggerSpec>)) -> String {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers>{triggers}</Triggers>
<Actions><Exec><Command>cmd.exe</Command></Exec></Actions></Task>"#
        );
        // SAFETY: COM is initialised on this thread before any use, and every
        // argument and out-param is a local that outlives its call.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let svc = crate::tasks::connect().expect("Task Scheduler service");
            let def = svc.NewTask(0).unwrap();
            def.SetXmlText(&BSTR::from(xml)).unwrap();
            let mut spec = spec_from_definition(&def, None, "\\", "test", String::new()).unwrap();
            edit(&mut spec.triggers);
            save_triggers(&def, &spec.triggers, "someone").unwrap();
            let mut out = BSTR::new();
            def.XmlText(&raw mut out).unwrap();
            out.display()
                .to_string()
                .split_whitespace()
                .collect::<Vec<_>>()
                .concat()
        }
    }

    fn fields(kind: TriggerKind, start: &str, interval: i16, days_of_week: i16) -> Trigger {
        Trigger {
            kind,
            start: start.into(),
            interval,
            days_of_week,
        }
    }

    fn has(xml: &str, part: &str) {
        assert!(
            xml.contains(&part.replace(char::is_whitespace, "")),
            "no {part} in {xml}"
        );
    }

    #[test]
    fn edit_same_type_keeps_the_rest() {
        let t = format!(
            "<CalendarTrigger>{HIDDEN}<StartBoundary>2026-12-06T19:00:00</StartBoundary>\
             <Enabled>false</Enabled><RandomDelay>PT30S</RandomDelay>\
             <ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay></CalendarTrigger>\
             <BootTrigger><Delay>PT2M</Delay></BootTrigger>"
        );
        let xml = edit_triggers(&t, |v| {
            assert_eq!(v[0].fields().unwrap().start, "2026-12-06T19:00:00");
            assert!(v[0].update(fields(TriggerKind::Daily, "2027-01-02T08:15:00", 3, 0)));
            assert_eq!(
                v[0].summary(),
                "Every 3 days at 08:15, from 2027-01-02 08:15 (disabled)"
            );
        });
        has(&xml, HIDDEN);
        has(&xml, "<StartBoundary>2027-01-02T08:15:00</StartBoundary>");
        has(&xml, "<DaysInterval>3</DaysInterval>");
        has(&xml, "<RandomDelay>PT30S</RandomDelay>");
        has(&xml, "<Enabled>false</Enabled>");
        has(&xml, "<Delay>PT2M</Delay>");
        assert_eq!(xml.matches("<CalendarTrigger>").count(), 1);
    }

    #[test]
    fn edit_to_another_type_keeps_the_rest() {
        let t = format!(
            "<TimeTrigger>{HIDDEN}<StartBoundary>2026-12-06T19:00:00</StartBoundary>\
             <EndBoundary>2030-01-01T00:00:00</EndBoundary><Enabled>false</Enabled>\
             <RandomDelay>PT30S</RandomDelay></TimeTrigger><BootTrigger/>"
        );
        let xml = edit_triggers(&t, |v| {
            assert!(v[0].update(fields(
                TriggerKind::Weekly,
                "2026-12-06T19:00:00",
                2,
                2 | 32
            )));
        });
        assert!(!xml.contains("<TimeTrigger>"), "{xml}");
        has(&xml, "<BootTrigger");
        has(&xml, HIDDEN);
        has(&xml, "<StartBoundary>2026-12-06T19:00:00</StartBoundary>");
        has(&xml, "<EndBoundary>2030-01-01T00:00:00</EndBoundary>");
        has(&xml, "<Enabled>false</Enabled>");
        has(&xml, "<RandomDelay>PT30S</RandomDelay>");
        has(&xml, "<WeeksInterval>2</WeeksInterval>");
        has(&xml, "<Monday/>");
        has(&xml, "<Friday/>");
    }

    #[test]
    fn time_zone_offset_survives() {
        let t = "<TimeTrigger><StartBoundary>2026-12-06T19:00:00Z</StartBoundary></TimeTrigger>";
        // Another field changes: the start stays as written.
        let xml = edit_triggers(t, |v| {
            let start = v[0].fields().unwrap().start.clone();
            assert!(v[0].update(fields(TriggerKind::Daily, &start, 2, 0)));
        });
        has(&xml, "<StartBoundary>2026-12-06T19:00:00Z</StartBoundary>");
        // The start changes: still written in UTC.
        let new = boundary_to_local("2026-12-07T06:00:00Z").unwrap().0;
        let xml = edit_triggers(t, |v| {
            assert!(v[0].update(fields(TriggerKind::OneTime, &new, 1, 0)));
        });
        has(&xml, "<StartBoundary>2026-12-07T06:00:00Z</StartBoundary>");
    }

    #[test]
    fn unchanged_and_uneditable_triggers_stay() {
        let t = "<LogonTrigger><UserId>someone-else</UserId></LogonTrigger>\
                 <IdleTrigger/><BootTrigger/>";
        let xml = edit_triggers(t, |v| {
            // Pressing Update without a change must not reset the user.
            assert!(v[0].update(fields(TriggerKind::Logon, "2027-01-01T00:00:00", 5, 3)));
            assert_eq!(v[0].summary(), "At log on of someone-else");
            assert!(v[1].fields().is_none());
            assert!(!v[1].update(fields(TriggerKind::Startup, "", 1, 0)));
            v.remove(2);
        });
        has(&xml, "<UserId>someone-else</UserId>");
        has(&xml, "<IdleTrigger");
        assert!(!xml.contains("<BootTrigger"), "{xml}");
    }
}
