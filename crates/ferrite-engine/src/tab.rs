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
        guarded(&mut engine, |e| e.handle(msg));
        // Drain what else is queued so bursts coalesce into one frame.
        for _ in 0..MAX_BATCH {
            if engine.shutdown {
                break;
            }
            match rx.try_recv() {
                Ok(msg) => {
                    guarded(&mut engine, |e| e.handle(msg));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if engine.shutdown {
            return;
        }
    }
}
