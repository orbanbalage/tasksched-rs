//! Win32 UI: folder tree on the left; task list, History filter and History
//! list on the right; status bar at the bottom.
//!
//! Both lists are virtual (`LVS_OWNERDATA`): the ListView only asks for the
//! rows it is drawing, so 100,000 history rows draw as fast as 10. All COM and
//! event-log work runs on worker threads and comes back as posted messages, so
//! the UI thread never waits on the Task Scheduler service or the event log.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, HBRUSH,
    HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RedrawWindow, ReleaseDC, SelectObject,
    UpdateWindow,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_DELETE, VK_F5, VK_RETURN,
};
use windows::Win32::UI::Shell::{FOLDERID_Documents, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

use crate::definition::{self, TaskSpec};
use crate::dialog;
use crate::history::{self, HistEvent};
use crate::tasks::{self, Action, TaskList, TaskRow};
use crate::util::wide;
use crate::xml;

/// "Worker results are waiting in `INBOX`". Carries no data: any process on
/// the desktop can post WM_APP messages to our window, so `lparam` must never
/// be trusted as a pointer.
const WM_APP_INBOX: u32 = WM_APP + 1;

const ID_TASKS: usize = 101;
const ID_HIST: usize = 102;
const ID_STATUS: usize = 103;
const ID_TREE: usize = 104;
const ID_FILTER: usize = 105;
const ID_FILTER_LABEL: usize = 106;

const IDM_RUN: u16 = 201;
const IDM_END: u16 = 202;
const IDM_ENABLE: u16 = 203;
const IDM_DISABLE: u16 = 204;
const IDM_DELETE: u16 = 205;
const IDM_REFRESH: u16 = 206;
const IDM_EXIT: u16 = 207;
const IDM_CREATE: u16 = 208;
const IDM_PROPERTIES: u16 = 209;
const IDM_IMPORT: u16 = 210;
const IDM_EXPORT: u16 = 211;

const TIMER_REFRESH: usize = 1;
const REFRESH_EVERY_MS: u32 = 5000;

/// Bumped on every new history request; workers drop stale work by comparing.
static HIST_GEN: AtomicU64 = AtomicU64::new(0);

/// Work for the Task Scheduler worker thread.
enum Cmd {
    Reload,
    Act(String, Action),
    /// Defaults for a new task in this folder.
    NewSpec(String),
    /// Read a task's definition for the Properties dialog.
    Load(String),
    Save(Box<TaskSpec>),
    /// Read an exported XML file into a new task for this folder.
    Import(String, PathBuf),
    /// Write this task's XML to the file.
    Export(String, PathBuf),
}

struct SpecMsg {
    spec: Result<TaskSpec, String>,
    /// What failed, for the error box: "open" or "import".
    verb: &'static str,
}
/// (task path, file) on success.
struct ExportedMsg(Result<(String, PathBuf), String>);
struct SavedMsg(Result<definition::Saved, String>);

struct TasksMsg(Result<TaskList, String>);
struct ActionMsg {
    path: String,
    action: Action,
    /// Fresh row after the action; `None` if the task is gone.
    result: Result<Option<TaskRow>, String>,
}
/// (generation, task path or all, only events newer than this record).
type HistReq = (u64, Option<String>, Option<u64>);

struct HistMsg {
    generation: u64,
    /// True for a background refresh: `events` are new ones to put on top.
    newer: bool,
    events: Vec<HistEvent>,
    done: bool,
    elapsed: Duration,
    error: Option<String>,
}

/// A worker thread's result, waiting for the UI thread.
enum UiMsg {
    Tasks(TasksMsg),
    Action(ActionMsg),
    Hist(HistMsg),
    Spec(SpecMsg),
    Saved(SavedMsg),
    Exported(ExportedMsg),
}

/// Worker results in arrival order. Workers push, then post `WM_APP_INBOX`;
/// the UI thread drains it.
static INBOX: Mutex<VecDeque<UiMsg>> = Mutex::new(VecDeque::new());

struct HistRow {
    cols: [Vec<u16>; 4],
    /// Lowercase text the filter box matches against.
    search: String,
}

struct State {
    start: Instant,
    tree: HWND,
    tasks_lv: HWND,
    filter: HWND,
    filter_label: HWND,
    hist_lv: HWND,
    status: HWND,
    split_x: i32,

    rows: Vec<TaskRow>,
    cells: Vec<[Vec<u16>; 6]>,
    /// Indexes into `rows` for the selected folder, in display order.
    visible: Vec<usize>,
    folders: Vec<String>,
    folder: String,
    first_load: bool,
    reload_pending: bool,
    cmd_tx: Sender<Cmd>,
    font: HFONT,
    main: HWND,

    hist: Vec<HistRow>,
    hist_visible: Vec<usize>,
    hist_filter: String,
    hist_gen: u64,
    hist_path: Option<String>,
    hist_first: Option<Duration>,
    hist_tx: Sender<HistReq>,
    /// Highest event record number loaded, for incremental refresh.
    hist_max_id: u64,
    hist_done: bool,
    hist_refresh_pending: bool,

    tasks_status: String,
    /// Until then a refresh leaves `tasks_status` alone, so that "Saved …"
    /// can be read before the task count takes its place.
    status_until: Option<Instant>,
    hist_status: String,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn ms(d: Duration) -> String {
    format!("{:.0} ms", d.as_secs_f64() * 1000.0)
}

/// Hands a worker result to the UI thread and wakes it.
fn post(hwnd: isize, msg: UiMsg) {
    INBOX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push_back(msg);
    // SAFETY: the message carries only integers, so there is nothing for the
    // receiver to dereference. If the window is already gone the call fails
    // and the queued result is simply never read.
    let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_APP_INBOX, WPARAM(0), LPARAM(0)) };
}

/// Handles every queued worker result, oldest first. The lock is released
/// before each handler runs, so handlers may post or pump messages freely.
fn drain_inbox() {
    loop {
        let next = INBOX
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        match next {
            None => return,
            Some(UiMsg::Tasks(m)) => on_tasks(m),
            Some(UiMsg::Action(m)) => on_action(m),
            Some(UiMsg::Hist(m)) => on_hist(m),
            Some(UiMsg::Spec(m)) => on_spec(m),
            Some(UiMsg::Saved(m)) => on_saved(m),
            Some(UiMsg::Exported(m)) => on_exported(m),
        }
    }
}

fn task_cells(r: &TaskRow) -> [Vec<u16>; 6] {
    [
        wide(&r.name),
        wide(r.state),
        wide(&r.last_run),
        wide(&r.last_result),
        wide(&r.next_run),
        wide(&r.path),
    ]
}

fn folder_label(path: &str) -> &str {
    if path == "\\" {
        "Task Scheduler Library"
    } else {
        tasks::split_path(path).1
    }
}

/// The app icon (resource ID 1, see assets/tasksched.rc) at the system's
/// large or small icon size for the current DPI, or the stock application
/// icon if the resource is missing (a build without a resource compiler).
fn app_icon(hinst: HINSTANCE, size: _LI_METRIC) -> HICON {
    const APP_ICON: PCWSTR = PCWSTR(std::ptr::without_provenance(1)); // MAKEINTRESOURCEW(1)
    // SAFETY: `hinst` is this module's handle and APP_ICON is an integer
    // resource ID, which LoadIconMetric and LoadIconW accept in place of a
    // string pointer and never dereference. IDI_APPLICATION is a stock ID.
    unsafe {
        LoadIconMetric(Some(hinst), APP_ICON, size)
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default()
    }
}

