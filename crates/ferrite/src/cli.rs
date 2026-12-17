//! Command-line parsing (hand-rolled; the CLI is small).

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::DEFAULT_URL;

pub const USAGE: &str = "\
Usage: ferrite [OPTIONS] [URL...]

Opens a Ferrite browser window with one tab per URL (default: ferrite://about).
A URL may also be a host name (wikipedia.org) or a search query. Every tab
runs in a process of its own: one that crashes, hangs or uses too much memory
does not take the browser or the other tabs with it.

Modes (at most one; without one, the browser window opens):
  --screenshot <OUT.png>    Load the URL headlessly (no window) with the
                            software backend and GPUI's platform text system
                            and write it as PNG. Without a URL, renders the
                            built-in demo page.
  --capture <OUT.png>       Open the window, wait until every tab has loaded
                            and painted, render the window offscreen, write
                            the image as PNG, print frame-time statistics to
                            stderr and quit. Requires a build with
                            `--features gpui-capture`.
  --compare-backends <DIR>  Render a page with the GPUI backend (a window
                            holding only the page, captured offscreen at the
                            window's scale factor) and with the software
                            backend at the same scale, then write gpui.png,
                            software.png, diff.png and stats.txt to DIR. The
                            page is the URL if one is given (loaded headlessly
                            like --screenshot), else the built-in demo page
                            plus compositor checks. It is covered by scrolling
                            the window one viewport at a time. Requires a
                            build with `--features gpui-capture`.

Options:
  --url <URL>               The URL to load (same as a positional URL).
  --size <WIDTHxHEIGHT>     Window content size in logical pixels, or the
                            --screenshot viewport in CSS pixels (default
                            1280x860; 1024x768 for --compare-backends).
  --scale <S>               --screenshot only: device pixels per CSS pixel
                            (default 1).
  --full-page               --screenshot only: make the image as tall as the
                            page.
  --scroll-y <PX>           --screenshot only: start PX CSS pixels down
                            (default: where the page scrolled itself, e.g.
                            to the element its URL's #fragment names).
  --no-javascript           Run no scripts, in every mode (the browser window,
                            --screenshot and --compare-backends). Scripts are
                            on by default; pages written for them show their
                            <noscript> content instead.
  --demo                    Browser window only: use the built-in demo engine
                            (every navigation shows the demo page; nothing is
                            fetched). A development and testing aid.
  --frames <N>              --capture only: frames to render after the tabs
                            settle, before capturing (default 8); frame-time
                            statistics cover these frames.
  --scroll-by <PX>          --capture only: scroll the active tab down by PX
                            CSS px before each of the --frames frames
                            (wrapping to the top at the end of the page), so
                            the frame-time statistics cover scrolling.
  --viewports <N>           --compare-backends only: compare at most N
                            viewports from the top of the page (default: the
                            whole demo page; 4 for a URL).
  -h, --help                Print this help and exit.

Exit status:
  0  success (for --compare-backends: differences within the threshold)
  1  --compare-backends: differences exceed the threshold (see stats.txt)
  2  usage error
  3  no window, GPU or offscreen capture available (--compare-backends,
     --capture)
  4  any other runtime error
";

pub const DEFAULT_SIZE: (f32, f32) = (1280.0, 860.0);
/// Default window size for `--compare-backends`: small enough to fit on any
/// screen, so the window system never resizes it.
pub const DEFAULT_COMPARE_SIZE: (f32, f32) = (1024.0, 768.0);
/// Frames rendered after the tabs settle before `--capture` writes its image.
pub const DEFAULT_CAPTURE_FRAMES: u32 = 8;
const MIN_SIZE: f32 = 200.0;
const MAX_SIZE: f32 = 16384.0;
/// Accepted `--scale` range (the software backend clamps to 1/64..=64 and
/// caps the surface size; this keeps the request meaningful).
const MIN_SCALE: f32 = 0.25;
const MAX_SCALE: f32 = 8.0;
/// Most tabs the command line may open.
pub const MAX_URLS: usize = 100;
/// Viewports `--compare-backends` compares for a URL unless `--viewports`
/// says otherwise (real pages can be dozens of viewports tall).
pub const DEFAULT_URL_VIEWPORTS: u32 = 4;
/// Most viewports `--compare-backends` compares (bounds the stitched
/// images: 64 viewports of 1024x768 at scale 2 are 400 MB of RGBA each).
pub const MAX_VIEWPORTS: u32 = 64;
const MAX_FRAMES: u32 = 10_000;

/// Options for the interactive browser window (and `--capture`).
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub capture: Option<PathBuf>,
    pub size: (f32, f32),
    /// One tab per entry, in order.
    pub urls: Vec<String>,
    /// Use the demo engine instead of the real one.
    pub demo: bool,
    /// `--capture`: frames to render after the tabs settle.
    pub frames: u32,
    /// `--capture`: CSS px to scroll the active tab by before each frame.
    pub scroll_by: Option<f32>,
    /// Scripts run (off with `--no-javascript`).
    pub scripting: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            capture: None,
            size: DEFAULT_SIZE,
            urls: vec![DEFAULT_URL.to_owned()],
            demo: false,
            frames: DEFAULT_CAPTURE_FRAMES,
            scroll_by: None,
            scripting: true,
        }
    }
}

