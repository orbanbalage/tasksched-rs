//! UI test for the app icon: what Explorer and the window actually show.
//!
//! Not part of a normal `cargo test`. Run it on Windows, after a build, with
//!
//! ```text
//! cargo test --release --test icon_ui -- --ignored --nocapture
//! ```
//!
//! It checks three things, at every size Explorer uses for its views
//! (Small/List/Details 16, Content 32, Medium/Tiles 48, Large 96, Extra large
//! 256) times the display scales 100 to 200 %:
//!
//! 1. `tasksched.exe` itself holds an icon at that size (what Explorer reads
//!    from the file, via `SHDefExtractIconW`).
//! 2. The Shell's own image for the file at that size (`IShellItemImageFactory`,
//!    the call Explorer's views draw with). If this one fails while 1 passes,
//!    Windows' icon cache is stale, not the build.
//! 3. The running window's class icons, which the title bar, the taskbar and
//!    Alt+Tab use.
//!
//! An image passes when it is the clock icon, not the stock exe icon: Rust
//! orange in the top-right quarter (the wedge) and in the bottom half (the
//! "rs"). Every image is also saved as a PNG under
//! `target\tmp\icon_ui\` for a look by eye.
//!
//! It starts the app once, for a few seconds, and never clicks or types.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    ReleaseDC, SelectObject,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DI_NORMAL, DestroyIcon, DrawIconEx, FindWindowExW, GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW,
    GetIconInfo, GetWindowThreadProcessId, HICON, ICONINFO,
};
use windows::core::{PCWSTR, w};

/// Explorer view sizes at 100 % (16, 32, 48, 96, 256) times the display
/// scales 100, 125, 150, 175 and 200 %, capped at 256.
const EXPLORER_SIZES: [u32; 16] = [
    16, 20, 24, 28, 32, 40, 48, 56, 60, 64, 72, 84, 96, 120, 144, 256,
];

/// A rendered image, top-down rows of BGRA bytes.
struct Image {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

impl Image {
    fn px(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.w + x) * 4) as usize;
        [
            self.bgra[i],
            self.bgra[i + 1],
            self.bgra[i + 2],
            self.bgra[i + 3],
        ]
    }

    /// Counts Rust-orange pixels (#D34516 and its lighter wedge tint) in the
    /// top-right quarter and in the bottom half.
    fn orange(&self) -> (u32, u32) {
        let (mut wedge, mut rs) = (0, 0);
        for y in 0..self.h {
            for x in 0..self.w {
                let [b, g, r, _] = self.px(x, y);
                let (r, g, b) = (i32::from(r), i32::from(g), i32::from(b));
                let is_orange = r >= 150 && r - g >= 60 && r - b >= 90 && g >= 25;
                if !is_orange {
                    continue;
                }
                if y < self.h / 2 && x >= self.w / 2 {
                    wedge += 1;
                } else if y > self.h / 2 {
                    rs += 1;
                }
            }
        }
        (wedge, rs)
    }

    /// Fails with a reason unless this looks like our clock icon.
    fn check(&self, what: &str) -> Result<(), String> {
        let (wedge, rs) = self.orange();
        let area = self.w * self.h;
        // The wedge covers about a sixth of the icon; the rs about 1-3 %.
        let wedge_min = (area / 40).max(4);
        let rs_min = (area / 400).max(2);
        if wedge < wedge_min {
            return Err(format!(
                "{what} {}x{}: no orange quarter ({wedge} px, want {wedge_min}+): not our icon",
                self.w, self.h
            ));
        }
        if rs < rs_min {
            return Err(format!(
                "{what} {}x{}: no \"rs\" ({rs} orange px in the bottom half, want {rs_min}+)",
                self.w, self.h
            ));
        }
        Ok(())
    }

    fn save_png(&self, path: &Path) {
        let mut rgba = Vec::with_capacity(self.bgra.len());
        for [b, g, r, a] in self.bgra.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[*r, *g, *b, *a]);
        }
        std::fs::write(path, png(self.w, self.h, &rgba)).expect("write PNG");
    }
}

