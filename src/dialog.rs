//! Create Task / Properties dialog: General, Triggers, Actions and Settings
//! tabs, built from plain Win32 controls (no resource file).
//!
//! The dialog is modeless with its owner disabled, so the main message loop
//! keeps running and background refreshes continue. Saving is sent to the
//! Task Scheduler worker; the dialog stays open until the service answers, so
//! an error never throws away the user's edits.

use std::cell::RefCell;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, FillRect, GetDC, GetSysColor, GetSysColorBrush, GetTextMetricsW, HBRUSH, HDC,
    HFONT, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, ReleaseDC,
    SelectObject, SetBkColor, TEXTMETRICW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

use crate::definition::{
    ALL_MONTHS, ActionSpec, EventFilter, MONTHS, TaskSpec, Trigger, TriggerKind, TriggerSpec,
    WEEKDAYS, WEEKS, month_days_text, parse_month_days,
};
use crate::util::wide;

/// Hands the edited task to the worker thread to save.
pub type SaveSender = Box<dyn Fn(Box<TaskSpec>)>;

const ID_OK: u16 = 1; // IDOK: Enter
const ID_CANCEL: u16 = 2; // IDCANCEL: Esc
const ID_TAB: u16 = 300;
const ID_TRIG_LIST: u16 = 310;
const ID_TRIG_DELETE: u16 = 311;
const ID_TRIG_KIND: u16 = 312;
const ID_TRIG_ADD: u16 = 313;
const ID_TRIG_UPDATE: u16 = 314;
const ID_TRIG_MONTH: u16 = 315;
const ID_TRIG_ALL_MONTHS: u16 = 316;
const ID_TRIG_CUSTOM: u16 = 317;
const ID_ACT_LIST: u16 = 320;
const ID_ACT_DELETE: u16 = 321;
const ID_ACT_BROWSE: u16 = 322;
const ID_ACT_ADD: u16 = 323;
const ID_ACT_UPDATE: u16 = 324;
const ID_LIMIT: u16 = 330;

/// Logs offered in the event trigger's list; any other name can be typed.
const EVENT_LOGS: [&str; 5] = [
    "System",
    "Application",
    "Security",
    "Setup",
    "Microsoft-Windows-TaskScheduler/Operational",
];

const PAGES: [&str; 4] = ["General", "Triggers", "Actions", "Settings"];

/// A group of trigger inputs that is shown or hidden as one.
#[derive(Clone, Copy)]
enum Row {
    Start,
    Every,
    MonthDays,
    Weeks,
    Weekdays,
    Months,
    Event,
    EventFilter,
    EventQuery,
    Idle,
}

impl Row {
    /// Whether this trigger type uses the inputs. `custom` is the "Custom
    /// query" box of the event type.
    fn used_by(self, kind: TriggerKind, custom: bool) -> bool {
        use TriggerKind::{Daily, Event, Idle, MonthlyDate, MonthlyWeekday, Weekly};
        match self {
            Row::Start => kind.has_start(),
            Row::Every => matches!(kind, Daily | Weekly),
            Row::MonthDays => kind == MonthlyDate,
            Row::Weeks => kind == MonthlyWeekday,
            Row::Weekdays => matches!(kind, Weekly | MonthlyWeekday),
            Row::Months => matches!(kind, MonthlyDate | MonthlyWeekday),
            Row::Event => kind == Event,
            Row::EventFilter => kind == Event && !custom,
            Row::EventQuery => kind == Event && custom,
            Row::Idle => kind == Idle,
        }
    }
}

struct Dlg {
    hwnd: HWND,
    owner: HWND,
    spec: TaskSpec,
    save_tx: SaveSender,
    /// Every control with the tab page it belongs to.
    pages: Vec<(HWND, usize)>,
    // General
    name: HWND,
    description: HWND,
    password: HWND,
    enabled: HWND,
    highest: HWND,
    hidden: HWND,
    // Triggers
    trig_list: HWND,
    trig_kind: HWND,
    trig_date: HWND,
    trig_time: HWND,
    trig_every: HWND,
    trig_unit: HWND,
    trig_days: [HWND; 7],
    trig_month_days: HWND,
    trig_weeks: [HWND; 5],
    trig_months: [HWND; 12],
    trig_all_months: HWND,
    trig_custom: HWND,
    trig_log: HWND,
    trig_source: HWND,
    trig_event_id: HWND,
    trig_query: HWND,
    /// The inputs that come and go with the trigger type.
    trig_rows: Vec<(HWND, Row)>,
    // Actions
    act_list: HWND,
    act_path: HWND,
    act_args: HWND,
    act_dir: HWND,
    // Settings
    allow_demand: HWND,
    start_when_available: HWND,
    limit: HWND,
    limit_hours: HWND,
    ac_only: HWND,
    stop_on_battery: HWND,
    wake: HWND,
    ok: HWND,
}

thread_local! {
    static DLG: RefCell<Option<Dlg>> = const { RefCell::new(None) };
}

fn with_dlg<R>(f: impl FnOnce(&mut Dlg) -> R) -> Option<R> {
    DLG.with(|d| d.borrow_mut().as_mut().map(f))
}

/// The open dialog, for the main loop's `IsDialogMessage`.
pub fn current() -> Option<HWND> {
    with_dlg(|d| d.hwnd)
}