pub fn run(start: Instant) {
    // SAFETY: One-time window setup on the UI thread. Every struct passed by
    // pointer (`icc`, `wc`, `msg`, the cue banner text) is a local that
    // outlives the call using it; class and window names are static `w!`
    // literals; `wndproc` matches the WNDPROC signature. Window handles
    // come from the CreateWindowExW calls just above their use.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES | ICC_TREEVIEW_CLASSES,
        };
        let _ = InitCommonControlsEx(&raw const icc);

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("TaskSchedMain");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: app_icon(hinst.into(), LIM_LARGE),
            hIconSm: app_icon(hinst.into(), LIM_SMALL),
            lpszClassName: class,
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as _),
            ..Default::default()
        };
        RegisterClassExW(&raw const wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("Task Scheduler (fast)"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1400,
            850,
            None,
            Some(build_menu()),
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW failed");

        fit_on_screen(hwnd);
        let scale = GetDpiForWindow(hwnd).max(96) as i32;
        let px = |v: i32| v * scale / 96;
        let font = ui_font();

        let tree = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_TREEVIEWW,
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WINDOW_STYLE(TVS_HASLINES | TVS_HASBUTTONS | TVS_LINESATROOT | TVS_SHOWSELALWAYS),
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(ID_TREE as _)),
            Some(hinst.into()),
            None,
        )
        .expect("TreeView create failed");
        let tasks_lv = make_list(
            hwnd,
            ID_TASKS,
            &[
                ("Name", px(280)),
                ("Status", px(80)),
                ("Last Run Time", px(150)),
                ("Last Run Result", px(230)),
                ("Next Run Time", px(150)),
                ("Path", px(300)),
            ],
        );
        let filter_label = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("History filter:"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x200), /* SS_CENTERIMAGE */
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(ID_FILTER_LABEL as _)),
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default();
        let filter = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(ID_FILTER as _)),
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default();
        let cue = wide("Type to filter by date, event ID, level or category");
        SendMessageW(
            filter,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(cue.as_ptr() as isize)),
        );
        let hist_lv = make_list(
            hwnd,
            ID_HIST,
            &[
                ("Date and Time", px(160)),
                ("Event ID", px(70)),
                ("Level", px(90)),
                ("Task Category", px(320)),
            ],
        );
        let status = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            STATUSCLASSNAMEW,
            PCWSTR::null(),
            // No SBARS_TOOLTIPS: it only shows a tip for text the bar itself
            // cuts off, and we shorten the text with "…" first. Our own
            // tooltip (`make_status_tip`) shows the full text instead.
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SBARS_SIZEGRIP),
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(ID_STATUS as _)),
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default();
        if !font.is_invalid() {
            for h in [tree, filter_label, filter, status] {
                SendMessageW(
                    h,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }
        make_status_tip(hwnd, status, hinst.into());

        let (cmd_tx, cmd_rx) = channel();
        let (hist_tx, hist_rx) = channel();
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                start,
                tree,
                tasks_lv,
                filter,
                filter_label,
                hist_lv,
                status,
                split_x: px(260),
                rows: Vec::new(),
                cells: Vec::new(),
                visible: Vec::new(),
                folders: Vec::new(),
                folder: "\\".into(),
                first_load: true,
                reload_pending: true,
                cmd_tx,
                font,
                main: hwnd,
                hist: Vec::new(),
                hist_visible: Vec::new(),
                hist_filter: String::new(),
                hist_gen: 0,
                hist_path: Some(String::new()), // forces the first request
                hist_first: None,
                hist_tx,
                hist_max_id: 0,
                hist_done: false,
                hist_refresh_pending: false,
                tasks_status: "Loading tasks…".into(),
                status_until: None,
                hist_status: String::new(),
            })
        });
        layout(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        // The window may have been activated before its panes existed.
        if GetForegroundWindow() == hwnd {
            focus_pane(hwnd);
        }
        let _ = UpdateWindow(hwnd);
        let first_window = start.elapsed();
        with_state(|s| s.tasks_status = format!("Window in {}. Loading tasks…", ms(first_window)));

        let h = hwnd.0 as isize;
        std::thread::spawn(move || service_worker(h, cmd_rx));
        std::thread::spawn(move || history_worker(h, hist_rx));
        with_state(|s| {
            let _ = s.cmd_tx.send(Cmd::Reload);
        });
        request_history(None);
        SetTimer(Some(hwnd), TIMER_REFRESH, REFRESH_EVERY_MS, None);

        let mut msg = MSG::default();
        while GetMessageW(&raw mut msg, None, 0, 0).as_bool() {
            if let Some(d) = dialog::current() {
                // One Esc closes the dialog from any tab or control.
                if dialog::handle_escape(&msg) || dialog::handle_tab(&msg) {
                    continue;
                }
                // Tab and Enter inside the Create/Properties dialog.
                if IsDialogMessageW(d, &raw const msg).as_bool() {
                    continue;
                }
            } else if msg.message == WM_KEYDOWN && handle_key(hwnd, msg.wParam.0 as u16) {
                continue;
            }
            if IsDialogMessageW(hwnd, &raw const msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
    }
}

/// Global shortcuts: F5 refresh anywhere; Enter runs and Delete deletes the
/// selected task while the task list has focus.
fn handle_key(hwnd: HWND, vk: u16) -> bool {
    let tasks_lv = with_state(|s| s.tasks_lv).unwrap_or_default();
    // SAFETY: takes no arguments.
    let focus_on_tasks = unsafe { GetFocus() } == tasks_lv;
    let cmd = match vk {
        v if v == VK_F5.0 => IDM_REFRESH,
        // SAFETY: takes a virtual-key code only.
        v if v == u16::from(b'N') && unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0 => {
            IDM_CREATE
        }
        v if v == VK_RETURN.0 && focus_on_tasks => IDM_RUN,
        v if v == VK_DELETE.0 && focus_on_tasks => IDM_DELETE,
        _ => return false,
    };
    // SAFETY: `hwnd` is our main window; WM_COMMAND carries only integers.
    unsafe {
        SendMessageW(
            hwnd,
            WM_COMMAND,
            Some(WPARAM(cmd as usize)),
            Some(LPARAM(0)),
        );
    }
    true
}

fn build_menu() -> HMENU {
    // SAFETY: the menus are fresh handles from CreateMenu/CreatePopupMenu and the
    // item labels are static `w!` literals. A failed call leaves a
    // shorter menu, not unsound state.
    unsafe {
        let bar = CreateMenu().unwrap_or_default();
        let file = CreatePopupMenu().unwrap_or_default();
        let _ = AppendMenuW(file, MF_STRING, IDM_REFRESH as usize, w!("&Refresh\tF5"));
        let _ = AppendMenuW(file, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(file, MF_STRING, IDM_EXIT as usize, w!("E&xit"));
        let _ = AppendMenuW(bar, MF_POPUP, file.0 as usize, w!("&File"));
        let _ = AppendMenuW(bar, MF_POPUP, action_menu().0 as usize, w!("&Action"));
        bar
    }
}

fn action_menu() -> HMENU {
    // SAFETY: `m` is a fresh popup menu and the labels are static `w!` literals.
    unsafe {
        let m = CreatePopupMenu().unwrap_or_default();
        let _ = AppendMenuW(
            m,
            MF_STRING,
            IDM_CREATE as usize,
            w!("&Create Task…\tCtrl+N"),
        );
        let _ = AppendMenuW(m, MF_STRING, IDM_PROPERTIES as usize, w!("&Properties…"));
        let _ = AppendMenuW(m, MF_STRING, IDM_IMPORT as usize, w!("&Import Task…"));
        let _ = AppendMenuW(m, MF_STRING, IDM_EXPORT as usize, w!("E&xport…"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, IDM_RUN as usize, w!("&Run\tEnter"));
        let _ = AppendMenuW(m, MF_STRING, IDM_END as usize, w!("&End"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, IDM_ENABLE as usize, w!("E&nable"));
        let _ = AppendMenuW(m, MF_STRING, IDM_DISABLE as usize, w!("&Disable"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, IDM_DELETE as usize, w!("De&lete\tDel"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, IDM_REFRESH as usize, w!("Re&fresh\tF5"));
        m
    }
}

/// The system message font (Segoe UI on Windows 10/11).
fn ui_font() -> HFONT {
    // SAFETY: `ncm` is a local with `cbSize` set, and its size is passed as the
    // buffer length; the font struct read by CreateFontIndirectW lives in it.
    unsafe {
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        if SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some((&raw mut ncm).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            CreateFontIndirectW(&raw const ncm.lfMessageFont)
        } else {
            HFONT::default()
        }
    }
}

/// Owns the Task Scheduler connection. Every COM call happens here.
fn service_worker(hwnd: isize, rx: Receiver<Cmd>) {
    // SAFETY: COM init on this worker thread, before any COM call; the
    // reserved pointer must be None.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut svc = None;
    while let Ok(cmd) = rx.recv() {
        if svc.is_none() {
            svc = tasks::connect().ok();
        }
        match cmd {
            Cmd::Reload => {
                let r = tasks::list_all().map_err(|e| e.to_string());
                post(hwnd, UiMsg::Tasks(TasksMsg(r)));
            }
            Cmd::NewSpec(folder) => {
                let r = match &svc {
                    Some(s) => Ok(definition::new_spec(s, &folder)),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(
                    hwnd,
                    UiMsg::Spec(SpecMsg {
                        spec: r,
                        verb: "open",
                    }),
                );
            }
            Cmd::Import(folder, file) => {
                let r = match &svc {
                    Some(s) => xml::import(s, &folder, &file),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(
                    hwnd,
                    UiMsg::Spec(SpecMsg {
                        spec: r,
                        verb: "import",
                    }),
                );
            }
            Cmd::Export(path, file) => {
                let r = match &svc {
                    Some(s) => xml::export(s, &path, &file).map(|()| (path, file)),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(hwnd, UiMsg::Exported(ExportedMsg(r)));
            }
            Cmd::Load(path) => {
                let r = match &svc {
                    Some(s) => definition::load(s, &path).map_err(|e| e.message().to_string()),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(
                    hwnd,
                    UiMsg::Spec(SpecMsg {
                        spec: r,
                        verb: "open",
                    }),
                );
            }
            Cmd::Save(spec) => {
                let r = match &svc {
                    Some(s) => definition::save(s, &spec),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(hwnd, UiMsg::Saved(SavedMsg(r)));
            }
            Cmd::Act(path, action) => {
                let result = match &svc {
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                    Some(s) => tasks::apply(s, &path, action)
                        .map_err(|e| e.message().to_string())
                        .and_then(|()| {
                            if action == Action::Run {
                                // Give the service a moment to report "Running".
                                std::thread::sleep(Duration::from_millis(300));
                            }
                            tasks::read_task(s, &path).map_err(|e| e.message().to_string())
                        }),
                };
                post(
                    hwnd,
                    UiMsg::Action(ActionMsg {
                        path,
                        action,
                        result,
                    }),
                );
            }
        }
    }
}

fn history_worker(hwnd: isize, rx: Receiver<HistReq>) {
    while let Ok(mut req) = rx.recv() {
        // Only the newest request matters (the user may click quickly).
        while let Ok(r) = rx.try_recv() {
            req = r;
        }
        let (generation, path, after) = req;
        if HIST_GEN.load(Ordering::Relaxed) != generation {
            continue;
        }
        let t = Instant::now();
        if after.is_some() {
            // Background refresh: usually zero or a few events, send in one go.
            let mut events = Vec::new();
            let res = history::query(path.as_deref(), after, |page, _| {
                events.extend(page);
                HIST_GEN.load(Ordering::Relaxed) == generation
            });
            let error = res.err().map(|e| e.to_string());
            post(
                hwnd,
                UiMsg::Hist(HistMsg {
                    generation,
                    newer: true,
                    events,
                    done: true,
                    elapsed: t.elapsed(),
                    error,
                }),
            );
            continue;
        }
        let res = history::query(path.as_deref(), None, |events, done| {
            if HIST_GEN.load(Ordering::Relaxed) != generation {
                return false;
            }
            post(
                hwnd,
                UiMsg::Hist(HistMsg {
                    generation,
                    newer: false,
                    events,
                    done,
                    elapsed: t.elapsed(),
                    error: None,
                }),
            );
            true
        });
        if let Err(e) = res {
            let error = Some(format!("{e} (is history enabled? run as administrator?)"));
            post(
                hwnd,
                UiMsg::Hist(HistMsg {
                    generation,
                    newer: false,
                    events: vec![],
                    done: true,
                    elapsed: t.elapsed(),
                    error,
                }),
            );
        }
    }
}

fn make_list(parent: HWND, id: usize, cols: &[(&str, i32)]) -> HWND {
    // SAFETY: `parent` is our live main window; `text` and `col` are locals
    // that outlive each synchronous SendMessageW that reads them.
    unsafe {
        let style = WS_CHILD
            | WS_VISIBLE
            | WS_TABSTOP
            | WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL);
        let lv = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            WC_LISTVIEWW,
            PCWSTR::null(),
            style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as _)),
            None,
            None,
        )
        .expect("ListView create failed");
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP;
        SendMessageW(
            lv,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(ex as usize)),
            Some(LPARAM(ex as isize)),
        );
        for (i, (title, width)) in cols.iter().enumerate() {
            let mut text = wide(title);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: *width,
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(i)),
                Some(LPARAM(&raw const col as isize)),
            );
        }
        lv
    }
}

/// Shrinks and moves the new (still hidden) window so it fits in the work
/// area of its monitor: the fixed 1400x850 start size ran under the taskbar
/// and off small screens (seen in cargo uitest-sandbox).
fn fit_on_screen(hwnd: HWND) {
    // SAFETY: plain queries on our own window; `wr` and `mi` are writable
    // locals with their sizes set where needed.
    unsafe {
        let mut wr = RECT::default();
        let _ = GetWindowRect(hwnd, &raw mut wr);
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &raw mut mi).as_bool() {
            return;
        }
        let work = mi.rcWork;
        let w = (wr.right - wr.left).min(work.right - work.left);
        let h = (wr.bottom - wr.top).min(work.bottom - work.top);
        let x = wr.left.clamp(work.left, work.right - w);
        let y = wr.top.clamp(work.top, work.bottom - h);
        if (x, y, w, h) != (wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top) {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

fn layout(hwnd: HWND) {
    let Some((tree, tasks_lv, label, filter, hist_lv, status, split_x)) = with_state(|s| {
        (
            s.tree,
            s.tasks_lv,
            s.filter_label,
            s.filter,
            s.hist_lv,
            s.status,
            s.split_x,
        )
    }) else {
        return;
    };
    // SAFETY: window handles are ours (a stale one only fails), and `rc` /
    // `src` are writable locals.
    unsafe {
        SendMessageW(status, WM_SIZE, None, None);
        let mut rc = RECT::default();
        let mut src = RECT::default();
        let _ = GetClientRect(hwnd, &raw mut rc);
        let _ = GetWindowRect(status, &raw mut src);
        let scale = GetDpiForWindow(hwnd).max(96) as i32;
        let px = |v: i32| v * scale / 96;
        let h = (rc.bottom - (src.bottom - src.top)).max(0);
        let gap = px(4);
        // The tree never takes more than a third, so the lists stay usable
        // in a small window.
        let x = split_x.min(rc.right / 3);
        let w = (rc.right - x - gap).max(0);
        let _ = MoveWindow(tree, 0, 0, x, h, true);
        let tasks_h = h * 45 / 100;
        let _ = MoveWindow(tasks_lv, x + gap, 0, w, tasks_h, true);
        let fy = tasks_h + gap;
        let fh = px(24);
        let lw = px(90);
        let _ = MoveWindow(label, x + gap, fy, lw, fh, true);
        let _ = MoveWindow(filter, x + gap + lw, fy, (w - lw).max(0), fh, true);
        let hy = fy + fh + gap;
        let _ = MoveWindow(hist_lv, x + gap, hy, w, (h - hy).max(0), true);
        fill_last_column(tasks_lv);
        fill_last_column(hist_lv);
        // Moving a pane keeps the bits Windows thinks are still valid; after
        // maximize/restore some of those were old paint (seen by cargo
        // uitest). Repaint every pane in full.
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
        );
    }
    refresh_status();
}

/// Stretches or shrinks a list's last column to end exactly at the list's
/// right edge, so there is no horizontal scroll bar with a few pixels to
/// scroll and no empty header section. If that would leave the last column
/// narrower than 120 px (at 96 DPI), it keeps its width and the list
/// scrolls instead. Called after layout and whenever the row count changes
/// (a vertical scroll bar coming or going changes the room).
fn fill_last_column(lv: HWND) {
    // SAFETY: integer-only ListView/header messages on our own list, and
    // `rc` is a writable local.
    unsafe {
        let header = HWND(SendMessageW(lv, LVM_GETHEADER, None, None).0 as _);
        let n = SendMessageW(header, HDM_GETITEMCOUNT, None, None).0;
        if n <= 0 {
            return;
        }
        let last = (n - 1) as usize;
        let others: i32 = (0..last)
            .map(|i| SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(i)), None).0 as i32)
            .sum();
        let mut rc = RECT::default();
        let _ = GetClientRect(lv, &raw mut rc);
        let room = rc.right - others;
        let min = 120 * GetDpiForWindow(lv).max(96) as i32 / 96;
        let now = SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(last)), None).0 as i32;
        if room >= min && room != now {
            SendMessageW(
                lv,
                LVM_SETCOLUMNWIDTH,
                Some(WPARAM(last)),
                Some(LPARAM(room as isize)),
            );
        }
    }
}

/// The tooltip of the status bar parts (see `refresh_status`).
static STATUS_TIP: AtomicIsize = AtomicIsize::new(0);

/// Creates the tooltip that shows a status bar part's full text, with one
/// tool per part; `refresh_status` sets their rectangles and text.
fn make_status_tip(owner: HWND, status: HWND, hinst: HINSTANCE) {
    // SAFETY: creates a tooltip owned by our window; each TTTOOLINFOW is a
    // local that outlives the synchronous SendMessageW reading it, and the
    // empty text buffer is copied by the tooltip.
    unsafe {
        let Ok(tip) = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(owner),
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };
        let wide_px = 600 * GetDpiForWindow(owner).max(96) as isize / 96;
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(wide_px)));
        let mut none = [0u16];
        for i in 0..2 {
            let ti = TTTOOLINFOW {
                cbSize: size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS,
                hwnd: status,
                uId: i,
                lpszText: PWSTR(none.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                tip,
                TTM_ADDTOOLW,
                None,
                Some(LPARAM((&raw const ti) as isize)),
            );
        }
        STATUS_TIP.store(tip.0 as isize, Ordering::Relaxed);
    }
}

