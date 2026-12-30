//! `cargo uitest-sandbox`: the same UI test, run inside a fresh Windows
//! Sandbox through the sandbox-mcp CLI (`sbx`), so its mouse and keyboard
//! input stays inside the sandbox and the PC remains usable.
//!
//! Host side only: builds both exes, starts a sandbox with no network,
//! copies the exes in, runs the test there, copies the report back to
//! `target\uitest\sandbox-<time>\` and always destroys the sandbox.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const DOWNLOAD: &str = "https://github.com/shanselman/sandbox-mcp/releases";
/// Where the exes go in the guest. The test writes its report next to
/// that folder's parent: `C:\apps\uitest\<time>\`.
const GUEST_BIN: &str = r"C:\apps\tasksched";
const GUEST_OUT: &str = r"C:\apps\uitest";
/// A full run takes about 4 minutes in the sandbox; leave plenty of room.
const RUN_TIMEOUT_SECS: u32 = 1200;

/// Lets the test make a local account and save tasks for it. Only ever passed
/// in here, where the whole Windows goes away afterwards.
pub const THROWAWAY_ACCOUNT: &str = "--throwaway-account";

/// The sandbox-mcp CLI: `%SBX%`, or `sbx.cmd` on the PATH.
fn find_sbx() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("SBX").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join("sbx.cmd"))
        .find(|p| p.is_file())
}

/// Runs `sbx <args>` with its output shown; returns the exit code and
/// what it printed on stdout.
fn sbx(exe: &Path, args: &[&str]) -> (i32, String) {
    println!("> sbx {}", args.join(" "));
    match Command::new(exe).args(args).output() {
        Ok(o) => {
            let out = String::from_utf8_lossy(&o.stdout).into_owned();
            print!("{out}");
            eprint!("{}", String::from_utf8_lossy(&o.stderr));
            (o.status.code().unwrap_or(1), out)
        }
        Err(e) => {
            eprintln!("can't run {}: {e}", exe.display());
            (1, String::new())
        }
    }
}

/// Destroys the sandbox when dropped, whatever happened before.
struct Running<'a>(&'a Path);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let _ = sbx(self.0, &["stop"]);
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<usize> {
    std::fs::create_dir_all(to)?;
    let mut n = 0;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let dest = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            n += copy_dir(&e.path(), &dest)?;
        } else {
            std::fs::copy(e.path(), dest)?;
            n += 1;
        }
    }
    Ok(n)
}

pub fn main(stamp: &str) -> ExitCode {
    let Some(sbx_exe) = find_sbx() else {
        eprintln!(
            "sbx.cmd not found. Download the sandbox-mcp portable ZIP from\n  {DOWNLOAD}\n\
             unpack it, and set SBX to the full path of its sbx.cmd (or put that folder on the PATH).\n\
             Needs Windows 11 Pro/Enterprise/Education 24H2 or later with Windows Sandbox turned on."
        );
        return ExitCode::FAILURE;
    };
    let Some(bin_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        eprintln!("can't find my own path");
        return ExitCode::FAILURE;
    };
    // Build the app too (cargo sets CARGO when it runs us).
    if let Ok(cargo) = std::env::var("CARGO") {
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
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("cargo build of tasksched failed");
            return ExitCode::FAILURE;
        }
    }
    let host_out = bin_dir
        .parent()
        .unwrap_or(&bin_dir)
        .join("uitest")
        .join(format!("sandbox-{stamp}"));
    // Only the two exes go in.
    let stage = host_out.join("bin");
    if let Err(e) = std::fs::create_dir_all(&stage) {
        eprintln!("can't create {}: {e}", stage.display());
        return ExitCode::FAILURE;
    }
    for exe in ["tasksched.exe", "tasksched-uitest.exe"] {
        if let Err(e) = std::fs::copy(bin_dir.join(exe), stage.join(exe)) {
            eprintln!("can't copy {exe}: {e}");
            return ExitCode::FAILURE;
        }
    }

    let (code, _) = sbx(&sbx_exe, &["start", "--network", "off"]);
    if code != 0 {
        eprintln!(
            "the sandbox did not start (is one already running? `sbx status`; `sbx doctor` checks the PC)"
        );
        return ExitCode::FAILURE;
    }
    let guard = Running(&sbx_exe);

    let stage_s = stage.to_string_lossy().into_owned();
    if sbx(&sbx_exe, &["push", &stage_s, GUEST_BIN]).0 != 0 {
        eprintln!("copying the exes into the sandbox failed");
        return ExitCode::FAILURE;
    }
    // Pass our arguments through, except --sandbox itself.
    let pass: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != "--sandbox")
        .map(|a| format!("'{}'", a.replace('\'', "''")))
        .collect();
    let command = format!(
        "& '{GUEST_BIN}\\tasksched-uitest.exe' {THROWAWAY_ACCOUNT} {}; exit $LASTEXITCODE",
        pass.join(" ")
    );
    println!("Running the test in the sandbox; its log shows when it ends (quick 2 min, full 4).");
    let timeout = RUN_TIMEOUT_SECS.to_string();
    let (run_code, _) = sbx(&sbx_exe, &["exec", "--timeout", &timeout, &command]);

    // Bring the report back, whatever the result.
    let (pull_code, pulled) = sbx(&sbx_exe, &["pull", GUEST_OUT, "uitest"]);
    let from = pulled
        .lines()
        .filter_map(|l| l.rsplit_once("-> ").map(|(_, p)| PathBuf::from(p.trim())))
        .next_back();
    match (pull_code, from) {
        (0, Some(from)) => match copy_dir(&from, &host_out) {
            Ok(n) => {
                println!("\n{n} files copied to {}", host_out.display());
                // The test writes into a <time> folder of its own.
                let reports = std::fs::read_dir(&host_out)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path().join("report.md"))
                    .filter(|p| p.is_file());
                for r in reports {
                    println!("Report: {}", r.display());
                }
            }
            Err(e) => eprintln!("can't copy the report from {}: {e}", from.display()),
        },
        _ => eprintln!("could not copy the report out of the sandbox"),
    }
    drop(guard);
    let _ = std::fs::remove_dir_all(&stage);

    match run_code {
        0 => ExitCode::SUCCESS,
        124 => {
            eprintln!("the test timed out after {RUN_TIMEOUT_SECS} s in the sandbox");
            ExitCode::FAILURE
        }
        c => ExitCode::from(u8::try_from(c).unwrap_or(1)),
    }
}
