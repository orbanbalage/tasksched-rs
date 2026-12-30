//! Reading and writing task definitions for the Create / Properties dialog.
//!
//! The dialog edits a plain [`TaskSpec`]; only the worker thread touches COM.
//! Saving an existing task starts from its current definition and changes
//! only what the dialog shows, so settings the dialog doesn't know about
//! (repetition, delays, network conditions, ...) are kept.

use windows::Win32::Foundation::{VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VariantClear};
use windows::core::{BSTR, Interface, Result};

use crate::tasks::{split_path, variant_i32};
use crate::util::{boundary_to_local, local_to_utc_boundary};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriggerKind {
    #[default]
    OneTime,
    Daily,
    Weekly,
    /// On days of the month (1 to 31, or the last one).
    MonthlyDate,
    /// On weekdays of chosen weeks, such as the first Monday.
    MonthlyWeekday,
    Logon,
    Startup,
    Event,
    Idle,
}

impl TriggerKind {
    pub const ALL: [TriggerKind; 9] = [
        TriggerKind::OneTime,
        TriggerKind::Daily,
        TriggerKind::Weekly,
        TriggerKind::MonthlyDate,
        TriggerKind::MonthlyWeekday,
        TriggerKind::Logon,
        TriggerKind::Startup,
        TriggerKind::Event,
        TriggerKind::Idle,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TriggerKind::OneTime => "One time",
            TriggerKind::Daily => "Daily",
            TriggerKind::Weekly => "Weekly",
            TriggerKind::MonthlyDate => "Monthly by date",
            TriggerKind::MonthlyWeekday => "Monthly by weekday",
            TriggerKind::Logon => "At log on",
            TriggerKind::Startup => "At startup",
            TriggerKind::Event => "On an event",
            TriggerKind::Idle => "On idle",
        }
    }

    pub fn has_start(self) -> bool {
        !matches!(
            self,
            TriggerKind::Logon | TriggerKind::Startup | TriggerKind::Event | TriggerKind::Idle
        )
    }
}

/// Weekday bits as Task Scheduler uses them: Sunday = 1 … Saturday = 64.
pub const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/// Month bits: January = 1 … December = 2048.
pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
pub const ALL_MONTHS: i16 = 0xFFF;
/// Week bits: first = 1 … fourth = 8, last = 16.
pub const WEEKS: [&str; 5] = ["First", "Second", "Third", "Fourth", "Last"];
const LAST_WEEK: i16 = 16;
/// "Last day" in [`Trigger::days_of_month`]; day 1 is bit 0.
const LAST_DAY: u32 = 1 << 31;

/// The parts of a trigger that the dialog can edit.
#[derive(Clone, Debug, Default)]
pub struct Trigger {
    pub kind: TriggerKind,
    /// Local time, `YYYY-MM-DDTHH:MM:SS`.
    pub start: String,
    /// Every N days (daily) or weeks (weekly).
    pub interval: i16,
    pub days_of_week: i16,
    /// Monthly by date: day 1 is bit 0, "last day" bit 31.
    pub days_of_month: u32,
    /// Monthly by weekday: bits in the order of [`WEEKS`].
    pub weeks: i16,
    /// Both monthly types: bits in the order of [`MONTHS`].
    pub months: i16,
    /// On an event: the event query, as XML.
    pub query: String,
}

impl Trigger {
    fn summary(&self) -> String {
        describe(self)
    }

