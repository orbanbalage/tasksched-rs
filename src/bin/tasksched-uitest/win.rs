//! Win32 helpers for driving another process's windows: finding windows,
//! real mouse and keyboard input, reading control state through memory in
//! the target process, and screen captures.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

pub fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Polls `f` every 50 ms until it returns `Some` or `timeout` passes.
pub fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if start.elapsed() > timeout {
            return None;
        }
        sleep(50);
    }
}

/// A window as the checks see it.
#[derive(Clone, Debug)]
pub struct Win {
    pub hwnd: HWND,
    pub parent: HWND,
    pub class: String,
    pub text: String,
    /// Window rectangle in screen pixels.
    pub rect: RECT,
    pub style: u32,
    pub visible: bool,
}

pub fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: `buf` is a writable local and its length is passed with it.
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Window text, asked with a timeout so a hung target can't hang us.
pub fn text_of(h: HWND) -> String {
    let mut buf = vec![0u16; 1024];
    let mut got = 0usize;
    // SAFETY: WM_GETTEXT across processes is marshalled by the system into
    // `buf`, a local whose length (in characters) is passed as wparam.
    unsafe {
        let _ = SendMessageTimeoutW(
            h,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1000,
            Some(&raw mut got),
        );
    }
    String::from_utf16_lossy(&buf[..got.min(buf.len())])
}

pub fn rect_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: `r` is a writable local.
    let _ = unsafe { GetWindowRect(h, &raw mut r) };
    r
}

/// The client area in screen coordinates.
pub fn client_screen(h: HWND) -> RECT {
    let mut r = RECT::default();
    let mut p = POINT::default();
    // SAFETY: `r` and `p` are writable locals.
    unsafe {
        let _ = GetClientRect(h, &raw mut r);
        let _ = ClientToScreen(h, &raw mut p);
    }
    RECT {
        left: r.left + p.x,
        top: r.top + p.y,
        right: r.right + p.x,
        bottom: r.bottom + p.y,
    }
}

pub fn describe(h: HWND) -> Win {
    // SAFETY: plain queries on a window handle; a stale one just fails.
    unsafe {
        Win {
            hwnd: h,
            parent: GetParent(h).unwrap_or_default(),
            class: class_of(h),
            text: text_of(h),
            rect: rect_of(h),
            style: GetWindowLongW(h, GWL_STYLE) as u32,
            visible: IsWindowVisible(h).as_bool(),
        }
    }
}

extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
    // SAFETY: `l` is the `&mut Vec<HWND>` that `children`/`top_windows` pass,
    // alive for the whole synchronous enumeration.
    let v = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
    v.push(h);
    TRUE
}

/// Every descendant of `h`, in Z order per parent.
pub fn children(h: HWND) -> Vec<Win> {
    let mut v: Vec<HWND> = Vec::new();
    // SAFETY: `collect` only pushes into `v`, which outlives the call.
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(collect), LPARAM((&raw mut v) as isize));
    }
    v.into_iter().map(describe).collect()
}

pub fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: `pid` is a writable local.
    unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
    pid
}

pub fn thread_of(h: HWND) -> u32 {
    // SAFETY: no out pointer.
    unsafe { GetWindowThreadProcessId(h, None) }
}

/// Visible top-level windows of process `pid`.
pub fn top_windows(pid: u32) -> Vec<Win> {
    let mut v: Vec<HWND> = Vec::new();
    // SAFETY: `collect` only pushes into `v`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM((&raw mut v) as isize));
    }
    v.into_iter()
        .filter(|&h| pid_of(h) == pid)
        .map(describe)
        .filter(|w| w.visible)
        .collect()
}

/// Sends a message with a timeout; `None` if the target didn't answer.
pub fn send(h: HWND, msg: u32, w: usize, l: isize) -> Option<isize> {
    let mut r = 0usize;
    // SAFETY: only integer arguments; anything pointer-like is an address in
    // the target process (see `Remote`), never dereferenced here.
    let ok = unsafe {
        SendMessageTimeoutW(
            h,
            msg,
            WPARAM(w),
            LPARAM(l),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&raw mut r),
        )
    };
    (ok.0 != 0).then_some(r as isize)
}

/// True if the window's thread answers within 2 s.
pub fn responsive(h: HWND) -> bool {
    send(h, WM_NULL, 0, 0).is_some()
}

pub fn post(h: HWND, msg: u32, w: usize, l: isize) {
    // SAFETY: integer arguments only.
    unsafe {
        let _ = PostMessageW(Some(h), msg, WPARAM(w), LPARAM(l));
    }
}

/// A block of memory inside the target process, for control messages that
/// take a pointer (the control reads and writes it in its own process).
pub struct Remote {
    process: HANDLE,
    base: *mut c_void,
    size: usize,
}

