//! The engine: one page per tab, running on its own thread, owning
//! the DOM, style, layout, paint and script. It talks to the UI only
//! through [`messages`].
//!
//! CONTRACT used by `ferrite-ui`, `ferrite` and the reftest harness:
//! [`spawn_tab`], [`TabHandle`], [`EventSink`], [`EngineConfig`] and
//! [`HeadlessPage`].
//!
//! Module map:
//! - [`messages`]: the UI ↔ engine boundary and its coordinate conventions
//! - `tab`: the engine thread (event loop, panic recovery)
//! - `engine`: navigation, session history, frames, input
//! - `page`: one document with its styles, layout, images and loads;
//!   `page::mutations` turns DOM changes into restyles and loads
//! - `script`: the per-document script runtime, the streaming HTML parser
//!   driver (`script::parse`) and script elements (`script::loading`)
//! - `web_storage`: `localStorage` and the `storage` events between tabs
//! - `process`: tabs in their own processes
//! - `loader`: the single event channel; fetches and off-thread decodes
//! - [`fixup`]: address-bar input → URL
//! - `documents`, `internal_pages`: documents built from responses, and
//!   `ferrite:` / error pages
//! - `srcset`, `images`: responsive images (media queries are
//!   `ferrite_css::MediaList`), decoding
//! - [`HeadlessPage`]: the synchronous variant for reftests and the CLI

pub mod messages;

mod documents;
mod dump;
mod engine;
pub mod fixup;
mod headless;
mod history;
mod images;
mod internal_pages;
mod loader;
mod page;
mod process;
mod script;
mod srcset;
mod tab;
mod web_storage;

use std::sync::Arc;
use std::sync::mpsc::Sender;

use ferrite_gfx::{CompatLog, Size, TextMeasurer};
use ferrite_net::Fetcher;

pub use headless::{DEFAULT_LOAD_TIMEOUT, HeadlessPage};
pub use messages::{EngineCommand, EngineEvent, Frame, InputEvent, SecurityState, TabId};
pub use page::{FailedLoad, PageTimings};
pub use process::{
    ProcessConfig, ProcessLimits, ProcessTab, RendererCommand, end_renderers, run_renderer,
    spawn_tab_process, stdio,
};
pub use script::{
    ConsoleEntry, ConsoleLevel, DocumentReadyState, DocumentWriteError, MAX_CONSOLE_ENTRIES,
};
pub use web_storage::WebStorage;

/// Stack size of tab threads, and the minimum for threads that drive a
/// [`HeadlessPage`]. Layout recurses once per box-tree level, up to the
/// layout crate's 1000-level cap (the HTML parser caps the DOM at 512
/// levels, but anonymous boxes and script-built trees go deeper); every
/// other pass over the document is iterative or bounded. Measured: a
/// 1000-level box tree needs well under half of this (see the
/// `deep_documents` tests).
///
/// Scripts may use the first half of it
/// ([`ferrite_script::Limits::native_stack`]): the engine throws a
/// RangeError at the next call beyond. The other half is always there for
/// what a script starts at any depth: layout (a read of `offsetWidth`),
/// HTML parsing, the JavaScript parser and compiler, regular expressions,
/// garbage collection. `tests/hostile_stack.rs` runs each of them from the
/// deepest point a script can reach.
pub const TAB_STACK_SIZE: usize = 32 << 20;

use loader::Msg;

/// Receives engine events on the engine thread and forwards them to the UI
/// (the UI implementation pushes into an async channel and wakes GPUI).
pub trait EventSink: Send + Sync {
    fn send(&self, tab: TabId, event: EngineEvent);

    /// The tab's event loop answers a `Msg::Ping(n)`: it has handled
    /// everything sent before it. Only a tab that is watched in its own
    /// process is pinged; the default does nothing.
    fn pong(&self, _tab: TabId, _n: u64) {}

    /// The engine is about to commit the document at `url` (or its crash
    /// page, or the blank page of a fresh engine): after the previous
    /// document has been unloaded and before the new one can load
    /// anything. A tab in its own process tells the browser, which then
    /// knows whose requests follow; the default does nothing.
    fn committing(&self, _tab: TabId, _url: &url::Url) {}
}

