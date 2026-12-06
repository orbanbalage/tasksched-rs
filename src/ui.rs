//! Win32 UI: folder tree on the left; task list, History filter and History
//! list on the right; status bar at the bottom.
//!
//! Both lists are virtual (`LVS_OWNERDATA`): the ListView only asks for the
//! rows it is drawing, so 100,000 history rows draw as fast as 10. All COM and
//! event-log work runs on worker threads and comes back as posted messages, so
//! the UI thread never waits on the Task Scheduler service or the event log.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, HBRUSH, HFONT, InvalidateRect, UpdateWindow,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, VK_CONTROL, VK_DELETE, VK_F5, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

use crate::definition::{self, TaskSpec};
use crate::dialog;
use crate::history::{self, HistEvent};
use crate::tasks::{self, Action, TaskList, TaskRow};
use crate::util::wide;

const WM_APP_TASKS: u32 = WM_APP + 1;
const WM_APP_HIST: u32 = WM_APP + 2;
const WM_APP_ACTION: u32 = WM_APP + 3;
const WM_APP_SPEC: u32 = WM_APP + 4;
const WM_APP_SAVED: u32 = WM_APP + 5;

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
}

struct SpecMsg(Result<TaskSpec, String>);
struct SavedMsg(Result<String, String>);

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