/// Options for `--screenshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenshotOptions {
    pub out: PathBuf,
    /// The page to load; `None` renders the built-in demo page.
    pub url: Option<String>,
    /// Viewport size in CSS px (the page is laid out for the width).
    pub size: (f32, f32),
    /// Device pixels per CSS px.
    pub scale: f32,
    /// Vertical scroll offset in CSS px; `None`: wherever loading scrolled
    /// the page (to its URL's fragment, HTML §7.4.6.4).
    pub scroll_y: Option<f32>,
    /// Viewport height = page height.
    pub full_page: bool,
    /// Scripts run (off with `--no-javascript`).
    pub scripting: bool,
}

/// Options for `--compare-backends`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareOptions {
    pub out_dir: PathBuf,
    /// Window content size in logical px (= CSS px; no page zoom).
    pub size: (f32, f32),
    /// The page to load; `None` compares the built-in demo page.
    pub url: Option<String>,
    /// Most viewports to compare, from the top (`None`: the whole page).
    pub viewports: Option<u32>,
    /// Scripts run (off with `--no-javascript`).
    pub scripting: bool,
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
    /// More URLs than the mode takes.
    TooManyUrls {
        mode: &'static str,
        max: usize,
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
            CliError::TooManyUrls { mode, max } => {
                write!(f, "{mode} takes at most {max} URL(s)")
            }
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
    scroll_y: Option<f32>,
    urls: Vec<String>,
    demo: bool,
    no_javascript: bool,
    frames: Option<u32>,
    viewports: Option<u32>,
    scroll_by: Option<f32>,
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
        if self.urls.len() > MAX_URLS {
            return Err(CliError::TooManyUrls {
                mode: "the browser window",
                max: MAX_URLS,
            });
        }
        if self.compare.is_none() {
            only(
                "--viewports",
                "--compare-backends",
                self.viewports.is_some(),
            )?;
        }
        if self.capture.is_none() {
            only("--scroll-by", "--capture", self.scroll_by.is_some())?;
        }
        if let Some(out) = self.screenshot {
            only("--demo", "the browser window", self.demo)?;
            only("--frames", "--capture", self.frames.is_some())?;
            if self.urls.len() > 1 {
                return Err(CliError::TooManyUrls {
                    mode: "--screenshot",
                    max: 1,
                });
            }
            return Ok(Command::Screenshot(ScreenshotOptions {
                out,
                url: self.urls.into_iter().next(),
                size: self.size.unwrap_or(DEFAULT_SIZE),
                scale: self.scale.unwrap_or(1.0),
                scroll_y: self.scroll_y,
                full_page: self.full_page,
                scripting: !self.no_javascript,
            }));
        }
        only("--scale", "--screenshot", self.scale.is_some())?;
        only("--full-page", "--screenshot", self.full_page)?;
        only("--scroll-y", "--screenshot", self.scroll_y.is_some())?;
        if let Some(out_dir) = self.compare {
            only("--demo", "the browser window", self.demo)?;
            only("--frames", "--capture", self.frames.is_some())?;
            if self.urls.len() > 1 {
                return Err(CliError::TooManyUrls {
                    mode: "--compare-backends",
                    max: 1,
                });
            }
            let url = self.urls.into_iter().next();
            let viewports = self
                .viewports
                .or_else(|| url.is_some().then_some(DEFAULT_URL_VIEWPORTS));
            return Ok(Command::CompareBackends(CompareOptions {
                out_dir,
                size: self.size.unwrap_or(DEFAULT_COMPARE_SIZE),
                url,
                viewports,
                scripting: !self.no_javascript,
            }));
        }
        if self.capture.is_none() {
            only("--frames", "--capture", self.frames.is_some())?;
        }
        let defaults = Options::default();
        Ok(Command::Run(Options {
            capture: self.capture,
            size: self.size.unwrap_or(DEFAULT_SIZE),
            urls: if self.urls.is_empty() {
                defaults.urls
            } else {
                self.urls
            },
            demo: self.demo,
            frames: self.frames.unwrap_or(DEFAULT_CAPTURE_FRAMES),
            scroll_by: self.scroll_by,
            scripting: !self.no_javascript,
        }))
    }
}

