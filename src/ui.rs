//! Win32 UI: task list on top, history below, status bar at the bottom.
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
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH, UpdateWindow};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

use crate::history::{self, HistEvent};
use crate::tasks::{self, TaskList};
use crate::util::wide;

const WM_APP_TASKS: u32 = WM_APP + 1;
const WM_APP_HIST: u32 = WM_APP + 2;
const ID_TASKS: usize = 101;
const ID_HIST: usize = 102;
const ID_STATUS: usize = 103;

/// Bumped on every new history request; workers drop stale work by comparing.
static HIST_GEN: AtomicU64 = AtomicU64::new(0);

struct TasksMsg(Result<TaskList, String>);
struct HistMsg {
    generation: u64,
    events: Vec<HistEvent>,
    done: bool,
    elapsed: Duration,
    error: Option<String>,
}

struct State {
    start: Instant,
    tasks_lv: HWND,
    hist_lv: HWND,
    status: HWND,
    tasks: Vec<[Vec<u16>; 6]>,
    paths: Vec<String>,
    hist: Vec<[Vec<u16>; 4]>,
    hist_gen: u64,
    hist_label: String,
    hist_first: Option<Duration>,
    tx: Sender<(u64, Option<String>)>,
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

pub fn run(start: Instant) {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES,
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
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("Task Scheduler (fast prototype, read-only)"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1200,
            800,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW failed");

        let scale = GetDpiForWindow(hwnd).max(96) as i32;
        let px = |v: i32| v * scale / 96;

        let tasks_lv = make_list(
            hwnd,
            ID_TASKS,
            &[
                ("Name", px(260)),
                ("Folder", px(260)),
                ("Status", px(80)),
                ("Last Run Time", px(150)),
                ("Last Run Result", px(220)),
                ("Next Run Time", px(150)),
            ],
        );
        let hist_lv = make_list(
            hwnd,
            ID_HIST,
            &[
                ("Date and Time", px(160)),
                ("Event ID", px(70)),
                ("Level", px(90)),
                ("Task Category", px(300)),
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

        let (tx, rx) = channel();
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                start,
                tasks_lv,
                hist_lv,
                status,
                tasks: Vec::new(),
                paths: Vec::new(),
                hist: Vec::new(),
                hist_gen: 0,
                hist_label: String::new(),
                hist_first: None,
                tx,
                tasks_status: "Loading tasks…".into(),
                hist_status: String::new(),
            })
        });
        layout(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        let first_window = start.elapsed();
        with_state(|s| s.tasks_status = format!("Window in {}. Loading tasks…", ms(first_window)));

        // Workers: one for the task list, one long-lived for history queries.
        let h = hwnd.0 as isize;
        std::thread::spawn(move || {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let r = tasks::list_all().map_err(|e| e.to_string());
            post(h, WM_APP_TASKS, Box::new(TasksMsg(r)));
        });
        std::thread::spawn(move || history_worker(h, rx));
        request_history(None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn history_worker(hwnd: isize, rx: Receiver<(u64, Option<String>)>) {
    while let Ok(mut req) = rx.recv() {
        // Only the newest request matters (the user may click quickly).
        while let Ok(r) = rx.try_recv() {
            req = r;
        }
        let (generation, path) = req;
        if HIST_GEN.load(Ordering::Relaxed) != generation {
            continue;
        }
        let t = Instant::now();
        let res = history::query(path.as_deref(), |events, done| {
            if HIST_GEN.load(Ordering::Relaxed) != generation {
                return false;
            }
            post(
                hwnd,
                WM_APP_HIST,
                Box::new(HistMsg {
                    generation,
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
    let Some((tasks_lv, hist_lv, status)) = with_state(|s| (s.tasks_lv, s.hist_lv, s.status))
    else {
        return;
    };
    unsafe {
        SendMessageW(status, WM_SIZE, None, None);
        let mut rc = RECT::default();
        let mut src = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let _ = GetWindowRect(status, &mut src);
        let h = (rc.bottom - (src.bottom - src.top)).max(0);
        let top = h * 45 / 100;
        let _ = MoveWindow(tasks_lv, 0, 0, rc.right, top, true);
        let _ = MoveWindow(hist_lv, 0, top + 4, rc.right, (h - top - 4).max(0), true);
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

fn request_history(path: Option<String>) {
    let generation = HIST_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let Some(lv) = with_state(|s| {
        s.hist.clear();
        s.hist_gen = generation;
        s.hist_first = None;
        s.hist_label = path.clone().unwrap_or_else(|| "all tasks".into());
        s.hist_status = format!("History ({}): loading…", s.hist_label);
        let _ = s.tx.send((generation, path));
        s.hist_lv
    }) else {
        return;
    };
    unsafe {
        SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    refresh_status();
}

fn on_tasks(msg: TasksMsg) {
    let lv_n = with_state(|s| {
        match msg.0 {
            Ok(list) => {
                let ui_time = s.start.elapsed();
                s.tasks_status = format!(
                    "{} tasks in {} folders: scan {} (connect {}), on screen at {}",
                    list.rows.len(),
                    list.folders,
                    ms(list.total_time),
                    ms(list.connect_time),
                    ms(ui_time)
                );
                s.paths = list.rows.iter().map(|r| r.path.clone()).collect();
                s.tasks = list
                    .rows
                    .into_iter()
                    .map(|r| {
                        [
                            wide(&r.name),
                            wide(&r.folder),
                            wide(r.state),
                            wide(&r.last_run),
                            wide(&r.last_result),
                            wide(&r.next_run),
                        ]
                    })
                    .collect();
            }
            Err(e) => s.tasks_status = format!("Could not read tasks: {e}"),
        }
        (s.tasks_lv, s.tasks.len())
    });
    if let Some((lv, n)) = lv_n {
        unsafe {
            SendMessageW(lv, LVM_SETITEMCOUNT, Some(WPARAM(n)), Some(LPARAM(0)));
        }
    }
    refresh_status();
}

fn on_hist(msg: HistMsg) {
    let r = with_state(|s| {
        if msg.generation != s.hist_gen {
            return None; // stale page from an earlier selection
        }
        if let Some(e) = &msg.error {
            s.hist_status = format!("History ({}): {e}", s.hist_label);
            return Some((s.hist_lv, s.hist.len()));
        }
        if s.hist_first.is_none() {
            s.hist_first = Some(msg.elapsed);
        }
        s.hist.extend(msg.events.into_iter().map(|e| {
            let what = if e.what.is_empty() {
                String::new()
            } else {
                e.what.to_string()
            };
            [
                wide(&e.time),
                wide(&e.id.to_string()),
                wide(e.level),
                wide(&what),
            ]
        }));
        let first = ms(s.hist_first.unwrap_or_default());
        s.hist_status = if msg.done {
            format!(
                "History ({}): {} events, first page {}, all {}",
                s.hist_label,
                s.hist.len(),
                first,
                ms(msg.elapsed)
            )
        } else {
            format!(
                "History ({}): {} events so far, first page {}, loading…",
                s.hist_label,
                s.hist.len(),
                first
            )
        };
        Some((s.hist_lv, s.hist.len()))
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

unsafe fn on_notify(lparam: LPARAM) -> LRESULT {
    unsafe {
        let hdr = &*(lparam.0 as *const NMHDR);
        if hdr.code == LVN_GETDISPINFOW {
            let di = &mut *(lparam.0 as *mut NMLVDISPINFOW);
            if (di.item.mask & LVIF_TEXT).0 != 0 {
                let (row, col) = (di.item.iItem as usize, di.item.iSubItem as usize);
                let ptr = with_state(|s| match hdr.idFrom {
                    ID_TASKS => s
                        .tasks
                        .get(row)
                        .and_then(|r| r.get(col))
                        .map(|v| v.as_ptr()),
                    ID_HIST => s.hist.get(row).and_then(|r| r.get(col)).map(|v| v.as_ptr()),
                    _ => None,
                })
                .flatten();
                // The ListView copies the text right away, so pointing into
                // our row storage is safe.
                if let Some(p) = ptr {
                    di.item.pszText = PWSTR(p as *mut u16);
                }
            }
        } else if hdr.code == LVN_ITEMCHANGED && hdr.idFrom == ID_TASKS {
            let nm = &*(lparam.0 as *const NMLISTVIEW);
            let selected =
                (nm.uNewState & LVIS_SELECTED.0) != 0 && (nm.uOldState & LVIS_SELECTED.0) == 0;
            if selected
                && nm.iItem >= 0
                && let Some(path) =
                    with_state(|s| s.paths.get(nm.iItem as usize).cloned()).flatten()
            {
                request_history(Some(path));
            }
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
            WM_NOTIFY => on_notify(lparam),
            WM_APP_TASKS => {
                on_tasks(*Box::from_raw(lparam.0 as *mut TasksMsg));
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