impl Remote {
    pub fn new(pid: u32, size: usize) -> Option<Remote> {
        // SAFETY: OpenProcess/VirtualAllocEx take plain values; the handle and
        // the allocation are released in Drop.
        unsafe {
            let process = OpenProcess(
                PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
                false,
                pid,
            )
            .ok()?;
            let base = VirtualAllocEx(
                process,
                None,
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if base.is_null() {
                let _ = CloseHandle(process);
                return None;
            }
            Some(Remote {
                process,
                base,
                size,
            })
        }
    }

    pub fn addr(&self, offset: usize) -> isize {
        self.base as isize + offset as isize
    }

    pub fn write<T: Copy>(&self, offset: usize, v: &T) {
        assert!(offset + size_of::<T>() <= self.size);
        // SAFETY: reads `size_of::<T>()` bytes from `v`, a live reference,
        // into our own allocation in the target, bounds-checked above.
        unsafe {
            let _ = WriteProcessMemory(
                self.process,
                self.base.byte_add(offset),
                (&raw const *v).cast(),
                size_of::<T>(),
                None,
            );
        }
    }

    pub fn read<T: Copy + Default>(&self, offset: usize) -> T {
        assert!(offset + size_of::<T>() <= self.size);
        let mut v = T::default();
        // SAFETY: writes `size_of::<T>()` bytes into `v`, a local of that
        // type, from our own allocation in the target (bounds-checked). Only
        // used for plain C structs and integers, valid for any bit pattern.
        unsafe {
            let _ = ReadProcessMemory(
                self.process,
                self.base.byte_add(offset),
                (&raw mut v).cast(),
                size_of::<T>(),
                None,
            );
        }
        v
    }

    pub fn read_wide(&self, offset: usize, max_chars: usize) -> String {
        assert!(offset + max_chars * 2 <= self.size);
        let mut buf = vec![0u16; max_chars];
        // SAFETY: fills `buf` (exactly `max_chars * 2` bytes) from our own
        // allocation in the target, bounds-checked above.
        unsafe {
            let _ = ReadProcessMemory(
                self.process,
                self.base.byte_add(offset),
                buf.as_mut_ptr().cast(),
                max_chars * 2,
                None,
            );
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // SAFETY: `base` and `process` came from VirtualAllocEx/OpenProcess
        // in `new` and are released exactly once, here.
        unsafe {
            let _ = VirtualFreeEx(self.process, self.base, 0, MEM_RELEASE);
            let _ = CloseHandle(self.process);
        }
    }
}

fn send_inputs(inputs: &[INPUT]) {
    // SAFETY: `inputs` is a live slice and cbSize is the size of one INPUT.
    unsafe {
        SendInput(inputs, size_of::<INPUT>() as i32);
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

pub fn move_to(x: i32, y: i32) {
    // SAFETY: plain coordinates.
    unsafe {
        let _ = SetCursorPos(x, y);
    }
    sleep(40);
}

pub fn click_at(x: i32, y: i32) {
    move_to(x, y);
    send_inputs(&[mouse(MOUSEEVENTF_LEFTDOWN), mouse(MOUSEEVENTF_LEFTUP)]);
    sleep(150);
}

pub fn double_click_at(x: i32, y: i32) {
    move_to(x, y);
    send_inputs(&[
        mouse(MOUSEEVENTF_LEFTDOWN),
        mouse(MOUSEEVENTF_LEFTUP),
        mouse(MOUSEEVENTF_LEFTDOWN),
        mouse(MOUSEEVENTF_LEFTUP),
    ]);
    sleep(200);
}

pub fn right_click_at(x: i32, y: i32) {
    move_to(x, y);
    send_inputs(&[mouse(MOUSEEVENTF_RIGHTDOWN), mouse(MOUSEEVENTF_RIGHTUP)]);
    sleep(200);
}

pub fn center(r: &RECT) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

pub fn click(h: HWND) {
    let (x, y) = center(&rect_of(h));
    click_at(x, y);
}

fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    // Real keyboards send a scan code as well, and some handling (menu
    // mnemonics among it) goes by the scan code.
    // SAFETY: plain value call.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if matches!(
        vk,
        VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_DELETE
    ) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

/// Presses `vk` with the given modifiers held.
pub fn key_with(mods: &[VIRTUAL_KEY], vk: VIRTUAL_KEY) {
    // Modifiers first, on their own, as a person presses them.
    if !mods.is_empty() {
        let down: Vec<INPUT> = mods.iter().map(|&m| key_input(m, false)).collect();
        send_inputs(&down);
        sleep(30);
    }
    let mut v = vec![key_input(vk, false)];
    v.push(key_input(vk, true));
    v.extend(mods.iter().rev().map(|&m| key_input(m, true)));
    send_inputs(&v);
    sleep(120);
}

pub fn key(vk: VIRTUAL_KEY) {
    key_with(&[], vk);
}

/// Types `s` as Unicode characters.
pub fn type_text(s: &str) {
    // "\r\n" would be two Enter presses (an empty line between).
    for c in s.encode_utf16().filter(|&c| c != u16::from(b'\r')) {
        let mk = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wScan: c,
                    dwFlags: KEYEVENTF_UNICODE
                        | if up {
                            KEYEVENTF_KEYUP
                        } else {
                            KEYBD_EVENT_FLAGS(0)
                        },
                    ..Default::default()
                },
            },
        };
        send_inputs(&[mk(false), mk(true)]);
        sleep(15);
    }
    sleep(100);
}

