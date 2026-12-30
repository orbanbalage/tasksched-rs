//! What the UI test does, screen by screen.

use std::path::PathBuf;
use std::process::{Child, Command, ExitCode};
use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app;
use crate::fixture::{self, CREATED, Fixture, IMPORTED, RUN_AS, TASK};
use crate::record::{Rec, diff_masked};
use crate::win::{self, Shot, Win};

const MAIN_CLASS: &str = "TaskSchedMain";
const DLG_CLASS: &str = "TaskSchedProps";
const PAGE_CLASS: &str = "TaskSchedPage";
const DIALOG_CLASS: &str = "#32770";
const MENU_CLASS: &str = "#32768";

// Control IDs from src/ui.rs and src/dialog.rs.
const ID_TASKS: i32 = 101;
const ID_HIST: i32 = 102;
const ID_STATUS: i32 = 103;
const ID_FILTER: i32 = 105;
const ID_TRIG_LIST: i32 = 310;
const ID_TRIG_DELETE: i32 = 311;
const ID_TRIG_KIND: i32 = 312;
const ID_TRIG_ADD: i32 = 313;
const ID_TRIG_UPDATE: i32 = 314;
const ID_ACT_LIST: i32 = 320;
const ID_ACT_DELETE: i32 = 321;
const ID_ACT_BROWSE: i32 = 322;
const ID_ACT_ADD: i32 = 323;
const ID_ACT_UPDATE: i32 = 324;
const ID_LIMIT: i32 = 330;
const ID_ACCOUNT: i32 = 340;
const ID_LOGON: i32 = 341;
const IDYES: i32 = 6;

type Res = Result<(), String>;

fn need<T>(v: Option<T>, what: &str) -> Result<T, String> {
    v.ok_or_else(|| what.to_string())
}

