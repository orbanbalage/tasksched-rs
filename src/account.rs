//! The account a task runs as, and when it may run: only while that account
//! is logged on, or in the background as well.

use windows::Win32::Foundation::{
    E_ACCESSDENIED, ERROR_ACCOUNT_RESTRICTION, ERROR_LOGON_FAILURE, ERROR_NONE_MAPPED,
};
use windows::Win32::Security::{
    LookupAccountNameW, PSID, SID_NAME_USE, SidTypeAlias, SidTypeGroup, SidTypeUser,
    SidTypeWellKnownGroup,
};
use windows::Win32::System::TaskScheduler::*;
use windows::core::{BSTR, HRESULT, PCWSTR, PWSTR};

use crate::util::wide;

/// When a task for a user account may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogonMode {
    /// Only while the account is logged on, on its desktop.
    LoggedOn,
    /// Also in the background, with a password that Windows stores.
    StoredPassword,
    /// Also in the background, with no password stored: no network, no
    /// encrypted files.
    NoPassword,
}

impl LogonMode {
    pub const ALL: [LogonMode; 3] = [
        LogonMode::LoggedOn,
        LogonMode::StoredPassword,
        LogonMode::NoPassword,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LogonMode::LoggedOn => "Only when the user is logged on",
            LogonMode::StoredPassword => {
                "Whether the user is logged on or not, with a stored password"
            }
            LogonMode::NoPassword => {
                "Whether the user is logged on or not, without storing a password"
            }
        }
    }

    pub fn from_logon_type(t: TASK_LOGON_TYPE) -> LogonMode {
        match t {
            TASK_LOGON_PASSWORD | TASK_LOGON_INTERACTIVE_TOKEN_OR_PASSWORD => {
                LogonMode::StoredPassword
            }
            TASK_LOGON_S4U => LogonMode::NoPassword,
            _ => LogonMode::LoggedOn,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountKind {
    User,
    /// SYSTEM and the like: no password, never on the desktop.
    Service,
    /// Runs for whichever members are logged on.
    Group,
}

/// A password that never shows up in debug output.
#[derive(Clone, Default)]
pub struct Password(String);

impl Password {
    pub fn new(s: String) -> Self {
        Self(s)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn reveal(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(hidden)")
    }
}

/// The task's "run as" settings, as the dialog edits them.
#[derive(Clone, Debug)]
pub struct RunAs {
    pub user: String,
    pub mode: LogonMode,
    pub password: Password,
    /// What the task had when it was opened, `None` for a new task. Left
    /// alone on saving unless the dialog changed it.
    loaded: Option<(String, LogonMode, AccountKind)>,
    /// The account tasksched itself runs under.
    me: String,
}

impl RunAs {
    /// A new task: the current user, only while logged on.
    pub fn new(user: String) -> Self {
        Self {
            me: user.clone(),
            user,
            mode: LogonMode::LoggedOn,
            password: Password::default(),
            loaded: None,
        }
    }

    pub fn existing(user: String, logon: TASK_LOGON_TYPE, group: bool, me: String) -> Self {
        let mode = LogonMode::from_logon_type(logon);
        let kind = if group {
            AccountKind::Group
        } else if logon == TASK_LOGON_SERVICE_ACCOUNT || service_sid(&user).is_some() {
            AccountKind::Service
        } else {
            AccountKind::User
        };
        Self {
            loaded: Some((user.clone(), mode, kind)),
            user,
            mode,
            password: Password::default(),
            me,
        }
    }

    /// What kind of account this is, as far as can be told without asking
    /// Windows (a group typed in by hand is only found when saving).
    pub fn kind(&self) -> AccountKind {
        match &self.loaded {
            Some((u, _, kind)) if same_name(u, &self.user) => *kind,
            _ if service_sid(&self.user).is_some() => AccountKind::Service,
            _ => AccountKind::User,
        }
    }

    pub fn changed(&self) -> bool {
        match &self.loaded {
            None => true,
            Some((u, m, kind)) => {
                !same_name(u, &self.user) || (*kind == AccountKind::User && *m != self.mode)
            }
        }
    }

    /// Whether this is the account tasksched runs under, also when typed
    /// without the PC or domain name.
    fn is_me(&self) -> bool {
        let user = self.user.trim();
        let user = user.strip_prefix(".\\").unwrap_or(user);
        let bare = self.me.rsplit('\\').next().unwrap_or_default();
        same_name(user, &self.me) || same_name(user, bare)
    }

    /// Whether Windows needs the account's password to save the task: to
    /// store it, or, for someone else's account, to check it once.
    /// Managed service accounts (`DOMAIN\name$`) log on with a password that
    /// Windows manages itself.
    pub fn needs_password(&self) -> bool {
        self.kind() == AccountKind::User
            && match self.mode {
                LogonMode::LoggedOn => false,
                LogonMode::StoredPassword => true,
                LogonMode::NoPassword => !self.is_me(),
            }
            && !self.user.trim().ends_with('$')
    }

    /// One or two sentences for the dialog about what the choice means.
    pub fn note(&self) -> &'static str {
        match self.kind() {
            AccountKind::Service if service_sid(&self.user) == Some(SID_SYSTEM) => {
                "SYSTEM has full rights on this PC and needs no password. The program runs in \
                 the background and can't show windows."
            }
            AccountKind::Service => {
                "This built-in account needs no password. The program runs in the background \
                 and can't show windows."
            }
            AccountKind::Group => "Runs for members of this group while they are logged on.",
            AccountKind::User => match self.mode {
                LogonMode::LoggedOn => "The program can show its windows on the user's desktop.",
                LogonMode::StoredPassword => {
                    "Runs in the background, so the program can't show windows. Windows stores \
                     the password."
                }
                LogonMode::NoPassword if self.needs_password() => {
                    "Runs in the background: no windows, no network, no encrypted files. \
                     Windows checks the password now and doesn't keep it."
                }
                LogonMode::NoPassword => {
                    "Runs in the background, so the program can't show windows. It also can't \
                     use the network or encrypted files."
                }
            },
        }
    }

    /// The user an "At log on" trigger waits for; empty means anyone.
    /// Accounts that work in the background rarely log on themselves, so for
    /// those it is `current`, the person making the task.
    pub fn logon_trigger_user<'a>(&'a self, current: &'a str) -> &'a str {
        match (self.kind(), self.mode) {
            (AccountKind::Group, _) => "",
            (AccountKind::User, LogonMode::LoggedOn) => &self.user,
            _ => current,
        }
    }

    /// Puts a changed account into the definition; an unchanged one stays
    /// exactly as it is.
    pub(crate) fn apply(&self, pr: &IPrincipal) -> Result<(), String> {
        if !self.changed() {
            return Ok(());
        }
        let (user, group, logon) = self.resolve()?;
        let plain = |e: windows::core::Error| e.message().to_string();
        // SAFETY: COM setters on a live IPrincipal with owned BSTR arguments.
        unsafe {
            // A principal has a user or a group, never both.
            pr.SetUserId(&BSTR::from(user)).map_err(plain)?;
            pr.SetGroupId(&BSTR::from(group)).map_err(plain)?;
            pr.SetLogonType(logon).map_err(plain)
        }
    }

    /// The user or group name and logon type to register.
    fn resolve(&self) -> Result<(String, String, TASK_LOGON_TYPE), String> {
        let name = self.user.trim();
        if let Some(sid) = service_sid(name) {
            return Ok((sid.into(), String::new(), TASK_LOGON_SERVICE_ACCOUNT));
        }
        if name.to_uppercase().starts_with(SERVICE_PREFIX) {
            return Ok((name.into(), String::new(), TASK_LOGON_SERVICE_ACCOUNT));
        }
        // ".\name" is a local account; the lookup wants it without the dot.
        let name = name.strip_prefix(".\\").unwrap_or(name);
        match lookup(name) {
            Some(k) if k == SidTypeUser => {
                let logon = match self.mode {
                    LogonMode::LoggedOn => TASK_LOGON_INTERACTIVE_TOKEN,
                    LogonMode::StoredPassword => TASK_LOGON_PASSWORD,
                    LogonMode::NoPassword => TASK_LOGON_S4U,
                };
                Ok((name.into(), String::new(), logon))
            }
            Some(k) if [SidTypeGroup, SidTypeAlias, SidTypeWellKnownGroup].contains(&k) => {
                if self.mode == LogonMode::LoggedOn {
                    Ok((String::new(), name.into(), TASK_LOGON_GROUP))
                } else {
                    Err(format!(
                        "\"{name}\" is a group. A task for a group can only run when its \
                         members are logged on."
                    ))
                }
            }
            _ => Err(format!("Windows can't find an account named \"{name}\".")),
        }
    }
}

const SID_SYSTEM: &str = "S-1-5-18";
const SID_LOCAL_SERVICE: &str = "S-1-5-19";
const SID_NETWORK_SERVICE: &str = "S-1-5-20";
const SERVICE_PREFIX: &str = "NT SERVICE\\";

/// The built-in accounts the dialog offers.
pub const SERVICE_ACCOUNTS: [&str; 3] = ["SYSTEM", "LOCAL SERVICE", "NETWORK SERVICE"];

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// The SID of a built-in service account, by any of its usual names. The SID
/// works whatever language Windows is in.
fn service_sid(user: &str) -> Option<&'static str> {
    let u = user.trim().to_uppercase();
    match u.strip_prefix("NT AUTHORITY\\").unwrap_or(&u) {
        "SYSTEM" | "LOCAL SYSTEM" | "LOCALSYSTEM" | SID_SYSTEM => Some(SID_SYSTEM),
        "LOCAL SERVICE" | "LOCALSERVICE" | SID_LOCAL_SERVICE => Some(SID_LOCAL_SERVICE),
        "NETWORK SERVICE" | "NETWORKSERVICE" | SID_NETWORK_SERVICE => Some(SID_NETWORK_SERVICE),
        _ => None,
    }
}

/// Asks Windows what a name is. May have to ask a domain controller, so only
/// the worker thread calls it.
fn lookup(name: &str) -> Option<SID_NAME_USE> {
    let w = wide(name);
    let mut sid = [0u32; 17]; // SECURITY_MAX_SID_SIZE is 68 bytes
    let mut sid_len = size_of_val(&sid) as u32;
    let mut domain = [0u16; 256];
    let mut domain_len = domain.len() as u32;
    let mut kind = SID_NAME_USE::default();
    // SAFETY: `w` is NUL-terminated; both buffers are locals passed with their
    // own sizes, and every pointer outlives the call.
    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(w.as_ptr()),
            Some(PSID(sid.as_mut_ptr().cast())),
            &raw mut sid_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &raw mut domain_len,
            &raw mut kind,
        )
    }
    .ok()?;
    Some(kind)
}

