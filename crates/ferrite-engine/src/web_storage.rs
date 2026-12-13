//! The process-wide Web Storage service (HTML §12.2): `localStorage`, and
//! the channels of the open tabs that carry `storage` events between them.
//!
//! One [`WebStorage`] lives in [`crate::EngineConfig`], shared by every tab.
//! A change made through `localStorage` in one tab is [broadcast]
//! (HTML §12.2.4 "the storage event") to the other tabs, which fire a
//! `StorageEvent` at their same-origin documents. Tabs run on separate
//! threads, so the notice travels on each tab's engine channel as a
//! [`Msg::Storage`], and is turned into a queued task there. `sessionStorage`
//! belongs to the tab ([`ferrite_store::SessionStorage`] in its engine) and
//! never leaves it.
//!
//! [broadcast]: WebStorage::broadcast

use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use ferrite_store::LocalStorage;

use crate::loader::Msg;
use crate::messages::TabId;

/// A change to a `localStorage` area, as the other tabs are told about it
/// (HTML §12.2.4 "broadcast": the event's `key`, `oldValue`, `newValue` and
/// `url`; all three values are `None` for `clear()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageNotice {
    /// The serialized origin whose area changed.
    pub origin: String,
    pub key: Option<String>,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    /// The URL of the document that made the change.
    pub url: String,
}

/// `localStorage` and the open tabs' channels (see the module docs).
pub struct WebStorage {
    local: LocalStorage,
    tabs: Mutex<Vec<(TabId, Sender<Msg>)>>,
}

impl WebStorage {
    /// Web Storage over `local` (a [`LocalStorage`] opened on a database
    /// file, or in memory).
    pub fn new(local: LocalStorage) -> Arc<Self> {
        Arc::new(Self {
            local,
            tabs: Mutex::new(Vec::new()),
        })
    }

    /// `localStorage` persisted in the SQLite database at `path`. A
    /// database that cannot be used is logged and replaced by an in-memory
    /// store (see [`LocalStorage::open`]).
    pub fn open(path: impl AsRef<Path>) -> Arc<Self> {
        Self::new(LocalStorage::open(path))
    }

    /// `localStorage` that lives only as long as the process (until
    /// profiles arrive, Milestone 6, the browser uses this).
    pub fn in_memory() -> Arc<Self> {
        Self::new(LocalStorage::open_in_memory())
    }

    pub(crate) fn local(&self) -> &LocalStorage {
        &self.local
    }

    /// Start sending `tab`'s notices to `channel` (the tab's engine
    /// channel), replacing an earlier registration of the same tab.
    pub(crate) fn register(&self, tab: TabId, channel: Sender<Msg>) {
        let mut tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
        tabs.retain(|(id, _)| *id != tab);
        tabs.push((tab, channel));
    }

    /// Stop sending to `tab` (it is shutting down).
    pub(crate) fn unregister(&self, tab: TabId) {
        let mut tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
        tabs.retain(|(id, _)| *id != tab);
    }

    /// Tell every tab but `from` about `notice`. The channel list is copied
    /// first and no lock is held while sending; a tab whose channel is gone
    /// (it exited without unregistering) is dropped from the list.
    pub(crate) fn broadcast(&self, from: TabId, notice: StorageNotice) {
        let targets: Vec<(TabId, Sender<Msg>)> = {
            let tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
            tabs.iter().filter(|(id, _)| *id != from).cloned().collect()
        };
        let notice = Arc::new(notice);
        let dead: Vec<TabId> = targets
            .into_iter()
            .filter(|(_, channel)| channel.send(Msg::Storage(Arc::clone(&notice))).is_err())
            .map(|(id, _)| id)
            .collect();
        if !dead.is_empty() {
            let mut tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
            tabs.retain(|(id, _)| !dead.contains(id));
        }
    }
}

/// Unregisters a tab from [`WebStorage`] when its engine thread ends.
pub(crate) struct Registration {
    storage: Arc<WebStorage>,
    tab: TabId,
}

impl Registration {
    pub(crate) fn new(storage: &Arc<WebStorage>, tab: TabId, channel: Sender<Msg>) -> Self {
        storage.register(tab, channel);
        Self {
            storage: Arc::clone(storage),
            tab,
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.storage.unregister(self.tab);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    fn notice() -> StorageNotice {
        StorageNotice {
            origin: "https://a.test".to_string(),
            key: Some("k".to_string()),
            old_value: None,
            new_value: Some("v".to_string()),
            url: "https://a.test/".to_string(),
        }
    }

    #[test]
    fn broadcast_skips_the_sender_and_prunes_dead_channels() {
        let storage = WebStorage::in_memory();
        let (live_tx, live_rx) = channel();
        let (dead_tx, dead_rx) = channel();
        let (own_tx, own_rx) = channel();
        storage.register(TabId(1), dead_tx);
        storage.register(TabId(2), own_tx);
        storage.register(TabId(3), live_tx);
        drop(dead_rx);
        storage.broadcast(TabId(2), notice());
        assert!(matches!(live_rx.try_recv(), Ok(Msg::Storage(n)) if *n == notice()));
        assert!(own_rx.try_recv().is_err(), "the sender is not told");
        let ids: Vec<TabId> = storage
            .tabs
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(ids, vec![TabId(2), TabId(3)]);
    }

    #[test]
    fn registering_twice_replaces_and_unregistering_forgets() {
        let storage = WebStorage::in_memory();
        let (first, first_rx) = channel();
        let (second, second_rx) = channel();
        storage.register(TabId(1), first);
        storage.register(TabId(1), second);
        storage.register(TabId(9), channel().0);
        storage.broadcast(TabId(9), notice());
        assert!(first_rx.try_recv().is_err());
        assert!(second_rx.try_recv().is_ok());
        storage.unregister(TabId(1));
        storage.unregister(TabId(1));
        assert_eq!(storage.tabs.lock().unwrap().len(), 1);
    }
}