fn refresh_status() {
    let Some((status, tasks_text, hist_text)) =
        with_state(|s| (s.status, s.tasks_status.clone(), s.hist_status.clone()))
    else {
        return;
    };
    // Two parts, tasks and History. When the window is too narrow for the
    // whole line, each part ends in "…" and its tooltip shows the full text.
    // SAFETY: `status` is our status bar; every buffer passed to it is a
    // local that outlives the synchronous SendMessageW reading it, and the
    // DC is released before returning.
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(status, &raw mut rc);
        let px = |v: i32| v * GetDpiForWindow(status).max(96) as i32 / 96;
        let avail = (rc.right - px(24)).max(0); // leave the size grip free
        let pad = px(12);
        let dc = GetDC(Some(status));
        let font = HFONT(SendMessageW(status, WM_GETFONT, None, None).0 as _);
        let old = SelectObject(dc, font.into());
        let width = |t: &[u16]| {
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, t, &raw mut sz);
            sz.cx
        };
        let tasks_w: Vec<u16> = tasks_text.encode_utf16().collect();
        let hist_w: Vec<u16> = hist_text.encode_utf16().collect();
        let (tw, hw) = (width(&tasks_w) + pad, width(&hist_w) + pad);
        let first = if tw + hw <= avail {
            tw
        } else {
            // Share the shortfall: neither part gets less than half unless
            // the other one needs less than its half.
            tw.min((avail / 2).max(avail - hw))
        };
        let fit = |t: &[u16], room: i32| -> Vec<u16> {
            if width(t) <= room {
                return t.to_vec();
            }
            let dots = [0x2026u16];
            let mut n = t.len();
            while n > 0 {
                n -= 1;
                let mut v = t[..n].to_vec();
                v.extend_from_slice(&dots);
                if width(&v) <= room {
                    return v;
                }
            }
            Vec::new()
        };
        let parts = [
            (fit(&tasks_w, first - pad), &tasks_w),
            (fit(&hist_w, avail - first - pad), &hist_w),
        ];
        SelectObject(dc, old);
        ReleaseDC(Some(status), dc);

        let edges = [first, -1];
        SendMessageW(
            status,
            SB_SETPARTS,
            Some(WPARAM(edges.len())),
            Some(LPARAM(edges.as_ptr() as isize)),
        );
        for (i, (shown, full)) in parts.iter().enumerate() {
            let mut shown = shown.to_vec();
            shown.push(0);
            let mut full = full.to_vec();
            full.push(0);
            SendMessageW(
                status,
                SB_SETTEXTW,
                Some(WPARAM(i)),
                Some(LPARAM(shown.as_ptr() as isize)),
            );
            // The part's tooltip: its full text when "…" cut it, else none
            // (a tool with empty text shows nothing).
            let tip = HWND(STATUS_TIP.load(Ordering::Relaxed) as *mut _);
            if !tip.is_invalid() {
                let mut ti = TTTOOLINFOW {
                    cbSize: size_of::<TTTOOLINFOW>() as u32,
                    hwnd: status,
                    uId: i,
                    ..Default::default()
                };
                SendMessageW(
                    status,
                    SB_GETRECT,
                    Some(WPARAM(i)),
                    Some(LPARAM((&raw mut ti.rect) as isize)),
                );
                SendMessageW(
                    tip,
                    TTM_NEWTOOLRECTW,
                    None,
                    Some(LPARAM((&raw const ti) as isize)),
                );
                let mut none = [0u16];
                ti.lpszText = if shown == full {
                    PWSTR(none.as_mut_ptr())
                } else {
                    PWSTR(full.as_mut_ptr())
                };
                SendMessageW(
                    tip,
                    TTM_UPDATETIPTEXTW,
                    None,
                    Some(LPARAM((&raw const ti) as isize)),
                );
            }
        }
    }
}

