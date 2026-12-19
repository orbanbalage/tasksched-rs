//! Screenshots, findings and the final report.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;

use crate::checks::{self, Measure};
use crate::win::{self, Shot};

pub struct Issue {
    pub check: String,
    pub detail: String,
    /// States (screens) where it was seen, with their screenshot if saved.
    pub seen: Vec<(String, Option<String>)>,
}

pub struct Rec {
    pub dir: PathBuf,
    n: usize,
    pub measure: Measure,
    /// Every state visited: name, screenshot file, findings in it.
    pub states: Vec<(String, Option<String>, usize)>,
    pub issues: Vec<Issue>,
    index: BTreeMap<(String, String), usize>,
    pub log: Vec<String>,
    started: Instant,
}

/// Checks whose findings come from automatic layout rules; everything else
/// (hangs, broken behaviour) is listed first in the report.
const LAYOUT: [&str; 5] = [
    "outside parent",
    "overlap",
    "text cut off",
    "empty scrollbar",
    "label background",
];

impl Rec {
    pub fn new(dir: PathBuf) -> Rec {
        Rec {
            dir,
            n: 0,
            measure: Measure::new(),
            states: Vec::new(),
            issues: Vec::new(),
            index: BTreeMap::new(),
            log: Vec::new(),
            started: Instant::now(),
        }
    }

    pub fn say(&mut self, s: &str) {
        let line = format!("[{:6.1}s] {s}", self.started.elapsed().as_secs_f32());
        println!("{line}");
        self.log.push(line);
    }

    pub fn elapsed_secs(&self) -> f32 {
        self.started.elapsed().as_secs_f32()
    }

    /// Records one finding (merged with the same finding seen elsewhere).
    pub fn finding(&mut self, state: &str, check: &str, detail: &str, shot: Option<&str>) {
        let key = (check.to_string(), detail.to_string());
        let seen = (state.to_string(), shot.map(str::to_string));
        match self.index.get(&key) {
            Some(&i) => self.issues[i].seen.push(seen),
            None => {
                self.say(&format!("FINDING [{check}] {detail} ({state})"));
                self.index.insert(key, self.issues.len());
                self.issues.push(Issue {
                    check: check.to_string(),
                    detail: detail.to_string(),
                    seen: vec![seen],
                });
            }
        }
    }

    /// Saves a capture as the next numbered PNG and returns its file name.
    pub fn save(&mut self, name: &str, shot: &Shot) -> Option<String> {
        self.n += 1;
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let file = format!("{:03}-{safe}.png", self.n);
        match crate::png::save(&self.dir.join(&file), shot.w, shot.h, &shot.bgra) {
            Ok(()) => Some(file),
            Err(e) => {
                self.say(&format!("could not save {file}: {e}"));
                None
            }
        }
    }

    /// Captures `rect` from the screen and saves it (for menus and popups).
    pub fn snap_rect(&mut self, name: &str, rect: RECT) -> Option<Shot> {
        let shot = win::capture(rect)?;
        let file = self.save(name, &shot);
        self.states.push((name.to_string(), file, 0));
        Some(shot)
    }

    /// Captures `top`, runs the layout checks on it and records the result.
    /// With `always` false the screenshot is only kept if something was found.
    pub fn check(&mut self, name: &str, top: HWND, always: bool) -> Option<Shot> {
        win::park_mouse(top);
        let shot = win::capture(win::frame_of(top));
        let found = checks::run(top, shot.as_ref(), &self.measure);
        let file = match &shot {
            Some(s) if always || !found.is_empty() => self.save(name, s),
            _ => None,
        };
        for f in &found {
            self.finding(name, f.check, &f.detail, file.as_deref());
        }
        self.states.push((name.to_string(), file, found.len()));
        shot
    }