fn text(h: HWND) -> String {
    // SAFETY: `buf` is sized from GetWindowTextLengthW plus the NUL, and GetWindowTextW never writes past its length.
    unsafe {
        let n = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(h, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

fn set_text(h: HWND, s: &str) {
    let w = wide(s);
    // SAFETY: `w` is a NUL-terminated UTF-16 buffer that outlives the call.
    unsafe {
        let _ = SetWindowTextW(h, PCWSTR(w.as_ptr()));
    }
}

/// Shows a multi-line edit's vertical scroll bar only while its text is
/// taller than the box, instead of a greyed-out bar on an empty box.
fn fit_scrollbar(edit: HWND) {
    // SAFETY: plain messages and GDI calls on our own edit; `tm` and `rc`
    // are locals, and the DC is released before returning.
    unsafe {
        let lines = SendMessageW(edit, EM_GETLINECOUNT, None, None).0.max(1) as i32;
        let mut rc = RECT::default();
        SendMessageW(edit, EM_GETRECT, None, Some(LPARAM((&raw mut rc) as isize)));
        let font = HFONT(SendMessageW(edit, WM_GETFONT, None, None).0 as _);
        let dc = GetDC(Some(edit));
        let old = SelectObject(dc, font.into());
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc, &raw mut tm);
        SelectObject(dc, old);
        ReleaseDC(Some(edit), dc);
        let fits = tm.tmHeight <= 0 || lines * tm.tmHeight <= rc.bottom - rc.top;
        let _ = ShowScrollBar(edit, SB_VERT, !fits);
    }
}

fn checked(h: HWND) -> bool {
    // SAFETY: BM_GETCHECK carries no pointers; a stale handle just returns 0.
    unsafe { SendMessageW(h, BM_GETCHECK, None, None).0 == BST_CHECKED.0 as isize }
}

fn set_checked(h: HWND, on: bool) {
    let v = if on { BST_CHECKED } else { BST_UNCHECKED };
    // SAFETY: BM_SETCHECK carries only integers.
    unsafe {
        SendMessageW(h, BM_SETCHECK, Some(WPARAM(v.0 as usize)), None);
    }
}

fn list_selection(lv: HWND) -> Option<usize> {
    // SAFETY: LVM_GETNEXTITEM carries only integers.
    let i = unsafe {
        SendMessageW(
            lv,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
    }
    .0;
    (i >= 0).then_some(i as usize)
}

/// The single column fills the list's width (no empty header section on the
/// right, whether or not a scroll bar shows).
fn fit_column(lv: HWND) {
    // SAFETY: LVM_SETCOLUMNWIDTH carries only integers.
    unsafe {
        SendMessageW(
            lv,
            LVM_SETCOLUMNWIDTH,
            Some(WPARAM(0)),
            Some(LPARAM(LVSCW_AUTOSIZE_USEHEADER as isize)),
        );
    }
}

/// Delete and Update selected only work on a selected row, so they are greyed
/// out without one. Uses no dialog state, because list
/// notifications can arrive while that state is borrowed.
fn update_list_buttons(lv: HWND) {
    // SAFETY: plain window queries and EnableWindow on our own controls; a
    // missing button gives a null handle that EnableWindow just rejects.
    unsafe {
        let on = list_selection(lv).is_some();
        let page = GetParent(lv).unwrap_or_default();
        let ids: &[u16] = match GetDlgCtrlID(lv) as u16 {
            ID_TRIG_LIST => &[ID_TRIG_DELETE, ID_TRIG_UPDATE],
            ID_ACT_LIST => &[ID_ACT_DELETE, ID_ACT_UPDATE],
            _ => &[],
        };
        for &id in ids {
            if let Ok(b) = GetDlgItem(Some(page), i32::from(id)) {
                // Disabling the focused button (Delete just removed the
                // last selected row) would leave no control with the focus,
                // and Tab would do nothing: give it to the list first.
                if !on && GetFocus() == b {
                    let _ = SetFocus(Some(lv));
                }
                let _ = EnableWindow(b, on);
            }
        }
    }
}

fn fill_list(lv: HWND, items: &[String]) {
    // SAFETY: each LVITEMW and its text buffer are locals that outlive the SendMessageW call; the ListView copies the text.
    unsafe {
        SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
        for (i, s) in items.iter().enumerate() {
            let mut t = wide(s);
            let item = LVITEMW {
                mask: LVIF_TEXT,
                iItem: i as i32,
                pszText: PWSTR(t.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_INSERTITEMW,
                None,
                Some(LPARAM((&raw const item) as isize)),
            );
        }
    }
}

/// Builds controls at DPI-scaled positions and remembers their tab page.
struct Builder {
    parent: HWND,
    font: HFONT,
    scale: i32,
    page: usize,
    /// One panel per tab page; a page's controls are children of its panel,
    /// so switching tabs only hides and shows the panels.
    panels: Vec<HWND>,
    /// Top-left of the panels in dialog pixels.
    origin: (i32, i32),
}

impl Builder {
    fn px(&self, v: i32) -> i32 {
        v * self.scale / 96
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors CreateWindowExW's own parameters"
    )]
    fn make(
        &mut self,
        ex: WINDOW_EX_STYLE,
        class: PCWSTR,
        label: &str,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        id: u16,
    ) -> HWND {
        let t = wide(label);
        // Page controls go on their page's panel, in the panel's coordinates.
        let (parent, dx, dy) = match self.panels.get(self.page) {
            Some(&panel) => (panel, self.origin.0, self.origin.1),
            None => (self.parent, 0, 0),
        };
        // SAFETY: `t` is NUL-terminated and outlives the call; `parent` is our live dialog or one of its panels.
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                class,
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                self.px(x) - dx,
                self.px(y) - dy,
                self.px(w),
                self.px(h),
                Some(parent),
                Some(HMENU(id as usize as _)),
                None,
                None,
            )
            .unwrap_or_default()
        };
        if !self.font.is_invalid() {
            // SAFETY: WM_SETFONT carries a font handle and a flag, no pointers.
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SETFONT,
                    Some(WPARAM(self.font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }
        hwnd
    }

    fn label(&mut self, s: &str, x: i32, y: i32, w: i32) -> HWND {
        self.make(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            s,
            0,
            x,
            y + 3,
            w,
            20,
            0,
        )
    }

    fn edit(&mut self, x: i32, y: i32, w: i32, extra: u32) -> HWND {
        self.make(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            "",
            WS_TABSTOP.0 | ES_AUTOHSCROLL as u32 | extra,
            x,
            y,
            w,
            24,
            0,
        )
    }

    fn check(&mut self, s: &str, x: i32, y: i32, w: i32, id: u16) -> HWND {
        self.make(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            s,
            WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
            x,
            y,
            w,
            22,
            id,
        )
    }

    fn button(&mut self, s: &str, x: i32, y: i32, w: i32, id: u16) -> HWND {
        self.make(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            s,
            WS_TABSTOP.0 | BS_PUSHBUTTON as u32,
            x,
            y,
            w,
            26,
            id,
        )
    }

    fn list(&mut self, x: i32, y: i32, w: i32, h: i32, id: u16, column: &str) -> HWND {
        let lv = self.make(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            "",
            WS_TABSTOP.0 | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_NOSORTHEADER,
            x,
            y,
            w,
            h,
            id,
        );
        // SAFETY: the column struct and its text are locals that outlive SendMessageW; the ListView copies them.
        unsafe {
            let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
            SendMessageW(
                lv,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex as isize)),
            );
            let mut t = wide(column);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: self.px(w - 24),
                pszText: PWSTR(t.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(0)),
                Some(LPARAM((&raw const col) as isize)),
            );
        }
        lv
    }
}