/// Why the service refused to save a task, in words that say what to do.
pub(crate) fn explain(code: HRESULT, message: &str) -> String {
    if code == E_ACCESSDENIED {
        format!(
            "{message}\n\nOnly an administrator can save this task. Tasks in system folders, \
             with highest privileges, for another account or for running while logged off can \
             need that. Close Task Scheduler and start it again with \"Run as administrator\"."
        )
    } else if code == ERROR_LOGON_FAILURE.to_hresult() {
        format!(
            "{message}\n\nCheck the account name and password. Windows needs the account's \
             password, not its PIN."
        )
    } else if code == ERROR_ACCOUNT_RESTRICTION.to_hresult() {
        format!("{message}\n\nAn account without a password can't be used for this.")
    } else if code == ERROR_NONE_MAPPED.to_hresult() {
        format!("{message}\n\nCheck the account name.")
    } else {
        message.to_string()
    }
}

/// Shown when Windows saved the task but the account may not start it.
pub(crate) const BATCH_RIGHT_WARNING: &str = "The task is saved, but Windows won't start it yet: \
    its account doesn't have the right to log on as a batch job.\n\nTo give it that right, open \
    Local Security Policy (secpol.msc), go to Local Policies, User Rights Assignment, and add \
    the account to \"Log on as a batch job\".";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_accounts_by_any_name() {
        for n in ["SYSTEM", " system ", "NT AUTHORITY\\SYSTEM", "S-1-5-18"] {
            assert_eq!(service_sid(n), Some(SID_SYSTEM), "{n}");
        }
        for n in SERVICE_ACCOUNTS {
            assert!(service_sid(n).is_some(), "{n}");
        }
        assert_eq!(service_sid("PC\\system2"), None);
        assert_eq!(service_sid("PC\\SYSTEM"), None);
    }

    #[test]
    fn password_only_when_windows_needs_it() {
        let mut r = RunAs::new("PC\\bob".into());
        assert!(!r.needs_password());
        r.mode = LogonMode::NoPassword;
        for me in ["PC\\bob", "BOB", ".\\bob"] {
            r.user = me.into();
            assert!(!r.needs_password(), "{me}");
        }
        for other in ["PC\\alice", "alice", "OTHER\\bob"] {
            r.user = other.into();
            assert!(r.needs_password(), "{other}");
        }
        r.mode = LogonMode::StoredPassword;
        assert!(r.needs_password());
        r.user = "SYSTEM".into();
        assert!(!r.needs_password());
        r.user = "CORP\\backup$".into();
        assert!(!r.needs_password());
    }

    #[test]
    fn untouched_account_is_left_alone() {
        let mut r = RunAs::existing(
            "PC\\bob".into(),
            TASK_LOGON_PASSWORD,
            false,
            "PC\\me".into(),
        );
        assert!(!r.changed() && r.needs_password());
        r.user = "pc\\BOB".into();
        assert!(!r.changed());
        r.mode = LogonMode::NoPassword;
        assert!(r.changed());
        let mut g = RunAs::existing("Users".into(), TASK_LOGON_GROUP, true, "PC\\me".into());
        assert!(!g.changed() && g.kind() == AccountKind::Group);
        g.user = "SYSTEM".into();
        assert!(g.changed() && g.kind() == AccountKind::Service);
    }

    #[test]
    fn logon_trigger_waits_for_a_real_person() {
        let mut r = RunAs::new("PC\\bob".into());
        assert_eq!(r.logon_trigger_user("PC\\me"), "PC\\bob");
        r.mode = LogonMode::StoredPassword;
        assert_eq!(r.logon_trigger_user("PC\\me"), "PC\\me");
        r.user = "SYSTEM".into();
        assert_eq!(r.logon_trigger_user("PC\\me"), "PC\\me");
        let g = RunAs::existing("Users".into(), TASK_LOGON_GROUP, true, "PC\\me".into());
        assert_eq!(g.logon_trigger_user("PC\\me"), "");
    }

    #[test]
    fn password_is_never_printed() {
        let mut r = RunAs::new("bob".into());
        r.password = Password::new("hunter2".into());
        assert!(!format!("{r:?}").contains("hunter2"));
    }
}
