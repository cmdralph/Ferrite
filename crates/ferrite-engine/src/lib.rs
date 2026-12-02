//! The engine: one [`Page`] per tab, running on its own thread, owning the
//! DOM, style, layout, paint and (Milestone 4) script. It talks to the UI only
//! through [`messages`].
//!
//! CONTRACT used by `ferrite-ui`, `ferrite` and the reftest harness:
//! [`spawn_tab`], [`TabHandle`], [`EventSink`], [`EngineConfig`] and
//! [`HeadlessPage`]. PLACEHOLDER bodies until Milestone 2.

pub mod messages;

use std::sync::Arc;

use ferrite_gfx::{CompatLog, Size, TextMeasurer};
use ferrite_net::NetService;
use ferrite_paint::DisplayList;

pub use messages::{EngineCommand, EngineEvent, Frame, InputEvent, SecurityState, TabId};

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
    pub viewport: Size,
    pub device_pixel_ratio: f32,
    /// Process-wide `ferrite://compat` log. Each tab scopes it to the
    /// document it is processing (`CompatLog::scope`).
    pub compat: CompatLog,
}

/// Handle to a running tab. Dropping it shuts the tab down.
pub struct TabHandle {
    pub id: TabId,
    commands: std::sync::mpsc::Sender<EngineCommand>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TabHandle {
    /// Send a command; never blocks. Returns false if the tab is gone.
    pub fn send(&self, command: EngineCommand) -> bool {
        self.commands.send(command).is_ok()
    }
}

impl Drop for TabHandle {
    fn drop(&mut self) {
        let _ = self.commands.send(EngineCommand::Shutdown);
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
    let (tx, rx) = std::sync::mpsc::channel::<EngineCommand>();
    let thread = std::thread::Builder::new()
        .name(format!("ferrite-tab-{}", id.0))
        .spawn(move || {
            let _ = (&config, &initial);
            while let Ok(cmd) = rx.recv() {
                if matches!(cmd, EngineCommand::Shutdown) {
                    break;
                }
                if let EngineCommand::Navigate { input } = cmd {
                    events.send(id, EngineEvent::NavigationStarted { url: input });
                }
            }
        })?;
    Ok(TabHandle {
        id,
        commands: tx,
        thread: Some(thread),
    })
}

/// Synchronous, single-threaded page for headless rendering, reftests and
/// the CLI `--screenshot` mode: load → (subresources) → style → layout → paint.
pub struct HeadlessPage {
    text: Arc<dyn TextMeasurer>,
    viewport: Size,
}

impl HeadlessPage {
    /// `net` is used for subresources (file: URLs for reftests); `None` = offline.
    pub fn new(text: Arc<dyn TextMeasurer>, _net: Option<Arc<NetService>>, viewport: Size) -> Self {
        Self { text, viewport }
    }

    /// Load an HTML string as if fetched from `base_url`; blocks until all
    /// stylesheets and images it references have loaded (or failed).
    pub fn load_html(&mut self, _html: &str, _base_url: &str) {
        let _ = &self.text;
    }

    /// Fetch and load a URL (blocking).
    pub fn load_url(&mut self, _url: &str) -> Result<(), String> {
        Ok(())
    }

    pub fn set_viewport(&mut self, viewport: Size) {
        self.viewport = viewport;
    }

    /// Run style → layout → paint and return the display list.
    pub fn render(&mut self) -> Arc<DisplayList> {
        Arc::new(DisplayList::new(self.viewport, ferrite_gfx::Color::WHITE))
    }

    pub fn title(&self) -> Option<String> {
        None
    }
}
