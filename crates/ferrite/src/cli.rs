//! Command-line parsing (hand-rolled; the CLI is small).

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

pub const USAGE: &str = "\
Usage: ferrite [OPTIONS]

Opens a Ferrite browser window showing the built-in demo page (ferrite://demo).

Options:
  --capture <OUT.png>       Render the window offscreen once the first frames
                            are drawn, write the image as PNG and quit.
                            Requires a build with `--features gpui-capture`.
  --size <WIDTHxHEIGHT>     Initial window content size in logical pixels
                            (default 1280x860).
  --load-progress <0..1>    Show the load progress bar at this fraction
                            (debugging aid for the chrome; no load runs).
  --scroll-y <PX>           Start with the page scrolled down by PX CSS
                            pixels (debugging aid, e.g. with --capture).
  -h, --help                Print this help and exit.
";

pub const DEFAULT_SIZE: (f32, f32) = (1280.0, 860.0);
const MIN_SIZE: f32 = 200.0;
const MAX_SIZE: f32 = 16384.0;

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

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Help,
    Run(Options),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    MissingValue(&'static str),
    InvalidValue { flag: &'static str, value: String },
    Unknown(String),
    NotUnicode(OsString),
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

/// Parse the arguments after the program name. `--flag=value` and
/// `--flag value` are both accepted.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, CliError> {
    let mut options = Options::default();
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
            "--capture" => {
                let v = value("--capture")?;
                if v.is_empty() {
                    return Err(CliError::InvalidValue {
                        flag: "--capture",
                        value: v,
                    });
                }
                options.capture = Some(PathBuf::from(v));
            }
            "--size" => {
                let v = value("--size")?;
                options.size = parse_size(&v).ok_or(CliError::InvalidValue {
                    flag: "--size",
                    value: v,
                })?;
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
                options.load_progress = Some(p);
            }
            "--scroll-y" => {
                let v = value("--scroll-y")?;
                options.scroll_y = v
                    .parse::<f32>()
                    .ok()
                    .filter(|y| y.is_finite() && *y >= 0.0)
                    .ok_or(CliError::InvalidValue {
                        flag: "--scroll-y",
                        value: v,
                    })?;
            }
            _ => return Err(CliError::Unknown(arg)),
        }
    }
    Ok(Command::Run(options))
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
    }
}