/// Draws `icon` at `size` x `size` onto a transparent 32-bit image.
fn render_icon(icon: HICON, size: u32) -> Image {
    let mut bmi = bitmap_info(size, size);
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `bmi` and `bits` are live locals for each call. CreateDIBSection
    // returns a bitmap whose `bits` buffer holds size*size*4 bytes (32 bpp,
    // top-down, as set in `bmi`) and stays valid until DeleteObject below,
    // which runs after the copy. The DC is ours and deleted at the end.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bmp = CreateDIBSection(
            Some(dc),
            &raw mut bmi,
            DIB_RGB_COLORS,
            &raw mut bits,
            None,
            0,
        )
        .expect("CreateDIBSection");
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        DrawIconEx(dc, 0, 0, icon, size as i32, size as i32, 0, None, DI_NORMAL)
            .expect("DrawIconEx");
        let len = (size * size * 4) as usize;
        let bgra = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(dc);
        Image {
            w: size,
            h: size,
            bgra,
        }
    }
}

/// Copies a bitmap's pixels out as 32-bit top-down BGRA.
fn read_bitmap(bmp: HBITMAP) -> Image {
    let mut info = BITMAP::default();
    // SAFETY: `info` is a writable BITMAP and its exact size is passed.
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(bmp.0),
            size_of::<BITMAP>() as i32,
            Some((&raw mut info).cast()),
        )
    };
    assert!(got > 0, "GetObjectW failed");
    let (w, h) = (info.bmWidth as u32, info.bmHeight.unsigned_abs());
    let mut bmi = bitmap_info(w, h);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    // SAFETY: `bgra` holds w*h*4 bytes, exactly h rows of the 32-bpp format
    // that `bmi` asks for. The screen DC is released right after.
    let lines = unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(
            dc,
            bmp,
            0,
            h,
            Some(bgra.as_mut_ptr().cast()),
            &raw mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        n
    };
    assert_eq!(lines, h as i32, "GetDIBits read {lines} of {h} rows");
    Image { w, h, bgra }
}

fn bitmap_info(w: u32, h: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn wide(s: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tasksched"))
}

fn out_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("icon_ui");
    std::fs::create_dir_all(&dir).expect("create output folder");
    dir
}

/// Panics with every failure at once, so one run shows the whole picture.
fn report(failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{} icon check(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
#[ignore = "UI test: needs Windows and a build; run with -- --ignored"]
fn exe_holds_the_icon_at_every_explorer_size() {
    let path = wide(&exe());
    let dir = out_dir();
    let mut failures = Vec::new();
    for size in EXPLORER_SIZES {
        let mut icon = HICON::default();
        // SAFETY: `path` is a NUL-terminated UTF-16 string that outlives the
        // call; `icon` is a writable HICON. Index 0 is the first icon group.
        let hr = unsafe {
            SHDefExtractIconW(PCWSTR(path.as_ptr()), 0, 0, Some(&raw mut icon), None, size)
        };
        if hr.is_err() || icon.is_invalid() {
            failures.push(format!(
                "file {size}x{size}: SHDefExtractIconW failed ({hr:?})"
            ));
            continue;
        }
        let img = render_icon(icon, size);
        // SAFETY: `icon` came from SHDefExtractIconW above and is ours to free.
        let _ = unsafe { DestroyIcon(icon) };
        img.save_png(&dir.join(format!("file-{size:03}.png")));
        if let Err(e) = img.check("file") {
            failures.push(e);
        }
    }
    report(failures);
}

#[test]
#[ignore = "UI test: needs Windows and a build; run with -- --ignored"]
fn explorer_shows_the_icon_at_every_view_size() {
    // SAFETY: plain COM initialisation for this test thread.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .expect("CoInitializeEx");
    let path = wide(&exe());
    // SAFETY: `path` is NUL-terminated UTF-16 and outlives the call.
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None) }
            .expect("SHCreateItemFromParsingName");
    let dir = out_dir();
    let mut failures = Vec::new();
    for size in EXPLORER_SIZES {
        let want = SIZE {
            cx: size as i32,
            cy: size as i32,
        };
        // SAFETY: `factory` is a live COM object; GetImage returns a new
        // bitmap that we own and delete below.
        let bmp = match unsafe { factory.GetImage(want, SIIGBF_ICONONLY) } {
            Ok(b) => b,
            Err(e) => {
                failures.push(format!("explorer {size}x{size}: GetImage failed ({e})"));
                continue;
            }
        };
        let img = read_bitmap(bmp);
        // SAFETY: `bmp` came from GetImage above and is ours to free.
        let _ = unsafe { DeleteObject(HGDIOBJ(bmp.0)) };
        img.save_png(&dir.join(format!("explorer-{size:03}.png")));
        if let Err(e) = img.check("explorer") {
            failures.push(format!(
                "{e} (if the file check passes, Windows' icon cache is stale: copy the exe to a new name)"
            ));
        }
    }
    report(failures);
}

