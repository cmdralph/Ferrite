//! GUI capture test of the browser chrome.
//!
//! Runs `ferrite --demo --capture` (the binary under test is built with
//! `gpui-capture` through the crate's self dev-dependency): the window opens
//! on the demo engine (`ferrite_ui::DemoEngine`, which answers every
//! navigation with the built-in demo display list through the real engine
//! protocol), waits until the tab has loaded and painted, and writes the
//! window's scene as PNG. The test then checks that the chrome rendered:
//! tab strip, active tab, toolbar, address bar with the URL's text, a tab
//! title, and page content.
//!
//! A second run opens 20 tabs and reports the window's frame build times
//! (render + layout + paint of the whole window, re-rendered every frame),
//! asserting a generous bound so that pathological regressions fail.
//!
//! Like `compare_backends.rs`, it needs a window server and a GPU and skips
//! (passing) without one: `FERRITE_SKIP_GPU_TESTS`, no `DISPLAY` /
//! `WAYLAND_DISPLAY` on Linux, a non-GUI session on macOS, or the binary
//! reporting that no frames or capture are available (exit status 3). It
//! has its own `main` (`harness = false`) and runs the browser in a child
//! process.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use ferrite::EXIT_UNAVAILABLE;
use image::{Rgba, RgbaImage};

const TIMEOUT: Duration = Duration::from_secs(300);
/// Window size of the chrome check (logical px); small enough for any screen,
/// with an odd height, since macOS 27.0.1 rounds window heights up to one.
const SIZE: (u32, u32) = (900, 641);
const TABS: usize = 20;
/// Frames re-rendered and measured in the many-tabs run.
const MEASURED_FRAMES: &str = "120";
/// Upper bound for the 95th percentile frame build time with 20 tabs. Very
/// generous (debug builds of our crates are unoptimized and machines vary);
/// it catches pathological regressions such as per-frame work quadratic in
/// the number of tabs. The measured numbers are printed.
const MAX_P95_MS: f64 = 250.0;

// Theme colors (ferrite_ui::theme::Theme::dark).
const TAB_STRIP_BG: u32 = 0x1c1e22;
const TOOLBAR_BG: u32 = 0x2a2d34;
const FIELD_BG: u32 = 0x1d1f24;

enum Outcome {
    Ok { stderr: String },
    Skipped(String),
    Failed(String),
}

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
    if cfg!(target_os = "macos")
        && let Ok(out) = Command::new("launchctl").arg("managername").output()
    {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && !name.is_empty() && name != "Aqua" {
            return Err(format!(
                "not a GUI session (launchctl session type {name:?})"
            ));
        }
    }
    Ok(())
}

/// Run the browser with `args` and wait for it (bounded).
fn run_ferrite(args: &[String], stderr_path: &Path) -> Outcome {
    let stderr = match std::fs::File::create(stderr_path) {
        Ok(f) => f,
        Err(err) => {
            return Outcome::Failed(format!("cannot create {}: {err}", stderr_path.display()));
        }
    };
    let mut child = match Command::new(env!("CARGO_BIN_EXE_ferrite"))
        .args(args)
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return Outcome::Failed(format!("cannot start the ferrite binary: {err}")),
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Outcome::Failed(format!("no result after {TIMEOUT:?}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(err) => return Outcome::Failed(format!("waiting for the child: {err}")),
        }
    };
    let stderr = std::fs::read_to_string(stderr_path).unwrap_or_default();
    match status.code() {
        Some(0) => Outcome::Ok { stderr },
        Some(code) if code == i32::from(EXIT_UNAVAILABLE) => {
            Outcome::Skipped("no window, frames or capture available".to_owned())
        }
        _ => Outcome::Failed(format!("ferrite exited with {status}; stderr:\n{stderr}")),
    }
}

fn rgb(hex: u32) -> [u8; 3] {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8]
}

fn close_to(p: &Rgba<u8>, hex: u32, tolerance: u8) -> bool {
    rgb(hex)
        .iter()
        .zip(p.0)
        .all(|(e, a)| e.abs_diff(a) <= tolerance)
}

/// The capture, addressed in logical px.
struct Shot {
    img: RgbaImage,
    scale: u32,
}

impl Shot {
    fn at(&self, x: u32, y: u32) -> Option<&Rgba<u8>> {
        let (x, y) = (
            x * self.scale + self.scale / 2,
            y * self.scale + self.scale / 2,
        );
        (x < self.img.width() && y < self.img.height()).then(|| self.img.get_pixel(x, y))
    }

    /// Device pixels in a logical rectangle matching `pred`.
    fn count(&self, x0: u32, y0: u32, x1: u32, y1: u32, pred: impl Fn(&Rgba<u8>) -> bool) -> usize {
        let s = self.scale;
        let mut n = 0;
        for y in (y0 * s)..(y1 * s).min(self.img.height()) {
            for x in (x0 * s)..(x1 * s).min(self.img.width()) {
                if pred(self.img.get_pixel(x, y)) {
                    n += 1;
                }
            }
        }
        n
    }

    fn distinct_colors(&self, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
        let s = self.scale;
        let mut seen = std::collections::HashSet::new();
        for y in (y0 * s)..(y1 * s).min(self.img.height()) {
            for x in (x0 * s)..(x1 * s).min(self.img.width()) {
                seen.insert(self.img.get_pixel(x, y).0);
            }
        }
        seen.len()
    }
}

