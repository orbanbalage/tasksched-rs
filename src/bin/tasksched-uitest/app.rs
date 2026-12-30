//! Reading and clicking the common controls of another process: tree view,
//! list views, tab control and combo box. Pointers in these messages are
//! addresses inside the app, so they go through `Remote`.

use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PWSTR;

use crate::win::{self, Remote};

pub fn ctrl_id(h: HWND) -> i32 {
    // SAFETY: plain query on a window handle.
    unsafe { GetDlgCtrlID(h) }
}

/// Converts a rectangle in `h`'s client coordinates to screen coordinates.
pub fn to_screen(h: HWND, r: RECT) -> RECT {
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: `p` is a writable local.
    let _ = unsafe { ClientToScreen(h, &raw mut p) };
    RECT {
        left: r.left + p.x,
        top: r.top + p.y,
        right: r.right + p.x,
        bottom: r.bottom + p.y,
    }
}

/// Sends `msg` with a RECT in the app whose first 8 bytes are `head` (an
/// item handle or a flag), and reads the RECT back.
fn rect_query(h: HWND, msg: u32, w: usize, head: i64) -> Option<RECT> {
    let r = Remote::new(win::pid_of(h), size_of::<RECT>())?;
    r.write(0, &head);
    let ok = win::send(h, msg, w, r.addr(0))?;
    (ok != 0).then(|| r.read::<RECT>(0))
}

// ---- Tree view ----

pub fn tree_next(tree: HWND, item: isize, how: u32) -> Option<isize> {
    let h = win::send(tree, TVM_GETNEXTITEM, how as usize, item)?;
    (h != 0).then_some(h)
}

pub fn tree_text(tree: HWND, item: isize) -> String {
    let Some(r) = Remote::new(win::pid_of(tree), size_of::<TVITEMW>() + 520) else {
        return String::new();
    };
    let at = size_of::<TVITEMW>();
    let it = TVITEMW {
        mask: TVIF_TEXT | TVIF_HANDLE,
        hItem: HTREEITEM(item),
        pszText: PWSTR(r.addr(at) as *mut u16),
        cchTextMax: 260,
        ..Default::default()
    };
    r.write(0, &it);
    let _ = win::send(tree, TVM_GETITEMW, 0, r.addr(0));
    r.read_wide(at, 260)
}

/// Every item, depth first, as (handle, text, depth).
pub fn tree_items(tree: HWND) -> Vec<(isize, String, usize)> {
    let mut out = Vec::new();
    fn walk(tree: HWND, first: Option<isize>, depth: usize, out: &mut Vec<(isize, String, usize)>) {
        let mut cur = first;
        while let Some(it) = cur {
            out.push((it, tree_text(tree, it), depth));
            walk(tree, tree_next(tree, it, TVGN_CHILD), depth + 1, out);
            cur = tree_next(tree, it, TVGN_NEXT);
        }
    }
    walk(tree, tree_next(tree, 0, TVGN_ROOT), 0, &mut out);
    out
}

pub fn tree_expand(tree: HWND, item: isize) {
    let _ = win::send(tree, TVM_EXPAND, TVE_EXPAND.0 as usize, item);
}

pub fn tree_selected(tree: HWND) -> Option<isize> {
    tree_next(tree, 0, TVGN_CARET)
}

/// Scrolls `item` into view and clicks its label. Right after a big expand
/// the tree can take a moment to scroll, so this waits until the item is
/// really inside it: a click anywhere else would land in another window.
pub fn tree_click(tree: HWND, item: isize) -> bool {
    let spot = win::wait_for(Duration::from_secs(3), || {
        let _ = win::send(tree, TVM_ENSUREVISIBLE, 0, item);
        win::sleep(60);
        let r = to_screen(tree, rect_query(tree, TVM_GETITEMRECT, 1, item as i64)?);
        let c = win::client_screen(tree);
        // A long label may reach past the right edge; click what shows of it.
        let (left, right) = (r.left.max(c.left), r.right.min(c.right));
        let y = (r.top + r.bottom) / 2;
        (left < right && y > c.top && y < c.bottom).then_some(((left + right) / 2, y))
    });
    if let Some((x, y)) = spot {
        win::click_at(x, y);
    }
    spot.is_some()
}