fn selected_path() -> Option<String> {
    let lv = with_state(|s| s.tasks_lv)?;
    // SAFETY: LVM_GETNEXTITEM takes only integers.
    let i = unsafe {
        SendMessageW(
            lv,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
    }
    .0;
    if i < 0 {
        return None;
    }
    with_state(|s| {
        s.visible
            .get(i as usize)
            .and_then(|&r| s.rows.get(r))
            .map(|row| row.path.clone())
    })
    .flatten()
}

fn select_task_row(lv: HWND, index: Option<usize>) {
    // SAFETY: `item` is a local that outlives each synchronous SendMessageW
    // that reads it.
    unsafe {
        let mut item = LVITEMW {
            stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
            ..Default::default()
        };
        match index {
            Some(i) => {
                item.state = item.stateMask;
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(i)),
                    Some(LPARAM(&raw const item as isize)),
                );
                SendMessageW(lv, LVM_ENSUREVISIBLE, Some(WPARAM(i)), Some(LPARAM(0)));
            }
            None => {
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(usize::MAX)),
                    Some(LPARAM(&raw const item as isize)),
                );
            }
        }
    }
}

/// Recomputes the task rows for the selected folder and keeps the selected
/// task selected (by path) across refreshes.
fn rebuild_visible(keep: Option<String>) {
    let Some((lv, n, sel)) = with_state(|s| {
        s.visible = (0..s.rows.len())
            .filter(|&i| s.rows[i].folder == s.folder)
            .collect();
        let sel = keep
            .as_ref()
            .and_then(|p| s.visible.iter().position(|&r| &s.rows[r].path == p));
        (s.tasks_lv, s.visible.len(), sel)
    }) else {
        return;
    };
    // SAFETY: LVM_GETNEXTITEM takes only integers.
    let current = unsafe {
        SendMessageW(
            lv,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
    }
    .0;
    // SAFETY: LVM_SETITEMCOUNT takes only integers; InvalidateRect gets no rect.
    unsafe {
        SendMessageW(
            lv,
            LVM_SETITEMCOUNT,
            Some(WPARAM(n)),
            Some(LPARAM((LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize)),
        );
        let _ = InvalidateRect(Some(lv), None, false);
    }
    fill_last_column(lv);
    // Only touch the selection when it moved, so a background refresh never
    // scrolls the list away from where the user is looking.
    let unchanged = match sel {
        Some(i) => current == i as isize,
        None => current < 0,
    };
    if !unchanged {
        select_task_row(lv, sel);
    }
}

fn build_tree() {
    let Some((tree, folders, current)) =
        with_state(|s| (s.tree, s.folders.clone(), s.folder.clone()))
    else {
        return;
    };
    // SAFETY: `tree` is our TreeView. Each TVINSERTSTRUCTW and its `text`
    // buffer are locals that outlive the synchronous insert, which copies
    // the text; tree item handles come from the TreeView itself.
    unsafe {
        SendMessageW(
            tree,
            TVM_DELETEITEM,
            Some(WPARAM(0)),
            Some(LPARAM(TVI_ROOT.0)),
        );
        let mut handles: Vec<(String, HTREEITEM)> = Vec::with_capacity(folders.len());
        let mut select = None;
        for (i, path) in folders.iter().enumerate() {
            let parent = if path == "\\" {
                TVI_ROOT
            } else {
                let parent_path = tasks::split_path(path).0;
                handles
                    .iter()
                    .find(|(p, _)| p == parent_path)
                    .map(|(_, h)| *h)
                    .unwrap_or(TVI_ROOT)
            };
            let mut text = wide(folder_label(path));
            let ins = TVINSERTSTRUCTW {
                hParent: parent,
                hInsertAfter: TVI_LAST,
                Anonymous: TVINSERTSTRUCTW_0 {
                    item: TVITEMW {
                        mask: TVIF_TEXT | TVIF_PARAM,
                        pszText: PWSTR(text.as_mut_ptr()),
                        lParam: LPARAM(i as isize),
                        ..Default::default()
                    },
                },
            };
            let h = HTREEITEM(
                SendMessageW(
                    tree,
                    TVM_INSERTITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&raw const ins as isize)),
                )
                .0,
            );
            if path == &current {
                select = Some(h);
            }
            handles.push((path.clone(), h));
        }
        if let Some((_, root)) = handles.first() {
            SendMessageW(
                tree,
                TVM_EXPAND,
                Some(WPARAM(TVE_EXPAND.0 as usize)),
                Some(LPARAM(root.0)),
            );
        }
        if let Some(h) = select {
            SendMessageW(
                tree,
                TVM_SELECTITEM,
                Some(WPARAM(TVGN_CARET as usize)),
                Some(LPARAM(h.0)),
            );
        }
    }
}