/// Hand a boxed message to the UI thread; frees it if the window is gone.
fn post<T>(hwnd: isize, msg: u32, payload: Box<T>) {
    let ptr = Box::into_raw(payload);
    let ok = unsafe { PostMessageW(Some(HWND(hwnd as _)), msg, WPARAM(0), LPARAM(ptr as isize)) };
    if ok.is_err() {
        drop(unsafe { Box::from_raw(ptr) });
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

pub fn run(start: Instant) {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES | ICC_TREEVIEW_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("TaskSchedMain");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
            lpszClassName: class,
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as _),
            ..Default::default()
        };
        RegisterClassExW(&wc);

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
                hist_status: String::new(),
            })
        });
        layout(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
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
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if let Some(d) = dialog::current() {
                if IsDialogMessageW(d, &msg).as_bool() {
                    continue;
                }
            } else if msg.message == WM_KEYDOWN && handle_key(hwnd, msg.wParam.0 as u16) {
                continue;
            }
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Global shortcuts: F5 refresh anywhere; Enter runs and Delete deletes the
/// selected task while the task list has focus.
fn handle_key(hwnd: HWND, vk: u16) -> bool {
    let tasks_lv = with_state(|s| s.tasks_lv).unwrap_or_default();
    let focus_on_tasks = unsafe { GetFocus() } == tasks_lv;
    let cmd = match vk {
        v if v == VK_F5.0 => IDM_REFRESH,
        v if v == u16::from(b'N') && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 => IDM_CREATE,
        v if v == VK_RETURN.0 && focus_on_tasks => IDM_RUN,
        v if v == VK_DELETE.0 && focus_on_tasks => IDM_DELETE,
        _ => return false,
    };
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

unsafe fn build_menu() -> HMENU {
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

unsafe fn action_menu() -> HMENU {
    unsafe {
        let m = CreatePopupMenu().unwrap_or_default();
        let _ = AppendMenuW(
            m,
            MF_STRING,
            IDM_CREATE as usize,
            w!("&Create Task…\tCtrl+N"),
        );
        let _ = AppendMenuW(m, MF_STRING, IDM_PROPERTIES as usize, w!("&Properties…"));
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
    unsafe {
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        if SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            CreateFontIndirectW(&ncm.lfMessageFont)
        } else {
            HFONT::default()
        }
    }
}

/// Owns the Task Scheduler connection. Every COM call happens here.
fn service_worker(hwnd: isize, rx: Receiver<Cmd>) {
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
                post(hwnd, WM_APP_TASKS, Box::new(TasksMsg(r)));
            }
            Cmd::NewSpec(folder) => {
                let r = match &svc {
                    Some(s) => Ok(definition::new_spec(s, &folder)),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(hwnd, WM_APP_SPEC, Box::new(SpecMsg(r)));
            }
            Cmd::Load(path) => {
                let r = match &svc {
                    Some(s) => definition::load(s, &path).map_err(|e| e.message().to_string()),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(hwnd, WM_APP_SPEC, Box::new(SpecMsg(r)));
            }
            Cmd::Save(spec) => {
                let r = match &svc {
                    Some(s) => definition::save(s, &spec).map_err(|e| e.message().to_string()),
                    None => Err("Could not connect to the Task Scheduler service".to_string()),
                };
                post(hwnd, WM_APP_SAVED, Box::new(SavedMsg(r)));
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
                    WM_APP_ACTION,
                    Box::new(ActionMsg {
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
                WM_APP_HIST,
                Box::new(HistMsg {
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
                WM_APP_HIST,
                Box::new(HistMsg {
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
                WM_APP_HIST,
                Box::new(HistMsg {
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

unsafe fn make_list(parent: HWND, id: usize, cols: &[(&str, i32)]) -> HWND {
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
                Some(LPARAM(&col as *const _ as isize)),
            );
        }
        lv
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
    unsafe {
        SendMessageW(status, WM_SIZE, None, None);
        let mut rc = RECT::default();
        let mut src = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let _ = GetWindowRect(status, &mut src);
        let scale = GetDpiForWindow(hwnd).max(96) as i32;
        let px = |v: i32| v * scale / 96;
        let h = (rc.bottom - (src.bottom - src.top)).max(0);
        let gap = px(4);
        let x = split_x.min(rc.right / 2);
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
    }
}

fn refresh_status() {
    let Some((status, text)) = with_state(|s| {
        (
            s.status,
            format!("{}    |    {}", s.tasks_status, s.hist_status),
        )
    }) else {
        return;
    };
    let w = wide(&text);
    unsafe {
        let _ = SetWindowTextW(status, PCWSTR(w.as_ptr()));
    }
}

fn selected_path() -> Option<String> {
    let lv = with_state(|s| s.tasks_lv)?;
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
    with_state(|s| s.visible.get(i as usize).map(|&r| s.rows[r].path.clone())).flatten()
}

fn select_task_row(lv: HWND, index: Option<usize>) {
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
                    Some(LPARAM(&item as *const _ as isize)),
                );
                SendMessageW(lv, LVM_ENSUREVISIBLE, Some(WPARAM(i)), Some(LPARAM(0)));
            }
            None => {
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(usize::MAX)),
                    Some(LPARAM(&item as *const _ as isize)),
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
    let current = unsafe {
        SendMessageW(
            lv,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
    }
    .0;
    unsafe {
        SendMessageW(
            lv,
            LVM_SETITEMCOUNT,
            Some(WPARAM(n)),
            Some(LPARAM((LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize)),
        );
        let _ = InvalidateRect(Some(lv), None, false);
    }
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
                    Some(LPARAM(&ins as *const _ as isize)),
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
    unsafe {
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(0)), Some(LPARAM(0)));
    }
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
    unsafe {
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(n)), Some(LPARAM(0)));
        let _ = InvalidateRect(Some(lv), None, false);
    }
    refresh_status();
}

fn on_tasks(msg: TasksMsg) {
    let keep = selected_path();
    let rebuild_tree = with_state(|s| {
        s.reload_pending = false;
        match msg.0 {
            Ok(list) => {
                let ui_time = s.start.elapsed();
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
                s.tasks_status = if s.first_load {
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
    let keep = selected_path().or(Some(msg.path.clone()));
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
        let parent = unsafe { GetParent(lv) }.unwrap_or_default();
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
                    Some(LPARAM(&item as *const _ as isize)),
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
                    Some(LPARAM(&mut rc as *mut _ as isize)),
                );
                let dy = (rc.bottom - rc.top) * added as i32;
                SendMessageW(lv, LVM_SCROLL, Some(WPARAM(0)), Some(LPARAM(dy as isize)));
            }
            let _ = InvalidateRect(Some(lv), None, false);
        }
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
        IDM_EXIT => {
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

fn on_spec(hwnd: HWND, msg: SpecMsg) {
    match msg.0 {
        Ok(spec) => {
            let Some((tx, font)) = with_state(|s| {
                s.tasks_status.clear();
                (s.cmd_tx.clone(), s.font)
            }) else {
                return;
            };
            refresh_status();
            dialog::open(
                hwnd,
                spec,
                Box::new(move |spec| {
                    let _ = tx.send(Cmd::Save(spec));
                }),
                font,
            );
        }
        Err(e) => {
            let hint = if e.to_lowercase().contains("access") {
                "\n\nTry running as administrator."
            } else {
                ""
            };
            let text = wide(&format!("Could not open the task:\n{e}{hint}"));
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
    if let Ok(path) = &msg.0 {
        with_state(|s| s.tasks_status = format!("Saved {path}"));
        refresh_status();
        // Force a full reload so a new task (or folder) shows up right away.
        with_state(|s| s.reload_pending = false);
        reload();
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

unsafe fn on_notify(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    unsafe {
        let hdr = &*(lparam.0 as *const NMHDR);
        match (hdr.idFrom, hdr.code) {
            (ID_TASKS | ID_HIST, LVN_GETDISPINFOW) => {
                let di = &mut *(lparam.0 as *mut NMLVDISPINFOW);
                if (di.item.mask & LVIF_TEXT).0 != 0 {
                    let (row, col) = (di.item.iItem as usize, di.item.iSubItem as usize);
                    let ptr = with_state(|s| match hdr.idFrom {
                        ID_TASKS => s
                            .visible
                            .get(row)
                            .and_then(|&r| s.cells[r].get(col))
                            .map(|v| v.as_ptr()),
                        _ => s
                            .hist_visible
                            .get(row)
                            .and_then(|&r| s.hist[r].cols.get(col))
                            .map(|v| v.as_ptr()),
                    })
                    .flatten();
                    // The ListView copies the text right away, so pointing
                    // into our row storage is safe.
                    if let Some(p) = ptr {
                        di.item.pszText = PWSTR(p as *mut u16);
                    }
                }
            }
            (ID_TASKS, LVN_ITEMCHANGED) => {
                let nm = &*(lparam.0 as *const NMLISTVIEW);
                let selected =
                    (nm.uNewState & LVIS_SELECTED.0) != 0 && (nm.uOldState & LVIS_SELECTED.0) == 0;
                if selected && nm.iItem >= 0 {
                    let path = with_state(|s| {
                        s.visible
                            .get(nm.iItem as usize)
                            .map(|&r| s.rows[r].path.clone())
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
                    let _ = GetCursorPos(&mut pt);
                    let menu = action_menu();
                    let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None);
                    let _ = DestroyMenu(menu);
                }
            }
            (ID_TASKS, NM_DBLCLK) => {
                // Double-click opens Properties, like taskschd.msc.
                SendMessageW(
                    hwnd,
                    WM_COMMAND,
                    Some(WPARAM(IDM_PROPERTIES as usize)),
                    Some(LPARAM(0)),
                );
            }
            (ID_TREE, TVN_SELCHANGEDW) => {
                let nm = &*(lparam.0 as *const NMTREEVIEWW);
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
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                layout(hwnd);
                LRESULT(0)
            }
            WM_NOTIFY => on_notify(hwnd, lparam),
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
            WM_APP_TASKS => {
                on_tasks(*Box::from_raw(lparam.0 as *mut TasksMsg));
                LRESULT(0)
            }
            WM_APP_ACTION => {
                on_action(*Box::from_raw(lparam.0 as *mut ActionMsg));
                LRESULT(0)
            }
            WM_APP_SPEC => {
                on_spec(hwnd, *Box::from_raw(lparam.0 as *mut SpecMsg));
                LRESULT(0)
            }
            WM_APP_SAVED => {
                on_saved(*Box::from_raw(lparam.0 as *mut SavedMsg));
                LRESULT(0)
            }
            WM_APP_HIST => {
                on_hist(*Box::from_raw(lparam.0 as *mut HistMsg));
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
