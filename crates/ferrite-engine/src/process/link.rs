//! A renderer connection over in-memory pipes instead of a process, for
//! tests: a renderer that runs in a thread of the test (or is played by the
//! test, message by message), and everything on the browser's side as in
//! production.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ferrite_gfx::{Size, TextMeasurer};
use ferrite_script::ScriptEngine;

use super::host::{Child, Exit, Host, ProcessConfig, ProcessTab, ThreadGuard};
use super::pipe::{PipeCloser, PipeReader, PipeWriter, pipe};
use super::renderer::{End, serve};
use super::watchdog::Watchdog;
use crate::EventSink;
use crate::messages::TabId;

/// What stands for the renderer process: killing it closes its pipes.
pub(crate) struct MemChild {
    closers: Vec<PipeCloser>,
    killed: AtomicBool,
    exited: AtomicBool,
    exit_text: Mutex<String>,
}

impl MemChild {
    /// The renderer ended by itself, with this text for its exit status.
    pub(crate) fn exited(&self, text: &str) {
        *self
            .exit_text
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = text.to_string();
        self.exited.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn was_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }
}

impl Child for MemChild {
    fn pid(&self) -> Option<u32> {
        None
    }

    fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        for closer in &self.closers {
            closer.close();
        }
    }

    fn try_wait(&self) -> Option<Exit> {
        if self.killed.load(Ordering::SeqCst) {
            return Some(Exit {
                text: "killed".into(),
            });
        }
        self.exited.load(Ordering::SeqCst).then(|| Exit {
            text: self
                .exit_text
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        })
    }
}

/// The renderer's ends of a connection.
pub(crate) struct Ends {
    /// What the browser writes.
    pub input: PipeReader,
    /// What the renderer writes.
    pub output: PipeWriter,
    pub child: Arc<MemChild>,
}

/// Connect `host` to pipes of `capacity` bytes: its reader and writer
/// threads run, and the renderer's ends are returned.
pub(crate) fn link(host: &Arc<Host>, capacity: usize) -> io::Result<Ends> {
    let (renderer_in, browser_out) = pipe(capacity);
    let (browser_in, renderer_out) = pipe(capacity);
    let child = Arc::new(MemChild {
        closers: vec![renderer_in.closer(), browser_in.closer()],
        killed: AtomicBool::new(false),
        exited: AtomicBool::new(false),
        exit_text: Mutex::new("exit status: 0".into()),
    });
    if host.attach(child.clone(), Box::new(browser_in)) {
        let writer = host.clone();
        std::thread::Builder::new()
            .name("ferrite-host-writer-test".into())
            .spawn(move || {
                let _alive = ThreadGuard::new();
                writer.write_loop(browser_out);
            })?;
    }
    Ok(Ends {
        input: renderer_in,
        output: renderer_out,
        child,
    })
}

/// A tab whose renderer runs in a thread of this process, over pipes of
/// `capacity` bytes. When the browser ends it, the renderer's thread ends
/// as a process would.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_over_pipes(
    id: TabId,
    config: &ProcessConfig,
    viewport: Size,
    device_pixel_ratio: f32,
    initial: Option<String>,
    events: Arc<dyn EventSink>,
    watchdog: Arc<Watchdog>,
    renderer_text: Arc<dyn TextMeasurer>,
    script: Option<Arc<dyn ScriptEngine>>,
    capacity: usize,
) -> io::Result<ProcessTab> {
    let host = Host::new(
        id,
        config,
        viewport,
        device_pixel_ratio,
        initial,
        events,
        watchdog,
    );
    let ends = link(&host, capacity)?;
    let child = ends.child.clone();
    std::thread::Builder::new()
        .name(format!("ferrite-renderer-{}", id.0))
        .spawn(move || {
            let _alive = ThreadGuard::new();
            let result = serve(
                renderer_text,
                move || script.unwrap_or_else(|| Arc::new(ferrite_script::BoaEngine)),
                ends.input,
                ends.output,
                End::Return,
            );
            child.exited(if result.is_ok() {
                "exit status: 0"
            } else {
                "exit status: 2"
            });
        })?;
    Ok(ProcessTab::from_host(host))
}
