//! Automatic layout checks on a window and everything inside it.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app;
use crate::win::{self, Remote, Shot, Win};

// Static control styles (low bits of the style).
const SS_RIGHT: u32 = 2;
const SS_LEFTNOWORDWRAP: u32 = 12;

pub struct Finding {
    pub check: &'static str,
    pub detail: String,
}

fn intersect(a: &RECT, b: &RECT) -> Option<RECT> {
    let r = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

fn contains(outer: &RECT, inner: &RECT, slack: i32) -> bool {
    inner.left >= outer.left - slack
        && inner.top >= outer.top - slack
        && inner.right <= outer.right + slack
        && inner.bottom <= outer.bottom + slack
}

fn inside(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn name(w: &Win) -> String {
    if w.text.is_empty() {
        format!("{} {:?}", w.class, w.hwnd.0)
    } else {
        format!("{} \"{}\"", w.class, w.text.replace('\n', " "))
    }
}

fn is_groupbox(w: &Win) -> bool {
    w.class.eq_ignore_ascii_case("Button") && (w.style & 0xF) == BS_GROUPBOX as u32
}

fn is_checkbox(w: &Win) -> bool {
    w.class.eq_ignore_ascii_case("Button")
        && matches!(
            w.style & 0xF,
            x if x == BS_CHECKBOX as u32
                || x == BS_AUTOCHECKBOX as u32
                || x == BS_RADIOBUTTON as u32
                || x == BS_AUTORADIOBUTTON as u32
                || x == BS_3STATE as u32
                || x == BS_AUTO3STATE as u32
        )
}

fn is_pushbutton(w: &Win) -> bool {
    w.class.eq_ignore_ascii_case("Button")
        && matches!(w.style & 0xF, x if x == BS_PUSHBUTTON as u32 || x == BS_DEFPUSHBUTTON as u32)
}

fn is_text_static(w: &Win) -> bool {
    w.class.eq_ignore_ascii_case("Static") && (w.style & 0x1F) <= SS_RIGHT
}

/// The text of a standard message box. Windows sizes the box to its text and
/// lays it out itself, so our own width estimate (a few pixels off there)
/// says nothing about the app.
fn is_message_text(w: &Win) -> bool {
    is_text_static(w)
        && win::class_of(w.parent) == "#32770"
        && matches!(app::ctrl_id(w.hwnd), -1 | 0xFFFF)
}

/// Windows that are meant to sit on top of (or inside) their siblings.
fn layered(w: &Win) -> bool {
    is_groupbox(w) || w.class == "SysTabControl32" || w.class == "TaskSchedPage"
}

/// A copy of the app's UI font (the system message font) for measuring.
pub struct Measure {
    dc: HDC,
    font: HFONT,
    old: HGDIOBJ,
}

impl Measure {
    pub fn new() -> Measure {
        // SAFETY: `ncm` is a local with cbSize set, passed with its size; the
        // DC and font are released in Drop.
        unsafe {
            let mut ncm = NONCLIENTMETRICSW {
                cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                ..Default::default()
            };
            let _ = SystemParametersInfoW(
                SPI_GETNONCLIENTMETRICS,
                ncm.cbSize,
                Some((&raw mut ncm).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            let font = CreateFontIndirectW(&raw const ncm.lfMessageFont);
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, font.into());
            Measure { dc, font, old }
        }
    }

    /// Width and height of one line of `s`, without mnemonic ampersands.
    pub fn extent(&self, s: &str) -> (i32, i32) {
        let t: Vec<u16> = s
            .replace("&&", "\u{1}")
            .replace('&', "")
            .replace('\u{1}', "&")
            .encode_utf16()
            .collect();
        let mut sz = SIZE::default();
        // SAFETY: `t` and `sz` are locals; the DC is ours.
        unsafe {
            let _ = GetTextExtentPoint32W(self.dc, &t, &raw mut sz);
        }
        (sz.cx, sz.cy)
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        // SAFETY: the objects were created in `new` and are freed once here.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.font.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Runs every static check over the visible windows inside `top`, using
/// `shot` (a capture of `top`) for the colour checks.
pub fn run(top: HWND, shot: Option<&Shot>, m: &Measure) -> Vec<Finding> {
    let all: Vec<Win> = win::children(top)
        .into_iter()
        .filter(|w| w.visible)
        .collect();
    // SAFETY: plain query.
    let dpi = unsafe { GetDpiForWindow(top) }.max(96) as i32;
    let px = |v: i32| v * dpi / 96;
    let mut out = Vec::new();

    for w in &all {
        // Inside the parent's client area?
        if !w.parent.is_invalid() {
            let pc = win::client_screen(w.parent);
            let pclass = win::class_of(w.parent);
            // ComboBox and DateTimePicker draw their own children's frames,
            // and a list view sizes its header to the columns' total width
            // (clipped by the list, so nothing shows outside it).
            let own_header = pclass == "SysListView32" && w.class == "SysHeader32";
            if !matches!(pclass.as_str(), "ComboBox" | "SysDateTimePick32")
                && !own_header
                && !contains(&pc, &w.rect, 1)
            {
                out.push(Finding {
                    check: "outside parent",
                    detail: format!(
                        "{} sticks out of its parent {} (control {:?}, parent client {:?})",
                        name(w),
                        pclass,
                        rect_tuple(&w.rect),
                        rect_tuple(&pc)
                    ),
                });
            }
        }
        // Text cut off.
        let (tw, th) = m.extent(&w.text);
        let cw = w.rect.right - w.rect.left;
        let ch = w.rect.bottom - w.rect.top;
        if !w.text.is_empty() && !w.text.contains('\n') {
            let avail = if is_checkbox(w) {
                // SAFETY: plain query.
                cw - unsafe { GetSystemMetricsForDpi(SM_CXMENUCHECK, dpi as u32) } - px(4)
            } else if is_pushbutton(w) {
                cw - px(8)
            } else if is_text_static(w) && !is_message_text(w) {
                cw
            } else {
                i32::MAX
            };
            if tw > avail {
                let lines = if is_text_static(w) && (w.style & 0x1F) != SS_LEFTNOWORDWRAP {
                    (ch / th.max(1)).max(1)
                } else {
                    1
                };
                if tw > avail * lines {
                    out.push(Finding {
                        check: "text cut off",
                        detail: format!(
                            "{} needs {tw} px but has {avail} px{}",
                            name(w),
                            if lines > 1 {
                                format!(" x {lines} lines")
                            } else {
                                String::new()
                            }
                        ),
                    });
                }
            }
            if th > ch + 1 && (is_text_static(w) || is_checkbox(w) || is_pushbutton(w)) {
                out.push(Finding {
                    check: "text cut off",
                    detail: format!("{} is {ch} px tall, text needs {th} px", name(w)),
                });
            }
        }
        // Scrollbars with nothing to scroll.
        out.extend(scrollbar_findings(w));
        // List column headers that cut off their own title.
        if w.class == "SysListView32" {
            out.extend(header_findings(w, m, px(14)));
        }
        if w.class == "msctls_statusbar32" {
            out.extend(status_findings(w, m));
        }
    }

    // Siblings covering each other.
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            if a.parent != b.parent || layered(a) || layered(b) {
                continue;
            }
            if let Some(r) = intersect(&a.rect, &b.rect)
                && r.right - r.left > 2
                && r.bottom - r.top > 2
            {
                out.push(Finding {
                    check: "overlap",
                    detail: format!(
                        "{} and {} overlap by {}x{} px",
                        name(a),
                        name(b),
                        r.right - r.left,
                        r.bottom - r.top
                    ),
                });
            }
        }
    }

    // Labels and checkboxes whose background differs from what's around them.
    if let Some(shot) = shot {
        for w in &all {
            if !(is_text_static(w) || is_checkbox(w)) || w.text.is_empty() {
                continue;
            }
            let (tw, _) = m.extent(&w.text);
            let inner_x = w.rect.right - 2;
            let text_end = if is_checkbox(w) {
                w.rect.left + px(20) + tw
            } else {
                w.rect.left + tw
            };
            if inner_x <= text_end + px(4) {
                continue;
            }
            let y = (w.rect.top + w.rect.bottom) / 2;
            let outer_x = w.rect.right + px(3);
            if all
                .iter()
                .any(|o| o.hwnd != w.hwnd && !layered(o) && inside(&o.rect, outer_x, y))
                || !inside(&win::client_screen(w.parent), outer_x, y)
            {
                continue;
            }
            if let (Some(a), Some(b)) = (shot.at(inner_x, y), shot.at(outer_x, y))
                && colour_gap(a, b) > 6
            {
                out.push(Finding {
                    check: "label background",
                    detail: format!(
                        "{} is painted {:?} but the area around it is {:?}",
                        name(w),
                        a,
                        b
                    ),
                });
            }
        }
    }
    out
}

fn colour_gap(a: (u8, u8, u8), b: (u8, u8, u8)) -> i32 {
    (a.0 as i32 - b.0 as i32)
        .abs()
        .max((a.1 as i32 - b.1 as i32).abs())
        .max((a.2 as i32 - b.2 as i32).abs())
}

pub fn rect_tuple(r: &RECT) -> (i32, i32, i32, i32) {
    (r.left, r.top, r.right - r.left, r.bottom - r.top)
}

fn scrollbar_findings(w: &Win) -> Vec<Finding> {
    let mut out = Vec::new();
    for (obj, bar, label) in [
        (OBJID_VSCROLL, SB_VERT, "vertical"),
        (OBJID_HSCROLL, SB_HORZ, "horizontal"),
    ] {
        let mut sbi = SCROLLBARINFO {
            cbSize: size_of::<SCROLLBARINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `sbi` is a writable local with cbSize set.
        if unsafe { GetScrollBarInfo(w.hwnd, obj, &raw mut sbi) }.is_err() {
            continue;
        }
        let state = sbi.rgstate[0];
        if state & STATE_SYSTEM_INVISIBLE.0 != 0 || state & STATE_SYSTEM_OFFSCREEN.0 != 0 {
            continue;
        }
        let mut si = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE,
            ..Default::default()
        };
        // SAFETY: `si` is a writable local with cbSize and fMask set.
        let _ = unsafe { GetScrollInfo(w.hwnd, bar, &raw mut si) };
        let range = si.nMax - si.nMin + 1;
        let disabled = state & STATE_SYSTEM_UNAVAILABLE.0 != 0;
        if disabled || (si.nPage > 0 && range <= si.nPage as i32) {
            out.push(Finding {
                check: "empty scrollbar",
                detail: format!(
                    "{} shows a {label} scrollbar with nothing to scroll{}",
                    name(w),
                    if disabled { " (greyed out)" } else { "" }
                ),
            });
        }
    }
    out
}

fn header_findings(lv: &Win, m: &Measure, pad: i32) -> Vec<Finding> {
    let mut out = Vec::new();
    let Some(r) = Remote::new(win::pid_of(lv.hwnd), size_of::<LVCOLUMNW>() + 1024) else {
        return out;
    };
    let text_at = size_of::<LVCOLUMNW>();
    for i in 0..32 {
        let col = LVCOLUMNW {
            mask: LVCF_TEXT | LVCF_WIDTH,
            pszText: windows::core::PWSTR(r.addr(text_at) as *mut u16),
            cchTextMax: 256,
            ..Default::default()
        };
        r.write(0, &col);
        if win::send(lv.hwnd, LVM_GETCOLUMNW, i, r.addr(0)) != Some(1) {
            break;
        }
        let got: LVCOLUMNW = r.read(0);
        let title = r.read_wide(text_at, 256);
        let (tw, _) = m.extent(&title);
        if got.cx > 0 && tw + pad > got.cx {
            out.push(Finding {
                check: "text cut off",
                detail: format!(
                    "{}: column \"{title}\" is {} px wide, its title needs {} px",
                    name(lv),
                    got.cx,
                    tw + pad
                ),
            });
        }
    }
    out
}

fn status_findings(sb: &Win, m: &Measure) -> Vec<Finding> {
    let mut out = Vec::new();
    let parts = win::send(sb.hwnd, SB_GETPARTS, 0, 0)
        .unwrap_or(1)
        .clamp(1, 16) as usize;
    for part in 0..parts {
        let Some(len) = win::send(sb.hwnd, SB_GETTEXTLENGTHW, part, 0) else {
            continue;
        };
        let len = (len & 0xFFFF) as usize;
        let Some(r) = Remote::new(win::pid_of(sb.hwnd), (len + 1) * 2 + 32) else {
            continue;
        };
        let _ = win::send(sb.hwnd, SB_GETTEXTW, part, r.addr(0));
        let text = r.read_wide(0, len + 1);
        let _ = win::send(sb.hwnd, SB_GETRECT, part, r.addr(0));
        let rc: RECT = r.read(0);
        let (tw, _) = m.extent(&text);
        // Parts draw their text inset by a few pixels on each side; the last
        // part also gives way to the size grip.
        let mut width = rc.right - rc.left - 6;
        if part + 1 == parts {
            width = width.min(sb.rect.right - sb.rect.left - rc.left - 24);
        }
        if tw > width {
            out.push(Finding {
                check: "text cut off",
                detail: format!(
                    "status bar part {part} text needs {tw} px, has {width} px: \"{text}\""
                ),
            });
        }
    }
    out
}
