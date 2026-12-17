//! `ferrite --renderer`: the program of one tab's process (ARCHITECTURE.md
//! §3b).
//!
//! The browser starts this executable once per tab with `--renderer` as the
//! first and only argument (it is not in the help text: nobody types it) and
//! talks to it over the child's standard input and output
//! ([`ferrite_engine::run_renderer`]). So:
//!
//! - nothing may write to standard output but the pipe: logs go to standard
//!   error, with the filter the browser has (`RUST_LOG`, inherited), and
//!   [`main`](../../src/main.rs) dispatches here before anything else could
//!   print;
//! - the process opens no window and has no application object: it takes
//!   the text system from `gpui_platform::current_platform(true)` (the
//!   headless platform of the system; on macOS the process is "background
//!   only": no Dock icon, never the front application, as checked with
//!   `lsappinfo` and System Events on 2026-12-17), because the
//!   same face must give the same glyphs as in the browser;
//! - scripts run (the Boa engine) when the browser's `Init` says so;
//! - rayon's pool, which the engine uses for image decodes, is bounded to
//!   half the cores (at least 2): with a process per tab the default of one
//!   thread per core would multiply by the number of tabs;
//! - when the browser's end of the pipe closes, the process ends at once,
//!   whatever the engine is doing, so a renderer never outlives the browser.
//!
//! A person who runs `ferrite --renderer` in a terminal gets a plain message
//! and a usage error, and nothing else happens.

use std::ffi::OsStr;
use std::io::{self, IsTerminal as _};
use std::process::ExitCode;
use std::sync::Arc;

use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_engine::{run_renderer, stdio};
use ferrite_script::BoaEngine;
use tracing_subscriber::EnvFilter;

use crate::{EXIT_ERROR, EXIT_USAGE};

/// The argument that makes the executable a tab's process. Only the first
/// argument counts.
pub const ARGUMENT: &str = "--renderer";

/// Whether `first` (the first argument after the program name) asks for the
/// renderer mode.
pub fn requested(first: Option<&OsStr>) -> bool {
    first == Some(OsStr::new(ARGUMENT))
}

/// How many threads rayon's pool of a renderer has: half the cores, at least
/// two.
pub fn pool_threads(cores: usize) -> usize {
    (cores / 2).max(2)
}

/// Whether standard input is a pipe (or a socket), as the browser's child
/// has it. On Windows the standard library cannot tell a pipe from a file:
/// a terminal is refused, which is the mistake a person makes.
fn stdin_is_pipe() -> bool {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd as _;
        use std::os::unix::fs::FileTypeExt as _;
        let Ok(fd) = io::stdin().as_fd().try_clone_to_owned() else {
            return false;
        };
        std::fs::File::from(fd)
            .metadata()
            .is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_socket())
    }
    #[cfg(not(unix))]
    {
        !io::stdin().is_terminal()
    }
}

/// Run as a renderer. Does not return while the browser lives: the process
/// ends when its input does ([`ferrite_engine::run_renderer`]).
pub fn run() -> ExitCode {
    if !stdin_is_pipe() {
        eprintln!(
            "ferrite: --renderer is the mode of a tab's process, which the browser starts; \
             standard input is not a pipe."
        );
        return ExitCode::from(EXIT_USAGE);
    }
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .init();

    let cores = std::thread::available_parallelism().map_or(2, usize::from);
    let built = rayon::ThreadPoolBuilder::new()
        .num_threads(pool_threads(cores))
        .thread_name(|i| format!("ferrite-rayon-{i}"))
        .build_global();
    if let Err(err) = built {
        tracing::warn!("cannot bound the thread pool: {err}");
    }

    // Created on the main thread (macOS needs that) and kept alive: it owns
    // the text system's resources.
    let platform = gpui_platform::current_platform(true);
    let text = Arc::new(GpuiTextSystem::new(platform.text_system()));
    let (input, output) = match stdio() {
        Ok(streams) => streams,
        Err(err) => {
            eprintln!("ferrite: --renderer: cannot open the pipe: {err}");
            return ExitCode::from(EXIT_ERROR);
        }
    };
    // It does not come back while the browser is there; only a stream that
    // could not even start does.
    let result = run_renderer(text, || Arc::new(BoaEngine), input, output);
    drop(platform);
    match result {
        // The browser was gone before the first message: nothing to say.
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
            ) =>
        {
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("ferrite: --renderer: {err}");
            ExitCode::from(EXIT_ERROR)
        }
        Ok(()) => ExitCode::SUCCESS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_argument_asks_for_the_renderer_mode() {
        assert!(requested(Some(OsStr::new("--renderer"))));
        assert!(!requested(None));
        assert!(!requested(Some(OsStr::new("--renderer=1"))));
        assert!(!requested(Some(OsStr::new("--demo"))));
    }

    #[test]
    fn the_pool_has_half_the_cores_and_at_least_two_threads() {
        assert_eq!(pool_threads(1), 2);
        assert_eq!(pool_threads(2), 2);
        assert_eq!(pool_threads(4), 2);
        assert_eq!(pool_threads(10), 5);
        assert_eq!(pool_threads(64), 32);
    }
}