/// Kills the app when the test ends, pass or fail.
struct App(std::process::Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The app's main window, once it exists.
fn main_window(pid: u32, timeout: Duration) -> Option<HWND> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        let mut after: Option<HWND> = None;
        // SAFETY: FindWindowExW walks top-level windows by class name, a
        // static literal; `owner` is a writable u32.
        while let Ok(hwnd) = unsafe { FindWindowExW(None, after, w!("TaskSchedMain"), None) } {
            let mut owner = 0u32;
            // SAFETY: `hwnd` was just returned by FindWindowExW and `owner` is writable.
            unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut owner)) };
            if owner == pid {
                return Some(hwnd);
            }
            after = Some(hwnd);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

#[test]
#[ignore = "UI test: starts the app; run with -- --ignored"]
fn window_title_bar_and_taskbar_use_the_icon() {
    let app = App(Command::new(exe()).spawn().expect("start tasksched.exe"));
    let hwnd = main_window(app.0.id(), Duration::from_secs(15))
        .expect("the app's window did not appear within 15 s");
    let dir = out_dir();
    let mut failures = Vec::new();
    for (index, what) in [(GCLP_HICONSM, "title bar"), (GCLP_HICON, "taskbar")] {
        // SAFETY: `hwnd` is the app's live window. Class icons are shared
        // USER objects, valid while the app runs; we only read them.
        let icon = HICON(unsafe { GetClassLongPtrW(hwnd, index) } as *mut _);
        if icon.is_invalid() {
            failures.push(format!("{what}: the window class has no icon"));
            continue;
        }
        let mut info = ICONINFO::default();
        // SAFETY: `icon` is a valid icon handle; `info` is writable. The
        // bitmaps GetIconInfo creates are ours and deleted below.
        unsafe { GetIconInfo(icon, &raw mut info) }.expect("GetIconInfo");
        let mut bm = BITMAP::default();
        // SAFETY: `bm` is a writable BITMAP and its exact size is passed.
        unsafe {
            GetObjectW(
                HGDIOBJ(info.hbmColor.0),
                size_of::<BITMAP>() as i32,
                Some((&raw mut bm).cast()),
            )
        };
        // SAFETY: both bitmaps came from GetIconInfo above and are ours.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        }
        let size = bm.bmWidth.max(1) as u32;
        let img = render_icon(icon, size);
        img.save_png(&dir.join(format!("window-{}-{size:03}.png", what.replace(' ', "-"))));
        if let Err(e) = img.check(what) {
            failures.push(e);
        }
    }
    drop(app);
    report(failures);
}

/// A minimal PNG encoder (RGBA, 8 bit, uncompressed deflate blocks).
fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut raw = Vec::with_capacity(rgba.len() + h as usize);
    for row in rgba.chunks_exact((w * 4) as usize) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let len = block.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}