/// Parse the arguments after the program name. `--flag=value` and
/// `--flag value` are both accepted; arguments not starting with `-` are
/// URLs (`--` ends option parsing).
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, CliError> {
    let mut flags = Flags::default();
    let mut args = args.into_iter();
    let mut only_urls = false;
    while let Some(raw) = args.next() {
        let arg = raw.into_string().map_err(CliError::NotUnicode)?;
        if only_urls || !arg.starts_with('-') {
            if arg.trim().is_empty() {
                return Err(CliError::InvalidValue {
                    flag: "URL",
                    value: arg,
                });
            }
            flags.urls.push(arg);
            continue;
        }
        if arg == "--" {
            only_urls = true;
            continue;
        }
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
        let no_value = |flag: &'static str| -> Result<(), CliError> {
            match &inline {
                Some(_) => Err(CliError::InvalidValue {
                    flag,
                    value: arg.clone(),
                }),
                None => Ok(()),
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
            "--url" => {
                let v = value("--url")?;
                if v.trim().is_empty() {
                    return Err(CliError::InvalidValue {
                        flag: "--url",
                        value: v,
                    });
                }
                flags.urls.push(v);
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
                no_value("--full-page")?;
                flags.full_page = true;
            }
            "--demo" => {
                no_value("--demo")?;
                flags.demo = true;
            }
            "--no-javascript" => {
                no_value("--no-javascript")?;
                flags.no_javascript = true;
            }
            "--frames" => {
                let v = value("--frames")?;
                let n = v.parse::<u32>().ok().filter(|n| *n <= MAX_FRAMES).ok_or(
                    CliError::InvalidValue {
                        flag: "--frames",
                        value: v,
                    },
                )?;
                flags.frames = Some(n);
            }
            "--scroll-by" => {
                let v = value("--scroll-by")?;
                let px = v
                    .parse::<f32>()
                    .ok()
                    .filter(|px| px.is_finite() && px.abs() <= MAX_SIZE)
                    .ok_or(CliError::InvalidValue {
                        flag: "--scroll-by",
                        value: v,
                    })?;
                flags.scroll_by = Some(px);
            }
            "--viewports" => {
                let v = value("--viewports")?;
                let n = v
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=MAX_VIEWPORTS).contains(n))
                    .ok_or(CliError::InvalidValue {
                        flag: "--viewports",
                        value: v,
                    })?;
                flags.viewports = Some(n);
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
        assert_eq!(Options::default().urls, vec!["ferrite://about".to_owned()]);
        assert_eq!(run(&["--help"]), Ok(Command::Help));
        assert_eq!(run(&["--size", "900x700", "-h"]), Ok(Command::Help));
    }

    #[test]
    fn window_options_and_urls() {
        let expected = Options {
            capture: Some(PathBuf::from("out.png")),
            size: (900.0, 700.0),
            urls: vec!["wikipedia.org".into(), "https://example.com/".into()],
            demo: true,
            frames: 60,
            scroll_by: Some(40.0),
            scripting: true,
        };
        assert_eq!(
            run(&[
                "--capture",
                "out.png",
                "wikipedia.org",
                "--size=900x700",
                "--demo",
                "--frames",
                "60",
                "--scroll-by",
                "40",
                "--url",
                "https://example.com/",
            ]),
            Ok(Command::Run(expected))
        );
        // `--` ends option parsing: what follows is a URL even if it starts
        // with a dash.
        let Ok(Command::Run(o)) = run(&["--", "-not-a-flag", "x"]) else {
            panic!("expected the window mode");
        };
        assert_eq!(o.urls, vec!["-not-a-flag".to_owned(), "x".to_owned()]);
        let many: Vec<String> = (0..=MAX_URLS).map(|i| format!("u{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(matches!(run(&many), Err(CliError::TooManyUrls { .. })));
    }

    #[test]
    fn screenshot_mode() {
        assert_eq!(
            run(&["--screenshot", "s.png"]),
            Ok(Command::Screenshot(ScreenshotOptions {
                out: PathBuf::from("s.png"),
                url: None,
                size: DEFAULT_SIZE,
                scale: 1.0,
                scroll_y: None,
                full_page: false,
                scripting: true,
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
                "--url",
                "https://en.wikipedia.org/wiki/Rust",
            ]),
            Ok(Command::Screenshot(ScreenshotOptions {
                out: PathBuf::from("s.png"),
                url: Some("https://en.wikipedia.org/wiki/Rust".into()),
                size: (800.0, 600.0),
                scale: 2.0,
                scroll_y: Some(10.0),
                full_page: true,
                scripting: true,
            }))
        );
        assert!(matches!(
            run(&["--screenshot", "s.png", "example.com"]),
            Ok(Command::Screenshot(ScreenshotOptions { url: Some(_), .. }))
        ));
        assert_eq!(
            run(&["--screenshot", "s.png", "a.test", "b.test"]),
            Err(CliError::TooManyUrls {
                mode: "--screenshot",
                max: 1
            })
        );
    }

    #[test]
    fn compare_mode() {
        assert_eq!(
            run(&["--compare-backends", "out"]),
            Ok(Command::CompareBackends(CompareOptions {
                out_dir: PathBuf::from("out"),
                size: DEFAULT_COMPARE_SIZE,
                url: None,
                viewports: None,
                scripting: true,
            }))
        );
        assert_eq!(
            run(&["--compare-backends", "out", "--size", "640x480"]),
            Ok(Command::CompareBackends(CompareOptions {
                out_dir: PathBuf::from("out"),
                size: (640.0, 480.0),
                url: None,
                viewports: None,
                scripting: true,
            }))
        );
        // A real page: a few viewports from the top by default.
        assert_eq!(
            run(&["--compare-backends", "out", "--url", "https://a.test/"]),
            Ok(Command::CompareBackends(CompareOptions {
                out_dir: PathBuf::from("out"),
                size: DEFAULT_COMPARE_SIZE,
                url: Some("https://a.test/".into()),
                viewports: Some(DEFAULT_URL_VIEWPORTS),
                scripting: true,
            }))
        );
        assert!(matches!(
            run(&["--compare-backends", "out", "a.test", "--viewports", "9"]),
            Ok(Command::CompareBackends(CompareOptions {
                url: Some(_),
                viewports: Some(9),
                ..
            }))
        ));
        assert!(matches!(
            run(&["--compare-backends", "out", "a.test", "b.test"]),
            Err(CliError::TooManyUrls { max: 1, .. })
        ));
        for bad in ["0", "65", "-1", "x"] {
            assert!(
                matches!(
                    run(&["--compare-backends", "out", "--viewports", bad]),
                    Err(CliError::InvalidValue {
                        flag: "--viewports",
                        ..
                    })
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn scripting_is_on_in_every_mode_until_told_otherwise() {
        let url = "https://a.test/";
        let scripting = |args: &[&str]| match run(args) {
            Ok(Command::Run(o)) => Some(o.scripting),
            Ok(Command::Screenshot(o)) => Some(o.scripting),
            Ok(Command::CompareBackends(o)) => Some(o.scripting),
            _ => None,
        };
        for mode in [
            &[][..],
            &["--screenshot", "s.png"],
            &["--compare-backends", "d"],
        ] {
            let mut on: Vec<&str> = mode.to_vec();
            on.push(url);
            assert_eq!(scripting(&on), Some(true), "{mode:?}");
            on.push("--no-javascript");
            assert_eq!(scripting(&on), Some(false), "{mode:?}");
        }
        assert_eq!(scripting(&["--no-javascript", "--demo"]), Some(false));
        assert!(matches!(
            run(&["--no-javascript=1"]),
            Err(CliError::InvalidValue {
                flag: "--no-javascript",
                ..
            })
        ));
        // The renderer mode is not a command-line mode: main handles it first.
        assert!(matches!(run(&["--renderer"]), Err(CliError::Unknown(_))));
        assert!(!USAGE.contains("--renderer"));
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
        for (args, flag) in [
            (&["--scale", "2"][..], "--scale"),
            (
                &["--compare-backends", "d", "--full-page"][..],
                "--full-page",
            ),
            (
                &["--compare-backends", "d", "--scroll-y", "5"][..],
                "--scroll-y",
            ),
            (&["--scroll-y", "5"][..], "--scroll-y"),
            (&["--screenshot", "s.png", "--demo"][..], "--demo"),
            (&["--compare-backends", "d", "--demo"][..], "--demo"),
            (&["--frames", "5"][..], "--frames"),
            (&["--screenshot", "s.png", "--frames", "5"][..], "--frames"),
            (&["--viewports", "2"][..], "--viewports"),
            (&["--scroll-by", "2"][..], "--scroll-by"),
            (
                &["--screenshot", "s.png", "--scroll-by", "2"][..],
                "--scroll-by",
            ),
            (
                &["--screenshot", "s.png", "--viewports", "2"][..],
                "--viewports",
            ),
        ] {
            assert!(
                matches!(run(args), Err(CliError::NotApplicable { flag: f, .. }) if f == flag),
                "{args:?}"
            );
        }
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
            run(&["--screenshot", "s.png", "--scroll-y", "-3"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert_eq!(run(&["--bogus"]), Err(CliError::Unknown("--bogus".into())));
        assert_eq!(
            run(&["--load-progress", "0.5"]),
            Err(CliError::Unknown("--load-progress".into()))
        );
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
        for bad in ["-1", "x", "99999999", ""] {
            assert!(
                matches!(
                    run(&["--capture", "c.png", "--frames", bad]),
                    Err(CliError::InvalidValue {
                        flag: "--frames",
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
        assert!(matches!(
            run(&["--demo=1"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            run(&["--url", " "]),
            Err(CliError::InvalidValue { flag: "--url", .. })
        ));
        assert!(matches!(
            run(&[""]),
            Err(CliError::InvalidValue { flag: "URL", .. })
        ));
    }
}