    /// Why this trigger could never run, in words for the user.
    pub fn problem(&self) -> Option<&'static str> {
        let monthly = matches!(
            self.kind,
            TriggerKind::MonthlyDate | TriggerKind::MonthlyWeekday
        );
        let weekdays = matches!(self.kind, TriggerKind::Weekly | TriggerKind::MonthlyWeekday);
        if self.kind == TriggerKind::MonthlyDate && self.days_of_month == 0 {
            Some("Enter days of the month from 1 to 31, or last. For example: 1, 15, last")
        } else if self.kind == TriggerKind::MonthlyWeekday && self.weeks == 0 {
            Some("Pick at least one week of the month.")
        } else if weekdays && self.days_of_week == 0 {
            Some("Pick at least one day of the week.")
        } else if monthly && self.months == 0 {
            Some("Pick at least one month.")
        } else if self.kind == TriggerKind::MonthlyDate && !self.has_real_date() {
            Some("None of the chosen months has that many days.")
        } else if self.kind == TriggerKind::Event && self.query.trim().is_empty() {
            Some("Enter the event query.")
        } else {
            None
        }
    }

    /// Whether any chosen month has any of the chosen days.
    fn has_real_date(&self) -> bool {
        const LENGTHS: [u32; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        self.days_of_month & LAST_DAY != 0
            || LENGTHS.iter().enumerate().any(|(m, len)| {
                self.months & (1 << m) != 0 && self.days_of_month.trailing_zeros() < *len
            })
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
                TriggerKind::MonthlyDate => {
                    self.days_of_month == other.days_of_month && self.months == other.months
                }
                TriggerKind::MonthlyWeekday => {
                    self.weeks == other.weeks
                        && self.days_of_week == other.days_of_week
                        && self.months == other.months
                }
                TriggerKind::Event => tidy_xml(&self.query) == tidy_xml(&other.query),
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
    /// `None` for types the dialog can't edit (at task creation, on a session change, ...).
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

/// The names whose bits are set, such as `Mon, Fri`.
fn names_text(mask: i16, names: &[&str]) -> String {
    names
        .iter()
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, n)| *n)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Days of the month as the dialog shows them: `1-5, 15, last`.
pub fn month_days_text(mask: u32) -> String {
    let on = |d: u32| (1..=31).contains(&d) && mask & (1 << (d - 1)) != 0;
    let mut parts = Vec::new();
    let mut d = 1;
    while d <= 31 {
        let first = d;
        while on(d) {
            d += 1;
        }
        match d - first {
            0 => d += 1,
            1 => parts.push(first.to_string()),
            2 => parts.extend([first.to_string(), (first + 1).to_string()]),
            _ => parts.push(format!("{first}-{}", d - 1)),
        }
    }
    if mask & LAST_DAY != 0 {
        parts.push("last".into());
    }
    parts.join(", ")
}

/// The reverse of [`month_days_text`]. `None` if any part isn't a day.
pub fn parse_month_days(s: &str) -> Option<u32> {
    let day = |s: &str| {
        s.trim()
            .parse::<u32>()
            .ok()
            .filter(|d| (1..=31).contains(d))
    };
    let mut mask = 0;
    for part in s.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        if part.eq_ignore_ascii_case("last") {
            mask |= LAST_DAY;
            continue;
        }
        let (from, to) = match part.split_once('-') {
            Some((a, b)) => (day(a)?, day(b)?),
            None => (day(part)?, day(part)?),
        };
        if from > to {
            return None;
        }
        for d in from..=to {
            mask |= 1 << (d - 1);
        }
    }
    Some(mask)
}

/// The simple form of an event query: one log, and a source, an event ID or
/// both. This is what taskschd.msc calls "Basic".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventFilter {
    pub log: String,
    pub source: String,
    pub id: String,
}

