//! Command-line parsing (hand-rolled; the CLI is small).

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

pub const USAGE: &str = "\
Usage: ferrite [OPTIONS]

Opens a Ferrite browser window showing the built-in demo page (ferrite://demo).

Modes (at most one; without one, the browser window opens):
  --capture <OUT.png>       Render the window offscreen once the first frames
                            are drawn, write the image as PNG and quit.
                            Requires a build with `--features gpui-capture`.
  --screenshot <OUT.png>    Render the demo page headlessly with the software
                            backend (GPUI's platform text system, no window)
                            and write it as PNG.
  --compare-backends <DIR>  Render the demo page with the GPUI backend (a
                            window holding only the page, captured offscreen
                            at the window's scale factor) and with the
                            software backend at the same scale, then write
                            gpui.png, software.png, diff.png and stats.txt to
                            DIR. The whole page is covered by scrolling the
                            window one viewport at a time. Requires a build
                            with `--features gpui-capture`.

Options:
  --size <WIDTHxHEIGHT>     Window content size in logical pixels, or the
                            --screenshot viewport in CSS pixels (default
                            1280x860; 1024x768 for --compare-backends).
  --scale <S>               --screenshot only: device pixels per CSS pixel
                            (default 1).
  --full-page               --screenshot only: make the viewport as tall as
                            the page.
  --load-progress <0..1>    Show the load progress bar at this fraction
                            (debugging aid for the chrome; no load runs).
  --scroll-y <PX>           Start with the page scrolled down by PX CSS
                            pixels (browser window and --screenshot).
  -h, --help                Print this help and exit.

Exit status:
  0  success (for --compare-backends: differences within the threshold)
  1  --compare-backends: differences exceed the threshold (see stats.txt)
  2  usage error
  3  no window, GPU or offscreen capture available (--compare-backends)
  4  any other runtime error
";

pub const DEFAULT_SIZE: (f32, f32) = (1280.0, 860.0);
/// Default window size for `--compare-backends`: small enough to fit on any
/// screen, so the window system never resizes it.
pub const DEFAULT_COMPARE_SIZE: (f32, f32) = (1024.0, 768.0);
const MIN_SIZE: f32 = 200.0;
const MAX_SIZE: f32 = 16384.0;
/// Accepted `--scale` range (the software backend clamps to 1/64..=64 and
/// caps the surface size; this keeps the request meaningful).
const MIN_SCALE: f32 = 0.25;
const MAX_SCALE: f32 = 8.0;

/// Options for the interactive browser window (and `--capture`).
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub capture: Option<PathBuf>,
    pub size: (f32, f32),
    pub load_progress: Option<f32>,
    pub scroll_y: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            capture: None,
            size: DEFAULT_SIZE,
            load_progress: None,
            scroll_y: 0.0,
        }
    }
}

/// Options for `--screenshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenshotOptions {
    pub out: PathBuf,
    /// Viewport size in CSS px (the page is laid out for the width).
    pub size: (f32, f32),
    /// Device pixels per CSS px.
    pub scale: f32,
    pub scroll_y: f32,
    /// Viewport height = page height.
    pub full_page: bool,
}

/// Options for `--compare-backends`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareOptions {
    pub out_dir: PathBuf,
    /// Window content size in logical px (= CSS px; no page zoom).
    pub size: (f32, f32),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Help,
    Run(Options),
    Screenshot(ScreenshotOptions),
    CompareBackends(CompareOptions),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    MissingValue(&'static str),
    InvalidValue {
        flag: &'static str,
        value: String,
    },
    Unknown(String),
    NotUnicode(OsString),
    /// Two mode flags were given.
    Conflict(&'static str, &'static str),
    /// A flag that only applies to some mode was given without it.
    NotApplicable {
        flag: &'static str,
        mode: &'static str,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::MissingValue(flag) => write!(f, "{flag} needs a value"),
            CliError::InvalidValue { flag, value } => {
                write!(f, "invalid value for {flag}: {value:?}")
            }
            CliError::Unknown(arg) => write!(f, "unknown argument {arg:?}"),
            CliError::NotUnicode(arg) => write!(f, "argument is not valid Unicode: {arg:?}"),
            CliError::Conflict(a, b) => write!(f, "{a} and {b} cannot be combined"),
            CliError::NotApplicable { flag, mode } => write!(f, "{flag} only applies to {mode}"),
        }
    }
}

impl std::error::Error for CliError {}

fn parse_size(value: &str) -> Option<(f32, f32)> {
    let (w, h) = value.split_once(['x', 'X'])?;
    let w: f32 = w.trim().parse().ok()?;
    let h: f32 = h.trim().parse().ok()?;
    let ok = |v: f32| v.is_finite() && (MIN_SIZE..=MAX_SIZE).contains(&v);
    (ok(w) && ok(h)).then_some((w, h))
}