/// Shared services every tab uses.
#[derive(Clone)]
pub struct EngineConfig {
    pub net: Arc<dyn Fetcher>,
    pub text: Arc<dyn TextMeasurer>,
    /// Template for non-URL address bar input; `%s` is the percent-encoded query.
    pub search_url: String,
    /// Initial page viewport in window points (see [`EngineCommand::Resize`]).
    pub viewport: Size,
    pub device_pixel_ratio: f32,
    /// Process-wide `ferrite://compat` log. Each tab scopes it to the
    /// document it is processing (`CompatLog::scope`).
    pub compat: CompatLog,
    /// The JavaScript engine every tab creates its documents' realms with
    /// (`None`: scripting is disabled, `<noscript>` content renders).
    pub script: Option<Arc<dyn ferrite_script::ScriptEngine>>,
    /// `localStorage`, shared by every tab, and the channels that carry
    /// `storage` events between them. Its database path is a parameter
    /// ([`WebStorage::open`]); [`WebStorage::in_memory`] keeps it in memory.
    pub storage: Arc<WebStorage>,
}

/// Handle to a running tab. Dropping it shuts the tab down.
pub struct TabHandle {
    pub id: TabId,
    commands: Sender<Msg>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TabHandle {
    /// Send a command; never blocks. Returns false if the tab is gone.
    pub fn send(&self, command: EngineCommand) -> bool {
        self.commands.send(Msg::Command(command)).is_ok()
    }

    /// Whether the engine thread has exited (after `Shutdown`, or when it
    /// could not recover from a crash).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for TabHandle {
    fn drop(&mut self) {
        let _ = self.commands.send(Msg::Command(EngineCommand::Shutdown));
        // Never join on the UI thread: a hung tab must not freeze the browser.
        drop(self.thread.take());
    }
}

/// Spawn a tab's engine thread. `initial` is optional address-bar input.
pub fn spawn_tab(
    id: TabId,
    config: EngineConfig,
    initial: Option<String>,
    events: Arc<dyn EventSink>,
) -> std::io::Result<TabHandle> {
    let (tx, rx) = std::sync::mpsc::channel::<Msg>();
    let engine_tx = tx.clone();
    let thread = std::thread::Builder::new()
        .name(format!("ferrite-tab-{}", id.0))
        .stack_size(TAB_STACK_SIZE)
        .spawn(move || tab::run(id, config, initial, events, rx, engine_tx))?;
    Ok(TabHandle {
        id,
        commands: tx,
        thread: Some(thread),
    })
}

/// Test support. Not part of the browser's API.
#[doc(hidden)]
pub mod testing {
    use std::io;
    use std::sync::Arc;

    use ferrite_gfx::{Size, TextMeasurer};

    use crate::{EventSink, ProcessConfig, ProcessTab, TabId};

    /// A tab whose renderer runs in a thread of this process, joined to the
    /// browser's side by in-memory pipes of `pipe_capacity` bytes (a small one
    /// pushes back as an operating system's pipe does). The renderer uses
    /// `renderer_text`, and the Boa engine for scripts. `config.command` is
    /// not used.
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors `spawn_tab_process` plus the two knobs of the test"
    )]
    pub fn spawn_tab_over_pipes(
        id: TabId,
        config: &ProcessConfig,
        viewport: Size,
        device_pixel_ratio: f32,
        initial: Option<String>,
        events: Arc<dyn EventSink>,
        renderer_text: Arc<dyn TextMeasurer>,
        pipe_capacity: usize,
    ) -> io::Result<ProcessTab> {
        crate::process::spawn_over_pipes(
            id,
            config,
            viewport,
            device_pixel_ratio,
            initial,
            events,
            crate::process::Watchdog::shared(),
            renderer_text,
            None,
            pipe_capacity,
        )
    }

    /// Threads of renderer connections (readers, writers, spawners and
    /// in-process renderers) that are running now.
    pub fn live_connection_threads() -> usize {
        crate::process::live_threads()
    }

    /// Renderer processes that were started and have not been collected.
    pub fn unreaped_renderers() -> usize {
        crate::process::unreaped_children()
    }

    /// The bytes a renderer's stream starts with.
    pub fn handshake_bytes() -> Vec<u8> {
        let mut bytes = Vec::new();
        let _ = ferrite_ipc::write_handshake(&mut bytes);
        bytes
    }

    /// One framed message of a renderer saying the title changed: for
    /// scripted renderers that flood the browser.
    pub fn title_event_message(title: &str) -> Vec<u8> {
        let message = crate::process::testing_title_event(title);
        let mut bytes = Vec::new();
        let _ = ferrite_ipc::write_message(&mut bytes, &message);
        bytes
    }

    /// Make every navigation whose final URL contains `trigger` panic
    /// while its response is processed (crash-recovery tests). `None`
    /// clears it. Process-wide.
    pub fn set_panic_trigger(trigger: Option<&str>) {
        crate::engine::set_panic_trigger(trigger);
    }

    /// A document realm's embedder data: script engines used in tests
    /// reach the page through it ([`ScriptHost::from_realm`]).
    pub use crate::script::ScriptHost;
}
