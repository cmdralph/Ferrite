//! [`DemoEngine`]: a stand-in engine for developing and testing the chrome
//! without the real one (`ferrite --demo`, the GUI capture test, the
//! many-tabs frame-time check). Each tab runs on its own thread like a real
//! tab and speaks the same [`EngineCommand`]/[`EngineEvent`] protocol, but
//! every navigation shows the built-in demo page
//! ([`ferrite_paint::demo::demo_display_list`]) laid out for the viewport
//! width; nothing is fetched. It keeps a session history so back/forward,
//! reload and the loading indicator can be exercised.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use ferrite_engine::{EngineCommand, EngineEvent, EventSink, Frame, SecurityState, TabId};
use ferrite_gfx::{Point, Size, TextMeasurer};
use ferrite_paint::demo::demo_display_list;

use crate::engine_bridge::{EngineFactory, SpawnRequest, TabEngine};

/// Starts [`DemoTab`]s. See the module docs.
#[derive(Clone)]
pub struct DemoEngine {
    text: Arc<dyn TextMeasurer>,
}

impl DemoEngine {
    pub fn new(text: Arc<dyn TextMeasurer>) -> Self {
        Self { text }
    }
}

/// One demo tab's command channel; dropping it ends the tab's thread.
pub struct DemoTab {
    commands: Sender<EngineCommand>,
}

impl TabEngine for DemoTab {
    fn send(&self, command: EngineCommand) -> bool {
        self.commands.send(command).is_ok()
    }
}

impl Drop for DemoTab {
    fn drop(&mut self) {
        let _ = self.commands.send(EngineCommand::Shutdown);
    }
}

impl EngineFactory for DemoEngine {
    fn spawn(
        &self,
        request: SpawnRequest,
        events: Arc<dyn EventSink>,
    ) -> std::io::Result<Box<dyn TabEngine>> {
        let (tx, rx) = channel();
        let text = self.text.clone();
        std::thread::Builder::new()
            .name(format!("ferrite-demo-tab-{}", request.id.0))
            .spawn(move || {
                DemoPage::new(request.id, request.viewport, text, events).run(request.initial, rx)
            })?;
        Ok(Box::new(DemoTab { commands: tx }))
    }
}

/// The URL a demo navigation commits for address-bar `input`.
pub fn demo_url(input: &str) -> String {
    let input = input.trim();
    if input.is_empty() {
        "ferrite://demo".to_owned()
    } else if input.contains("://") || input.starts_with("about:") || input.starts_with("data:") {
        input.to_owned()
    } else if input.contains('.') && !input.contains(' ') {
        format!("https://{input}/")
    } else {
        format!("ferrite://demo?q={}", input.replace(' ', "+"))
    }
}

fn security_for(url: &str) -> SecurityState {
    let scheme = url
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    match scheme.as_str() {
        "ferrite" | "about" => SecurityState::Internal,
        "file" | "data" => SecurityState::Local,
        "https" => SecurityState::Secure {
            protocol: "TLS 1.3 (demo)".to_owned(),
            cipher: "none (demo engine)".to_owned(),
            certificate_subject: None,
        },
        _ => SecurityState::Insecure,
    }
}

struct DemoPage {
    id: TabId,
    viewport: Size,
    text: Arc<dyn TextMeasurer>,
    events: Arc<dyn EventSink>,
    history: Vec<String>,
    index: usize,
    epoch: u64,
    /// Width the current frame was laid out for.
    laid_out: Option<f32>,
}