/// Opens the dialog for `spec`. Only one can be open at a time.
pub fn open(owner: HWND, spec: TaskSpec, save_tx: SaveSender, font: HFONT) {
    if current().is_some() {
        return;
    }
    // SAFETY: every struct and UTF-16 buffer passed below is a local that outlives the call that reads it, and all windows are created and used on this UI thread.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_TAB_CLASSES | ICC_DATE_CLASSES,
        };
        let _ = InitCommonControlsEx(&raw const icc);
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("TaskSchedProps");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dlgproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _),
            ..Default::default()
        };
        RegisterClassExW(&raw const wc); // fails harmlessly if already registered
        let page_class = w!("TaskSchedPage");
        let pc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(pageproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: page_class,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _),
            ..Default::default()
        };
        RegisterClassExW(&raw const pc);

        let scale = GetDpiForWindow(owner).max(96) as i32;
        let px = |v: i32| v * scale / 96;
        let title = match &spec.path {
            Some(p) => format!("{} Properties", crate::tasks::split_path(p).1),
            None => "Create Task".to_string(),
        };
        let t = wide(&title);
        // Centre on the owner.
        let mut orc = RECT::default();
        let _ = GetWindowRect(owner, &raw mut orc);
        let (w, h) = (px(640), px(600));
        let x = orc.left + ((orc.right - orc.left) - w) / 2;
        let y = orc.top + ((orc.bottom - orc.top) - h) / 2;
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT,
            class,
            PCWSTR(t.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            Some(owner),
            None,
            Some(hinst.into()),
            None,
        ) else {
            return;
        };

        let mut b = Builder {
            parent: hwnd,
            font,
            scale,
            page: usize::MAX,
            panels: Vec::new(),
            origin: (0, 0),
        };
        let tab = b.make(
            WINDOW_EX_STYLE::default(),
            WC_TABCONTROLW,
            "",
            WS_TABSTOP.0 | WS_CLIPSIBLINGS.0,
            8,
            8,
            608,
            500,
            ID_TAB,
        );
        for (i, name) in PAGES.iter().enumerate() {
            let mut t = wide(name);
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: PWSTR(t.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                tab,
                TCM_INSERTITEMW,
                Some(WPARAM(i)),
                Some(LPARAM((&raw const item) as isize)),
            );
        }

        // The tab's page area, in dialog coordinates.
        let mut area = RECT::default();
        let _ = GetClientRect(tab, &raw mut area);
        SendMessageW(
            tab,
            TCM_ADJUSTRECT,
            Some(WPARAM(0)),
            Some(LPARAM((&raw mut area) as isize)),
        );
        let (ox, oy) = (area.left + px(8), area.top + px(8));
        for i in 0..PAGES.len() {
            let panel = CreateWindowExW(
                WS_EX_CONTROLPARENT,
                page_class,
                PCWSTR::null(),
                // No WS_CLIPCHILDREN: a group box never paints its own
                // inside, so the panel must paint under it or the previous
                // page's pixels stay there.
                WS_CHILD | WS_CLIPSIBLINGS | if i == 0 { WS_VISIBLE } else { WINDOW_STYLE(0) },
                ox,
                oy,
                area.right - area.left,
                area.bottom - area.top,
                Some(hwnd),
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap_or_default();
            b.panels.push(panel);
        }
        b.origin = (ox, oy);

        let (x0, y0, fw) = (24, 48, 576);

        // General
        b.page = 0;
        b.label("Name:", x0, y0, 90);
        let name = b.edit(
            x0 + 100,
            y0,
            fw - 100,
            if spec.path.is_some() {
                ES_READONLY as u32
            } else {
                0
            },
        );
        b.label("Location:", x0, y0 + 34, 90);
        b.label(&spec.folder, x0 + 100, y0 + 34, fw - 100);
        b.label("Description:", x0, y0 + 68, 90);
        let description = b.make(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            "",
            // The scroll bar comes and goes with the text: `fit_scrollbar`.
            WS_TABSTOP.0 | WS_VSCROLL.0 | (ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32,
            x0 + 100,
            y0 + 68,
            fw - 100,
            90,
            0,
        );
        b.label("Run as:", x0, y0 + 172, 90);
        b.label(
            &format!("{}, {}", spec.user, spec.logon_label),
            x0 + 100,
            y0 + 172,
            fw - 100,
        );
        b.label("Password:", x0, y0 + 206, 90);
        let password = b.edit(x0 + 100, y0 + 206, 220, ES_PASSWORD as u32);
        b.label(
            if spec.needs_password {
                "Needed to save a task that runs whether you are logged on or not."
            } else {
                "Not needed for this task."
            },
            x0 + 330,
            y0 + 206,
            fw - 330,
        );
        let enabled = b.check("Enabled", x0, y0 + 250, 300, 0);
        let highest = b.check("Run with highest privileges", x0, y0 + 278, 300, 0);
        let hidden = b.check("Hidden", x0, y0 + 306, 300, 0);

        // Triggers
        b.page = 1;
        let trig_list = b.list(x0, y0, fw, 130, ID_TRIG_LIST, "Trigger");
        b.button("Delete", x0 + fw - 100, y0 + 138, 100, ID_TRIG_DELETE);
        let gy = y0 + 174;
        b.make(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            "Trigger",
            BS_GROUPBOX as u32,
            x0,
            gy,
            fw,
            260,
            0,
        );
        b.label("Begin:", x0 + 16, gy + 28, 80);
        let trig_kind = b.make(
            WINDOW_EX_STYLE::default(),
            WC_COMBOBOXW,
            "",
            WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
            x0 + 100,
            gy + 26,
            200,
            200,
            ID_TRIG_KIND,
        );
        for k in TriggerKind::ALL {
            let t = wide(k.label());
            SendMessageW(
                trig_kind,
                CB_ADDSTRING,
                None,
                Some(LPARAM(t.as_ptr() as isize)),
            );
        }
        SendMessageW(trig_kind, CB_SETCURSEL, Some(WPARAM(1)), None);
        // Only the rows that the chosen type uses are shown: `on_kind_changed`.
        let mut trig_rows = Vec::new();
        trig_rows.push((b.label("Start:", x0 + 16, gy + 60, 80), Row::Start));
        let trig_date = b.make(
            WINDOW_EX_STYLE::default(),
            DATETIMEPICK_CLASSW,
            "",
            WS_TABSTOP.0 | DTS_SHORTDATEFORMAT,
            x0 + 100,
            gy + 58,
            140,
            24,
            0,
        );
        let trig_time = b.make(
            WINDOW_EX_STYLE::default(),
            DATETIMEPICK_CLASSW,
            "",
            WS_TABSTOP.0 | DTS_TIMEFORMAT | DTS_UPDOWN,
            x0 + 250,
            gy + 58,
            110,
            24,
            0,
        );
        trig_rows.extend([(trig_date, Row::Start), (trig_time, Row::Start)]);
        trig_rows.push((b.label("Recur every:", x0 + 16, gy + 92, 80), Row::Every));
        let trig_every = b.edit(x0 + 100, gy + 90, 60, ES_NUMBER as u32);
        set_text(trig_every, "1");
        let trig_unit = b.label("days", x0 + 168, gy + 92, 80);
        trig_rows.extend([(trig_every, Row::Every), (trig_unit, Row::Every)]);
        trig_rows.push((b.label("Days:", x0 + 16, gy + 92, 80), Row::MonthDays));
        let trig_month_days = b.edit(x0 + 100, gy + 90, 260, 0);
        set_text(trig_month_days, "1");
        let hint = b.label(
            "1 to 31 or last, for example: 1, 10-15, last",
            x0 + 100,
            gy + 122,
            fw - 120,
        );
        trig_rows.extend([(trig_month_days, Row::MonthDays), (hint, Row::MonthDays)]);
        trig_rows.push((b.label("On the:", x0 + 16, gy + 92, 80), Row::Weeks));
        let mut trig_weeks = [HWND::default(); 5];
        for (i, w) in WEEKS.iter().enumerate() {
            trig_weeks[i] = b.check(w, x0 + 100 + (i as i32) * 76, gy + 92, 74, 0);
            trig_rows.push((trig_weeks[i], Row::Weeks));
        }
        set_checked(trig_weeks[0], true);
        let mut trig_days = [HWND::default(); 7];
        for (i, d) in WEEKDAYS.iter().enumerate() {
            trig_days[i] = b.check(d, x0 + 100 + (i as i32) * 64, gy + 122, 60, 0);
            trig_rows.push((trig_days[i], Row::Weekdays));
        }
        trig_rows.push((b.label("Months:", x0 + 16, gy + 154, 80), Row::Months));
        let mut trig_months = [HWND::default(); 12];
        for (i, m) in MONTHS.iter().enumerate() {
            let (col, row) = (i as i32 % 6, i as i32 / 6);
            trig_months[i] = b.check(
                m,
                x0 + 100 + col * 64,
                gy + 154 + row * 26,
                60,
                ID_TRIG_MONTH,
            );
            set_checked(trig_months[i], true);
            trig_rows.push((trig_months[i], Row::Months));
        }
        let trig_all_months = b.check("All", x0 + 484, gy + 154, 60, ID_TRIG_ALL_MONTHS);
        set_checked(trig_all_months, true);
        trig_rows.push((trig_all_months, Row::Months));
        let trig_custom = b.check("Custom query (XML)", x0 + 100, gy + 58, 200, ID_TRIG_CUSTOM);
        trig_rows.push((trig_custom, Row::Event));
        trig_rows.push((b.label("Log:", x0 + 16, gy + 92, 80), Row::EventFilter));
        let trig_log = b.make(
            WINDOW_EX_STYLE::default(),
            WC_COMBOBOXW,
            "",
            WS_TABSTOP.0 | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32,
            x0 + 100,
            gy + 90,
            fw - 116,
            200,
            0,
        );
        for log in EVENT_LOGS {
            let t = wide(log);
            SendMessageW(
                trig_log,
                CB_ADDSTRING,
                None,
                Some(LPARAM(t.as_ptr() as isize)),
            );
        }
        set_text(trig_log, EVENT_LOGS[0]);
        trig_rows.push((trig_log, Row::EventFilter));
        trig_rows.push((b.label("Source:", x0 + 16, gy + 124, 80), Row::EventFilter));
        let trig_source = b.edit(x0 + 100, gy + 122, fw - 116, 0);
        trig_rows.push((trig_source, Row::EventFilter));
        trig_rows.push((
            b.label("Event ID:", x0 + 16, gy + 156, 80),
            Row::EventFilter,
        ));
        let trig_event_id = b.edit(x0 + 100, gy + 154, 80, ES_NUMBER as u32);
        trig_rows.push((trig_event_id, Row::EventFilter));
        trig_rows.push((b.label("Query:", x0 + 16, gy + 90, 80), Row::EventQuery));
        let trig_query = b.make(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            "",
            WS_TABSTOP.0 | WS_VSCROLL.0 | (ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32,
            x0 + 100,
            gy + 90,
            fw - 116,
            120,
            0,
        );
        // The default limit is 30,000 characters; event queries can be longer.
        SendMessageW(trig_query, EM_SETLIMITTEXT, Some(WPARAM(0)), None);
        fit_scrollbar(trig_query);
        trig_rows.push((trig_query, Row::EventQuery));
        trig_rows.push((
            b.label(
                "Starts when Windows finds the computer idle: no input and little activity.",
                x0 + 16,
                gy + 60,
                fw - 32,
            ),
            Row::Idle,
        ));
        b.button(
            "Update selected",
            x0 + fw - 276,
            gy + 220,
            130,
            ID_TRIG_UPDATE,
        );
        b.button("Add as new", x0 + fw - 136, gy + 220, 120, ID_TRIG_ADD);

        // Actions
        b.page = 2;
        let act_list = b.list(x0, y0, fw, 170, ID_ACT_LIST, "Action");
        b.button("Delete", x0 + fw - 100, y0 + 178, 100, ID_ACT_DELETE);
        let gy = y0 + 214;
        b.make(
            WINDOW_EX_STYLE::default(),
            w!("BUTTON"),
            "Start a program",
            BS_GROUPBOX as u32,
            x0,
            gy,
            fw,
            220,
            0,
        );
        b.label("Program/script:", x0 + 16, gy + 28, 110);
        let act_path = b.edit(x0 + 130, gy + 26, fw - 250, 0);
        b.button("Browse…", x0 + fw - 112, gy + 25, 96, ID_ACT_BROWSE);
        b.label("Arguments:", x0 + 16, gy + 64, 110);
        let act_args = b.edit(x0 + 130, gy + 62, fw - 146, 0);
        b.label("Start in:", x0 + 16, gy + 100, 110);
        let act_dir = b.edit(x0 + 130, gy + 98, fw - 146, 0);
        b.button(
            "Update selected",
            x0 + fw - 276,
            gy + 178,
            130,
            ID_ACT_UPDATE,
        );
        b.button("Add as new", x0 + fw - 136, gy + 178, 120, ID_ACT_ADD);

        // Settings
        b.page = 3;
        let allow_demand = b.check("Allow task to be run on demand", x0, y0, fw, 0);
        let start_when_available = b.check(
            "Run task as soon as possible after a scheduled start is missed",
            x0,
            y0 + 30,
            fw,
            0,
        );
        let limit = b.check(
            "Stop the task if it runs longer than:",
            x0,
            y0 + 60,
            280,
            ID_LIMIT,
        );
        let limit_hours = b.edit(x0 + 290, y0 + 59, 60, ES_NUMBER as u32);
        b.label("hours", x0 + 358, y0 + 60, 60);
        let ac_only = b.check(
            "Start the task only if the computer is on AC power",
            x0,
            y0 + 104,
            fw,
            0,
        );
        let stop_on_battery = b.check(
            "Stop if the computer switches to battery power",
            x0 + 20,
            y0 + 134,
            fw - 20,
            0,
        );
        let wake = b.check("Wake the computer to run this task", x0, y0 + 164, fw, 0);

        // OK / Cancel (on every page).
        b.page = usize::MAX;
        let ok = b.button(
            if spec.path.is_some() { "OK" } else { "Create" },
            416,
            520,
            96,
            ID_OK,
        );
        b.button("Cancel", 520, 520, 96, ID_CANCEL);

        // Keep the tab control below its pages so it never paints over them.
        let _ = SetWindowPos(tab, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);

        set_text(name, &spec.name);
        set_text(
            description,
            &spec.description.replace("\r\n", "\n").replace('\n', "\r\n"),
        );
        fit_scrollbar(description);
        let _ = EnableWindow(password, spec.needs_password);
        set_checked(enabled, spec.enabled);
        set_checked(highest, spec.highest);
        set_checked(hidden, spec.hidden);
        set_checked(allow_demand, spec.allow_demand);
        set_checked(start_when_available, spec.start_when_available);
        set_checked(limit, spec.limit_hours.is_some());
        set_text(limit_hours, &spec.limit_hours.unwrap_or(72).to_string());
        let _ = EnableWindow(limit_hours, spec.limit_hours.is_some());
        set_checked(ac_only, spec.ac_only);
        set_checked(stop_on_battery, spec.stop_on_battery);
        set_checked(wake, spec.wake);

        let pages: Vec<(HWND, usize)> = b.panels.iter().copied().zip(0..).collect();
        DLG.with(|d| {
            *d.borrow_mut() = Some(Dlg {
                hwnd,
                owner,
                spec,
                save_tx,
                pages,
                name,
                description,
                password,
                enabled,
                highest,
                hidden,
                trig_list,
                trig_kind,
                trig_date,
                trig_time,
                trig_every,
                trig_unit,
                trig_days,
                trig_month_days,
                trig_weeks,
                trig_months,
                trig_all_months,
                trig_custom,
                trig_log,
                trig_source,
                trig_event_id,
                trig_query,
                trig_rows,
                act_list,
                act_path,
                act_args,
                act_dir,
                allow_demand,
                start_when_available,
                limit,
                limit_hours,
                ac_only,
                stop_on_battery,
                wake,
                ok,
            })
        });
        refresh_lists();
        on_kind_changed();
        show_page(0);
        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ =
            windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(if current_spec_is_new() {
                name
            } else {
                description
            }));
    }
}