fn luminance(p: &Rgba<u8>) -> u32 {
    (u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000
}

/// Check the chrome in a capture of a `SIZE` window showing one demo tab.
fn check_chrome(path: &Path) -> Result<(), String> {
    let img = image::open(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?
        .to_rgba8();
    let scale = img.width() / SIZE.0;
    if scale == 0 || img.width() != SIZE.0 * scale || img.height() != SIZE.1 * scale {
        return Err(format!(
            "capture is {}x{}, expected a multiple of {}x{}",
            img.width(),
            img.height(),
            SIZE.0,
            SIZE.1
        ));
    }
    let shot = Shot { img, scale };
    let (w, _) = SIZE;
    let left = if cfg!(target_os = "macos") { 78 } else { 8 };
    let mut failures = Vec::new();
    let mut expect = |what: &str, ok: bool, detail: String| {
        if !ok {
            failures.push(format!("{what}: {detail}"));
        }
    };
    let probe = |x, y, hex| {
        let p = shot.at(x, y).copied();
        (
            p.is_some_and(|p| close_to(&p, hex, 6)),
            format!("pixel ({x}, {y}) is {p:?}, expected #{hex:06x}"),
        )
    };
    let (ok, d) = probe(w - 4, 4, TAB_STRIP_BG);
    expect("tab strip background", ok, d);
    let (ok, d) = probe(left + 190, 11, TOOLBAR_BG);
    expect("active tab background", ok, d);
    let (ok, d) = probe(w - 4, 62, TOOLBAR_BG);
    expect("toolbar background", ok, d);
    let (ok, d) = probe(w - 30, 62, FIELD_BG);
    expect("address bar field", ok, d);

    // Light text on the dark chrome: the URL in the address bar, the title
    // in the active tab.
    let url_text = shot.count(130, 50, 420, 74, |p| luminance(p) > 140);
    expect(
        "address bar text",
        url_text > 40,
        format!("{url_text} light pixels"),
    );
    let title_text = shot.count(left + 30, 14, left + 190, 36, |p| luminance(p) > 140);
    expect(
        "tab title text",
        title_text > 30,
        format!("{title_text} light pixels"),
    );
    // The demo page: many colors (text, gradients, images).
    let colors = shot.distinct_colors(0, 90, w, SIZE.1);
    expect(
        "page content",
        colors > 64,
        format!("{colors} distinct colors in the content area"),
    );
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n  "))
    }
}

/// "mean X ms, p95 Y ms, max Z ms" from the capture's stderr.
fn frame_times(stderr: &str) -> Option<(f64, f64, f64)> {
    let line = stderr.lines().find(|l| l.contains("frame build time"))?;
    let num = |key: &str| -> Option<f64> {
        let rest = &line[line.find(key)? + key.len()..];
        rest.trim_start().split(' ').next()?.parse().ok()
    };
    Some((num("mean")?, num("p95")?, num("max")?))
}

fn main() -> ExitCode {
    const NAME: &str = "browser chrome renders and stays responsive";
    if let Err(reason) = display_available() {
        println!("test {NAME} ... skipped: {reason}");
        return ExitCode::SUCCESS;
    }
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("chrome_capture");
    if let Err(err) = std::fs::create_dir_all(&dir) {
        println!(
            "test {NAME} ... FAILED: cannot create {}: {err}",
            dir.display()
        );
        return ExitCode::FAILURE;
    }

    // 1. One demo tab: the chrome renders.
    let shot = dir.join("chrome.png");
    let args: Vec<String> = [
        "--demo",
        "--capture",
        &shot.to_string_lossy(),
        "--size",
        &format!("{}x{}", SIZE.0, SIZE.1),
        "ferrite://demo",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match run_ferrite(&args, &dir.join("chrome.stderr")) {
        Outcome::Ok { .. } => {}
        Outcome::Skipped(reason) => {
            println!("test {NAME} ... skipped: {reason}");
            return ExitCode::SUCCESS;
        }
        Outcome::Failed(reason) => {
            println!("test {NAME} ... FAILED: {reason}");
            return ExitCode::FAILURE;
        }
    }
    if let Err(reason) = check_chrome(&shot) {
        println!(
            "test {NAME} ... FAILED (see {}):\n  {reason}",
            shot.display()
        );
        return ExitCode::FAILURE;
    }

    // 2. Twenty tabs: frame build times.
    let many = dir.join("tabs20.png");
    let mut args: Vec<String> = [
        "--demo",
        "--capture",
        &many.to_string_lossy(),
        "--size",
        "1280x800",
        "--frames",
        MEASURED_FRAMES,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    args.extend((0..TABS).map(|i| format!("ferrite://demo?tab={i}")));
    let stderr = match run_ferrite(&args, &dir.join("tabs20.stderr")) {
        Outcome::Ok { stderr } => stderr,
        Outcome::Skipped(reason) => {
            println!("test {NAME} ... skipped: {reason}");
            return ExitCode::SUCCESS;
        }
        Outcome::Failed(reason) => {
            println!("test {NAME} ... FAILED: {reason}");
            return ExitCode::FAILURE;
        }
    };
    if !stderr.contains(&format!("{TABS} tab(s)")) {
        println!("test {NAME} ... FAILED: expected {TABS} tabs; stderr:\n{stderr}");
        return ExitCode::FAILURE;
    }
    let Some((mean, p95, max)) = frame_times(&stderr) else {
        println!("test {NAME} ... FAILED: no frame statistics; stderr:\n{stderr}");
        return ExitCode::FAILURE;
    };
    println!(
        "{TABS} tabs, 1280x800: frame build time mean {mean:.2} ms, p95 {p95:.2} ms, max {max:.2} ms"
    );
    if p95 > MAX_P95_MS {
        println!("test {NAME} ... FAILED: p95 frame build time {p95:.2} ms > {MAX_P95_MS} ms");
        return ExitCode::FAILURE;
    }
    println!("test {NAME} ... ok (captures in {})", dir.display());
    ExitCode::SUCCESS
}
