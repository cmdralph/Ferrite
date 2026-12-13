//! GPUI-vs-software backend comparison as a regression test.
//!
//! Runs `ferrite --compare-backends` (the binary under test is built with
//! `gpui-capture` through the crate's self dev-dependency) and fails when it
//! reports differences beyond its documented threshold (exit status 1; see
//! `ferrite::backend_diff::DEFAULT_THRESHOLDS` and the generated
//! `stats.txt`).
//!
//! It needs a window server and a GPU. Without one it prints why and passes:
//! - `FERRITE_SKIP_GPU_TESTS` is set,
//! - Linux/FreeBSD: neither `DISPLAY` nor `WAYLAND_DISPLAY` is set,
//! - macOS: the session is not a GUI (Aqua) session, e.g. plain SSH,
//! - the binary itself reports that no window, frames or capture are
//!   available (exit status 3), e.g. a locked screen.
//!
//! The comparison runs in a child process so that a window-system failure
//! cannot take the test runner down, and it has its own `main` (`harness =
//! false`) because nothing here may run on libtest's worker threads.

use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use ferrite::{EXIT_THRESHOLD, EXIT_UNAVAILABLE};

/// Backstop for a hung child (it has its own 60 s frame watchdog).
const TIMEOUT: Duration = Duration::from_secs(300);
/// Small enough to fit on any screen, so the window is never resized. macOS
/// 27.0.1 rounds window heights up to odd numbers: an odd one is kept.
const WINDOW_SIZE: &str = "800x601";
const NAME: &str = "gpui and software backends render the demo alike";

/// `Err(reason)` when this machine cannot open windows.
fn display_available() -> Result<(), String> {
    if std::env::var_os("FERRITE_SKIP_GPU_TESTS").is_some() {
        return Err("FERRITE_SKIP_GPU_TESTS is set".to_owned());
    }
    if cfg!(any(target_os = "linux", target_os = "freebsd"))
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
    {
        return Err("neither DISPLAY nor WAYLAND_DISPLAY is set".to_owned());
    }
    if cfg!(target_os = "macos") {
        // `launchctl managername` names the bootstrap session: "Aqua" for a
        // logged-in GUI session; "Background" or "System" (SSH, launchd
        // jobs) cannot reach the window server. If it cannot run, try anyway.
        if let Ok(out) = Command::new("launchctl").arg("managername").output() {
            let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if out.status.success() && !name.is_empty() && name != "Aqua" {
                return Err(format!(
                    "not a GUI session (launchctl session type {name:?})"
                ));
            }
        }
    }
    Ok(())
}

fn print_stats(dir: &Path) {
    match std::fs::read_to_string(dir.join("stats.txt")) {
        Ok(stats) => println!("{stats}"),
        Err(err) => println!("(no stats.txt in {}: {err})", dir.display()),
    }
}

fn main() -> ExitCode {
    if let Err(reason) = display_available() {
        println!("test {NAME} ... skipped: {reason}");
        return ExitCode::SUCCESS;
    }
    let out_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("compare_backends");
    let mut child = match Command::new(env!("CARGO_BIN_EXE_ferrite"))
        .arg("--compare-backends")
        .arg(&out_dir)
        .args(["--size", WINDOW_SIZE])
        .env("RUST_LOG", "warn")
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            println!("test {NAME} ... FAILED: cannot start the ferrite binary: {err}");
            return ExitCode::FAILURE;
        }
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                println!("test {NAME} ... FAILED: no result after {TIMEOUT:?}");
                return ExitCode::FAILURE;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(err) => {
                println!("test {NAME} ... FAILED: waiting for the child: {err}");
                return ExitCode::FAILURE;
            }
        }
    };
    match status.code() {
        Some(0) => {
            println!(
                "test {NAME} ... ok ({:.1}s; images and stats.txt in {})",
                started.elapsed().as_secs_f32(),
                out_dir.display()
            );
            ExitCode::SUCCESS
        }
        Some(code) if code == i32::from(EXIT_UNAVAILABLE) => {
            println!("test {NAME} ... skipped: no window, frames or capture available");
            ExitCode::SUCCESS
        }
        Some(code) if code == i32::from(EXIT_THRESHOLD) => {
            print_stats(&out_dir);
            println!(
                "test {NAME} ... FAILED: differences exceed the threshold (see {})",
                out_dir.display()
            );
            ExitCode::FAILURE
        }
        _ => {
            println!("test {NAME} ... FAILED: ferrite --compare-backends exited with {status}");
            ExitCode::FAILURE
        }
    }
}