fn current_spec_is_new() -> bool {
    with_dlg(|d| d.spec.path.is_none()).unwrap_or(true)
}

fn show_page(page: usize) {
    let Some((dlg, pages)) = with_dlg(|d| (d.hwnd, d.pages.clone())) else {
        return;
    };
    for (h, p) in pages {
        if p == usize::MAX {
            continue;
        }
        // SAFETY: ShowWindow takes a handle and a flag; a stale handle only fails.
        unsafe {
            let _ = ShowWindow(h, if p == page { SW_SHOW } else { SW_HIDE });
        }
    }
    // Repaint the dialog and every control now, so the old page's pixels
    // are gone before the new page is seen.
    // SAFETY: `dlg` is our dialog window; no update rectangle or region.
    unsafe {
        let _ = RedrawWindow(
            Some(dlg),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
}

fn refresh_lists() {
    let Some((tl, al, trig, acts)) = with_dlg(|d| {
        (
            d.trig_list,
            d.act_list,
            d.spec
                .triggers
                .iter()
                .map(|t| t.summary())
                .collect::<Vec<_>>(),
            d.spec
                .actions
                .iter()
                .map(|a| a.summary())
                .collect::<Vec<_>>(),
        )
    }) else {
        return;
    };
    fill_list(tl, &trig);
    fill_list(al, &acts);
    for lv in [tl, al] {
        fit_column(lv);
        update_list_buttons(lv);
    }
}

fn selected_kind() -> TriggerKind {
    // SAFETY: CB_GETCURSEL carries no pointers.
    let i =
        with_dlg(|d| unsafe { SendMessageW(d.trig_kind, CB_GETCURSEL, None, None).0 }).unwrap_or(0);
    TriggerKind::ALL
        .get(i.max(0) as usize)
        .copied()
        .unwrap_or(TriggerKind::Daily)
}

/// Shows only the inputs that matter for the chosen trigger type.
fn on_kind_changed() {
    let kind = selected_kind();
    with_dlg(|d| {
        set_text(
            d.trig_unit,
            if kind == TriggerKind::Weekly {
                "weeks"
            } else {
                "days"
            },
        );
        let custom = checked(d.trig_custom);
        for (h, row) in &d.trig_rows {
            let show = if row.used_by(kind, custom) {
                SW_SHOW
            } else {
                SW_HIDE
            };
            // SAFETY: ShowWindow takes a handle and a flag; a stale handle only fails.
            unsafe {
                let _ = ShowWindow(*h, show);
            }
        }
    });
}

/// The simple event fields.
fn event_filter(d: &Dlg) -> EventFilter {
    EventFilter {
        log: text(d.trig_log),
        source: text(d.trig_source),
        id: text(d.trig_event_id),
    }
}

/// Shows an event query in the simple fields if they can hold all of it,
/// and as a custom query if not.
fn show_query(d: &Dlg, query: &str) {
    set_text(
        d.trig_query,
        &query.replace("\r\n", "\n").replace('\n', "\r\n"),
    );
    let simple = EventFilter::from_query(query);
    set_checked(d.trig_custom, simple.is_none());
    if let Some(f) = simple {
        set_text(d.trig_log, &f.log);
        set_text(d.trig_source, &f.source);
        set_text(d.trig_event_id, &f.id);
    }
}

/// "Custom query" was ticked: start from what the simple fields say. Or it
/// was unticked: go back to them, filled in from the query where possible.
fn on_custom_clicked() {
    with_dlg(|d| {
        if checked(d.trig_custom) {
            if let Ok(q) = event_filter(d).to_query() {
                set_text(d.trig_query, &q);
            }
        } else if EventFilter::from_query(&text(d.trig_query)).is_some() {
            show_query(d, &text(d.trig_query));
        }
    });
    on_kind_changed();
}

/// Keeps the month boxes and their "All" box in step.
fn on_month_clicked(all: bool) {
    with_dlg(|d| {
        if all {
            let on = checked(d.trig_all_months);
            for h in d.trig_months {
                set_checked(h, on);
            }
        } else {
            set_checked(d.trig_all_months, mask(&d.trig_months) == ALL_MONTHS);
        }
    });
}

/// The checked boxes as bits, the first box being bit 0.
fn mask(boxes: &[HWND]) -> i16 {
    boxes
        .iter()
        .enumerate()
        .filter(|(_, h)| checked(**h))
        .fold(0, |m, (i, _)| m | (1 << i))
}

fn set_mask(boxes: &[HWND], mask: i16) {
    for (i, h) in boxes.iter().enumerate() {
        set_checked(*h, mask & (1 << i) != 0);
    }
}

fn picker_time(h: HWND) -> SYSTEMTIME {
    // SAFETY: takes no arguments.
    let mut st = unsafe { GetLocalTime() };
    // SAFETY: DTM_GETSYSTEMTIME writes one SYSTEMTIME into `st`, a local that outlives the call.
    unsafe {
        SendMessageW(
            h,
            DTM_GETSYSTEMTIME,
            None,
            Some(LPARAM((&raw mut st) as isize)),
        );
    }
    st
}

fn set_picker(h: HWND, st: &SYSTEMTIME) {
    // SAFETY: DTM_SETSYSTEMTIME reads one SYSTEMTIME, which outlives the call.
    unsafe {
        SendMessageW(
            h,
            DTM_SETSYSTEMTIME,
            Some(WPARAM(GDT_VALID.0 as usize)),
            Some(LPARAM(std::ptr::from_ref(st) as isize)),
        );
    }
}

/// Reads the trigger fields; `None` (after telling the user) if they don't
/// make a valid trigger.
fn trigger_fields() -> Option<Trigger> {
    let kind = selected_kind();
    let t = with_dlg(|d| {
        let query = if kind != TriggerKind::Event {
            String::new()
        } else if checked(d.trig_custom) {
            text(d.trig_query).trim().to_string()
        } else {
            event_filter(d).to_query()?
        };
        let (date, time) = (picker_time(d.trig_date), picker_time(d.trig_time));
        Ok::<_, &'static str>(Trigger {
            kind,
            query,
            start: format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                date.wYear, date.wMonth, date.wDay, time.wHour, time.wMinute, time.wSecond
            ),
            interval: text(d.trig_every).trim().parse().unwrap_or(1).max(1),
            days_of_week: mask(&d.trig_days),
            // Text that isn't a list of days counts as no days.
            days_of_month: parse_month_days(&text(d.trig_month_days)).unwrap_or(0),
            weeks: mask(&d.trig_weeks),
            months: mask(&d.trig_months),
        })
    })?;
    match t.and_then(|t| t.problem().map_or(Ok(t), Err)) {
        Ok(t) => Some(t),
        Err(p) => {
            message(p, MB_ICONWARNING);
            None
        }
    }
}