impl DemoPage {
    fn new(
        id: TabId,
        viewport: Size,
        text: Arc<dyn TextMeasurer>,
        events: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            id,
            viewport,
            text,
            events,
            history: Vec::new(),
            index: 0,
            epoch: 0,
            laid_out: None,
        }
    }

    fn emit(&self, event: EngineEvent) {
        self.events.send(self.id, event);
    }

    fn run(mut self, initial: Option<String>, commands: Receiver<EngineCommand>) {
        if let Some(input) = initial {
            self.navigate(&input);
        }
        while let Ok(command) = commands.recv() {
            match command {
                EngineCommand::Shutdown => break,
                EngineCommand::Navigate { input } => self.navigate(&input),
                EngineCommand::Reload { .. } => self.load(),
                EngineCommand::Stop => self.emit(EngineEvent::LoadFinished),
                EngineCommand::GoBack => {
                    if self.index > 0 {
                        self.index -= 1;
                        self.load();
                    }
                }
                EngineCommand::GoForward => {
                    if self.index + 1 < self.history.len() {
                        self.index += 1;
                        self.load();
                    }
                }
                EngineCommand::Resize { viewport, .. } => {
                    if viewport.width.is_finite() && viewport.height.is_finite() {
                        self.viewport = viewport;
                        let width_changed = self
                            .laid_out
                            .is_some_and(|w| (w - viewport.width).abs() >= 0.5);
                        if width_changed {
                            self.paint();
                        }
                    }
                }
                EngineCommand::SetZoom(_)
                | EngineCommand::ScrollTo(_)
                | EngineCommand::Input(_)
                | EngineCommand::SetVisible(_)
                | EngineCommand::AnimationFrame => {}
            }
        }
    }

    fn navigate(&mut self, input: &str) {
        let url = demo_url(input);
        self.history.truncate(self.index + 1);
        self.history.push(url);
        self.index = self.history.len() - 1;
        self.load();
    }

    fn load(&mut self) {
        let Some(url) = self.history.get(self.index).cloned() else {
            return;
        };
        self.emit(EngineEvent::NavigationStarted {
            url: url.clone(),
            browser_initiated: true,
        });
        self.emit(EngineEvent::LoadProgress(0.4));
        self.emit(EngineEvent::Committed {
            url: url.clone(),
            security: security_for(&url),
        });
        self.emit(EngineEvent::HistoryChanged {
            can_go_back: self.index > 0,
            can_go_forward: self.index + 1 < self.history.len(),
        });
        self.emit(EngineEvent::TitleChanged(format!("Ferrite demo — {url}")));
        self.paint();
        self.emit(EngineEvent::ScrolledTo(Point::ZERO));
        self.emit(EngineEvent::LoadFinished);
    }

    fn paint(&mut self) {
        let width = self.viewport.width;
        let list = demo_display_list(&*self.text, width);
        self.laid_out = Some(width);
        self.epoch += 1;
        self.emit(EngineEvent::ContentSizeChanged(list.canvas_size));
        self.emit(EngineEvent::Frame(Frame {
            display_list: Arc::new(list),
            damage: None,
            epoch: self.epoch,
            scroll: Point::ZERO,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_bridge::event_channel;
    use ferrite_gfx::test_font::AhemFont;
    use futures::executor::block_on;

    #[test]
    fn urls() {
        assert_eq!(demo_url(""), "ferrite://demo");
        assert_eq!(demo_url(" ferrite://about "), "ferrite://about");
        assert_eq!(demo_url("wikipedia.org"), "https://wikipedia.org/");
        assert_eq!(demo_url("rust lang"), "ferrite://demo?q=rust+lang");
        assert_eq!(security_for("ferrite://demo"), SecurityState::Internal);
        assert_eq!(security_for("data:text/html,x"), SecurityState::Local);
        assert_eq!(security_for("http://x/"), SecurityState::Insecure);
        assert!(matches!(
            security_for("https://x/"),
            SecurityState::Secure { .. }
        ));
    }

    #[test]
    fn demo_tab_speaks_the_protocol() {
        let (sink, mut rx) = event_channel();
        let engine = DemoEngine::new(Arc::new(AhemFont));
        let request = SpawnRequest {
            id: TabId(5),
            initial: Some("ferrite://demo".into()),
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 2.0,
        };
        let tab = engine.spawn(request, sink);
        let Ok(tab) = tab else {
            panic!("spawn failed");
        };
        let mut seen = Vec::new();
        while !seen.iter().any(|e| matches!(e, EngineEvent::LoadFinished)) {
            let Some(batch) = block_on(rx.next_batch()) else {
                break;
            };
            seen.extend(batch.into_iter().map(|(_, e)| e));
        }
        assert!(seen.iter().any(
            |e| matches!(e, EngineEvent::Frame(f) if f.display_list.canvas_size.width == 800.0)
        ));
        assert!(
            seen.iter().any(
                |e| matches!(e, EngineEvent::Committed { url, .. } if url == "ferrite://demo")
            )
        );
        assert!(tab.send(EngineCommand::Navigate {
            input: "example.com".into()
        }));
        assert!(tab.send(EngineCommand::GoBack));
        let mut history = Vec::new();
        while history.len() < 2 {
            let Some(batch) = block_on(rx.next_batch()) else {
                break;
            };
            for (_, e) in batch {
                if let EngineEvent::HistoryChanged {
                    can_go_back,
                    can_go_forward,
                } = e
                {
                    history.push((can_go_back, can_go_forward));
                }
            }
        }
        assert_eq!(history, [(true, false), (false, true)]);
        drop(tab);
    }
}
