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

/// Most bytes of notices that may wait for one tab (in its channel or as
/// queued tasks). A single notice is always accepted when nothing else
/// waits, so a write near the quota still reaches an idle tab.
const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;

/// Most notices that may wait for one tab.
const MAX_PENDING_NOTICES: usize = 10_000;

/// Bytes charged for a notice besides its strings.
const NOTICE_OVERHEAD: usize = 128;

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

impl StorageNotice {
    /// Bytes a pending notice holds on to.
    fn size(&self) -> usize {
        let len = |s: &Option<String>| s.as_ref().map_or(0, String::len);
        NOTICE_OVERHEAD
            + self.origin.len()
            + self.url.len()
            + len(&self.key)
            + len(&self.old_value)
            + len(&self.new_value)
    }
}

/// What waits for one tab: notices sent to it and not yet turned into a
/// task that has run (or been dropped).
#[derive(Debug, Default)]
struct Pending {
    state: Mutex<PendingState>,
}

#[derive(Debug, Default)]
struct PendingState {
    notices: usize,
    bytes: usize,
    /// A notice was refused for the tab's current document and the tab was
    /// told (once per document, see [`WebStorage::set_origin`]).
    overflowed: bool,
}

impl Pending {
    fn state(&self) -> std::sync::MutexGuard<'_, PendingState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The room a pending notice takes in its tab's [`Pending`]; returned when
/// the notice is dropped, wherever that happens (a closed channel, a
/// document that is not the notice's origin, a task that ran or was
/// discarded with its event loop).
#[derive(Debug)]
struct Hold {
    pending: Arc<Pending>,
    bytes: usize,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut state = self.pending.state();
        state.notices = state.notices.saturating_sub(1);
        state.bytes = state.bytes.saturating_sub(self.bytes);
    }
}

/// A [`StorageNotice`] on its way to one tab. The notice is shared by every
/// receiver; the `Hold` keeps the tab's pending bound accounted for.
#[derive(Debug)]
pub(crate) struct Delivery {
    notice: Arc<StorageNotice>,
    _hold: Hold,
}

impl Delivery {
    pub(crate) fn notice(&self) -> &StorageNotice {
        &self.notice
    }
}

/// A tab as `localStorage` knows it.
struct TabEntry {
    id: TabId,
    channel: Sender<Msg>,
    /// The serialized origin of the tab's current document; `None` for an
    /// opaque origin or a document without scripting, which have no
    /// `localStorage` and are sent nothing.
    origin: Option<String>,
    pending: Arc<Pending>,
}

/// `localStorage` and the open tabs' channels (see the module docs).
pub struct WebStorage {
    local: LocalStorage,
    tabs: Mutex<Vec<TabEntry>>,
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
    /// channel), replacing an earlier registration of the same tab. Until
    /// [`set_origin`](Self::set_origin) says otherwise the tab has no
    /// document that can receive them.
    pub(crate) fn register(&self, tab: TabId, channel: Sender<Msg>) {
        let mut tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
        tabs.retain(|entry| entry.id != tab);
        tabs.push(TabEntry {
            id: tab,
            channel,
            origin: None,
            pending: Arc::default(),
        });
    }

    /// Stop sending to `tab` (it is shutting down).
    pub(crate) fn unregister(&self, tab: TabId) {
        let mut tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
        tabs.retain(|entry| entry.id != tab);
    }

    /// Record the serialized origin of the document `tab` has just
    /// committed (`None` when it has no `localStorage`). Only tabs whose
    /// document has the origin of a change are told about it. A new document
    /// is told again if its notices overflow.
    pub(crate) fn set_origin(&self, tab: TabId, origin: Option<String>) {
        let mut tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = tabs.iter_mut().find(|entry| entry.id == tab) {
            entry.pending.state().overflowed = false;
            entry.origin = origin;
        }
    }