pub fn foreground() -> HWND {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow() }
}

/// Brings `h` to the front by clicking its caption (SetForegroundWindow is
/// refused to background processes).
pub fn activate(h: HWND) {
    if foreground() == h {
        return;
    }
    // SAFETY: plain value call.
    unsafe {
        let _ = SetForegroundWindow(h);
    }
    sleep(100);
    if foreground() != h {
        let r = rect_of(h);
        let c = client_screen(h);
        click_at((r.left + r.right) / 2, (r.top + c.top) / 2 - 2);
    }
}

/// The window that has the keyboard focus in `thread`.
pub fn focus_in(thread: u32) -> HWND {
    let mut gi = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `gi` is a writable local with cbSize set.
    let _ = unsafe { GetGUIThreadInfo(thread, &raw mut gi) };
    gi.hwndFocus
}

/// The visible frame (without the invisible resize borders) in screen pixels.
pub fn frame_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: `r` is a writable RECT and its size is passed with it.
    let ok = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if ok.is_err() { rect_of(h) } else { r }
}

/// Pixels copied from the screen.
pub struct Shot {
    pub rect: RECT,
    pub w: usize,
    pub h: usize,
    pub bgra: Vec<u8>,
}

impl Shot {
    /// Pixel at screen point (x, y) as (r, g, b), if inside the shot.
    pub fn at(&self, x: i32, y: i32) -> Option<(u8, u8, u8)> {
        let (dx, dy) = (x - self.rect.left, y - self.rect.top);
        if dx < 0 || dy < 0 || dx as usize >= self.w || dy as usize >= self.h {
            return None;
        }
        let p = (dy as usize * self.w + dx as usize) * 4;
        Some((self.bgra[p + 2], self.bgra[p + 1], self.bgra[p]))
    }
}

/// Copies `r` from the screen, so it shows exactly what the user sees,
/// stale pixels included.
pub fn capture(r: RECT) -> Option<Shot> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return None;
    }
    // SAFETY: standard screen-to-DIB copy. `bmi` and `bits` are locals that
    // outlive the calls; `bits` points at w*h*4 bytes owned by the DIB, read
    // only while the DIB is alive, and every GDI object is released.
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(
            Some(mem),
            &raw const bmi,
            DIB_RGB_COLORS,
            &raw mut bits,
            None,
            0,
        );
        let out = match dib {
            Ok(dib) if !bits.is_null() => {
                let old = SelectObject(mem, dib.into());
                let _ = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY);
                let _ = GdiFlush();
                let n = (w * h * 4) as usize;
                let data = std::slice::from_raw_parts(bits.cast::<u8>(), n).to_vec();
                SelectObject(mem, old);
                let _ = DeleteObject(dib.into());
                Some(Shot {
                    rect: r,
                    w: w as usize,
                    h: h as usize,
                    bgra: data,
                })
            }
            _ => None,
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        out
    }
}

/// Moves the mouse onto `top`'s title bar, so no hover highlight or tooltip
/// lands in a screenshot.
pub fn park_mouse(top: HWND) {
    let r = frame_of(top);
    move_to((r.left + r.right) / 2, r.top + 8);
}

/// Top-level windows of `pid` with this class.
pub fn windows_of_class(pid: u32, class: &str) -> Vec<Win> {
    top_windows(pid)
        .into_iter()
        .filter(|w| w.class == class)
        .collect()
}

/// True while `h` is a window that exists.
pub fn alive(h: HWND) -> bool {
    // SAFETY: plain query; a destroyed handle returns false.
    unsafe { IsWindow(Some(h)) }.as_bool()
}

/// The whole primary screen in screen pixels.
pub fn screen_rect() -> RECT {
    // SAFETY: GetSystemMetrics takes and returns plain integers.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    }
}
