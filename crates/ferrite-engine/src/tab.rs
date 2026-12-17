//! The engine thread of one tab: an event loop over the tab's [`Msg`]
//! channel (UI commands, network completions, decodes), waking up on its
//! own only for the next frame deadline.
//!
//! Every step runs under `catch_unwind`: a panic anywhere in page
//! processing becomes [`EngineEvent::Crashed`] and a fresh page showing an
//! internal "this page crashed" document, so an engine bug can never take
//! the browser down.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::Instant;

use crate::engine::{Engine, EngineSetup};
use crate::loader::Msg;
use crate::messages::{EngineCommand, EngineEvent, TabId};
use crate::web_storage::Registration;
use crate::{EngineConfig, EventSink};

/// Messages handled before a frame gets a chance to be produced.
const MAX_BATCH: usize = 1024;

/// Text of a panic payload.
pub(crate) fn panic_reason(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "the engine panicked".to_string()
    }
}

/// Run `f` on the engine; on a panic, recover (crash page), and if even
/// that fails, replace the engine. Returns false when the engine cannot
/// be recovered at all.
pub(crate) fn guarded(engine: &mut Engine, f: impl FnOnce(&mut Engine)) -> bool {
    let Err(payload) = catch_unwind(AssertUnwindSafe(|| f(engine))) else {
        return true;
    };
    let reason = panic_reason(payload.as_ref());
    tracing::error!("tab engine panicked: {reason}");
    if catch_unwind(AssertUnwindSafe(|| engine.recover(&reason))).is_ok() {
        return true;
    }
    match catch_unwind(AssertUnwindSafe(|| engine.fresh())) {
        Ok(fresh) => {
            *engine = fresh;
            true
        }
        Err(_) => false,
    }
}

/// Handle one message. A `Ping(n)` is answered here, in its place in the
/// queue, whatever the engine is doing with the messages before it.
fn handle(engine: &mut Engine, id: TabId, events: &dyn EventSink, msg: Msg) {
    if let Msg::Ping(n) = msg {
        events.pong(id, n);
    } else {
        guarded(engine, |e| e.handle(msg));
    }
}

/// The thread body of a tab.
pub(crate) fn run(
    id: TabId,
    config: EngineConfig,
    initial: Option<String>,
    events: Arc<dyn EventSink>,
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
) {
    // Unregisters the tab from the storage service when the thread ends.
    let _registration = Registration::new(&config.storage, id, tx.clone());
    let setup = EngineSetup {
        net: Some(config.net),
        text: config.text,
        search_url: config.search_url,
        viewport: config.viewport,
        device_pixel_ratio: config.device_pixel_ratio,
        compat: config.compat,
        headless: false,
        script: config.script,
        storage: config.storage,
    };
    let created = catch_unwind(AssertUnwindSafe(|| {
        Engine::new(id, setup, events.clone(), tx)
    }));
    let mut engine = match created {
        Ok(engine) => engine,
        Err(payload) => {
            events.send(
                id,
                EngineEvent::Crashed {
                    reason: panic_reason(payload.as_ref()),
                },
            );
            return;
        }
    };
    if let Some(input) = initial {
        guarded(&mut engine, |e| {
            e.handle(Msg::Command(EngineCommand::Navigate { input }))
        });
    }
    loop {
        if !guarded(&mut engine, |e| {
            e.after_messages();
            e.tick(Instant::now());
            e.after_messages();
        }) {
            events.send(
                id,
                EngineEvent::Crashed {
                    reason: "the tab could not recover from a crash".into(),
                },
            );
            return;
        }
        if engine.shutdown {
            return;
        }
        let now = Instant::now();
        let mut deadline = None;
        guarded(&mut engine, |e| deadline = e.next_deadline(now));
        let first = match deadline {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(now)),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let msg = match first {
            Ok(msg) => msg,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        handle(&mut engine, id, &*events, msg);
        // Drain what else is queued so bursts coalesce into one frame.
        for _ in 0..MAX_BATCH {
            if engine.shutdown {
                break;
            }
            match rx.try_recv() {
                Ok(msg) => handle(&mut engine, id, &*events, msg),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if engine.shutdown {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::mpsc::channel;

    use ferrite_gfx::test_font::AhemFont;
    use ferrite_gfx::{CompatLog, Size};
    use ferrite_net::{NetConfig, NetService};

    use super::*;
    use crate::WebStorage;

    #[derive(Default)]
    struct Recorder {
        pongs: Mutex<Vec<(TabId, u64)>>,
        events: Mutex<Vec<EngineEvent>>,
    }

    impl EventSink for Recorder {
        fn send(&self, _tab: TabId, event: EngineEvent) {
            self.events.lock().unwrap().push(event);
        }

        fn pong(&self, tab: TabId, n: u64) {
            self.pongs.lock().unwrap().push((tab, n));
        }
    }

    #[test]
    fn the_loop_answers_pings_in_order_with_the_tabs_id() {
        let net = NetService::new(NetConfig {
            worker_threads: 1,
            ..NetConfig::default()
        })
        .unwrap();
        let config = EngineConfig {
            net,
            text: Arc::new(AhemFont),
            search_url: String::new(),
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            compat: CompatLog::new(),
            script: None,
            storage: WebStorage::in_memory(),
        };
        let recorder = Arc::new(Recorder::default());
        let (tx, rx) = channel();
        // Everything is queued before the loop starts, as when a tab is
        // pinged while it works through its queue.
        tx.send(Msg::Ping(7)).unwrap();
        tx.send(Msg::Command(EngineCommand::Stop)).unwrap();
        tx.send(Msg::Ping(8)).unwrap();
        tx.send(Msg::Ping(u64::MAX)).unwrap();
        tx.send(Msg::Command(EngineCommand::Shutdown)).unwrap();
        tx.send(Msg::Ping(9)).unwrap();
        let events: Arc<dyn EventSink> = recorder.clone();
        run(TabId(5), config, None, events, rx, tx);
        assert_eq!(
            *recorder.pongs.lock().unwrap(),
            [(TabId(5), 7), (TabId(5), 8), (TabId(5), u64::MAX)],
            "answered in order; nothing after the shutdown"
        );
        assert!(
            !recorder
                .events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, EngineEvent::Crashed { .. }))
        );
    }
}