fn request_history(path: Option<String>) {
    let same = with_state(|s| s.hist_path == path).unwrap_or(true);
    if same {
        return;
    }
    let generation = HIST_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(lv) = with_state(|s| {
        s.hist.clear();
        s.hist_visible.clear();
        s.hist_gen = generation;
        s.hist_first = None;
        s.hist_max_id = 0;
        s.hist_done = false;
        s.hist_refresh_pending = false;
        s.hist_path = path.clone();
        s.hist_status = format!(
            "History ({}): loading…",
            path.as_deref().unwrap_or("all tasks")
        );
        let _ = s.hist_tx.send((generation, path, None));
        s.hist_lv
    }) else {
        return;
    };
    // SAFETY: LVM_SETITEMCOUNT takes only integers.
    unsafe {
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    fill_last_column(lv);
    refresh_status();
}

fn hist_label(s: &State) -> String {
    let who = s.hist_path.as_deref().unwrap_or("all tasks");
    if s.hist_filter.is_empty() {
        format!("History ({who}): {} events", s.hist.len())
    } else {
        format!(
            "History ({who}): {} of {} events match",
            s.hist_visible.len(),
            s.hist.len()
        )
    }
}

fn apply_hist_filter() {
    let Some((lv, n)) = with_state(|s| {
        let f = &s.hist_filter;
        s.hist_visible = (0..s.hist.len())
            .filter(|&i| f.is_empty() || s.hist[i].search.contains(f.as_str()))
            .collect();
        s.hist_status = hist_label(s);
        (s.hist_lv, s.hist_visible.len())
    }) else {
        return;
    };
    // SAFETY: LVM_SETITEMCOUNT takes only integers; InvalidateRect gets no rect.
    unsafe {
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(n)), Some(LPARAM(0)));
        let _ = InvalidateRect(Some(lv), None, false);
    }
    fill_last_column(lv);
    refresh_status();
}