/// A non-empty path value.
fn path_value(flag: &'static str, v: String) -> Result<PathBuf, CliError> {
    if v.is_empty() {
        Err(CliError::InvalidValue { flag, value: v })
    } else {
        Ok(PathBuf::from(v))
    }
}

/// Every flag as given, before mode validation.
#[derive(Default)]
struct Flags {
    capture: Option<PathBuf>,
    screenshot: Option<PathBuf>,
    compare: Option<PathBuf>,
    size: Option<(f32, f32)>,
    scale: Option<f32>,
    full_page: bool,
    load_progress: Option<f32>,
    scroll_y: Option<f32>,
}

impl Flags {
    fn into_command(self) -> Result<Command, CliError> {
        let modes = [
            ("--capture", self.capture.is_some()),
            ("--screenshot", self.screenshot.is_some()),
            ("--compare-backends", self.compare.is_some()),
        ];
        let mut given = modes.iter().filter(|(_, on)| *on).map(|(name, _)| *name);
        if let (Some(a), Some(b)) = (given.next(), given.next()) {
            return Err(CliError::Conflict(a, b));
        }
        let only = |flag: &'static str, mode: &'static str, present: bool| {
            if present {
                Err(CliError::NotApplicable { flag, mode })
            } else {
                Ok(())
            }
        };
        if let Some(out) = self.screenshot {
            only(
                "--load-progress",
                "the browser window",
                self.load_progress.is_some(),
            )?;
            return Ok(Command::Screenshot(ScreenshotOptions {
                out,
                size: self.size.unwrap_or(DEFAULT_SIZE),
                scale: self.scale.unwrap_or(1.0),
                scroll_y: self.scroll_y.unwrap_or(0.0),
                full_page: self.full_page,
            }));
        }
        only("--scale", "--screenshot", self.scale.is_some())?;
        only("--full-page", "--screenshot", self.full_page)?;
        if let Some(out_dir) = self.compare {
            only(
                "--load-progress",
                "the browser window",
                self.load_progress.is_some(),
            )?;
            only(
                "--scroll-y",
                "the browser window and --screenshot",
                self.scroll_y.is_some(),
            )?;
            return Ok(Command::CompareBackends(CompareOptions {
                out_dir,
                size: self.size.unwrap_or(DEFAULT_COMPARE_SIZE),
            }));
        }
        Ok(Command::Run(Options {
            capture: self.capture,
            size: self.size.unwrap_or(DEFAULT_SIZE),
            load_progress: self.load_progress,
            scroll_y: self.scroll_y.unwrap_or(0.0),
        }))
    }
}