impl EventFilter {
    /// The event query for this filter, or what is wrong with it.
    pub fn to_query(&self) -> std::result::Result<String, &'static str> {
        let (log, source, id) = (self.log.trim(), self.source.trim(), self.id.trim());
        if log.is_empty() {
            return Err("Enter the event log, for example System.");
        }
        if source.is_empty() && id.is_empty() {
            return Err(
                "Enter a source, an event ID or both. To react to every event in \
                        the log, use a custom query.",
            );
        }
        if source.contains('\'') {
            return Err("The source can't contain an apostrophe. Use a custom query instead.");
        }
        let mut tests = Vec::new();
        if !source.is_empty() {
            tests.push(format!("Provider[@Name='{}']", escape_xml(source)));
        }
        if !id.is_empty() {
            let id: u16 = id
                .parse()
                .map_err(|_| "The event ID must be a number from 0 to 65535.")?;
            tests.push(format!("EventID={id}"));
        }
        let (log, tests) = (escape_xml(log), tests.join(" and "));
        Ok(format!(
            "<QueryList><Query Id=\"0\" Path=\"{log}\">\
             <Select Path=\"{log}\">*[System[{tests}]]</Select></Query></QueryList>"
        ))
    }

    /// Reads a query back, or `None` if it says anything this form can't.
    pub fn from_query(query: &str) -> Option<EventFilter> {
        let between = |start: &str, end: &str| {
            let from = query.find(start)? + start.len();
            let len = query[from..].find(end)?;
            Some(unescape_xml(&query[from..from + len]))
        };
        let digits = between("EventID=", "]").unwrap_or_default();
        let f = EventFilter {
            log: between("<Select Path=\"", "\"")?,
            source: between("Provider[@Name='", "'").unwrap_or_default(),
            id: digits,
        };
        // Whatever was missed above makes the rebuilt query differ.
        (tidy_xml(&f.to_query().ok()?) == tidy_xml(query)).then_some(f)
    }
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

/// XML without the white space around its tags, to compare two queries.
fn tidy_xml(s: &str) -> String {
    s.split('<')
        .map(|part| match part.split_once('>') {
            Some((tag, text)) => format!("{}>{}", tag.trim(), text.trim()),
            None => part.trim().to_string(),
        })
        .collect::<Vec<_>>()
        .join("<")
}

fn describe_event(query: &str) -> String {
    let Some(f) = EventFilter::from_query(query) else {
        return "On an event (custom query)".into();
    };
    let mut s = format!("On an event in {}", f.log);
    if !f.source.is_empty() {
        s.push_str(&format!(", source {}", f.source));
    }
    if !f.id.is_empty() {
        s.push_str(&format!(", ID {}", f.id));
    }
    s
}