// ---- List view ----

pub fn list_count(lv: HWND) -> usize {
    win::send(lv, LVM_GETITEMCOUNT, 0, 0).unwrap_or(0).max(0) as usize
}

pub fn list_text(lv: HWND, row: usize, col: usize) -> String {
    let Some(r) = Remote::new(win::pid_of(lv), size_of::<LVITEMW>() + 1040) else {
        return String::new();
    };
    let at = size_of::<LVITEMW>();
    let it = LVITEMW {
        iSubItem: col as i32,
        pszText: PWSTR(r.addr(at) as *mut u16),
        cchTextMax: 520,
        ..Default::default()
    };
    r.write(0, &it);
    let _ = win::send(lv, LVM_GETITEMTEXTW, row, r.addr(0));
    r.read_wide(at, 520)
}

pub fn list_selected(lv: HWND) -> Option<usize> {
    let i = win::send(lv, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize)?;
    (i >= 0).then_some(i as usize)
}

pub fn list_find(lv: HWND, col0: &str) -> Option<usize> {
    (0..list_count(lv)).find(|&i| list_text(lv, i, 0) == col0)
}

/// Screen rectangle of a row's first column, scrolled into view.
pub fn list_row_rect(lv: HWND, row: usize) -> Option<RECT> {
    let _ = win::send(lv, LVM_ENSUREVISIBLE, row, 0);
    win::sleep(60);
    rect_query(lv, LVM_GETITEMRECT, row, LVIR_LABEL as i64).map(|r| to_screen(lv, r))
}

pub fn list_click(lv: HWND, row: usize) -> bool {
    match list_row_rect(lv, row) {
        Some(r) => {
            let (x, y) = win::center(&r);
            win::click_at(x.min(r.left + 60), y);
            true
        }
        None => false,
    }
}

/// The list's column header control.
pub fn list_header(lv: HWND) -> Option<HWND> {
    let h = win::send(lv, LVM_GETHEADER, 0, 0)?;
    (h != 0).then_some(HWND(h as *mut _))
}

pub fn header_rects(hdr: HWND) -> Vec<RECT> {
    let n = win::send(hdr, HDM_GETITEMCOUNT, 0, 0).unwrap_or(0).max(0) as usize;
    (0..n)
        .filter_map(|i| rect_query(hdr, HDM_GETITEMRECT, i, 0).map(|r| to_screen(hdr, r)))
        .collect()
}

// ---- Tab control ----

pub fn tab_selected(tab: HWND) -> Option<usize> {
    let i = win::send(tab, TCM_GETCURSEL, 0, 0)?;
    (i >= 0).then_some(i as usize)
}

pub fn tab_click(tab: HWND, i: usize) -> bool {
    match rect_query(tab, TCM_GETITEMRECT, i, 0) {
        Some(r) => {
            let (x, y) = win::center(&to_screen(tab, r));
            win::click_at(x, y);
            true
        }
        None => false,
    }
}

// ---- Combo box ----

pub fn combo_count(cb: HWND) -> usize {
    win::send(cb, CB_GETCOUNT, 0, 0).unwrap_or(0).max(0) as usize
}

pub fn combo_selected(cb: HWND) -> Option<usize> {
    let i = win::send(cb, CB_GETCURSEL, 0, 0)?;
    (i >= 0).then_some(i as usize)
}

pub fn combo_text(cb: HWND, i: usize) -> String {
    // CB_GETLBTEXT is one of the messages Windows copies across processes
    // itself, so it takes a buffer here, not one inside the app.
    let len = win::send(cb, CB_GETLBTEXTLEN, i, 0).unwrap_or(0).max(0) as usize;
    let mut buf = vec![0u16; len + 1];
    let _ = win::send(cb, CB_GETLBTEXT, i, buf.as_mut_ptr() as isize);
    let n = buf.iter().position(|&c| c == 0).unwrap_or(len);
    String::from_utf16_lossy(&buf[..n])
}

// ---- Buttons ----

pub fn is_checked(h: HWND) -> bool {
    win::send(h, BM_GETCHECK, 0, 0) == Some(BST_CHECKED.0 as isize)
}
