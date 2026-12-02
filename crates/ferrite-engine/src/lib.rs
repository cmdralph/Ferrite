//! The engine: one [`Page`](page) per tab, running on its own thread, owning
//! the DOM, style, layout, paint and (Milestone 4) script. It talks to the
//! UI only through [`messages`].
//!
//! CONTRACT used by `ferrite-ui`, `ferrite` and the reftest harness:
//! [`spawn_tab`], [`TabHandle`], [`EventSink`], [`EngineConfig`] and
//! [`HeadlessPage`].
//!
//! Module map:
//! - [`messages`]: the UI ↔ engine boundary and its coordinate conventions
//! - `tab`: the engine thread (event loop, panic recovery)
//! - `engine`: navigation, session history, frames, input
//! - `page`: one document with its styles, layout, images and loads
//! - `loader`: the single event channel; fetches and off-thread decodes
//! - [`fixup`]: address-bar input → URL
//! - `documents`, `internal_pages`: documents built from responses, and
//!   `ferrite:` / error pages
//! - `srcset`, `media`, `images`: responsive images, media queries
//!   (stopgap), decoding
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
mod media;
mod page;
mod srcset;
mod tab;

use std::sync::Arc;
use std::sync::mpsc::Sender;

use ferrite_gfx::{CompatLog, Size, TextMeasurer};
use ferrite_net::NetService;

pub use headless::{DEFAULT_LOAD_TIMEOUT, HeadlessPage};
pub use messages::{EngineCommand, EngineEvent, Frame, InputEvent, SecurityState, TabId};
pub use page::PageTimings;

use loader::Msg;

/// Receives engine events on the engine thread and forwards them to the UI
/// (the UI implementation pushes into an async channel and wakes GPUI).
pub trait EventSink: Send + Sync {
    fn send(&self, tab: TabId, event: EngineEvent);
}

/// Shared services every tab uses.
#[derive(Clone)]
pub struct EngineConfig {
    pub net: Arc<NetService>,
    pub text: Arc<dyn TextMeasurer>,
    /// Template for non-URL address bar input; `%s` is the percent-encoded query.
    pub search_url: String,
    /// Initial page viewport in window points (see [`EngineCommand::Resize`]).
    pub viewport: Size,
    pub device_pixel_ratio: f32,
    /// Process-wide `ferrite://compat` log. Each tab scopes it to the
    /// document it is processing (`CompatLog::scope`).
    pub compat: CompatLog,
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
    /// Make every navigation whose final URL contains `trigger` panic
    /// while its response is processed (crash-recovery tests). `None`
    /// clears it. Process-wide.
    pub fn set_panic_trigger(trigger: Option<&str>) {
        crate::engine::set_panic_trigger(trigger);
    }
}