fn add_or_update_trigger(update: bool) {
    let Some(t) = trigger_fields() else {
        return;
    };
    let mut problem = None;
    with_dlg(|d| {
        if update {
            match list_selection(d.trig_list).and_then(|i| d.spec.triggers.get_mut(i)) {
                Some(old) => {
                    if !old.update(t) {
                        problem = Some("This type of trigger can't be edited here.");
                    }
                }
                None => problem = Some("Select the trigger to update first."),
            }
        } else {
            d.spec.triggers.push(TriggerSpec::New(t));
        }
    });
    if let Some(p) = problem {
        message(p, MB_ICONWARNING);
        return;
    }
    refresh_lists();
}

/// Fills the fields from the selected trigger, if its type can be edited.
fn on_trigger_selected() {
    with_dlg(|d| {
        let Some(t) = list_selection(d.trig_list)
            .and_then(|i| d.spec.triggers.get(i))
            .and_then(TriggerSpec::fields)
        else {
            return;
        };
        let kind = TriggerKind::ALL.iter().position(|k| *k == t.kind);
        // SAFETY: CB_SETCURSEL carries only integers.
        unsafe {
            SendMessageW(
                d.trig_kind,
                CB_SETCURSEL,
                Some(WPARAM(kind.unwrap_or(0))),
                None,
            );
        }
        if let Some(st) = crate::util::boundary_fields(&t.start) {
            set_picker(d.trig_date, &st);
            set_picker(d.trig_time, &st);
        }
        set_text(d.trig_every, &t.interval.to_string());
        set_mask(&d.trig_days, t.days_of_week);
        // Other types have no monthly fields: leave the defaults for those.
        if t.kind == TriggerKind::MonthlyDate {
            set_text(d.trig_month_days, &month_days_text(t.days_of_month));
        }
        if t.kind == TriggerKind::MonthlyWeekday {
            set_mask(&d.trig_weeks, t.weeks);
        }
        if t.kind == TriggerKind::Event {
            show_query(d, &t.query);
        }
        if Row::Months.used_by(t.kind, false) {
            set_mask(&d.trig_months, t.months);
            set_checked(d.trig_all_months, t.months == ALL_MONTHS);
        }
    });
    on_kind_changed();
}