fn on_tasks(msg: TasksMsg) {
    let keep = selected_path();
    let rebuild_tree = with_state(|s| {
        s.reload_pending = false;
        match msg.0 {
            Ok(list) => {
                let ui_time = s.start.elapsed();
                // SAFETY: takes no arguments.
                let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
                let timing = format!(
                    "scan {} (connect {}), refreshed at {:02}:{:02}:{:02} (every {} s)",
                    ms(list.total_time),
                    ms(list.connect_time),
                    now.wHour,
                    now.wMinute,
                    now.wSecond,
                    REFRESH_EVERY_MS / 1000
                );
                let counts = if s.first_load {
                    format!(
                        "{} tasks in {} folders: {timing}, on screen at {}",
                        list.rows.len(),
                        list.folders.len(),
                        ms(ui_time)
                    )
                } else {
                    format!(
                        "{} tasks in {} folders: {timing}",
                        list.rows.len(),
                        list.folders.len()
                    )
                };
                if s.status_until.is_none_or(|t| t <= Instant::now()) {
                    s.tasks_status = counts;
                }
                s.cells = list.rows.iter().map(task_cells).collect();
                s.rows = list.rows;
                let changed = s.folders != list.folders;
                s.folders = list.folders;
                if !s.folders.contains(&s.folder) {
                    s.folder = "\\".into();
                }
                s.first_load = false;
                changed
            }
            Err(e) => {
                s.tasks_status = format!("Could not read tasks: {e}");
                false
            }
        }
    });
    if rebuild_tree == Some(true) {
        build_tree();
    }
    rebuild_visible(keep);
    refresh_status();
}