    /// Tell every tab but `from` whose document has the notice's origin
    /// about `notice`. The matching channels are copied first and no lock is
    /// held while sending; a tab whose channel is gone (it exited without
    /// unregistering) is dropped from the list.
    ///
    /// What waits for a tab is bounded ([`MAX_PENDING_BYTES`],
    /// [`MAX_PENDING_NOTICES`]): past the bound the notice is dropped for
    /// that tab, which is told once ([`Msg::StorageOverflow`]) per document.
    /// A page that stalls its event loop loses `storage` events instead of
    /// making the process hold every change.
    pub(crate) fn broadcast(&self, from: TabId, notice: StorageNotice) {
        let targets: Vec<(TabId, Sender<Msg>, Arc<Pending>)> = {
            let tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
            tabs.iter()
                .filter(|entry| entry.id != from && entry.origin.as_deref() == Some(&notice.origin))
                .map(|entry| (entry.id, entry.channel.clone(), Arc::clone(&entry.pending)))
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let size = notice.size();
        let notice = Arc::new(notice);
        let mut dead = Vec::new();
        for (id, channel, pending) in targets {
            let msg = {
                let mut state = pending.state();
                let fits = state.notices == 0
                    || (state.notices < MAX_PENDING_NOTICES
                        && state.bytes.saturating_add(size) <= MAX_PENDING_BYTES);
                if fits {
                    state.notices += 1;
                    state.bytes += size;
                    drop(state);
                    Msg::Storage(Delivery {
                        notice: Arc::clone(&notice),
                        _hold: Hold {
                            pending: Arc::clone(&pending),
                            bytes: size,
                        },
                    })
                } else if !std::mem::replace(&mut state.overflowed, true) {
                    drop(state);
                    Msg::StorageOverflow
                } else {
                    continue;
                }
            };
            if channel.send(msg).is_err() {
                dead.push(id);
            }
        }
        if !dead.is_empty() {
            let mut tabs = self.tabs.lock().unwrap_or_else(PoisonError::into_inner);
            tabs.retain(|entry| !dead.contains(&entry.id));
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
    use std::sync::mpsc::{Receiver, channel};

    use super::*;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    fn notice() -> StorageNotice {
        StorageNotice {
            origin: A.to_string(),
            key: Some("k".to_string()),
            old_value: None,
            new_value: Some("v".to_string()),
            url: "https://a.test/".to_string(),
        }
    }

    fn big_notice(bytes: usize) -> StorageNotice {
        StorageNotice {
            new_value: Some("x".repeat(bytes)),
            ..notice()
        }
    }

    fn tab(storage: &WebStorage, id: u64, origin: &str) -> Receiver<Msg> {
        let (tx, rx) = channel();
        storage.register(TabId(id), tx);
        storage.set_origin(TabId(id), Some(origin.to_string()));
        rx
    }

    fn drain(rx: &Receiver<Msg>) -> Vec<Msg> {
        rx.try_iter().collect()
    }

    #[test]
    fn broadcast_skips_the_sender_and_prunes_dead_channels() {
        let storage = WebStorage::in_memory();
        let live_rx = tab(&storage, 3, A);
        let own_rx = tab(&storage, 2, A);
        let dead_rx = tab(&storage, 1, A);
        drop(dead_rx);
        storage.broadcast(TabId(2), notice());
        assert!(matches!(live_rx.try_recv(), Ok(Msg::Storage(d)) if *d.notice() == notice()));
        assert!(own_rx.try_recv().is_err(), "the sender is not told");
        let ids: Vec<TabId> = storage
            .tabs
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.id)
            .collect();
        assert_eq!(ids, vec![TabId(3), TabId(2)]);
    }

    #[test]
    fn registering_twice_replaces_and_unregistering_forgets() {
        let storage = WebStorage::in_memory();
        let first_rx = tab(&storage, 1, A);
        let second_rx = tab(&storage, 1, A);
        tab(&storage, 9, A);
        storage.broadcast(TabId(9), notice());
        assert!(first_rx.try_recv().is_err());
        assert!(second_rx.try_recv().is_ok());
        storage.unregister(TabId(1));
        storage.unregister(TabId(1));
        assert_eq!(storage.tabs.lock().unwrap().len(), 1);
    }

    #[test]
    fn only_tabs_of_the_notices_origin_are_sent_it() {
        let storage = WebStorage::in_memory();
        let same = tab(&storage, 1, A);
        let other = tab(&storage, 2, B);
        let (tx, none) = channel();
        storage.register(TabId(3), tx); // no document yet
        let (tx, opaque) = channel();
        storage.register(TabId(4), tx);
        storage.set_origin(TabId(4), None);
        tab(&storage, 9, A);
        storage.broadcast(TabId(9), notice());
        assert_eq!(drain(&same).len(), 1);
        assert!(drain(&other).is_empty());
        assert!(drain(&none).is_empty());
        assert!(drain(&opaque).is_empty());
        // The tab navigates to the other origin.
        storage.set_origin(TabId(1), Some(B.to_string()));
        storage.set_origin(TabId(2), Some(A.to_string()));
        storage.broadcast(TabId(9), notice());
        assert!(drain(&same).is_empty());
        assert_eq!(drain(&other).len(), 1);
    }

    #[test]
    fn pending_bytes_are_bounded_and_the_overflow_is_told_once() {
        let storage = WebStorage::in_memory();
        let stalled = tab(&storage, 1, A);
        let sender = tab(&storage, 2, A);
        // 2000 writes of 1 MB each to a tab that never reads.
        for _ in 0..2000 {
            storage.broadcast(TabId(2), big_notice(1 << 20));
        }
        let msgs = drain(&stalled);
        let notices = msgs.iter().filter(|m| matches!(m, Msg::Storage(_))).count();
        let overflows = msgs
            .iter()
            .filter(|m| matches!(m, Msg::StorageOverflow))
            .count();
        assert!(
            notices * (1 << 20) <= MAX_PENDING_BYTES,
            "{notices} notices queued"
        );
        assert!(notices > 0);
        assert_eq!(overflows, 1, "one log entry per document, not per notice");
        assert!(drain(&sender).is_empty());
        // Dropping what was queued gives the room back.
        drop(msgs);
        storage.broadcast(TabId(2), notice());
        assert!(matches!(drain(&stalled).as_slice(), [Msg::Storage(_)]));
        // A new document is told about its own overflow.
        storage.set_origin(TabId(1), Some(A.to_string()));
        for _ in 0..100 {
            storage.broadcast(TabId(2), big_notice(1 << 20));
        }
        let overflows = drain(&stalled)
            .iter()
            .filter(|m| matches!(m, Msg::StorageOverflow))
            .count();
        assert_eq!(overflows, 1);
    }

    #[test]
    fn pending_count_is_bounded_and_released_when_notices_are_dropped() {
        let storage = WebStorage::in_memory();
        let rx = tab(&storage, 1, A);
        for _ in 0..MAX_PENDING_NOTICES + 50 {
            storage.broadcast(TabId(2), notice());
        }
        let msgs = drain(&rx);
        let notices: Vec<Msg> = msgs
            .into_iter()
            .filter(|m| matches!(m, Msg::Storage(_)))
            .collect();
        assert_eq!(notices.len(), MAX_PENDING_NOTICES);
        let pending = Arc::clone(&storage.tabs.lock().unwrap()[0].pending);
        assert_eq!(pending.state().notices, MAX_PENDING_NOTICES);
        drop(notices);
        assert_eq!(pending.state().notices, 0);
        assert_eq!(pending.state().bytes, 0);
    }

    #[test]
    fn a_notice_to_a_closed_channel_gives_its_room_back() {
        let storage = WebStorage::in_memory();
        let rx = tab(&storage, 1, A);
        let pending = Arc::clone(&storage.tabs.lock().unwrap()[0].pending);
        drop(rx);
        storage.broadcast(TabId(2), notice());
        assert_eq!(pending.state().notices, 0);
        assert_eq!(pending.state().bytes, 0);
    }

    #[test]
    fn a_large_notice_is_accepted_when_nothing_waits() {
        let storage = WebStorage::in_memory();
        let rx = tab(&storage, 1, A);
        storage.broadcast(TabId(2), big_notice(MAX_PENDING_BYTES + 1));
        assert!(matches!(drain(&rx).as_slice(), [Msg::Storage(_)]));
    }

    #[test]
    fn receivers_share_one_copy_of_the_notice() {
        let storage = WebStorage::in_memory();
        let one = tab(&storage, 1, A);
        let two = tab(&storage, 2, A);
        storage.broadcast(TabId(3), notice());
        let (Ok(Msg::Storage(a)), Ok(Msg::Storage(b))) = (one.try_recv(), two.try_recv()) else {
            panic!("both tabs are told");
        };
        assert!(Arc::ptr_eq(&a.notice, &b.notice));
        assert_eq!(Arc::strong_count(&a.notice), 2);
    }
}