fn delete_selected(trigger: bool) {
    with_dlg(|d| {
        let lv = if trigger { d.trig_list } else { d.act_list };
        if let Some(i) = list_selection(lv) {
            if trigger && i < d.spec.triggers.len() {
                d.spec.triggers.remove(i);
            } else if !trigger && i < d.spec.actions.len() {
                d.spec.actions.remove(i);
            }
        }
    });
    refresh_lists();
}

fn action_fields() -> Option<(String, String, String)> {
    with_dlg(|d| {
        (
            text(d.act_path).trim().to_string(),
            text(d.act_args),
            text(d.act_dir).trim().to_string(),
        )
    })
}

fn add_or_update_action(update: bool) {
    let Some((path, args, dir)) = action_fields() else {
        return;
    };
    if path.is_empty() {
        message("Enter a program or script to start.", MB_ICONWARNING);
        return;
    }
    let mut problem = None;
    with_dlg(|d| {
        if update {
            match list_selection(d.act_list).and_then(|i| d.spec.actions.get_mut(i)) {
                Some(a) if a.exec => {
                    a.path = path;
                    a.args = args;
                    a.dir = dir;
                }
                Some(_) => problem = Some("Only \"Start a program\" actions can be edited here."),
                None => problem = Some("Select the action to update first."),
            }
        } else {
            d.spec.actions.push(ActionSpec {
                existing: None,
                exec: true,
                path,
                args,
                dir,
                other: String::new(),
            });
        }
    });
    if let Some(p) = problem {
        message(p, MB_ICONWARNING);
    }
    refresh_lists();
}