/// Parse the arguments after the program name. `--flag=value` and
/// `--flag value` are both accepted.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, CliError> {
    let mut flags = Flags::default();
    let mut args = args.into_iter();
    while let Some(raw) = args.next() {
        let arg = raw.into_string().map_err(CliError::NotUnicode)?;
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &'static str| -> Result<String, CliError> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => args
                    .next()
                    .ok_or(CliError::MissingValue(name))?
                    .into_string()
                    .map_err(CliError::NotUnicode),
            }
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--capture" => flags.capture = Some(path_value("--capture", value("--capture")?)?),
            "--screenshot" => {
                flags.screenshot = Some(path_value("--screenshot", value("--screenshot")?)?);
            }
            "--compare-backends" => {
                flags.compare = Some(path_value(
                    "--compare-backends",
                    value("--compare-backends")?,
                )?);
            }
            "--size" => {
                let v = value("--size")?;
                flags.size = Some(parse_size(&v).ok_or(CliError::InvalidValue {
                    flag: "--size",
                    value: v,
                })?);
            }
            "--scale" => {
                let v = value("--scale")?;
                let s = v
                    .parse::<f32>()
                    .ok()
                    .filter(|s| s.is_finite() && (MIN_SCALE..=MAX_SCALE).contains(s))
                    .ok_or(CliError::InvalidValue {
                        flag: "--scale",
                        value: v,
                    })?;
                flags.scale = Some(s);
            }
            "--full-page" => {
                if inline.is_some() {
                    return Err(CliError::InvalidValue {
                        flag: "--full-page",
                        value: arg,
                    });
                }
                flags.full_page = true;
            }
            "--load-progress" => {
                let v = value("--load-progress")?;
                let p = v
                    .parse::<f32>()
                    .ok()
                    .filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
                    .ok_or(CliError::InvalidValue {
                        flag: "--load-progress",
                        value: v,
                    })?;
                flags.load_progress = Some(p);
            }
            "--scroll-y" => {
                let v = value("--scroll-y")?;
                let y = v
                    .parse::<f32>()
                    .ok()
                    .filter(|y| y.is_finite() && *y >= 0.0)
                    .ok_or(CliError::InvalidValue {
                        flag: "--scroll-y",
                        value: v,
                    })?;
                flags.scroll_y = Some(y);
            }
            _ => return Err(CliError::Unknown(arg)),
        }
    }
    flags.into_command()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, CliError> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn defaults_and_help() {
        assert_eq!(run(&[]), Ok(Command::Run(Options::default())));
        assert_eq!(run(&["--help"]), Ok(Command::Help));
        assert_eq!(run(&["--size", "900x700", "-h"]), Ok(Command::Help));
    }

    #[test]
    fn options() {
        let expected = Options {
            capture: Some(PathBuf::from("out.png")),
            size: (900.0, 700.0),
            load_progress: Some(0.4),
            scroll_y: 120.0,
        };
        assert_eq!(
            run(&[
                "--capture",
                "out.png",
                "--size=900x700",
                "--load-progress",
                "0.4",
                "--scroll-y",
                "120",
            ]),
            Ok(Command::Run(expected))
        );
    }

    #[test]
    fn screenshot_mode() {
        assert_eq!(
            run(&["--screenshot", "s.png"]),
            Ok(Command::Screenshot(ScreenshotOptions {
                out: PathBuf::from("s.png"),
                size: DEFAULT_SIZE,
                scale: 1.0,
                scroll_y: 0.0,
                full_page: false,
            }))
        );
        assert_eq!(
            run(&[
                "--size",
                "800x600",
                "--screenshot=s.png",
                "--scale",
                "2",
                "--full-page",
                "--scroll-y=10",
            ]),
            Ok(Command::Screenshot(ScreenshotOptions {
                out: PathBuf::from("s.png"),
                size: (800.0, 600.0),
                scale: 2.0,
                scroll_y: 10.0,
                full_page: true,
            }))
        );
    }

    #[test]
    fn compare_mode() {
        assert_eq!(
            run(&["--compare-backends", "out"]),
            Ok(Command::CompareBackends(CompareOptions {
                out_dir: PathBuf::from("out"),
                size: DEFAULT_COMPARE_SIZE,
            }))
        );
        assert_eq!(
            run(&["--compare-backends", "out", "--size", "640x480"]),
            Ok(Command::CompareBackends(CompareOptions {
                out_dir: PathBuf::from("out"),
                size: (640.0, 480.0),
            }))
        );
    }

    #[test]
    fn mode_conflicts_and_misplaced_flags() {
        assert_eq!(
            run(&["--capture", "a.png", "--screenshot", "b.png"]),
            Err(CliError::Conflict("--capture", "--screenshot"))
        );
        assert_eq!(
            run(&["--compare-backends", "d", "--screenshot", "b.png"]),
            Err(CliError::Conflict("--screenshot", "--compare-backends"))
        );
        assert!(matches!(
            run(&["--scale", "2"]),
            Err(CliError::NotApplicable {
                flag: "--scale",
                ..
            })
        ));
        assert!(matches!(
            run(&["--compare-backends", "d", "--full-page"]),
            Err(CliError::NotApplicable {
                flag: "--full-page",
                ..
            })
        ));
        assert!(matches!(
            run(&["--compare-backends", "d", "--scroll-y", "5"]),
            Err(CliError::NotApplicable {
                flag: "--scroll-y",
                ..
            })
        ));
        assert!(matches!(
            run(&["--screenshot", "s.png", "--load-progress", "0.5"]),
            Err(CliError::NotApplicable {
                flag: "--load-progress",
                ..
            })
        ));
    }

    #[test]
    fn errors() {
        assert_eq!(
            run(&["--capture"]),
            Err(CliError::MissingValue("--capture"))
        );
        assert!(matches!(
            run(&["--size", "10x10"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            run(&["--size", "axb"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            run(&["--load-progress", "2"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            run(&["--load-progress", "NaN"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            run(&["--scroll-y", "-3"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert_eq!(run(&["--bogus"]), Err(CliError::Unknown("--bogus".into())));
        assert!(matches!(
            run(&["--capture="]),
            Err(CliError::InvalidValue { .. })
        ));
        for bad in ["0", "-1", "inf", "NaN", "100", "x"] {
            assert!(
                matches!(
                    run(&["--screenshot", "s.png", "--scale", bad]),
                    Err(CliError::InvalidValue {
                        flag: "--scale",
                        ..
                    })
                ),
                "{bad}"
            );
        }
        assert!(matches!(
            run(&["--screenshot="]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            run(&["--compare-backends"]),
            Err(CliError::MissingValue("--compare-backends"))
        ));
        assert!(matches!(
            run(&["--full-page=yes"]),
            Err(CliError::InvalidValue { .. })
        ));
    }
}