fn on_action(msg: ActionMsg) {
    // Read the selection before the rows change: `visible` holds indexes
    // into `rows` until rebuild_visible, so a removed row leaves it stale.
    let keep = selected_path().or(Some(msg.path.clone()));
    let failed = with_state(|s| {
        let idx = s.rows.iter().position(|r| r.path == msg.path);
        match (&msg.result, idx) {
            (Ok(Some(row)), Some(i)) => {
                s.cells[i] = task_cells(row);
                s.rows[i] = row.clone();
            }
            (Ok(None), Some(i)) => {
                s.rows.remove(i);
                s.cells.remove(i);
            }
            _ => {}
        }
        match &msg.result {
            Ok(_) => {
                s.tasks_status = format!(
                    "{}: {} done",
                    tasks::split_path(&msg.path).1,
                    msg.action.label()
                );
                None
            }
            Err(e) => Some((s.tasks_lv, e.clone())),
        }
    })
    .flatten();
    rebuild_visible(keep);
    refresh_status();
    if let Some((lv, err)) = failed {
        let hint = if err.to_lowercase().contains("access") {
            "\n\nTry running as administrator."
        } else {
            ""
        };
        let text = wide(&format!(
            "Could not {} \"{}\":\n{err}{hint}",
            msg.action.label().to_lowercase(),
            msg.path
        ));
        // SAFETY: `lv` is our ListView; a stale handle only fails.
        let parent = unsafe { GetParent(lv) }.unwrap_or_default();
        // SAFETY: `text` is a NUL-terminated UTF-16 buffer that outlives this modal call.
        unsafe {
            MessageBoxW(
                Some(parent),
                PCWSTR(text.as_ptr()),
                w!("Task Scheduler"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

fn hist_row(e: &HistEvent) -> HistRow {
    let id = e.id.to_string();
    let search = format!("{} {} {} {}", e.time, id, e.level, e.what).to_lowercase();
    HistRow {
        cols: [wide(&e.time), wide(&id), wide(e.level), wide(e.what)],
        search,
    }
}

fn clock() -> String {
    // SAFETY: takes no arguments.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

/// Timer tick: ask for History events newer than the newest one shown.
fn refresh_history() {
    with_state(|s| {
        if s.hist_done && !s.hist_refresh_pending {
            s.hist_refresh_pending = true;
            let _ = s
                .hist_tx
                .send((s.hist_gen, s.hist_path.clone(), Some(s.hist_max_id)));
        }
    });
}

/// Puts newly arrived events on top, keeping the selected event selected and,
/// if the user has scrolled down, the same rows in view.
fn on_hist_newer(msg: HistMsg) {
    let r = with_state(|s| {
        if msg.generation != s.hist_gen {
            return None;
        }
        s.hist_refresh_pending = false;
        if msg.error.is_some() {
            return None;
        }
        if let Some(m) = msg.events.iter().map(|e| e.record_id).max() {
            s.hist_max_id = s.hist_max_id.max(m);
        }
        let mut rows: Vec<HistRow> = msg.events.iter().map(hist_row).collect();
        let added_visible = rows
            .iter()
            .filter(|r| s.hist_filter.is_empty() || r.search.contains(s.hist_filter.as_str()))
            .count();
        if !rows.is_empty() {
            rows.append(&mut s.hist);
            s.hist = rows;
            let f = &s.hist_filter;
            s.hist_visible = (0..s.hist.len())
                .filter(|&i| f.is_empty() || s.hist[i].search.contains(f.as_str()))
                .collect();
        }
        s.hist_status = format!(
            "{}, refreshed at {} (every {} s)",
            hist_label(s),
            clock(),
            REFRESH_EVERY_MS / 1000
        );
        Some((s.hist_lv, s.hist_visible.len(), added_visible))
    })
    .flatten();
    let Some((lv, n, added)) = r else { return };
    if added > 0 {
        // SAFETY: `lv` is our history ListView; `item` and `rc` are locals that
        // outlive each synchronous SendMessageW that uses them.
        unsafe {
            let sel = SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0;
            let top = SendMessageW(lv, LVM_GETTOPINDEX, None, None).0;
            SendMessageW(
                lv,
                LVM_SETITEMCOUNT,
                Some(WPARAM(n)),
                Some(LPARAM(LVSICF_NOSCROLL as isize)),
            );
            if sel >= 0 {
                let mut item = LVITEMW {
                    stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                    ..Default::default()
                };
                item.state = item.stateMask;
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(sel as usize + added)),
                    Some(LPARAM(&raw const item as isize)),
                );
            }
            if top > 0 {
                // Scrolled down: shift the view so the same rows stay put.
                let mut rc = RECT {
                    left: LVIR_BOUNDS as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_GETITEMRECT,
                    Some(WPARAM(0)),
                    Some(LPARAM(&raw mut rc as isize)),
                );
                let dy = (rc.bottom - rc.top) * added as i32;
                SendMessageW(lv, LVM_SCROLL, Some(WPARAM(0)), Some(LPARAM(dy as isize)));
            }
            let _ = InvalidateRect(Some(lv), None, false);
        }
        fill_last_column(lv);
    }
    refresh_status();
}

fn on_hist(msg: HistMsg) {
    if msg.newer {
        on_hist_newer(msg);
        return;
    }
    let r = with_state(|s| {
        if msg.generation != s.hist_gen {
            return None; // stale page from an earlier selection
        }
        if let Some(e) = &msg.error {
            // Keep refreshing: History may get enabled while we are open.
            s.hist_done = true;
            s.hist_status = format!("History: {e}");
            return Some((s.hist_lv, s.hist_visible.len()));
        }
        if s.hist_first.is_none() {
            s.hist_first = Some(msg.elapsed);
        }
        if msg.done {
            s.hist_done = true;
        }
        for e in msg.events {
            s.hist_max_id = s.hist_max_id.max(e.record_id);
            let row = hist_row(&e);
            if s.hist_filter.is_empty() || row.search.contains(s.hist_filter.as_str()) {
                s.hist_visible.push(s.hist.len());
            }
            s.hist.push(row);
        }
        let first = ms(s.hist_first.unwrap_or_default());
        s.hist_status = if msg.done {
            format!(
                "{}, first page {}, all {}",
                hist_label(s),
                first,
                ms(msg.elapsed)
            )
        } else {
            format!("{} so far, first page {}, loading…", hist_label(s), first)
        };
        Some((s.hist_lv, s.hist_visible.len()))
    })
    .flatten();
    if let Some((lv, n)) = r {
        // SAFETY: LVM_SETITEMCOUNT takes only integers.
        unsafe {
            // Keep scroll position and selection while rows stream in.
            SendMessageW(
                lv,
                LVM_SETITEMCOUNT,
                Some(WPARAM(n)),
                Some(LPARAM((LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize)),
            );
        }
        refresh_status();
    }
}

fn on_command(hwnd: HWND, id: u16, code: u16) {
    if id as usize == ID_FILTER && code == EN_CHANGE as u16 {
        let Some(filter) = with_state(|s| s.filter) else {
            return;
        };
        let mut buf = [0u16; 256];
        // SAFETY: the binding passes `buf`'s length, so the control can't write past
        // it; the count it returns is bounds-checked by the slice below.
        let n = unsafe { GetWindowTextW(filter, &mut buf) } as usize;
        let text = String::from_utf16_lossy(&buf[..n]).trim().to_lowercase();
        with_state(|s| s.hist_filter = text);
        apply_hist_filter();
        return;
    }
    let action = match id {
        IDM_RUN => Action::Run,
        IDM_END => Action::End,
        IDM_ENABLE => Action::Enable,
        IDM_DISABLE => Action::Disable,
        IDM_DELETE => Action::Delete,
        IDM_REFRESH => {
            reload();
            return;
        }
        IDM_CREATE => {
            with_state(|s| {
                s.tasks_status = "Opening Create Task…".into();
                let _ = s.cmd_tx.send(Cmd::NewSpec(s.folder.clone()));
            });
            refresh_status();
            return;
        }
        IDM_PROPERTIES => {
            if let Some(path) = selected_path() {
                with_state(|s| {
                    s.tasks_status = format!("Opening {}…", tasks::split_path(&path).1);
                    let _ = s.cmd_tx.send(Cmd::Load(path));
                });
                refresh_status();
            }
            return;
        }
        IDM_IMPORT => {
            if let Some(file) = pick_xml(hwnd, None) {
                with_state(|s| {
                    s.tasks_status = "Importing…".into();
                    let _ = s.cmd_tx.send(Cmd::Import(s.folder.clone(), file));
                });
                refresh_status();
            }
            return;
        }
        IDM_EXPORT => {
            if let Some(path) = selected_path()
                && let Some(file) = pick_xml(hwnd, Some(tasks::split_path(&path).1))
            {
                with_state(|s| {
                    s.tasks_status = format!("Exporting {}…", tasks::split_path(&path).1);
                    let _ = s.cmd_tx.send(Cmd::Export(path, file));
                });
                refresh_status();
            }
            return;
        }
        IDM_EXIT => {
            // SAFETY: `hwnd` is our main window, destroyed once from its own thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        }
        _ => return,
    };
    let Some(path) = selected_path() else { return };
    if action == Action::Delete {
        let text = wide(&format!(
            "Delete the task \"{path}\"?\n\nThis cannot be undone."
        ));
        // SAFETY: `text` is a NUL-terminated UTF-16 buffer that outlives this modal call.
        let answer = unsafe {
            MessageBoxW(
                Some(hwnd),
                PCWSTR(text.as_ptr()),
                w!("Delete task"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if answer != IDYES {
            return;
        }
    }
    with_state(|s| {
        s.tasks_status = format!("{}: {}…", tasks::split_path(&path).1, action.label());
        let _ = s.cmd_tx.send(Cmd::Act(path, action));
    });
    refresh_status();
}

fn on_spec(msg: SpecMsg) {
    let Some((hwnd, tx, font)) = with_state(|s| {
        s.tasks_status.clear();
        (s.main, s.cmd_tx.clone(), s.font)
    }) else {
        return;
    };
    refresh_status();
    match msg.spec {
        Ok(spec) => {
            let save: dialog::SaveSender = Box::new(move |spec| {
                let _ = tx.send(Cmd::Save(spec));
            });
            dialog::open(hwnd, spec, save, font);
        }
        Err(e) => {
            let hint = if e.to_lowercase().contains("access") {
                "\n\nTry running as administrator."
            } else {
                ""
            };
            let text = wide(&format!("Could not {} the task:\n{e}{hint}", msg.verb));
            // SAFETY: `text` is a NUL-terminated UTF-16 buffer that outlives this modal call.
            unsafe {
                MessageBoxW(
                    Some(hwnd),
                    PCWSTR(text.as_ptr()),
                    w!("Task Scheduler"),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }
}

fn on_saved(msg: SavedMsg) {
    dialog::on_saved(&msg.0);
    if let Ok(saved) = &msg.0 {
        with_state(|s| {
            s.tasks_status = format!("Saved {}", saved.path);
            s.status_until = Some(Instant::now() + Duration::from_secs(3));
            // Force a full reload so a new task (or folder) shows up right away.
            s.reload_pending = false;
        });
        refresh_status();
        reload();
    }
}

fn on_exported(msg: ExportedMsg) {
    match msg.0 {
        Ok((path, file)) => {
            with_state(|s| {
                s.tasks_status = format!(
                    "Exported {} to {}",
                    tasks::split_path(&path).1,
                    file.display()
                );
            });
            refresh_status();
        }
        Err(e) => {
            let Some(hwnd) = with_state(|s| {
                s.tasks_status.clear();
                s.main
            }) else {
                return;
            };
            refresh_status();
            let text = wide(&format!("Could not export the task:\n{e}"));
            // SAFETY: `text` is a NUL-terminated UTF-16 buffer that outlives this modal call.
            unsafe {
                MessageBoxW(
                    Some(hwnd),
                    PCWSTR(text.as_ptr()),
                    w!("Task Scheduler"),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }
}

/// The standard Open dialog for a task XML file, or with `save_as` (the
/// suggested file name, without `.xml`) the Save As dialog.
fn pick_xml(hwnd: HWND, save_as: Option<&str>) -> Option<PathBuf> {
    let mut file = [0u16; 1024];
    if let Some(name) = save_as {
        // Leave room for ".xml" and the terminating NUL.
        let units: Vec<u16> = name.encode_utf16().take(file.len() - 8).collect();
        file[..units.len()].copy_from_slice(&units);
    }
    let filter = wide("XML files (*.xml)\0*.xml\0All files (*.*)\0*.*\0");
    let ext = wide("xml");
    let start_dir = documents_dir();
    let title = wide(if save_as.is_some() {
        "Export Task"
    } else {
        "Import Task"
    });
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrDefExt: PCWSTR(ext.as_ptr()),
        // Windows prefers the folder last used in this dialog; this is only
        // the first-time default (otherwise Save As starts in the current
        // directory, often System32).
        lpstrInitialDir: start_dir
            .as_ref()
            .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_PATHMUSTEXIST
            | if save_as.is_some() {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    // SAFETY: `ofn` points at `file`, `filter`, `ext`, `start_dir` and `title`, locals that
    // outlive this modal call; `filter` ends in a double NUL and nMaxFile is
    // `file`'s length, so the dialog can't write past it.
    let ok = unsafe {
        if save_as.is_some() {
            GetSaveFileNameW(&raw mut ofn)
        } else {
            GetOpenFileNameW(&raw mut ofn)
        }
    };
    if !ok.as_bool() {
        return None;
    }
    let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(PathBuf::from(String::from_utf16_lossy(&file[..n])))
}

/// The user's Documents folder, NUL-terminated UTF-16.
fn documents_dir() -> Option<Vec<u16>> {
    // SAFETY: the GUID is a static; on success Windows hands us a
    // NUL-terminated string that we copy and then free exactly once with
    // CoTaskMemFree, as the API requires.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Documents, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0.cast_const().cast()));
        s.map(|s| wide(&s))
    }
}

fn reload() {
    with_state(|s| {
        if !s.reload_pending {
            s.reload_pending = true;
            let _ = s.cmd_tx.send(Cmd::Reload);
        }
    });
}

/// Handles WM_NOTIFY from our child controls.
///
/// # Safety
///
/// `lparam` must be the `lparam` of a WM_NOTIFY that Windows delivered to our
/// window procedure: a valid pointer to an `NMHDR` that heads the notification
/// struct matching its `idFrom` / `code`, live and exclusively ours until we
/// return.
unsafe fn on_notify(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    // SAFETY: the caller guarantees `lparam` points at a live NMHDR.
    let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
    match (hdr.idFrom, hdr.code) {
        (ID_TASKS | ID_HIST, LVN_GETDISPINFOW) => {
            // SAFETY: our two ListViews send LVN_GETDISPINFOW with an
            // NMLVDISPINFOW (which starts with the NMHDR above) that we may
            // write to until we return. `hdr` is not used after this point.
            let di = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
            if (di.item.mask & LVIF_TEXT).0 != 0 {
                let (row, col) = (di.item.iItem as usize, di.item.iSubItem as usize);
                let id_from = di.hdr.idFrom;
                let ptr = with_state(|s| match id_from {
                    ID_TASKS => s
                        .visible
                        .get(row)
                        .and_then(|&r| s.cells.get(r)?.get(col))
                        .map(|v| v.as_ptr()),
                    _ => s
                        .hist_visible
                        .get(row)
                        .and_then(|&r| s.hist.get(r)?.cols.get(col))
                        .map(|v| v.as_ptr()),
                })
                .flatten();
                // The ListView copies the text before this message returns,
                // and nothing can change our row storage in between (we are
                // on the UI thread and make no calls back into Windows), so
                // pointing into it is sound. The ListView never writes
                // through pszText for LVN_GETDISPINFOW.
                if let Some(p) = ptr {
                    di.item.pszText = PWSTR(p.cast_mut());
                }
            }
        }
        (ID_TASKS, LVN_ITEMCHANGED) => {
            // SAFETY: the task ListView sends LVN_ITEMCHANGED with an
            // NMLISTVIEW, live until we return; we only read it.
            let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
            let selected =
                (nm.uNewState & LVIS_SELECTED.0) != 0 && (nm.uOldState & LVIS_SELECTED.0) == 0;
            if selected && nm.iItem >= 0 {
                let path = with_state(|s| {
                    s.visible
                        .get(nm.iItem as usize)
                        .and_then(|&r| s.rows.get(r))
                        .map(|row| row.path.clone())
                })
                .flatten();
                if path.is_some() {
                    request_history(path);
                }
            }
        }
        (ID_TASKS, NM_RCLICK) => {
            if selected_path().is_some() {
                let mut pt = POINT::default();
                // SAFETY: `pt` is a writable local.
                let _ = unsafe { GetCursorPos(&raw mut pt) };
                let menu = action_menu();
                // SAFETY: `menu` is the popup we just created and `hwnd` is
                // our live main window; no pointers are passed.
                let _ = unsafe {
                    TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None)
                };
                // SAFETY: `menu` is ours, not attached to any window, and not
                // used after this.
                let _ = unsafe { DestroyMenu(menu) };
            }
        }
        (ID_TASKS, NM_DBLCLK) => {
            // Double-click opens Properties, like taskschd.msc.
            // SAFETY: `hwnd` is our main window; WM_COMMAND carries only integers.
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_COMMAND,
                    Some(WPARAM(IDM_PROPERTIES as usize)),
                    Some(LPARAM(0)),
                );
            }
        }
        (ID_TREE, TVN_SELCHANGEDW) => {
            // SAFETY: the TreeView sends TVN_SELCHANGEDW with an
            // NMTREEVIEWW, live until we return; we only read it.
            let nm = unsafe { &*(lparam.0 as *const NMTREEVIEWW) };
            let idx = nm.itemNew.lParam.0 as usize;
            let changed = with_state(|s| match s.folders.get(idx) {
                Some(f) if *f != s.folder => {
                    s.folder = f.clone();
                    true
                }
                _ => false,
            })
            .unwrap_or(false);
            if changed {
                rebuild_visible(None);
                request_history(None);
            }
        }
        _ => {}
    }
    LRESULT(0)
}

/// The pane that had the focus when the main window was last deactivated.
static LAST_FOCUS: AtomicIsize = AtomicIsize::new(0);

/// Gives the focus back to the pane that last had it, or the folder tree.
fn focus_pane(hwnd: HWND) {
    let last = HWND(LAST_FOCUS.load(Ordering::Relaxed) as *mut _);
    // SAFETY: plain window queries and SetFocus on our own child windows.
    unsafe {
        let target = if IsChild(hwnd, last).as_bool() && IsWindowVisible(last).as_bool() {
            last
        } else {
            // Not through `with_state`: this runs inside other handlers.
            GetDlgItem(Some(hwnd), ID_TREE as i32).unwrap_or_default()
        };
        if !target.is_invalid() {
            let _ = SetFocus(Some(target));
        }
    }
}

/// Main window procedure.
///
/// # Safety
///
/// Only Windows may call this, with the arguments of a message for our main
/// window, as registered in `run`. A panic here aborts the process (Rust
/// does not unwind out of `extern "system"`), so handlers must not rely on
/// unwinding to restore state.
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            layout(hwnd);
            LRESULT(0)
        }
        // SAFETY: Windows delivers WM_NOTIFY with `lparam` pointing at the
        // sending control's NMHDR-headed struct, which is what on_notify needs.
        WM_NOTIFY => unsafe { on_notify(hwnd, lparam) },
        WM_COMMAND => {
            on_command(
                hwnd,
                (wparam.0 & 0xFFFF) as u16,
                ((wparam.0 >> 16) & 0xFFFF) as u16,
            );
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_REFRESH => {
            reload();
            refresh_history();
            LRESULT(0)
        }
        WM_APP_INBOX => {
            drain_inbox();
            LRESULT(0)
        }
        // Keep the keyboard focus on a pane, never on the main window
        // itself: with the focus there, Alt+F / Alt+A don't open the menus
        // and arrow keys do nothing (at start and after a dialog closes).
        // A minimized window keeps Windows' own handling.
        WM_ACTIVATE if wparam.0 >> 16 == 0 => {
            // SAFETY: plain focus queries and calls on our own windows.
            unsafe {
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    let f = GetFocus();
                    if IsChild(hwnd, f).as_bool() {
                        LAST_FOCUS.store(f.0 as isize, Ordering::Relaxed);
                    }
                } else {
                    focus_pane(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            focus_pane(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: no arguments besides the exit code.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: forwards the exact arguments Windows gave us.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