fn on_action_selected() {
    with_dlg(|d| {
        if let Some(a) = list_selection(d.act_list).and_then(|i| d.spec.actions.get(i))
            && a.exec
        {
            set_text(d.act_path, &a.path);
            set_text(d.act_args, &a.args);
            set_text(d.act_dir, &a.dir);
        }
    });
}

fn browse() {
    let Some((hwnd, path)) = with_dlg(|d| (d.hwnd, d.act_path)) else {
        return;
    };
    let mut file = [0u16; 1024];
    let filter =
        wide("Programs and scripts\0*.exe;*.bat;*.cmd;*.ps1;*.vbs;*.js;*.com\0All files\0*.*\0");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: `ofn` points at `file` and `filter`, locals that outlive this modal call, and nMaxFile is `file`'s length.
    if unsafe { GetOpenFileNameW(&raw mut ofn) }.as_bool() {
        let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
        let mut p = String::from_utf16_lossy(&file[..n]);
        if p.contains(' ') {
            p = format!("\"{p}\"");
        }
        set_text(path, &p);
    }
}

fn message(text: &str, icon: MESSAGEBOX_STYLE) {
    let hwnd = current().unwrap_or_default();
    let t = wide(text);
    // SAFETY: `t` is NUL-terminated UTF-16 and outlives this modal call.
    unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(t.as_ptr()),
            w!("Task Scheduler"),
            MB_OK | icon,
        );
    }
}

/// Reads every field back into the spec, validates, and sends it to save.
fn submit() {
    let r = with_dlg(|d| {
        let s = &mut d.spec;
        if s.path.is_none() {
            s.name = text(d.name).trim().to_string();
        }
        s.description = text(d.description);
        s.password = text(d.password);
        s.enabled = checked(d.enabled);
        s.highest = checked(d.highest);
        s.hidden = checked(d.hidden);
        s.allow_demand = checked(d.allow_demand);
        s.start_when_available = checked(d.start_when_available);
        s.limit_hours = if checked(d.limit) {
            text(d.limit_hours)
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|h| *h > 0)
        } else {
            None
        };
        s.ac_only = checked(d.ac_only);
        s.stop_on_battery = checked(d.stop_on_battery);
        s.wake = checked(d.wake);

        let problem = if s.name.is_empty() {
            Some("Enter a name for the task.")
        } else if s
            .name
            .contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        {
            Some("The name can't contain \\ / : * ? \" < > |")
        } else if s.actions.is_empty() {
            Some("Add at least one action on the Actions tab.")
        } else if s.needs_password && s.password.is_empty() {
            Some("Enter the account password on the General tab to save this task.")
        } else {
            None
        };
        if problem.is_none() {
            (d.save_tx)(Box::new(s.clone()));
            // SAFETY: EnableWindow takes a handle and a flag.
            unsafe {
                let _ = EnableWindow(d.ok, false);
            }
            set_text(d.ok, "Saving…");
        }
        problem
    })
    .flatten();
    if let Some(p) = r {
        message(p, MB_ICONWARNING);
    }
}

/// The worker's answer to a save: close on success, otherwise show why and
/// keep the dialog (and the user's edits) open.
pub fn on_saved(result: &Result<String, String>) {
    match result {
        Ok(_) => close(),
        Err(e) => {
            // SAFETY: EnableWindow takes a handle and a flag.
            with_dlg(|d| unsafe {
                let _ = EnableWindow(d.ok, true);
                set_text(
                    d.ok,
                    if d.spec.path.is_some() {
                        "OK"
                    } else {
                        "Create"
                    },
                );
            });
            let hint = if e.to_lowercase().contains("access") {
                "\n\nTry running as administrator."
            } else {
                ""
            };
            message(
                &format!("Could not save the task:\n{e}{hint}"),
                MB_ICONERROR,
            );
        }
    }
}

/// Esc pressed anywhere in the dialog: close it, unless a drop-down list is
/// open (then Esc just closes the list). Returns whether it was handled.
/// Tab and Shift+Tab move out of the multi-line boxes like out of any other
/// field (a multi-line edit would otherwise keep the focus and
/// trap keyboard users). Ctrl+Tab still types a tab character.
pub fn handle_tab(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN || msg.wParam.0 != usize::from(VK_TAB.0) {
        return false;
    }
    let Some((dlg, multiline)) = with_dlg(|d| (d.hwnd, [d.description, d.trig_query])) else {
        return false;
    };
    if !multiline.contains(&msg.hwnd) {
        return false;
    }
    // SAFETY: plain key-state and window queries, and SetFocus on a control
    // of our own dialog.
    unsafe {
        if GetKeyState(i32::from(VK_CONTROL.0)) < 0 {
            return false;
        }
        let back = GetKeyState(i32::from(VK_SHIFT.0)) < 0;
        if let Ok(next) = GetNextDlgTabItem(dlg, Some(msg.hwnd), back) {
            let _ = SetFocus(Some(next));
        }
    }
    true
}

