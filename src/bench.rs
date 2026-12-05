//! `tasksched.exe --bench`: headless timings, printed and saved to bench.txt.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::{history, tasks};

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

pub fn run() -> windows::core::Result<()> {
    let mut out = String::new();
    macro_rules! say { ($($t:tt)*) => {{ let s = format!($($t)*); println!("{s}"); let _ = writeln!(out, "{s}"); }} }

    say!("tasksched bench, history channel {}", history::CHANNEL);

    // 1. All tasks.
    let list = tasks::list_all()?;
    say!(
        "tasks: {} in {} folders; connect {}, full scan {}",
        list.rows.len(),
        list.folders.len(),
        ms(list.connect_time),
        ms(list.total_time)
    );

    // 2. Whole history log.
    let t = Instant::now();
    let mut first = None;
    let n = history::query(None, None, |_, _| {
        first.get_or_insert(t.elapsed());
        true
    })?;
    say!(
        "history (all tasks): {n} events; first page {}, all {}",
        ms(first.unwrap_or_default()),
        ms(t.elapsed())
    );
    if n == 0 {
        say!(
            "  history looks disabled or empty; enable it with 'Enable All Tasks History' and let tasks run for a while"
        );
    }

    // 3. First page of history for every task (what clicking a task costs).
    let mut per_task: Vec<(Duration, usize, &str)> = Vec::with_capacity(list.rows.len());
    let t_all = Instant::now();
    for row in &list.rows {
        let t = Instant::now();
        let mut got = 0;
        let _ = history::query(Some(&row.path), None, |page, _| {
            got = page.len();
            false // stop after the first page, like opening the History tab
        });
        per_task.push((t.elapsed(), got, &row.path));
    }
    per_task.sort_by_key(|p| p.0);
    if !per_task.is_empty() {
        let pick = |q: f64| per_task[((per_task.len() - 1) as f64 * q) as usize].0;
        say!(
            "per-task first history page over {} tasks: median {}, p90 {}, max {}, total {}",
            per_task.len(),
            ms(pick(0.5)),
            ms(pick(0.9)),
            ms(pick(1.0)),
            ms(t_all.elapsed())
        );
        say!("slowest 5:");
        for (d, got, path) in per_task.iter().rev().take(5) {
            say!("  {}  {got} events  {path}", ms(*d));
        }
    }

    let _ = std::fs::write("bench.txt", &out);
    println!("\nSaved to bench.txt");
    Ok(())
}