    /// Repaints `top` and compares before/after: anything that changes was
    /// stale paint left on screen. `mask` areas (clock in the status bar)
    /// are ignored.
    pub fn stale(&mut self, name: &str, top: HWND, mask: &[RECT]) {
        win::park_mouse(top);
        let r = win::frame_of(top);
        let Some(first) = win::capture(r) else {
            return;
        };
        // The lists refresh themselves every few seconds. What changes on
        // its own, without a repaint, is live content, not leftover paint.
        win::sleep(500);
        let Some(before) = win::capture(r) else {
            return;
        };
        let to_screen = |b: RECT| RECT {
            left: r.left + b.left,
            top: r.top + b.top,
            right: r.left + b.right,
            bottom: r.top + b.bottom,
        };
        let given = mask;
        let mut mask: Vec<RECT> = mask.to_vec();
        if let Some((_, live)) = diff_masked(&first, &before, &mask) {
            mask.push(to_screen(live));
        }
        // SAFETY: RedrawWindow on another process's window only invalidates
        // it; no pointers are passed.
        unsafe {
            let _ = RedrawWindow(
                Some(top),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
        win::sleep(500);
        let Some(after) = win::capture(r) else { return };
        // The title bar and its buttons are drawn by Windows (DWM), not the
        // app, and their hover fade can still be running: leave them out.
        let caption = RECT {
            bottom: win::client_screen(top).top,
            ..r
        };
        mask.push(caption);
        if let Some((n, bx)) = diff_masked(&before, &after, &mask) {
            // The status bar (the caller's mask) changed too: the app
            // refreshed its lists during the repaint, so this proves nothing.
            if given.iter().any(|m| differs_in(&before, &after, m)) {
                self.say(&format!(
                    "{name}: repaint check skipped, the lists refreshed meanwhile"
                ));
                return;
            }
            // Changed again on its own right after the repaint: live content.
            win::sleep(500);
            if let Some(later) = win::capture(r)
                && diff_masked(&after, &later, &mask).is_some()
            {
                return;
            }
            let file_a = self.save(&format!("{name}-before-repaint"), &before);
            let _ = self.save(&format!("{name}-after-repaint"), &after);
            self.finding(
                name,
                "leftover pixels",
                &format!(
                    "{n} pixels changed when the window was repainted, in the box {:?} (x, y, w, h from the window's top left)",
                    checks::rect_tuple(&bx)
                ),
                file_a.as_deref(),
            );
        }
    }

    pub fn write_report(&self, header: &str) -> std::io::Result<PathBuf> {
        let mut md = String::new();
        let _ = writeln!(md, "# UI test report\n\n{header}\n");
        let behaviour: Vec<&Issue> = self
            .issues
            .iter()
            .filter(|i| !LAYOUT.contains(&i.check.as_str()))
            .collect();
        let layout: Vec<&Issue> = self
            .issues
            .iter()
            .filter(|i| LAYOUT.contains(&i.check.as_str()))
            .collect();
        let _ = writeln!(
            md,
            "{} findings: {} behaviour, {} layout. {} states checked in {:.0} s.\n",
            self.issues.len(),
            behaviour.len(),
            layout.len(),
            self.states.len(),
            self.elapsed_secs()
        );
        for (title, list) in [("Behaviour", behaviour), ("Layout", layout)] {
            let _ = writeln!(md, "## {title}\n");
            if list.is_empty() {
                let _ = writeln!(md, "None.\n");
            }
            for i in list {
                let (state, shot) = &i.seen[0];
                let more = if i.seen.len() > 1 {
                    format!(" (and {} more)", i.seen.len() - 1)
                } else {
                    String::new()
                };
                let link = shot
                    .as_ref()
                    .map(|s| format!(" [{s}]({s})"))
                    .unwrap_or_default();
                let _ = writeln!(
                    md,
                    "- **{}**: {} \n  seen in `{state}`{more}{link}",
                    i.check, i.detail
                );
            }
            md.push('\n');
        }
        let _ = writeln!(
            md,
            "## States\n\n| State | Findings | Screenshot |\n|---|---|---|"
        );
        for (name, file, n) in &self.states {
            let link = file
                .as_ref()
                .map(|s| format!("[{s}]({s})"))
                .unwrap_or_default();
            let _ = writeln!(md, "| {name} | {n} | {link} |");
        }
        let _ = writeln!(md, "\n## Log\n\n```");
        for l in &self.log {
            let _ = writeln!(md, "{l}");
        }
        md.push_str("```\n");
        let path = self.dir.join("report.md");
        std::fs::write(&path, md)?;
        Ok(path)
    }
}

/// True if any pixel inside `m` (screen coordinates) differs.
fn differs_in(a: &Shot, b: &Shot, m: &RECT) -> bool {
    if a.w != b.w || a.h != b.h {
        return true;
    }
    let clamp = |v: i32, hi: usize| v.clamp(0, hi as i32) as usize;
    let (x0, x1) = (
        clamp(m.left - a.rect.left, a.w),
        clamp(m.right - a.rect.left, a.w),
    );
    let (y0, y1) = (
        clamp(m.top - a.rect.top, a.h),
        clamp(m.bottom - a.rect.top, a.h),
    );
    (y0..y1).any(|y| {
        (x0..x1).any(|x| {
            let p = (y * a.w + x) * 4;
            a.bgra[p..p + 3] != b.bgra[p..p + 3]
        })
    })
}

/// Like `checks::diff`, but ignores pixels inside `mask` (screen rects) and
/// a lone blinking caret (a change at most 3 px wide).
pub fn diff_masked(a: &Shot, b: &Shot, mask: &[RECT]) -> Option<(usize, RECT)> {
    if a.w != b.w || a.h != b.h {
        return None;
    }
    let masked = |x: usize, y: usize| {
        let (sx, sy) = (a.rect.left + x as i32, a.rect.top + y as i32);
        mask.iter()
            .any(|m| sx >= m.left && sx < m.right && sy >= m.top && sy < m.bottom)
    };
    let mut n = 0;
    let mut bx = RECT {
        left: i32::MAX,
        top: i32::MAX,
        right: i32::MIN,
        bottom: i32::MIN,
    };
    // The outermost pixel row and column are the window border, which DWM
    // blends with whatever is behind the window: skip them.
    for y in 1..a.h.saturating_sub(1) {
        for x in 1..a.w.saturating_sub(1) {
            let p = (y * a.w + x) * 4;
            if a.bgra[p..p + 3] != b.bgra[p..p + 3] && !masked(x, y) {
                n += 1;
                bx.left = bx.left.min(x as i32);
                bx.top = bx.top.min(y as i32);
                bx.right = bx.right.max(x as i32 + 1);
                bx.bottom = bx.bottom.max(y as i32 + 1);
            }
        }
    }
    (n > 0 && bx.right - bx.left > 3).then_some((n, bx))
}