pub fn handle_escape(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN || msg.wParam.0 != usize::from(VK_ESCAPE.0) {
        return false;
    }
    let Some(dlg) = current() else { return false };
    // SAFETY: plain handle queries; stale handles only make them fail.
    let inside = unsafe { msg.hwnd == dlg || IsChild(dlg, msg.hwnd).as_bool() };
    if !inside {
        return false; // e.g. a date picker's calendar popup
    }
    let (kind, log, date) =
        with_dlg(|d| (d.trig_kind, d.trig_log, d.trig_date)).unwrap_or_default();
    // An open drop-down list or calendar closes first; the dialog stays.
    // The date picker keeps the keyboard focus while its calendar is open.
    // SAFETY: CB_GETDROPPEDSTATE and DTM_GETMONTHCAL carry no pointers.
    let (list_open, calendar_open) = unsafe {
        (
            [kind, log]
                .iter()
                .any(|h| SendMessageW(*h, CB_GETDROPPEDSTATE, None, None).0 != 0),
            SendMessageW(date, DTM_GETMONTHCAL, None, None).0 != 0,
        )
    };
    if list_open {
        return false;
    }
    if calendar_open {
        // Straight to the picker: IsDialogMessage would turn Esc into Cancel.
        // SAFETY: `msg` is the message GetMessageW just filled in.
        unsafe {
            DispatchMessageW(msg);
        }
        return true;
    }
    close();
    true
}

fn close() {
    if let Some((hwnd, owner)) = with_dlg(|d| (d.hwnd, d.owner)) {
        // SAFETY: both handles are ours; the dialog is destroyed once, from its own thread.
        unsafe {
            // Re-enable the owner first so Windows gives it the focus back.
            let _ = EnableWindow(owner, true);
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Tab page panel: hands its controls' notifications to the dialog and gives
/// labels and checkboxes the panel's background.
unsafe extern "system" fn pageproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // SAFETY: forwards the exact arguments Windows gave us to our own
        // dialog window, on the same thread, while they are still live.
        WM_COMMAND | WM_NOTIFY => unsafe {
            match GetParent(hwnd) {
                Ok(dlg) => SendMessageW(dlg, msg, Some(wparam), Some(lparam)),
                Err(_) => LRESULT(0),
            }
        },
        // A multi-line edit posts WM_CLOSE to its parent on Esc. Left to
        // DefWindowProc that would destroy the panel, so close the dialog.
        WM_CLOSE => {
            close();
            LRESULT(0)
        }
        // Paint the whole panel ourselves, so nothing from another page or
        // the tab control underneath can show through.
        // SAFETY: `wparam` is the panel's HDC, valid during this message;
        // `rc` is a local; the system colour brush needs no freeing.
        WM_ERASEBKGND => unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &raw mut rc);
            FillRect(
                HDC(wparam.0 as _),
                &raw const rc,
                GetSysColorBrush(COLOR_WINDOW),
            );
            LRESULT(1)
        },
        // SAFETY: `wparam` is the control's HDC, valid during this message;
        // the system colour brush needs no freeing.
        WM_CTLCOLORSTATIC => unsafe {
            SetBkColor(HDC(wparam.0 as _), COLORREF(GetSysColor(COLOR_WINDOW)));
            LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
        },
        // SAFETY: forwards the exact arguments Windows gave us.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn dlgproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Windows calls this on the UI thread with the message's own arguments. For WM_NOTIFY `lparam` points at an NMHDR (or the larger struct its code implies, from our own controls) that is live until we return; everything else forwards or carries integers.
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                match id {
                    ID_OK => submit(),
                    ID_CANCEL => close(),
                    ID_TRIG_ADD => add_or_update_trigger(false),
                    ID_TRIG_UPDATE => add_or_update_trigger(true),
                    ID_TRIG_DELETE => delete_selected(true),
                    ID_TRIG_KIND if code == CBN_SELCHANGE => on_kind_changed(),
                    ID_TRIG_MONTH => on_month_clicked(false),
                    ID_TRIG_CUSTOM => on_custom_clicked(),
                    ID_TRIG_ALL_MONTHS => on_month_clicked(true),
                    ID_ACT_DELETE => delete_selected(false),
                    ID_ACT_ADD => add_or_update_action(false),
                    ID_ACT_UPDATE => add_or_update_action(true),
                    ID_ACT_BROWSE => browse(),
                    ID_LIMIT => {
                        with_dlg(|d| EnableWindow(d.limit_hours, checked(d.limit)));
                    }
                    // The multi-line boxes, Description and event query. Not
                    // through `with_dlg`: code that holds it sets edit text.
                    _ if code == EN_CHANGE => {
                        let edit = HWND(lparam.0 as _);
                        let style = GetWindowLongW(edit, GWL_STYLE) as u32;
                        if style & ES_MULTILINE as u32 != 0 {
                            fit_scrollbar(edit);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_NOTIFY => {
                let hdr = &*(lparam.0 as *const NMHDR);
                match (hdr.idFrom as u16, hdr.code) {
                    (ID_TAB, TCN_SELCHANGE) => {
                        let i = SendMessageW(hdr.hwndFrom, TCM_GETCURSEL, None, None).0;
                        show_page(i.max(0) as usize);
                    }
                    (ID_ACT_LIST, LVN_ITEMCHANGED) => {
                        let nm = &*(lparam.0 as *const NMLISTVIEW);
                        if (nm.uNewState & LVIS_SELECTED.0) != 0 {
                            on_action_selected();
                        }
                        update_list_buttons(hdr.hwndFrom);
                    }
                    (ID_TRIG_LIST, LVN_ITEMCHANGED) => {
                        let nm = &*(lparam.0 as *const NMLISTVIEW);
                        if (nm.uNewState & LVIS_SELECTED.0) != 0 {
                            on_trigger_selected();
                        }
                        update_list_buttons(hdr.hwndFrom);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            // Labels and checkboxes on the white tab pages.
            WM_CTLCOLORSTATIC => {
                SetBkColor(HDC(wparam.0 as _), COLORREF(GetSysColor(COLOR_WINDOW)));
                LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
            }
            WM_CLOSE => {
                close();
                LRESULT(0)
            }
            WM_DESTROY => {
                DLG.with(|d| *d.borrow_mut() = None);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