fn describe(t: &Trigger) -> String {
    let at = t
        .start
        .replace('T', " ")
        .chars()
        .take(16)
        .collect::<String>();
    let when = format!("at {}, from {at}", at.get(11..).unwrap_or(""));
    let interval = t.interval;
    let weekdays = names_text(t.days_of_week, &WEEKDAYS);
    let monthly = if t.months == ALL_MONTHS {
        "Monthly".to_string()
    } else {
        format!("Monthly in {}", names_text(t.months, &MONTHS))
    };
    match t.kind {
        TriggerKind::OneTime => format!("One time at {at}"),
        TriggerKind::Daily if interval <= 1 => format!("Daily {when}"),
        TriggerKind::Daily => format!("Every {interval} days {when}"),
        TriggerKind::Weekly if interval <= 1 => format!("Weekly on {weekdays} {when}"),
        TriggerKind::Weekly => format!("Every {interval} weeks on {weekdays} {when}"),
        TriggerKind::MonthlyDate => {
            let days = month_days_text(t.days_of_month);
            format!("{monthly} on day {days} {when}")
        }
        TriggerKind::MonthlyWeekday => {
            let weeks = names_text(t.weeks, &WEEKS).to_lowercase();
            format!("{monthly} on the {weeks} {weekdays} {when}")
        }
        TriggerKind::Logon => "At log on".into(),
        TriggerKind::Startup => "At startup".into(),
        TriggerKind::Event => describe_event(&t.query),
        TriggerKind::Idle => "On idle".into(),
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
            TASK_TRIGGER_MONTHLY => TriggerKind::MonthlyDate,
            TASK_TRIGGER_MONTHLYDOW => TriggerKind::MonthlyWeekday,
            TASK_TRIGGER_LOGON => TriggerKind::Logon,
            TASK_TRIGGER_BOOT => TriggerKind::Startup,
            TASK_TRIGGER_EVENT => TriggerKind::Event,
            TASK_TRIGGER_IDLE => TriggerKind::Idle,
            _ => return None,
        };
        let start = if kind.has_start() {
            boundary_to_local(&get_bstr(|p| t.StartBoundary(p)))?.0
        } else {
            String::new()
        };
        let mut f = Trigger {
            kind,
            start,
            interval: 1,
            ..Default::default()
        };
        match kind {
            TriggerKind::Daily => {
                let d = t.cast::<IDailyTrigger>().ok()?;
                d.DaysInterval(&raw mut f.interval).ok()?;
            }
            TriggerKind::Weekly => {
                let w = t.cast::<IWeeklyTrigger>().ok()?;
                w.WeeksInterval(&raw mut f.interval).ok()?;
                w.DaysOfWeek(&raw mut f.days_of_week).ok()?;
            }
            TriggerKind::MonthlyDate => {
                let m = t.cast::<IMonthlyTrigger>().ok()?;
                let mut days = 0;
                m.DaysOfMonth(&raw mut days).ok()?;
                f.days_of_month = days.cast_unsigned();
                if get_bool(|p| m.RunOnLastDayOfMonth(p)) {
                    f.days_of_month |= LAST_DAY;
                }
                m.MonthsOfYear(&raw mut f.months).ok()?;
            }
            TriggerKind::MonthlyWeekday => {
                let m = t.cast::<IMonthlyDOWTrigger>().ok()?;
                m.WeeksOfMonth(&raw mut f.weeks).ok()?;
                if get_bool(|p| m.RunOnLastWeekOfMonth(p)) {
                    f.weeks |= LAST_WEEK;
                }
                m.DaysOfWeek(&raw mut f.days_of_week).ok()?;
                m.MonthsOfYear(&raw mut f.months).ok()?;
            }
            TriggerKind::Event => {
                let e = t.cast::<IEventTrigger>().ok()?;
                f.query = get_bstr(|p| e.Subscription(p));
            }
            _ => {}
        }
        Some(f)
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
            TriggerKind::MonthlyDate => {
                let m = trig.cast::<IMonthlyTrigger>()?;
                m.SetDaysOfMonth((t.days_of_month & !LAST_DAY).cast_signed())?;
                m.SetRunOnLastDayOfMonth(vb(t.days_of_month & LAST_DAY != 0))?;
                m.SetMonthsOfYear(t.months)?;
            }
            TriggerKind::MonthlyWeekday => {
                let m = trig.cast::<IMonthlyDOWTrigger>()?;
                m.SetWeeksOfMonth(t.weeks & !LAST_WEEK)?;
                m.SetRunOnLastWeekOfMonth(vb(t.weeks & LAST_WEEK != 0))?;
                m.SetDaysOfWeek(t.days_of_week)?;
                m.SetMonthsOfYear(t.months)?;
            }
            TriggerKind::Event => trig
                .cast::<IEventTrigger>()?
                .SetSubscription(&BSTR::from(t.query.as_str()))?,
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
        TriggerKind::MonthlyDate => TASK_TRIGGER_MONTHLY,
        TriggerKind::MonthlyWeekday => TASK_TRIGGER_MONTHLYDOW,
        TriggerKind::Logon => TASK_TRIGGER_LOGON,
        TriggerKind::Startup => TASK_TRIGGER_BOOT,
        TriggerKind::Event => TASK_TRIGGER_EVENT,
        TriggerKind::Idle => TASK_TRIGGER_IDLE,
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
/// an "at log on", "at startup" or "on an event" trigger.
fn delay(t: &ITrigger) -> String {
    // SAFETY: COM getters on interfaces that cast() checked; get_bstr's out-param outlives each call.
    unsafe {
        if let Ok(t) = t.cast::<ITimeTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<IDailyTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<IWeeklyTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<IMonthlyTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<IMonthlyDOWTrigger>() {
            get_bstr(|p| t.RandomDelay(p))
        } else if let Ok(t) = t.cast::<ILogonTrigger>() {
            get_bstr(|p| t.Delay(p))
        } else if let Ok(t) = t.cast::<IEventTrigger>() {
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
            } else if let Ok(t) = to.cast::<IMonthlyTrigger>() {
                t.SetRandomDelay(&d)?;
            } else if let Ok(t) = to.cast::<IMonthlyDOWTrigger>() {
                t.SetRandomDelay(&d)?;
            } else if let Ok(t) = to.cast::<ILogonTrigger>() {
                t.SetDelay(&d)?;
            } else if let Ok(t) = to.cast::<IEventTrigger>() {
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

        save_triggers(&def, &spec.triggers, &spec.user)?;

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
            describe(&fields(TriggerKind::Daily, "2026-12-06T19:00:00", 1, 0)),
            "Daily at 19:00, from 2026-12-06 19:00"
        );
        assert_eq!(
            describe(&fields(
                TriggerKind::Weekly,
                "2026-12-06T08:30:00",
                2,
                2 | 32
            )),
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
            let mut spec = spec_from_definition(&def, None, "\\", "test").unwrap();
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
            ..Default::default()
        }
    }

    fn by_date(days: &str, months: i16) -> Trigger {
        Trigger {
            days_of_month: parse_month_days(days).unwrap(),
            months,
            ..fields(TriggerKind::MonthlyDate, "2026-12-06T19:00:00", 1, 0)
        }
    }

    fn by_weekday(weeks: i16, days: i16, months: i16) -> Trigger {
        Trigger {
            weeks,
            months,
            ..fields(TriggerKind::MonthlyWeekday, "2026-12-06T19:00:00", 1, days)
        }
    }

    #[test]
    fn month_days() {
        for (typed, shown) in [
            ("1, 15, last", "1, 15, last"),
            ("LAST;3;2", "2, 3, last"),
            ("29-31,1 - 3", "1-3, 29-31"),
            ("1-31", "1-31"),
            ("", ""),
        ] {
            assert_eq!(month_days_text(parse_month_days(typed).unwrap()), shown);
        }
        for bad in ["0", "32", "5-2", "x", "1 2", "-1", "1-", "99999999999"] {
            assert_eq!(parse_month_days(bad), None, "{bad}");
        }
    }

    #[test]
    fn monthly_summaries_and_problems() {
        assert_eq!(
            describe(&by_date("1, 15, last", ALL_MONTHS)),
            "Monthly on day 1, 15, last at 19:00, from 2026-12-06 19:00"
        );
        assert_eq!(
            describe(&by_weekday(1 | LAST_WEEK, 2, 1 | 64)),
            "Monthly in Jan, Jul on the first, last Mon at 19:00, from 2026-12-06 19:00"
        );
        assert!(by_date("29", 2).problem().is_none());
        assert!(by_date("last", 2).problem().is_none());
        assert!(by_date("30", 2).problem().is_some());
        assert!(by_date("31", 8 | 32).problem().is_some());
        assert!(by_date("31", 8 | 16).problem().is_none());
        assert!(by_date("", ALL_MONTHS).problem().is_some());
        assert!(by_date("1", 0).problem().is_some());
        assert!(by_weekday(1, 2, 1).problem().is_none());
        assert!(by_weekday(0, 2, 1).problem().is_some());
        assert!(by_weekday(1, 0, 1).problem().is_some());
        assert!(by_weekday(1, 2, 0).problem().is_some());
    }

    #[test]
    fn edit_monthly_by_date() {
        let t = format!(
            "<CalendarTrigger>{HIDDEN}<StartBoundary>2026-12-06T19:00:00</StartBoundary>\
             <RandomDelay>PT30S</RandomDelay><ScheduleByMonth>\
             <DaysOfMonth><Day>1</Day><Day>31</Day><Day>Last</Day></DaysOfMonth>\
             <Months><January/><December/></Months></ScheduleByMonth></CalendarTrigger>"
        );
        let xml = edit_triggers(&t, |v| {
            let f = v[0].fields().unwrap();
            assert_eq!(f.kind, TriggerKind::MonthlyDate);
            assert_eq!(month_days_text(f.days_of_month), "1, 31, last");
            assert_eq!(f.months, 1 | 2048);
            assert!(v[0].update(by_date("15, last", 2)));
        });
        has(&xml, HIDDEN);
        has(&xml, "<RandomDelay>PT30S</RandomDelay>");
        has(&xml, "<Months><February/></Months>");
        has(&xml, "<Day>15</Day><Day>Last</Day></DaysOfMonth>");
        assert!(!xml.contains("<Day>1</Day>"), "{xml}");
        // Without "last" the flag has to go away again.
        let xml = edit_triggers(&t, |v| assert!(v[0].update(by_date("31", 1))));
        has(&xml, "<DaysOfMonth><Day>31</Day></DaysOfMonth>");
    }

    #[test]
    fn edit_monthly_by_weekday() {
        let t = "<CalendarTrigger><StartBoundary>2026-12-06T19:00:00</StartBoundary>\
             <RandomDelay>PT30S</RandomDelay><ScheduleByMonthDayOfWeek>\
             <Weeks><Week>2</Week><Week>Last</Week></Weeks><DaysOfWeek><Friday/></DaysOfWeek>\
             <Months><March/></Months></ScheduleByMonthDayOfWeek></CalendarTrigger>";
        let xml = edit_triggers(t, |v| {
            let f = v[0].fields().unwrap();
            assert_eq!(f.kind, TriggerKind::MonthlyWeekday);
            assert_eq!((f.weeks, f.days_of_week, f.months), (2 | LAST_WEEK, 32, 4));
            assert!(v[0].update(by_weekday(1, 2, 8)));
        });
        has(&xml, "<Weeks><Week>1</Week></Weeks>");
        has(&xml, "<DaysOfWeek><Monday/></DaysOfWeek>");
        has(&xml, "<Months><April/></Months>");
        has(&xml, "<RandomDelay>PT30S</RandomDelay>");
        // Changing between the two monthly types keeps the delay too.
        let xml = edit_triggers(t, |v| assert!(v[0].update(by_date("1", ALL_MONTHS))));
        has(&xml, "<DaysOfMonth><Day>1</Day></DaysOfMonth>");
        has(&xml, "<RandomDelay>PT30S</RandomDelay>");
        assert!(!xml.contains("DayOfWeek"), "{xml}");
    }

    #[test]
    fn new_monthly_triggers() {
        let xml = edit_triggers("", |v| {
            v.push(TriggerSpec::New(by_date("last", ALL_MONTHS)));
            v.push(TriggerSpec::New(by_weekday(LAST_WEEK, 32, 1)));
        });
        has(&xml, "<DaysOfMonth><Day>Last</Day></DaysOfMonth>");
        has(&xml, "<Weeks><Week>Last</Week></Weeks>");
        has(&xml, "<December/>");
    }

    fn filter(log: &str, source: &str, id: &str) -> EventFilter {
        EventFilter {
            log: log.into(),
            source: source.into(),
            id: id.into(),
        }
    }

    #[test]
    fn event_filters() {
        for f in [
            filter("System", "EventLog", "6005"),
            filter("System", "", "0"),
            filter("A & B/<Operational>", "My \"Source\"", ""),
        ] {
            assert_eq!(EventFilter::from_query(&f.to_query().unwrap()), Some(f));
        }
        for bad in [
            filter("", "x", "1"),
            filter("System", "", ""),
            filter("System", "", "x"),
            filter("System", "", "65536"),
            filter("System", "it's", ""),
        ] {
            assert!(bad.to_query().is_err(), "{bad:?}");
        }
        // As taskschd.msc writes it, with other white space.
        let spaced = "<QueryList>\r\n  <Query Id=\"0\" Path=\"System\">\r\n    <Select Path=\"System\">\
            *[System[Provider[@Name='EventLog'] and EventID=6005]]</Select>\n  </Query>\n</QueryList>";
        let f = filter("System", "EventLog", "6005");
        assert_eq!(EventFilter::from_query(spaced), Some(f));
        assert_eq!(
            describe_event(spaced),
            "On an event in System, source EventLog, ID 6005"
        );
        // Anything more is a custom query, never silently simplified.
        for custom in [
            spaced.replace("EventID=6005", "(EventID=1 or EventID=2)"),
            spaced.replace("EventID=6005", "EventID=6005 and Level=2"),
            spaced.replace("</Query>", "<Suppress Path=\"System\">*</Suppress></Query>"),
            spaced.replace(
                "*[System[Provider[@Name='EventLog'] and EventID=6005]]",
                "*",
            ),
            "junk".into(),
        ] {
            assert_eq!(EventFilter::from_query(&custom), None, "{custom}");
            assert_eq!(describe_event(&custom), "On an event (custom query)");
        }
    }

    fn on_event(query: &str) -> Trigger {
        Trigger {
            query: query.into(),
            ..fields(TriggerKind::Event, "", 1, 0)
        }
    }

    #[test]
    fn edit_event_trigger() {
        let old = filter("System", "EventLog", "6005").to_query().unwrap();
        let t = format!(
            "<EventTrigger>{HIDDEN}<Subscription>{}</Subscription><Delay>PT2M</Delay>\
             <ValueQueries><Value name=\"id\">Event/System/EventRecordID</Value></ValueQueries>\
             </EventTrigger>",
            escape_xml(&old)
        );
        let new = filter("Application", "", "1000").to_query().unwrap();
        let xml = edit_triggers(&t, |v| {
            assert_eq!(v[0].fields().unwrap().kind, TriggerKind::Event);
            assert_eq!(
                v[0].summary(),
                "On an event in System, source EventLog, ID 6005"
            );
            assert!(v[0].update(on_event(&new)));
        });
        has(&xml, HIDDEN);
        has(&xml, "<Delay>PT2M</Delay>");
        has(&xml, "Event/System/EventRecordID");
        has(&xml, "*[System[EventID=1000]]");
        assert!(!xml.contains("6005"), "{xml}");
        // To another type without a start time: the delay stays.
        let xml = edit_triggers(&t, |v| {
            assert!(v[0].update(fields(TriggerKind::Startup, "", 1, 0)));
        });
        has(&xml, "<BootTrigger>");
        has(&xml, "<Delay>PT2M</Delay>");
        assert!(!xml.contains("<EventTrigger"), "{xml}");
    }

    #[test]
    fn new_event_and_idle_triggers() {
        let q = filter("System", "", "7").to_query().unwrap();
        let xml = edit_triggers("<BootTrigger><Enabled>false</Enabled></BootTrigger>", |v| {
            assert!(v[0].update(fields(TriggerKind::Idle, "", 1, 0)));
            assert_eq!(v[0].summary(), "On idle (disabled)");
            v.push(TriggerSpec::New(on_event(&q)));
        });
        has(&xml, "<IdleTrigger><Enabled>false</Enabled></IdleTrigger>");
        has(&xml, "<EventTrigger>");
        has(&xml, "EventID=7");
        assert!(!xml.contains("<BootTrigger"), "{xml}");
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
                 <RegistrationTrigger/><BootTrigger/>";
        let xml = edit_triggers(t, |v| {
            // Pressing Update without a change must not reset the user.
            assert!(v[0].update(fields(TriggerKind::Logon, "2027-01-01T00:00:00", 5, 3)));
            assert_eq!(v[0].summary(), "At log on of someone-else");
            assert!(v[1].fields().is_none());
            assert!(!v[1].update(fields(TriggerKind::Startup, "", 1, 0)));
            v.remove(2);
        });
        has(&xml, "<UserId>someone-else</UserId>");
        has(&xml, "<RegistrationTrigger");
        assert!(!xml.contains("<BootTrigger"), "{xml}");
    }
}