fn vk(c: char) -> VIRTUAL_KEY {
    VIRTUAL_KEY(c as u16)
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

struct Ctx {
    rec: Rec,
    fx: Fixture,
    pid: u32,
    main: HWND,
    tree: HWND,
    tasks: HWND,
    hist: HWND,
    filter: HWND,
    status: HWND,
    quick: bool,
}

pub fn main() -> ExitCode {
    let quick = std::env::args().any(|a| a == "--quick");
    fixture::com_init();
    let Ok(me) = std::env::current_exe() else {
        eprintln!("can't find my own path");
        return ExitCode::FAILURE;
    };
    let bin_dir = me.parent().map(PathBuf::from).unwrap_or_default();
    // target\release\ -> target\uitest\<time>\
    let dir = bin_dir
        .parent()
        .unwrap_or(&bin_dir)
        .join("uitest")
        .join(stamp());
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("can't create {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }

    // Build the app itself (cargo sets CARGO when it runs us).
    if let Ok(cargo) = std::env::var("CARGO") {
        println!("Building tasksched.exe…");
        let ok = Command::new(cargo)
            .args([
                "build",
                "--release",
                "--features",
                "uitest",
                "--bin",
                "tasksched",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("cargo build of tasksched failed");
            return ExitCode::FAILURE;
        }
    }
    let exe = bin_dir.join("tasksched.exe");
    if !exe.exists() {
        eprintln!("{} not found; run `cargo uitest`", exe.display());
        return ExitCode::FAILURE;
    }

    let fx = match Fixture::create() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("can't set up the test task: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut rec = Rec::new(dir.clone());
    rec.say(&format!(
        "Test task {} created. Screenshots go to {}",
        fx.task_path(),
        dir.display()
    ));

    let mut child = match Command::new(&exe).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("can't start {}: {e}", exe.display());
            return ExitCode::FAILURE;
        }
    };
    let pid = child.id();
    let header;
    let main = win::wait_for(secs(15), || {
        win::windows_of_class(pid, MAIN_CLASS)
            .first()
            .map(|w| w.hwnd)
    });
    match main {
        Some(main) => {
            let mut cx = attach(rec, fx, pid, main, quick);
            // SAFETY: plain query.
            let dpi = unsafe { GetDpiForWindow(cx.main) };
            header = format!(
                "Run {} with the display at {dpi} DPI ({}%).{}",
                stamp(),
                dpi * 100 / 96,
                if quick {
                    " Quick run (--quick): folder walk limited."
                } else {
                    ""
                }
            );
            run_all(&mut cx);
            finish(cx, &mut child, &header)
        }
        None => {
            rec.finding(
                "start",
                "app did not start",
                "no main window within 15 s",
                None,
            );
            let _ = child.kill();
            let _ = rec.write_report("The app window never appeared.");
            ExitCode::FAILURE
        }
    }
}

pub fn stamp() -> String {
    // SAFETY: no arguments.
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

fn attach(rec: Rec, fx: Fixture, pid: u32, main: HWND, quick: bool) -> Ctx {
    let kids = win::children(main);
    let by_id = |id: i32| {
        kids.iter()
            .find(|w| app::ctrl_id(w.hwnd) == id)
            .map(|w| w.hwnd)
            .unwrap_or_default()
    };
    let tree = kids
        .iter()
        .find(|w| w.class == "SysTreeView32")
        .map(|w| w.hwnd)
        .unwrap_or_default();
    Ctx {
        rec,
        fx,
        pid,
        main,
        tree,
        tasks: by_id(ID_TASKS),
        hist: by_id(ID_HIST),
        filter: by_id(ID_FILTER),
        status: by_id(ID_STATUS),
        quick,
    }
}

fn run_all(cx: &mut Ctx) {
    type Step = fn(&mut Ctx) -> Res;
    let steps: [(&str, Step); 12] = [
        ("main window", main_window),
        ("resizing", resizing),
        ("menus", menus),
        ("folder tree", folder_walk),
        ("test task and lists", task_and_lists),
        ("task actions", task_actions),
        ("Create Task dialog", create_dialog),
        ("Properties dialog", properties_dialog),
        ("XML export and import", xml_export_import),
        ("run as another account", run_as),
        ("delete through the UI", delete_created),
        ("exit", exit_app),
    ];
    // `--only=<part of a step name>` runs just the matching steps (plus the
    // start and exit), for working on one of them.
    let only = std::env::args().find_map(|a| a.strip_prefix("--only=").map(str::to_lowercase));
    for (name, step) in steps {
        if let Some(o) = &only
            && !matches!(name, "main window" | "exit")
            && !name.to_lowercase().contains(o.as_str())
        {
            continue;
        }
        cx.rec.say(&format!("== {name}"));
        if let Err(e) = step(cx) {
            // The whole screen, so a failure is visible afterwards (also
            // from a sandbox run, where nobody watched it).
            let shot = win::capture(win::screen_rect())
                .and_then(|s| cx.rec.save(&format!("failed-{name}"), &s));
            cx.rec.finding(name, "step failed", &e, shot.as_deref());
            recover(cx);
        }
        if win::wait_for(secs(1), || {
            win::windows_of_class(cx.pid, MAIN_CLASS).first().cloned()
        })
        .is_none()
            && name != "exit"
        {
            cx.rec
                .finding(name, "crash", "the main window is gone", None);
            break;
        }
        if !win::responsive(cx.main) && name != "exit" {
            cx.rec.finding(
                name,
                "hang",
                "the main window stopped answering for 2 s",
                None,
            );
        }
    }
}

fn finish(cx: Ctx, child: &mut Child, header: &str) -> ExitCode {
    let Ctx { mut rec, fx, .. } = cx;
    if matches!(child.try_wait(), Ok(None)) {
        for w in win::top_windows(child.id()) {
            win::post(w.hwnd, WM_CLOSE, 0, 0);
        }
        win::sleep(2000);
        let _ = child.kill();
    }
    drop(fx); // deletes the test tasks and folder
    let left = fixture::leftovers();
    if left {
        rec.finding(
            "cleanup",
            "cleanup",
            "the test folder or tasks are still there",
            None,
        );
    } else {
        rec.say("Cleanup done: test tasks and folder removed.");
    }
    let path = rec.write_report(header);
    match &path {
        Ok(p) => println!("\nReport: {}", p.display()),
        Err(e) => eprintln!("can't write the report: {e}"),
    }
    println!(
        "{} findings, {} states, {:.0} s",
        rec.issues.len(),
        rec.states.len(),
        rec.elapsed_secs()
    );
    if rec.issues.is_empty() && path.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// ---------------------------------------------------------------- helpers

impl Ctx {
    fn status_text(&self) -> String {
        win::text_of(self.status)
    }

    fn status_mask(&self) -> Vec<RECT> {
        vec![win::rect_of(self.status)]
    }

    fn front(&self) {
        win::activate(self.main);
    }

    fn others(&self) -> Vec<Win> {
        win::top_windows(self.pid)
            .into_iter()
            .filter(|w| w.hwnd != self.main)
            .collect()
    }

    fn wait_window(&self, class: &str, timeout: u64) -> Option<HWND> {
        win::wait_for(secs(timeout), || {
            win::windows_of_class(self.pid, class)
                .first()
                .map(|w| w.hwnd)
        })
    }

    fn wait_gone(&self, h: HWND, timeout: u64) -> bool {
        win::wait_for(secs(timeout), || (!win::alive(h)).then_some(())).is_some()
    }

    /// With the focus on the main window itself (no pane), Alt+letter
    /// doesn't open the menus and the arrow keys do nothing.
    fn focus_on_pane(&mut self, state: &str, when: &str) {
        let f = win::wait_for(secs(1), || {
            let f = win::focus_in(win::thread_of(self.main));
            (f != self.main && !f.is_invalid()).then_some(f)
        });
        if f.is_none() {
            self.rec.finding(
                state,
                "keyboard",
                &format!("no pane has the keyboard focus {when} (Alt+F, arrows do nothing)"),
                None,
            );
        }
    }

    fn check_main(&mut self, name: &str, always: bool) {
        let main = self.main;
        self.rec.check(name, main, always);
    }

    fn select_test_folder(&mut self) -> Res {
        let want = if self.fx.folder == "\\" {
            None
        } else {
            Some(fixture::FOLDER)
        };
        let items = app::tree_items(self.tree);
        let item = match want {
            Some(name) => items.iter().find(|(_, t, d)| t == name && *d == 1),
            None => items.first(),
        };
        let (item, _, _) = need(item, "the test folder is not in the tree")?;
        self.front();
        if !app::tree_click(self.tree, *item) {
            return Err("the test folder doesn't scroll into view".into());
        }
        win::wait_for(secs(10), || app::list_find(self.tasks, TASK))
            .map(|_| ())
            .ok_or_else(|| "the test task never showed up in the list".into())
    }

    /// Clicks the row of one of our own tasks and makes sure it is the
    /// selected one. Refuses anything that isn't ours.
    fn select_own(&mut self, name: &str) -> Res {
        if !Fixture::owns(name) {
            return Err(format!("refusing to select {name}: not a test task"));
        }
        let row = need(
            win::wait_for(secs(8), || app::list_find(self.tasks, name)),
            &format!("{name} is not in the task list"),
        )?;
        self.front();
        app::list_click(self.tasks, row);
        win::sleep(200);
        self.assert_own_selected(name)
    }

    fn assert_own_selected(&self, name: &str) -> Res {
        let sel = app::list_selected(self.tasks).map(|i| app::list_text(self.tasks, i, 0));
        match sel {
            Some(s) if s == name && Fixture::owns(&s) => Ok(()),
            other => Err(format!(
                "expected {name} to be selected, found {other:?}; stopped to protect real tasks"
            )),
        }
    }

    fn row_status(&self, name: &str) -> String {
        app::list_find(self.tasks, name)
            .map(|i| app::list_text(self.tasks, i, 1))
            .unwrap_or_default()
    }

    /// Opens a menu of the menu bar with Alt+key and returns the popup.
    fn open_menu(&self, key: char) -> Option<HWND> {
        for attempt in 0..2 {
            self.front();
            win::key_with(&[VK_MENU], vk(key));
            if let Some(m) = self.wait_window(MENU_CLASS, 2) {
                if attempt > 0 {
                    println!("  (Alt+{key} needed a second try)");
                }
                return Some(m);
            }
            let fg = win::foreground();
            println!(
                "  (Alt+{key}: no menu; foreground {} of pid {}, focus on {})",
                win::class_of(fg),
                win::pid_of(fg),
                win::class_of(win::focus_in(win::thread_of(self.main)))
            );
            self.close_menus();
        }
        None
    }

    fn close_menus(&self) {
        for _ in 0..3 {
            if win::windows_of_class(self.pid, MENU_CLASS).is_empty() {
                break;
            }
            win::key(VK_ESCAPE);
        }
        // A lone Alt leaves the menu bar armed; Esc clears it.
        win::key(VK_ESCAPE);
    }

    fn menu_command(&self, menu: char, item: char) -> Res {
        need(self.open_menu(menu), "menu did not open")?;
        win::key(vk(item));
        win::sleep(300);
        Ok(())
    }
}

/// Closes whatever is left open after a failed step, never answering Yes.
fn recover(cx: &mut Ctx) {
    for _ in 0..6 {
        let others = cx.others();
        if others.is_empty() {
            break;
        }
        for w in others {
            win::activate(w.hwnd);
            win::key(VK_ESCAPE);
            win::sleep(300);
        }
    }
    cx.close_menus();
}

fn set_edit(h: HWND, s: &str) {
    win::click(h);
    let _ = win::send(h, 0x00B1 /* EM_SETSEL */, 0, -1);
    if s.is_empty() {
        win::key(VK_DELETE);
    } else {
        win::type_text(s);
    }
}

fn union(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

// ---------------------------------------------------------------- main window

fn main_window(cx: &mut Ctx) -> Res {
    let loaded = win::wait_for(secs(30), || {
        cx.status_text().contains(" tasks in ").then_some(())
    });
    if loaded.is_none() {
        cx.rec.finding(
            "start",
            "slow start",
            &format!("tasks not loaded after 30 s; status: {}", cx.status_text()),
            None,
        );
    }
    cx.front();
    win::sleep(500);
    cx.focus_on_pane("main-start", "at start");
    cx.check_main("main-start", true);
    let mask = cx.status_mask();
    cx.rec.stale("main-start", cx.main, &mask);
    Ok(())
}

fn resizing(cx: &mut Ctx) -> Res {
    let start = win::rect_of(cx.main);
    let sizes = [
        (1600, 1000, "large"),
        (900, 560, "medium"),
        (560, 380, "small"),
        (360, 260, "tiny"),
    ];
    for (w, h, label) in sizes {
        // SAFETY: SetWindowPos on another process's top-level window takes
        // only integers.
        unsafe {
            let _ = SetWindowPos(cx.main, None, 40, 40, w, h, SWP_NOZORDER);
        }
        win::sleep(600);
        cx.check_main(&format!("main-{label}"), true);
        let mask = cx.status_mask();
        cx.rec.stale(&format!("main-{label}"), cx.main, &mask);
    }
    // SAFETY: ShowWindowAsync on another process's window takes only a value.
    unsafe {
        let _ = ShowWindowAsync(cx.main, SW_MAXIMIZE);
    }
    win::sleep(800);
    cx.check_main("main-maximized", true);
    let mask = cx.status_mask();
    cx.rec.stale("main-maximized", cx.main, &mask);
    // SAFETY: as above.
    unsafe {
        let _ = ShowWindowAsync(cx.main, SW_RESTORE);
        let _ = SetWindowPos(
            cx.main,
            None,
            start.left,
            start.top,
            start.right - start.left,
            start.bottom - start.top,
            SWP_NOZORDER,
        );
    }
    win::sleep(600);
    // Kept always: this is where panes have kept old paint before.
    cx.check_main("main-restored", true);
    let mask = cx.status_mask();
    cx.rec.stale("main-restored", cx.main, &mask);
    Ok(())
}

fn menus(cx: &mut Ctx) -> Res {
    for (key, label) in [('F', "file"), ('A', "action")] {
        let popup = need(cx.open_menu(key), &format!("{label} menu did not open"))?;
        win::sleep(300);
        let r = union(win::frame_of(cx.main), win::rect_of(popup));
        cx.rec.snap_rect(&format!("menu-{label}"), r);
        cx.close_menus();
    }
    // Arrow through the whole menu bar once.
    need(cx.open_menu('F'), "file menu did not open")?;
    win::key(VK_RIGHT);
    win::sleep(200);
    if win::windows_of_class(cx.pid, MENU_CLASS).is_empty() {
        cx.rec.finding(
            "menus",
            "keyboard",
            "Right arrow in the File menu doesn't move to the Action menu",
            None,
        );
    }
    cx.close_menus();
    Ok(())
}

fn folder_walk(cx: &mut Ctx) -> Res {
    // Expand everything (repeat: children appear as parents expand).
    for _ in 0..6 {
        for (it, _, _) in app::tree_items(cx.tree) {
            app::tree_expand(cx.tree, it);
        }
    }
    let items = app::tree_items(cx.tree);
    cx.rec.say(&format!("{} folders in the tree", items.len()));
    cx.check_main("tree-expanded", true);
    let limit = if cx.quick { 6 } else { usize::MAX };
    for (i, (it, text, depth)) in items.iter().enumerate().take(limit) {
        cx.front();
        if !app::tree_click(cx.tree, *it) {
            cx.rec
                .finding("tree", "click", &format!("can't click folder {text}"), None);
            continue;
        }
        win::sleep(250);
        if app::tree_selected(cx.tree) != Some(*it) {
            cx.rec.finding(
                &format!("folder {text}"),
                "click",
                &format!("clicking folder \"{text}\" did not select it"),
                None,
            );
        }
        // Keep a screenshot of the first few folders and of every top level one.
        let always = i < 4 || *depth <= 1 && i < 12;
        cx.check_main(&format!("folder-{i}-{text}"), always);
        if !win::responsive(cx.main) {
            cx.rec.finding(
                &format!("folder {text}"),
                "hang",
                "window not responding",
                None,
            );
        }
    }
    // Collapse back to the first level, like after start.
    if let Some((root, _, _)) = items.first() {
        let _ = win::send(cx.tree, TVM_EXPAND_MSG, 1 /* TVE_COLLAPSE */, *root);
        app::tree_expand(cx.tree, *root);
    }
    Ok(())
}

const TVM_EXPAND_MSG: u32 = windows::Win32::UI::Controls::TVM_EXPAND;

fn task_and_lists(cx: &mut Ctx) -> Res {
    cx.select_test_folder()?;
    cx.check_main("test-folder", true);
    cx.select_own(TASK)?;
    win::sleep(800);
    cx.check_main("test-task-selected", true);
    let mask = cx.status_mask();
    cx.rec.stale("test-task-selected", cx.main, &mask);

    // Column headers of both lists.
    for (lv, label) in [(cx.tasks, "tasks"), (cx.hist, "history")] {
        if let Some(hdr) = app::list_header(lv) {
            for (i, r) in app::header_rects(hdr).iter().enumerate() {
                let (x, y) = win::center(r);
                win::click_at(x, y);
                win::sleep(150);
                if !win::responsive(cx.main) {
                    cx.rec
                        .finding(label, "hang", &format!("clicking column {i}"), None);
                }
            }
        }
        cx.check_main(&format!("{label}-headers-clicked"), false);
    }
    cx.assert_own_selected(TASK)?;

    // History filter: something, nothing, then clear.
    for (text, label) in [
        ("10", "match"),
        ("zzzz-no-match", "no-match"),
        ("", "cleared"),
    ] {
        set_edit(cx.filter, text);
        win::sleep(400);
        cx.check_main(&format!("history-filter-{label}"), true);
    }

    // Keyboard: Tab through the panes.
    cx.front();
    app::list_click(cx.tasks, need(app::list_find(cx.tasks, TASK), "task row")?);
    let mut seen = Vec::new();
    for _ in 0..6 {
        win::key(VK_TAB);
        win::sleep(120);
        seen.push(win::focus_in(win::thread_of(cx.main)));
    }
    for pane in [cx.tree, cx.tasks, cx.filter, cx.hist] {
        if !seen.contains(&pane) {
            cx.rec.finding(
                "main keyboard",
                "tab order",
                &format!("Tab never reaches {}", win::class_of(pane)),
                None,
            );
        }
    }

    // Right-click menu on the test task.
    cx.select_own(TASK)?;
    let row = need(app::list_find(cx.tasks, TASK), "task row")?;
    let r = need(app::list_row_rect(cx.tasks, row), "row rect")?;
    win::right_click_at(r.left + 20, (r.top + r.bottom) / 2);
    match cx.wait_window(MENU_CLASS, 3) {
        Some(popup) => {
            win::sleep(200);
            let rr = union(win::frame_of(cx.main), win::rect_of(popup));
            cx.rec.snap_rect("task-context-menu", rr);
        }
        None => cx.rec.finding(
            "context menu",
            "click",
            "right-click on a task shows no menu",
            None,
        ),
    }
    cx.close_menus();
    Ok(())
}

fn task_actions(cx: &mut Ctx) -> Res {
    let wait_status = |cx: &mut Ctx, want: &dyn Fn(&str) -> bool, what: &str| {
        let ok = win::wait_for(secs(12), || want(&cx.row_status(TASK)).then_some(()));
        if ok.is_none() {
            let got = cx.row_status(TASK);
            cx.rec.finding(
                what,
                "action",
                &format!("{what}: task status stayed \"{got}\""),
                None,
            );
        }
    };
    cx.select_own(TASK)?;
    cx.menu_command('A', 'D')?; // Disable
    wait_status(cx, &|s| s == "Disabled", "Disable");
    cx.check_main("task-disabled", false);
    cx.select_own(TASK)?;
    cx.menu_command('A', 'N')?; // Enable
    wait_status(cx, &|s| s == "Ready", "Enable");
    cx.select_own(TASK)?;
    win::key(VK_RETURN); // Run
    wait_status(cx, &|s| s == "Running", "Run (Enter)");
    cx.check_main("task-running", true);
    cx.select_own(TASK)?;
    cx.menu_command('A', 'E')?; // End
    wait_status(cx, &|s| s != "Running", "End");
    cx.select_own(TASK)?;
    win::key(VK_F5);
    win::sleep(800);
    cx.check_main("after-refresh", false);
    cx.assert_own_selected(TASK)
}

// ---------------------------------------------------------------- dialog

struct Dlg {
    hwnd: HWND,
    tab: HWND,
    pages: Vec<HWND>,
    name: String,
}

fn find_dialog(cx: &Ctx, name: &str) -> Result<Dlg, String> {
    let hwnd = need(cx.wait_window(DLG_CLASS, 10), "the dialog did not open")?;
    win::sleep(400);
    let kids = win::children(hwnd);
    let tab = need(
        kids.iter()
            .find(|w| w.class == "SysTabControl32")
            .map(|w| w.hwnd),
        "no tab control",
    )?;
    let pages = kids
        .iter()
        .filter(|w| w.class == PAGE_CLASS)
        .map(|w| w.hwnd)
        .collect();
    Ok(Dlg {
        hwnd,
        tab,
        pages,
        name: name.to_string(),
    })
}

fn by_id(parent: HWND, id: i32) -> Option<HWND> {
    win::children(parent)
        .into_iter()
        .find(|w| app::ctrl_id(w.hwnd) == id)
        .map(|w| w.hwnd)
}

fn of_class(parent: HWND, class: &str) -> Vec<HWND> {
    win::children(parent)
        .into_iter()
        .filter(|w| w.class.eq_ignore_ascii_case(class))
        .map(|w| w.hwnd)
        .collect()
}

fn checkboxes(page: HWND) -> Vec<Win> {
    win::children(page)
        .into_iter()
        .filter(|w| {
            w.class.eq_ignore_ascii_case("Button") && matches!(w.style & 0xF, 2 | 3 | 5 | 6) // check and 3-state boxes
        })
        .collect()
}

impl Dlg {
    fn page(&self, i: usize) -> Result<HWND, String> {
        need(self.pages.get(i).copied(), "missing tab page")
    }

    fn show(&self, cx: &mut Ctx, i: usize) {
        win::activate(self.hwnd);
        app::tab_click(self.tab, i);
        win::sleep(300);
        if app::tab_selected(self.tab) != Some(i) {
            cx.rec.finding(
                &self.name,
                "click",
                &format!("clicking tab {i} did not select it"),
                None,
            );
        }
        // SAFETY: plain query.
        if !unsafe { IsWindowVisible(self.pages[i]) }.as_bool() {
            cx.rec.finding(
                &self.name,
                "click",
                &format!("tab {i}'s page is not shown"),
                None,
            );
        }
    }

    fn check(&self, cx: &mut Ctx, state: &str, always: bool) -> Option<Shot> {
        cx.rec
            .check(&format!("{}-{state}", self.name), self.hwnd, always)
    }
}

const TABS: [&str; 4] = ["general", "triggers", "actions", "settings"];

/// Visits every tab, then revisits them in another order and compares: a
/// tab that looks different the second time has leftover paint.
fn tab_tour(cx: &mut Ctx, d: &Dlg) {
    let mut first: Vec<Option<Shot>> = Vec::new();
    for (i, t) in TABS.iter().enumerate() {
        d.show(cx, i);
        first.push(d.check(cx, &format!("tab-{t}"), true));
        cx.rec.stale(&format!("{}-tab-{t}", d.name), d.hwnd, &[]);
    }
    for i in [2usize, 0, 3, 1, 0] {
        d.show(cx, i);
        win::park_mouse(d.hwnd);
        let again = win::capture(win::frame_of(d.hwnd));
        if let (Some(Some(a)), Some(b)) = (first.get(i), again)
            && let Some((n, bx)) = diff_masked(a, &b, &[])
        {
            let state = format!("{}-tab-{}-revisited", d.name, TABS[i]);
            let file = cx.rec.save(&state, &b);
            cx.rec.finding(
                &state,
                "leftover pixels",
                &format!(
                    "the {} tab looks different after visiting other tabs: {n} pixels in {:?}",
                    TABS[i],
                    crate::checks::rect_tuple(&bx)
                ),
                file.as_deref(),
            );
        }
    }
}

/// Every check box twice (back to where it was), checking each one flips.
fn toggle_all(cx: &mut Ctx, d: &Dlg, page: HWND, tab: &str) {
    for w in checkboxes(page) {
        // SAFETY: plain queries.
        let usable =
            unsafe { IsWindowVisible(w.hwnd).as_bool() && IsWindowEnabled(w.hwnd).as_bool() };
        if !usable {
            continue;
        }
        let before = app::is_checked(w.hwnd);
        win::click(w.hwnd);
        if app::is_checked(w.hwnd) == before {
            cx.rec.finding(
                &format!("{}-{tab}", d.name),
                "click",
                &format!("clicking \"{}\" did not change it", w.text),
                None,
            );
        }
        win::click(w.hwnd);
    }
}

/// Presses Tab through the page and reports focus that lands on hidden
/// controls, other pages, or gets stuck.
fn tab_order(cx: &mut Ctx, d: &Dlg, i: usize) {
    let thread = win::thread_of(d.hwnd);
    let state = format!("{}-{}", d.name, TABS[i]);
    let mut prev = win::focus_in(thread);
    let mut stuck = 0;
    for _ in 0..24 {
        win::key(VK_TAB);
        win::sleep(80);
        let f = win::focus_in(thread);
        if f == prev {
            stuck += 1;
        }
        prev = f;
        // SAFETY: plain queries.
        let (visible, parent) = unsafe {
            (
                IsWindowVisible(f).as_bool(),
                GetParent(f).unwrap_or_default(),
            )
        };
        if !visible {
            cx.rec.finding(
                &state,
                "tab order",
                &format!("Tab moves focus to a hidden {}", win::class_of(f)),
                None,
            );
        }
        if d.pages.contains(&parent) && parent != d.pages[i] {
            cx.rec.finding(
                &state,
                "tab order",
                &format!(
                    "Tab reaches a control on another tab page ({})",
                    win::class_of(f)
                ),
                None,
            );
        }
    }
    if stuck > 2 {
        cx.rec
            .finding(&state, "tab order", "Tab stops moving the focus", None);
    }
}

fn exercise_general(cx: &mut Ctx, d: &Dlg) -> Res {
    d.show(cx, 0);
    let page = d.page(0)?;
    let edits = of_class(page, "Edit");
    let desc = need(edits.get(1).copied(), "no description box")?;
    toggle_all(cx, d, page, "general");
    let long = "Line one of a long description\r\nline two\r\nline three\r\nline four\r\nline five\r\nline six\r\nline seven\r\nline eight";
    set_edit(desc, long);
    d.check(cx, "general-long-description", true);
    set_edit(desc, "");
    d.check(cx, "general-empty-description", false);
    tab_order(cx, d, 0);
    Ok(())
}

fn exercise_triggers(cx: &mut Ctx, d: &Dlg) -> Res {
    d.show(cx, 1);
    let page = d.page(1)?;
    let list = need(by_id(page, ID_TRIG_LIST), "no trigger list")?;
    let kind = need(by_id(page, ID_TRIG_KIND), "no trigger kind box")?;
    let add = need(by_id(page, ID_TRIG_ADD), "no Add as new button")?;
    let del = need(by_id(page, ID_TRIG_DELETE), "no trigger Delete button")?;

    // The drop-down list, open.
    win::click(kind);
    if let Some(lb) = cx.wait_window("ComboLBox", 2) {
        win::sleep(200);
        let r = union(win::frame_of(d.hwnd), win::rect_of(lb));
        cx.rec
            .snap_rect(&format!("{}-trigger-kinds-open", d.name), r);
    } else {
        cx.rec
            .finding(&d.name, "click", "the trigger type box doesn't open", None);
    }
    win::key(VK_ESCAPE);
    if !win::alive(d.hwnd) {
        return Err("Esc in the open drop-down closed the whole dialog".into());
    }

    // Each trigger type, chosen with the keyboard.
    let n = app::combo_count(kind);
    for i in 0..n {
        let label = app::combo_text(kind, i);
        win::click(kind);
        win::key(VK_ESCAPE);
        win::key(VK_HOME);
        for _ in 0..i {
            win::key(VK_DOWN);
        }
        win::sleep(200);
        if app::combo_selected(kind) != Some(i) {
            cx.rec.finding(
                &d.name,
                "keyboard",
                &format!("arrow keys did not pick trigger type \"{label}\""),
                None,
            );
        }
        let state = format!("trigger-{}", label.to_lowercase().replace(' ', "-"));
        d.check(cx, &state, true);
        toggle_all(cx, d, page, &state);
    }

    // Date picker calendar, on "One time" (the first type): the last type
    // tried above may have no date fields.
    win::click(kind);
    win::key(VK_ESCAPE);
    win::key(VK_HOME);
    win::sleep(200);
    let pickers = of_class(page, "SysDateTimePick32");
    for (pi, p) in pickers.iter().enumerate() {
        // SAFETY: plain query.
        if !unsafe { IsWindowVisible(*p) }.as_bool() {
            continue;
        }
        // A time picker (DTS_UPDOWN, part of DTS_TIMEFORMAT) has no calendar.
        if win::describe(*p).style & 0x1 != 0 {
            continue;
        }
        let r = win::rect_of(*p);
        win::click_at(r.right - 8, (r.top + r.bottom) / 2);
        win::sleep(400);
        let cal = cx.wait_window("DropDown", 1).or_else(|| {
            // Older comctl names the popup after the calendar itself.
            cx.wait_window("SysMonthCal32", 1)
        });
        if let Some(cal) = cal {
            let rr = union(win::frame_of(d.hwnd), win::rect_of(cal));
            cx.rec
                .snap_rect(&format!("{}-date-picker-{pi}-open", d.name), rr);
            win::key(VK_ESCAPE);
            win::sleep(200);
        } else {
            cx.rec.finding(
                &d.name,
                "click",
                &format!("date picker {pi}: clicking its arrow opens no calendar"),
                None,
            );
        }
        if !win::alive(d.hwnd) {
            return Err("Esc in the calendar closed the whole dialog".into());
        }
    }

    // Pick "One time" (first type) and add a trigger, then delete it again.
    win::click(kind);
    win::key(VK_ESCAPE);
    win::key(VK_HOME);
    let before = app::list_count(list);
    win::click(add);
    win::sleep(300);
    let after = app::list_count(list);
    if after != before + 1 {
        cx.rec.finding(
            &d.name,
            "action",
            &format!("Add as new: list went from {before} to {after} rows"),
            None,
        );
    }
    d.check(cx, "trigger-added", true);
    if after > before {
        app::list_click(list, after - 1);
        win::click(del);
        win::sleep(300);
        let now = app::list_count(list);
        if now != after - 1 {
            cx.rec.finding(
                &d.name,
                "action",
                &format!("Delete trigger: list went from {after} to {now} rows"),
                None,
            );
        }
    }
    tab_order(cx, d, 1);
    Ok(())
}

/// Selects the test task's only trigger, checks that the fields show it,
/// changes them to "every `days` days" and presses Update selected.
fn edit_trigger(cx: &mut Ctx, d: &Dlg, shown_kind: usize, days: u32) -> Res {
    d.show(cx, 1);
    let page = d.page(1)?;
    let list = need(by_id(page, ID_TRIG_LIST), "no trigger list")?;
    let kind = need(by_id(page, ID_TRIG_KIND), "no trigger kind box")?;
    let update = need(by_id(page, ID_TRIG_UPDATE), "no Update selected button")?;
    let every = need(of_class(page, "Edit").first().copied(), "no recurrence box")?;
    // SAFETY: plain query.
    let enabled = || unsafe { IsWindowEnabled(update) }.as_bool();
    if app::list_selected(list).is_none() && enabled() {
        cx.rec.finding(
            &d.name,
            "action",
            "Update selected is enabled with no trigger selected",
            None,
        );
    }
    app::list_click(list, 0);
    win::sleep(200);
    if app::combo_selected(kind) != Some(shown_kind) || !enabled() {
        cx.rec.finding(
            &d.name,
            "action",
            "selecting a trigger does not fill in its fields",
            None,
        );
    }
    d.check(cx, "trigger-selected", true);
    // "Daily" is the second type.
    win::click(kind);
    win::key(VK_ESCAPE);
    win::key(VK_HOME);
    win::key(VK_DOWN);
    win::sleep(200);
    set_edit(every, &days.to_string());
    let before = app::list_count(list);
    win::click(update);
    win::sleep(300);
    let want = format!("Every {days} days at 23:59, from 2099-01-01 23:59");
    let got = app::list_text(list, 0, 0);
    if got != want || app::list_count(list) != before {
        cx.rec.finding(
            &d.name,
            "action",
            &format!("Update selected: the trigger reads \"{got}\", expected \"{want}\""),
            None,
        );
    }
    d.check(cx, "trigger-updated", true);
    Ok(())
}

/// The saved test task has the edited trigger, with the settings the dialog
/// doesn't show still in it.
fn check_saved_trigger(cx: &mut Ctx, days: u32) {
    let xml = cx.fx.task_xml().unwrap_or_default();
    for part in [
        format!("<DaysInterval>{days}</DaysInterval>"),
        "<StartBoundary>2099-01-01T23:59:00</StartBoundary>".into(),
        "<Interval>PT5M</Interval>".into(),
        "<Duration>PT1H</Duration>".into(),
    ] {
        if !xml.contains(&part) {
            cx.rec.finding(
                "properties",
                "action",
                &format!("the saved task's trigger has no {part}"),
                None,
            );
        }
    }
}

/// Turns the test task's trigger into a monthly one through Properties and
/// checks what was saved: first by date (from daily), then by weekday.
fn edit_monthly(cx: &mut Ctx, by_weekday: bool) -> Res {
    cx.select_own(TASK)?;
    cx.menu_command('A', 'P')?;
    let name = if by_weekday {
        "properties-weekday"
    } else {
        "properties-monthly"
    };
    let d = find_dialog(cx, name)?;
    d.show(cx, 1);
    let page = d.page(1)?;
    let list = need(by_id(page, ID_TRIG_LIST), "no trigger list")?;
    let kind = need(by_id(page, ID_TRIG_KIND), "no trigger kind box")?;
    let update = need(by_id(page, ID_TRIG_UPDATE), "no Update selected button")?;
    app::list_click(list, 0);
    win::sleep(200);
    let (shown, new) = if by_weekday { (3, 4) } else { (1, 3) };
    if app::combo_selected(kind) != Some(shown) {
        cx.rec.finding(
            name,
            "action",
            "selecting the saved trigger does not show its type",
            None,
        );
    }
    win::click(kind);
    win::key(VK_ESCAPE);
    win::key(VK_HOME);
    for _ in 0..new {
        win::key(VK_DOWN);
    }
    win::sleep(200);
    let click_box = |label: &str| -> Res {
        let w = checkboxes(page).into_iter().find(|w| w.text == label);
        win::click(need(w, &format!("no \"{label}\" box"))?.hwnd);
        Ok(())
    };
    let (want, parts) = if by_weekday {
        // "First" is on by default and February comes from the saved trigger.
        click_box("Last")?;
        click_box("Mon")?;
        (
            "Monthly in Feb on the first, last Mon at 23:59, from 2099-01-01 23:59",
            [
                "<Week>1</Week>",
                "<Week>Last</Week>",
                "<Monday",
                "<February",
            ],
        )
    } else {
        // All months off, then only February.
        click_box("All")?;
        click_box("Feb")?;
        let days = need(
            of_class(page, "Edit").get(1).copied(),
            "no days of the month box",
        )?;
        // A day February never has must be refused.
        set_edit(days, "30");
        win::click(update);
        if message_box(cx, "monthly-impossible-date").is_none() {
            cx.rec.finding(
                name,
                "action",
                "30 February was accepted as a trigger",
                None,
            );
        }
        set_edit(days, "1, 15, last");
        (
            "Monthly in Feb on day 1, 15, last at 23:59, from 2099-01-01 23:59",
            [
                "<Day>1</Day>",
                "<Day>15</Day>",
                "<Day>Last</Day>",
                "<February",
            ],
        )
    };
    win::click(update);
    win::sleep(300);
    let got = app::list_text(list, 0, 0);
    if got != want {
        cx.rec.finding(
            name,
            "action",
            &format!("the trigger reads \"{got}\", expected \"{want}\""),
            None,
        );
    }
    d.check(cx, "updated", true);
    press_dialog_button(&d, 1)?;
    if !cx.wait_gone(d.hwnd, 10) {
        let msg = message_box(cx, "monthly-save-error").unwrap_or_default();
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return Err(format!("OK did not close Properties: {msg}"));
    }
    let xml = cx.fx.task_xml().unwrap_or_default();
    for part in parts.into_iter().chain(["<Interval>PT5M</Interval>"]) {
        if !xml.contains(part) {
            cx.rec.finding(
                name,
                "action",
                &format!("the saved task's trigger has no {part}"),
                None,
            );
        }
    }
    if xml.contains("<March") {
        cx.rec
            .finding(name, "action", "unchecked months were saved", None);
    }
    Ok(())
}

fn exercise_actions(cx: &mut Ctx, d: &Dlg, new: bool) -> Res {
    d.show(cx, 2);
    let page = d.page(2)?;
    let list = need(by_id(page, ID_ACT_LIST), "no action list")?;
    let edits = of_class(page, "Edit");
    let (path, args) = (
        need(edits.first().copied(), "no program box")?,
        need(edits.get(1).copied(), "no arguments box")?,
    );
    let add = need(by_id(page, ID_ACT_ADD), "no Add as new button")?;
    let update = need(by_id(page, ID_ACT_UPDATE), "no Update selected button")?;
    let del = need(by_id(page, ID_ACT_DELETE), "no action Delete button")?;
    let browse = need(by_id(page, ID_ACT_BROWSE), "no Browse button")?;

    // Browse opens the file dialog; cancel it.
    win::click(browse);
    match win::wait_for(secs(10), || {
        win::windows_of_class(cx.pid, DIALOG_CLASS)
            .first()
            .map(|w| w.hwnd)
    }) {
        Some(open) => {
            win::sleep(1200);
            cx.rec
                .snap_rect(&format!("{}-browse-open", d.name), win::frame_of(open));
            win::activate(open);
            win::key(VK_ESCAPE);
            if !cx.wait_gone(open, 5) {
                return Err("the Browse file dialog did not close on Esc".into());
            }
        }
        None => cx
            .rec
            .finding(&d.name, "click", "Browse… opened nothing", None),
    }

    if !new {
        // Edit the existing action in place.
        app::list_click(list, 0);
        win::sleep(200);
        if win::text_of(path).is_empty() {
            cx.rec.finding(
                &d.name,
                "action",
                "selecting an action does not fill in its fields",
                None,
            );
        }
        set_edit(args, "/c ping -n 31 127.0.0.1");
        app::list_click(list, 0);
        win::click(update);
        win::sleep(200);
        d.check(cx, "action-updated", true);
    }

    // Add one, then (except for a new task) delete it again.
    set_edit(path, "cmd.exe");
    set_edit(args, "/c exit 0");
    let before = app::list_count(list);
    win::click(add);
    win::sleep(300);
    let after = app::list_count(list);
    if after != before + 1 {
        cx.rec.finding(
            &d.name,
            "action",
            &format!("Add as new: list went from {before} to {after} rows"),
            None,
        );
    }
    d.check(cx, "action-added", true);
    if !new && after > before {
        app::list_click(list, after - 1);
        win::click(del);
        win::sleep(300);
        let now = app::list_count(list);
        if now != after - 1 {
            cx.rec.finding(
                &d.name,
                "action",
                &format!("Delete action: list went from {after} to {now} rows"),
                None,
            );
        }
    }
    tab_order(cx, d, 2);
    Ok(())
}

fn exercise_settings(cx: &mut Ctx, d: &Dlg) -> Res {
    d.show(cx, 3);
    let page = d.page(3)?;
    let limit = need(by_id(page, ID_LIMIT), "no time limit box")?;
    let hours = need(of_class(page, "Edit").first().copied(), "no hours box")?;
    let was = app::is_checked(limit);
    win::click(limit);
    // SAFETY: plain query.
    let enabled = unsafe { IsWindowEnabled(hours) }.as_bool();
    if enabled == was {
        cx.rec.finding(
            &d.name,
            "action",
            "the hours box doesn't follow the \"Stop the task if it runs longer than\" check box",
            None,
        );
    }
    d.check(cx, "settings-limit-toggled", true);
    win::click(limit);
    toggle_all(cx, d, page, "settings");
    tab_order(cx, d, 3);
    Ok(())
}

fn press_dialog_button(d: &Dlg, id: i32) -> Res {
    let b = need(by_id(d.hwnd, id), "button not found")?;
    win::activate(d.hwnd);
    win::click(b);
    Ok(())
}

/// Answers a message box: shot, text check, then Enter (OK) or Esc.
fn message_box(cx: &mut Ctx, state: &str) -> Option<String> {
    let mb = cx.wait_window(DIALOG_CLASS, 3)?;
    win::sleep(200);
    let text = by_id(mb, 0xFFFF).map(win::text_of).unwrap_or_default();
    cx.rec.check(state, mb, true);
    win::activate(mb);
    win::key(VK_ESCAPE);
    cx.wait_gone(mb, 3);
    Some(text)
}

fn create_dialog(cx: &mut Ctx) -> Res {
    cx.select_test_folder()?;
    // Esc closes it and gives the main window back.
    cx.front();
    win::key_with(&[VK_CONTROL], vk('N'));
    let d = find_dialog(cx, "create")?;
    d.check(cx, "opened", true);
    win::key(VK_ESCAPE);
    if !cx.wait_gone(d.hwnd, 3) {
        return Err("Esc did not close Create Task".into());
    }
    // SAFETY: plain query.
    if !unsafe { IsWindowEnabled(cx.main) }.as_bool() {
        cx.rec.finding(
            "create",
            "action",
            "the main window stays disabled after the dialog closes",
            None,
        );
    }
    cx.focus_on_pane("create", "after the dialog closes");

    // Through the menu this time, and do everything.
    cx.menu_command('A', 'C')?;
    let d = find_dialog(cx, "create")?;
    tab_tour(cx, &d);

    // Create with no name must refuse.
    press_dialog_button(&d, 1)?;
    match message_box(cx, "create-no-name-message") {
        Some(t) => cx.rec.say(&format!("Create with no name says: {t}")),
        None => cx.rec.finding(
            "create",
            "action",
            "Create with an empty name gave no message",
            None,
        ),
    }

    exercise_general(cx, &d)?;
    exercise_triggers(cx, &d)?;
    exercise_actions(cx, &d, true)?;
    exercise_settings(cx, &d)?;

    // Name it and create it for real (in the test folder).
    d.show(cx, 0);
    let name_box = need(of_class(d.page(0)?, "Edit").first().copied(), "no name box")?;
    set_edit(name_box, CREATED);
    d.check(cx, "ready-to-create", true);
    press_dialog_button(&d, 1)?;
    if !cx.wait_gone(d.hwnd, 10) {
        let msg = message_box(cx, "create-error").unwrap_or_default();
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return Err(format!("Create did not close the dialog: {msg}"));
    }
    if win::wait_for(secs(10), || cx.fx.exists(CREATED).then_some(())).is_none() {
        cx.rec.finding(
            "create",
            "action",
            "the created task is not in the Task Scheduler",
            None,
        );
    }
    win::key(VK_F5);
    if win::wait_for(secs(10), || app::list_find(cx.tasks, CREATED)).is_none() {
        cx.rec.finding(
            "create",
            "action",
            "the created task doesn't appear in the list",
            None,
        );
    }
    cx.check_main("after-create", true);
    Ok(())
}

fn properties_dialog(cx: &mut Ctx) -> Res {
    cx.select_test_folder()?;
    cx.select_own(TASK)?;
    // Double-click opens Properties.
    let row = need(app::list_find(cx.tasks, TASK), "task row")?;
    let r = need(app::list_row_rect(cx.tasks, row), "row rect")?;
    cx.assert_own_selected(TASK)?;
    win::double_click_at(r.left + 20, (r.top + r.bottom) / 2);
    let d = find_dialog(cx, "properties")?;
    let title = win::text_of(d.hwnd);
    if !title.contains(TASK) {
        win::key(VK_ESCAPE);
        return Err(format!(
            "Properties opened for \"{title}\", not the test task"
        ));
    }
    tab_tour(cx, &d);
    exercise_general(cx, &d)?;
    exercise_triggers(cx, &d)?;
    // One time (the first type) becomes daily.
    edit_trigger(cx, &d, 0, 3)?;
    exercise_actions(cx, &d, false)?;
    exercise_settings(cx, &d)?;

    // Save a change and check it stuck.
    d.show(cx, 0);
    let desc = need(
        of_class(d.page(0)?, "Edit").get(1).copied(),
        "no description box",
    )?;
    set_edit(desc, "Edited by cargo uitest");
    press_dialog_button(&d, 1)?;
    if !cx.wait_gone(d.hwnd, 10) {
        let msg = message_box(cx, "properties-save-error").unwrap_or_default();
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return Err(format!("OK did not close Properties: {msg}"));
    }
    let saved = win::wait_for(secs(8), || cx.status_text().contains("Saved").then_some(()));
    if saved.is_none() {
        cx.rec.finding(
            "properties",
            "action",
            &format!(
                "no \"Saved\" in the status bar after OK: {}",
                cx.status_text()
            ),
            None,
        );
    }
    check_saved_trigger(cx, 3);

    // Edit the trigger again, this time without changing its type.
    cx.select_own(TASK)?;
    cx.menu_command('A', 'P')?;
    let d = find_dialog(cx, "properties-again")?;
    edit_trigger(cx, &d, 1, 4)?;
    press_dialog_button(&d, 1)?;
    if !cx.wait_gone(d.hwnd, 10) {
        let msg = message_box(cx, "properties-again-error").unwrap_or_default();
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return Err(format!("OK did not close Properties: {msg}"));
    }
    check_saved_trigger(cx, 4);

    edit_monthly(cx, false)?;
    edit_monthly(cx, true)?;

    // Reopen with the Action menu and cancel with the button.
    cx.select_own(TASK)?;
    cx.menu_command('A', 'P')?;
    let d = find_dialog(cx, "properties")?;
    d.check(cx, "reopened", false);
    press_dialog_button(&d, 2)?;
    if !cx.wait_gone(d.hwnd, 3) {
        return Err("Cancel did not close Properties".into());
    }
    Ok(())
}

/// Types `file` into the standard Open / Save As dialog that `menu_item` of
/// the Action menu opens, and presses Enter.
fn file_dialog(cx: &mut Ctx, menu_item: char, state: &str, file: &std::path::Path) -> Res {
    cx.menu_command('A', menu_item)?;
    let fd = need(
        cx.wait_window(DIALOG_CLASS, 10),
        &format!("{state}: no file dialog opened"),
    )?;
    // The shell dialog fills in its folder view a moment later.
    win::sleep(1000);
    cx.rec.snap_rect(state, win::rect_of(fd));
    win::activate(fd);
    // The focus starts in "File name"; Alt+N puts it there in any case.
    win::key_with(&[VK_MENU], vk('N'));
    win::key_with(&[VK_CONTROL], vk('A'));
    win::type_text(&file.display().to_string());
    win::key(VK_RETURN);
    if !cx.wait_gone(fd, 5) {
        win::activate(fd);
        win::key(VK_ESCAPE);
        return Err(format!(
            "{state}: the file dialog did not take the file name"
        ));
    }
    Ok(())
}

/// Action > Export… writes the test task to a file, Action > Import Task…
/// reads it back as a new task named after the file, and a file that isn't
/// a task gives an error instead of a dialog.
fn xml_export_import(cx: &mut Ctx) -> Res {
    let dir = std::env::temp_dir().join("tasksched-uitest");
    std::fs::create_dir_all(&dir).map_err(|e| format!("temp folder: {e}"))?;
    let file = dir.join(format!("{IMPORTED}.xml"));
    let _ = std::fs::remove_file(&file);

    cx.select_test_folder()?;
    cx.select_own(TASK)?;
    file_dialog(cx, 'X', "export-save-dialog", &file)?;
    let exported = win::wait_for(secs(8), || {
        cx.status_text().contains("Exported").then_some(())
    });
    if exported.is_none() {
        cx.rec.finding(
            "export",
            "action",
            &format!("no \"Exported\" in the status bar: {}", cx.status_text()),
            None,
        );
    }
    let bytes = std::fs::read(&file).map_err(|e| format!("the exported file: {e}"))?;
    if !bytes.starts_with(&[0xFF, 0xFE]) {
        cx.rec.finding(
            "export",
            "file",
            "the exported file is not UTF-16 LE with a byte-order mark",
            None,
        );
    }
    match tasksched::xml::decode(&bytes) {
        Ok(text) if text.contains("<Task") && text.contains("cmd.exe") => {}
        Ok(_) => cx.rec.finding(
            "export",
            "file",
            "the exported file doesn't hold the test task",
            None,
        ),
        Err(e) => cx
            .rec
            .finding("export", "file", &format!("unreadable export: {e}"), None),
    }
    cx.check_main("after-export", true);

    // Import it: the Create Task dialog opens with the file's name.
    file_dialog(cx, 'I', "import-open-dialog", &file)?;
    let d = find_dialog(cx, "import")?;
    let title = win::text_of(d.hwnd);
    let name_box = need(of_class(d.page(0)?, "Edit").first().copied(), "no name box")?;
    let name = win::text_of(name_box);
    d.check(cx, "opened", true);
    if name != IMPORTED || title != "Create Task" {
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return Err(format!(
            "Import opened \"{title}\" with the name \"{name}\", expected Create Task / {IMPORTED}"
        ));
    }
    d.show(cx, 2);
    d.check(cx, "actions", false);
    press_dialog_button(&d, 1)?;
    if !cx.wait_gone(d.hwnd, 10) {
        let msg = message_box(cx, "import-error").unwrap_or_default();
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return Err(format!("Create did not close the imported task: {msg}"));
    }
    if win::wait_for(secs(10), || cx.fx.exists(IMPORTED).then_some(())).is_none() {
        cx.rec.finding(
            "import",
            "action",
            "the imported task is not in the Task Scheduler",
            None,
        );
    }
    cx.front();
    win::key(VK_F5);
    if win::wait_for(secs(10), || app::list_find(cx.tasks, IMPORTED)).is_none() {
        cx.rec.finding(
            "import",
            "action",
            "the imported task doesn't appear in the list",
            None,
        );
    }
    cx.check_main("after-import", true);

    // A file that isn't a task: an error box, no dialog, nothing registered.
    let bad = dir.join("not a task.xml");
    std::fs::write(&bad, b"this is not XML").map_err(|e| format!("temp file: {e}"))?;
    file_dialog(cx, 'I', "import-bad-open-dialog", &bad)?;
    match message_box(cx, "import-bad-message") {
        Some(t) if t.contains("import") => cx.rec.say(&format!("Importing a bad file says: {t}")),
        Some(t) => cx.rec.finding(
            "import",
            "action",
            &format!("unexpected message for a bad file: {t}"),
            None,
        ),
        None => cx.rec.finding(
            "import",
            "action",
            "importing a file that isn't a task showed no error",
            None,
        ),
    }
    if let Some(h) = cx.wait_window(DLG_CLASS, 1) {
        cx.rec.finding(
            "import",
            "action",
            "a bad file still opened the Create Task dialog",
            None,
        );
        win::activate(h);
        win::key(VK_ESCAPE);
    }
    let _ = std::fs::remove_file(&bad);
    let _ = std::fs::remove_file(&file);
    Ok(())
}

/// The "Run as" fields of the General tab.
struct RunAsFields {
    account: HWND,
    logon: HWND,
    password: HWND,
}

fn run_as_fields(d: &Dlg) -> Result<RunAsFields, String> {
    let page = d.page(0)?;
    let combo = need(by_id(page, ID_ACCOUNT), "no Run as box")?;
    Ok(RunAsFields {
        account: need(of_class(combo, "Edit").first().copied(), "no account field")?,
        logon: need(by_id(page, ID_LOGON), "no When box")?,
        password: need(
            win::children(page)
                .iter()
                // ES_PASSWORD
                .find(|w| w.class.eq_ignore_ascii_case("Edit") && w.style & 0x20 != 0)
                .map(|w| w.hwnd),
            "no password box",
        )?,
    })
}

impl RunAsFields {
    /// Types the account and picks the `when`-th item with the keyboard, then
    /// checks which fields that leaves usable.
    fn fill(
        &self,
        cx: &mut Ctx,
        d: &Dlg,
        account: &str,
        when: Option<usize>,
        wants_password: bool,
    ) {
        set_edit(self.account, account);
        if let Some(n) = when {
            win::click(self.logon);
            win::key(VK_ESCAPE);
            win::key(VK_HOME);
            for _ in 0..n {
                win::key(VK_DOWN);
            }
        }
        win::sleep(200);
        // SAFETY: plain queries.
        let (logon, password) = unsafe {
            (
                IsWindowEnabled(self.logon).as_bool(),
                IsWindowEnabled(self.password).as_bool(),
            )
        };
        if logon != when.is_some() || password != wants_password {
            cx.rec.finding(
                &d.name,
                "action",
                &format!(
                    "{account}, choice {when:?}: When is {}, Password is {}",
                    if logon { "enabled" } else { "greyed out" },
                    if password { "enabled" } else { "greyed out" },
                ),
                None,
            );
        }
        if when.is_some() && app::combo_selected(self.logon) != when {
            cx.rec.finding(
                &d.name,
                "keyboard",
                &format!("arrow keys did not pick choice {when:?} of When"),
                None,
            );
        }
    }
}

/// Presses OK or Create and waits for the task to be saved.
fn save_dialog(cx: &mut Ctx, d: &Dlg, state: &str) -> Res {
    press_dialog_button(d, 1)?;
    if cx.wait_gone(d.hwnd, 10) {
        return Ok(());
    }
    let msg = message_box(cx, state).unwrap_or_default();
    // A warning after a save closes the dialog by itself.
    if cx.wait_gone(d.hwnd, 2) {
        cx.rec.say(&format!("{state} says: {msg}"));
        return Ok(());
    }
    win::activate(d.hwnd);
    win::key(VK_ESCAPE);
    Err(format!("{state}: the dialog stayed open: {msg}"))
}

fn expect_xml(cx: &mut Ctx, state: &str, parts: &[&str]) {
    let xml = cx.fx.xml_of(RUN_AS).unwrap_or_default();
    for p in parts {
        if !xml.contains(p) {
            cx.rec
                .finding(state, "action", &format!("the saved task has no {p}"), None);
        }
    }
}

/// Every choice of account and when, and, in the sandbox, saving a task for a
/// throwaway account and then for SYSTEM.
fn run_as(cx: &mut Ctx) -> Res {
    cx.select_test_folder()?;
    cx.front();
    win::key_with(&[VK_CONTROL], vk('N'));
    let d = find_dialog(cx, "run-as")?;
    let f = run_as_fields(&d)?;
    let own = win::text_of(f.account);

    // Both drop-down lists, open. Esc closes the list and not the dialog.
    for (id, what) in [(ID_ACCOUNT, "accounts"), (ID_LOGON, "when")] {
        let cb = need(by_id(d.page(0)?, id), "no drop-down box")?;
        let r = win::rect_of(cb);
        win::click_at(r.right - 8, (r.top + r.bottom) / 2);
        if let Some(lb) = cx.wait_window("ComboLBox", 2) {
            win::sleep(200);
            let r = union(win::frame_of(d.hwnd), win::rect_of(lb));
            cx.rec.snap_rect(&format!("run-as-{what}-open"), r);
        } else {
            cx.rec
                .finding("run-as", "click", &format!("{what}: no list opens"), None);
        }
        win::key(VK_ESCAPE);
        win::sleep(200);
        if !win::alive(d.hwnd) {
            return Err("Esc in an open drop-down closed the whole dialog".into());
        }
    }

    // Picking SYSTEM from the list with the keyboard counts like typing it.
    win::click(f.account);
    win::key(VK_DOWN);
    win::key(VK_DOWN);
    win::sleep(200);
    let picked = win::text_of(f.account);
    // SAFETY: plain query.
    if picked == own || unsafe { IsWindowEnabled(f.logon) }.as_bool() {
        cx.rec.finding(
            "run-as",
            "keyboard",
            &format!("picking \"{picked}\" from the account list has no effect"),
            None,
        );
    }

    f.fill(cx, &d, "SYSTEM", None, false);
    d.check(cx, "system", true);
    f.fill(cx, &d, "NETWORK SERVICE", None, false);
    d.check(cx, "network-service", true);
    f.fill(cx, &d, &own, Some(0), false);
    d.check(cx, "logged-on", true);
    f.fill(cx, &d, &own, Some(2), false);
    d.check(cx, "no-password", true);
    f.fill(cx, &d, &own, Some(1), true);
    d.check(cx, "with-password", true);

    // A name and an action, so that only the password is missing.
    let name_box = need(of_class(d.page(0)?, "Edit").first().copied(), "no name box")?;
    set_edit(name_box, RUN_AS);
    d.show(cx, 2);
    let page = d.page(2)?;
    let path = need(of_class(page, "Edit").first().copied(), "no program box")?;
    set_edit(path, "cmd.exe");
    win::click(need(by_id(page, ID_ACT_ADD), "no Add as new button")?);
    d.show(cx, 0);
    press_dialog_button(&d, 1)?;
    match message_box(cx, "run-as-no-password-message") {
        Some(t) if t.contains("password") => {}
        t => cx.rec.finding(
            "run-as",
            "action",
            &format!("Create without the password says {t:?}"),
            None,
        ),
    }

    if !std::env::args().any(|a| a == crate::sandbox::THROWAWAY_ACCOUNT) {
        cx.rec
            .say("Saving for another account is only tested in the sandbox.");
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return if cx.wait_gone(d.hwnd, 3) {
            Ok(())
        } else {
            Err("Esc did not close Create Task".into())
        };
    }

    // The sandbox and this account are gone after the run. At most 14
    // characters, or `net user` stops to ask.
    let (user, password) = ("uitest-user", "Tmp-Pass-2026!");
    let made = Command::new("net")
        .args(["user", user, password, "/add"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !made {
        win::activate(d.hwnd);
        win::key(VK_ESCAPE);
        return Err("could not make the throwaway account".into());
    }

    // Wrong password: refused, and the dialog keeps everything.
    f.fill(cx, &d, user, Some(1), true);
    set_edit(f.password, "not-the-password");
    press_dialog_button(&d, 1)?;
    match message_box(cx, "run-as-wrong-password-message") {
        Some(t) => cx.rec.say(&format!("A wrong password says: {t}")),
        None => cx
            .rec
            .finding("run-as", "action", "a wrong password gave no message", None),
    }
    if !win::alive(d.hwnd) {
        return Err("the dialog closed after a wrong password".into());
    }
    set_edit(f.password, password);
    d.check(cx, "ready", true);
    save_dialog(cx, &d, "run-as-create")?;
    expect_xml(
        cx,
        "run-as-create",
        &["<LogonType>Password</LogonType>", "<UserId>"],
    );

    // Properties shows it, and changes it to SYSTEM.
    cx.front();
    win::key(VK_F5);
    need(
        win::wait_for(secs(10), || app::list_find(cx.tasks, RUN_AS)),
        "the new task isn't listed",
    )?;
    cx.select_own(RUN_AS)?;
    cx.menu_command('A', 'P')?;
    let d = find_dialog(cx, "run-as-properties")?;
    let f = run_as_fields(&d)?;
    d.check(cx, "opened", true);
    let shown = win::text_of(f.account);
    if !shown.to_lowercase().ends_with(user) || app::combo_selected(f.logon) != Some(1) {
        cx.rec.finding(
            "run-as-properties",
            "action",
            &format!("Properties shows \"{shown}\" and not the saved account"),
            None,
        );
    }
    f.fill(cx, &d, "SYSTEM", None, false);
    save_dialog(cx, &d, "run-as-system")?;
    expect_xml(cx, "run-as-system", &["<UserId>S-1-5-18</UserId>"]);
    cx.check_main("after-run-as", true);
    Ok(())
}

fn delete_created(cx: &mut Ctx) -> Res {
    for name in [CREATED, IMPORTED, RUN_AS, TASK] {
        if app::list_find(cx.tasks, name).is_none() {
            continue;
        }
        cx.select_own(name)?;
        win::key(VK_DELETE);
        let mb = need(cx.wait_window(DIALOG_CLASS, 3), "Delete asked nothing")?;
        win::sleep(200);
        let text = by_id(mb, 0xFFFF).map(win::text_of).unwrap_or_default();
        cx.rec.check(&format!("delete-confirm-{name}"), mb, true);
        // Only ever say Yes to a question about our own task.
        if text.contains(name) && Fixture::owns(name) && cx.assert_own_selected(name).is_ok() {
            let yes = need(by_id(mb, IDYES), "no Yes button")?;
            win::activate(mb);
            win::click(yes);
        } else {
            win::activate(mb);
            win::key(VK_ESCAPE);
            return Err(format!("unexpected delete question: {text}"));
        }
        if win::wait_for(secs(10), || {
            app::list_find(cx.tasks, name).is_none().then_some(())
        })
        .is_none()
        {
            cx.rec.finding(
                "delete",
                "action",
                &format!("{name} still listed after Delete"),
                None,
            );
        }
    }
    cx.check_main("after-delete", true);
    Ok(())
}

fn exit_app(cx: &mut Ctx) -> Res {
    cx.menu_command('F', 'X')?;
    if !cx.wait_gone(cx.main, 5) {
        return Err("File > Exit did not close the app within 5 s".into());
    }
    Ok(())
}
