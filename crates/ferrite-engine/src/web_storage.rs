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
//! What a [`WebStorage`] does is done by a [`StorageBackend`]. The one it
//! has by default ([`LocalBackend`]) keeps the areas and the tabs in this
//! process. A tab in a renderer process has a backend of its own that asks
//! the browser's: [`StorageOp`] and [`StorageReply`] are what crosses, as
//! are the [`StorageNotice`]s, which that backend turns into
//! [`Delivery`]s with a [`NoticeGate`], so that what waits for a tab is
//! bounded wherever the notice came from.
//!
//! [broadcast]: WebStorage::broadcast

use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use ferrite_store::{LocalStorage, StorageChange, StorageError};
use serde::{Deserialize, Serialize};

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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    pub(crate) fn size(&self) -> usize {
        let len = |s: &Option<String>| s.as_ref().map_or(0, String::len);
        NOTICE_OVERHEAD
            + self.origin.len()
            + self.url.len()
            + len(&self.key)
            + len(&self.old_value)
            + len(&self.new_value)
    }
}

/// One call to a `localStorage` area (HTML §12.2.1), in the origin the call
/// names. What a renderer asks of the browser.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum StorageOp {
    /// `getItem(key)`: answered with [`StorageReply::Text`].
    Get(String),
    /// `length`: [`StorageReply::Count`].
    Len,
    /// `key(index)`: [`StorageReply::Text`].
    Key(u64),
    /// The supported property names: [`StorageReply::Keys`].
    Keys,
    /// `setItem(key, value)`: [`StorageReply::Changed`].
    Set(String, String),
    /// `removeItem(key)`: [`StorageReply::Changed`], always `Ok`.
    Remove(String),
    /// `clear()`: [`StorageReply::Changed`], always `Ok`.
    Clear,
}

/// The answer to a [`StorageOp`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum StorageReply {
    Text(Option<String>),
    Count(u64),
    Keys(Vec<String>),
    Changed(Result<Option<StorageChange>, StorageError>),
}

/// What a tab's `localStorage` is made of (see the module docs). Every
/// method may be called from any thread; [`call`](Self::call) blocks.
pub(crate) trait StorageBackend: Send + Sync {
    /// Run `op` on `origin`'s area. A reply of another kind than the op
    /// asks for (a faulty peer) is read as "nothing there" by
    /// [`WebStorage`]'s methods; a backend whose peer is gone answers as
    /// for an empty area.
    fn call(&self, origin: &str, op: StorageOp) -> StorageReply;
    /// Record the serialized origin of the document `tab` has just
    /// committed (`None` when it has no `localStorage`).
    fn set_origin(&self, tab: TabId, origin: Option<String>);
    /// Tell every tab but `from` whose document has the notice's origin.
    fn broadcast(&self, from: TabId, notice: StorageNotice);
    /// Start sending `tab`'s notices to `receiver`, replacing an earlier
    /// registration of the same tab.
    fn register(&self, tab: TabId, receiver: NoticeReceiver);
    /// Stop sending to `tab`.
    fn unregister(&self, tab: TabId);
}

/// Where a tab's notices go. Returns false when the tab is gone, which
/// ends its registration.
pub(crate) type NoticeReceiver = Box<dyn Fn(NoticeEvent) -> bool + Send + Sync>;

/// What a tab is sent.
pub(crate) enum NoticeEvent {
    /// Another tab changed `localStorage`.
    Notice(Delivery),
    /// Notices for the tab's document were dropped because too many wait
    /// (see [`NoticeGate::admit`]); sent once per document.
    Overflow,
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
    /// told (once per document, see [`NoticeGate::new_document`]).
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

    /// The notice itself, shared with the other receivers of it.
    pub(crate) fn shared(&self) -> &Arc<StorageNotice> {
        &self.notice
    }
}

/// The bound on what waits for one tab ([`MAX_PENDING_BYTES`],
/// [`MAX_PENDING_NOTICES`]), for whoever hands notices to the tab: the
/// local backend does it for each of its tabs, and the backend of a tab in
/// another process does it for the notices that arrive over the pipe.
///
/// Cloning gives another handle on the same bound.
#[derive(Clone, Debug, Default)]
pub(crate) struct NoticeGate {
    pending: Arc<Pending>,
}

impl NoticeGate {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Turn a notice that is to be sent to the tab into a [`Delivery`] that
    /// counts against the bound until it is dropped. Past the bound the
    /// notice is dropped, and the first time per document the result is
    /// [`NoticeEvent::Overflow`] instead; after that `None`. A page that
    /// stalls its event loop loses `storage` events instead of making the
    /// process hold every change.
    pub(crate) fn admit(&self, notice: impl Into<Arc<StorageNotice>>) -> Option<NoticeEvent> {
        let notice = notice.into();
        let size = notice.size();
        self.admit_sized(notice, size)
    }

    fn admit_sized(&self, notice: Arc<StorageNotice>, size: usize) -> Option<NoticeEvent> {
        let mut state = self.pending.state();
        let fits = state.notices == 0
            || (state.notices < MAX_PENDING_NOTICES
                && state.bytes.saturating_add(size) <= MAX_PENDING_BYTES);
        if fits {
            state.notices += 1;
            state.bytes = state.bytes.saturating_add(size);
            drop(state);
            Some(NoticeEvent::Notice(Delivery {
                notice,
                _hold: Hold {
                    pending: Arc::clone(&self.pending),
                    bytes: size,
                },
            }))
        } else if !std::mem::replace(&mut state.overflowed, true) {
            Some(NoticeEvent::Overflow)
        } else {
            None
        }
    }

    /// The tab has a new document: it is told again if its notices
    /// overflow.
    pub(crate) fn new_document(&self) {
        self.pending.state().overflowed = false;
    }
}

/// A tab as the local backend knows it.
struct TabEntry {
    id: TabId,
    receiver: Arc<dyn Fn(NoticeEvent) -> bool + Send + Sync>,
    /// The serialized origin of the tab's current document; `None` for an
    /// opaque origin or a document without scripting, which have no
    /// `localStorage` and are sent nothing.
    origin: Option<String>,
    gate: NoticeGate,
}

/// `localStorage` and the open tabs of this process: the backend of the
/// browser, of headless pages and of tabs in threads.
pub(crate) struct LocalBackend {
    local: LocalStorage,
    tabs: Mutex<Vec<TabEntry>>,
}

impl LocalBackend {
    pub(crate) fn new(local: LocalStorage) -> Self {
        Self {
            local,
            tabs: Mutex::new(Vec::new()),
        }
    }

    fn tabs(&self) -> std::sync::MutexGuard<'_, Vec<TabEntry>> {
        self.tabs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl StorageBackend for LocalBackend {
    fn call(&self, origin: &str, op: StorageOp) -> StorageReply {
        match op {
            StorageOp::Get(key) => StorageReply::Text(self.local.get(origin, &key)),
            StorageOp::Len => StorageReply::Count(self.local.len(origin) as u64),
            StorageOp::Key(index) => StorageReply::Text(
                usize::try_from(index)
                    .ok()
                    .and_then(|index| self.local.key(origin, index)),
            ),
            StorageOp::Keys => StorageReply::Keys(self.local.keys(origin)),
            StorageOp::Set(key, value) => {
                StorageReply::Changed(self.local.set(origin, &key, &value))
            }
            StorageOp::Remove(key) => StorageReply::Changed(Ok(self.local.remove(origin, &key))),
            StorageOp::Clear => StorageReply::Changed(Ok(self.local.clear(origin))),
        }
    }

    /// Only tabs whose document has the origin of a change are told about
    /// it. A new document is told again if its notices overflow.
    fn set_origin(&self, tab: TabId, origin: Option<String>) {
        let mut tabs = self.tabs();
        if let Some(entry) = tabs.iter_mut().find(|entry| entry.id == tab) {
            entry.gate.new_document();
            entry.origin = origin;
        }
    }

    /// The matching receivers are copied first and no lock is held while
    /// sending; a tab whose receiver says it is gone (it exited without
    /// unregistering) is dropped from the list. What waits for a tab is
    /// bounded ([`NoticeGate::admit`]).
    fn broadcast(&self, from: TabId, notice: StorageNotice) {
        let targets: Vec<_> = {
            let tabs = self.tabs();
            tabs.iter()
                .filter(|entry| entry.id != from && entry.origin.as_deref() == Some(&notice.origin))
                .map(|entry| (entry.id, Arc::clone(&entry.receiver), entry.gate.clone()))
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let size = notice.size();
        let notice = Arc::new(notice);
        let mut dead = Vec::new();
        for (id, receiver, gate) in targets {
            if let Some(event) = gate.admit_sized(Arc::clone(&notice), size)
                && !receiver(event)
            {
                dead.push(id);
            }
        }
        if !dead.is_empty() {
            self.tabs().retain(|entry| !dead.contains(&entry.id));
        }
    }

    /// Until [`set_origin`](Self::set_origin) says otherwise the tab has no
    /// document that can receive notices.
    fn register(&self, tab: TabId, receiver: NoticeReceiver) {
        let mut tabs = self.tabs();
        tabs.retain(|entry| entry.id != tab);
        tabs.push(TabEntry {
            id: tab,
            receiver: Arc::from(receiver),
            origin: None,
            gate: NoticeGate::new(),
        });
    }

    fn unregister(&self, tab: TabId) {
        self.tabs().retain(|entry| entry.id != tab);
    }
}

/// `localStorage` and the open tabs' channels (see the module docs).
pub struct WebStorage {
    backend: Arc<dyn StorageBackend>,
}

impl WebStorage {
    /// Web Storage over `local` (a [`LocalStorage`] opened on a database
    /// file, or in memory).
    pub fn new(local: LocalStorage) -> Arc<Self> {
        Self::with_backend(Arc::new(LocalBackend::new(local)))
    }

    /// Web Storage that does what `backend` says (a tab in another process
    /// has the browser's storage behind a pipe).
    pub(crate) fn with_backend(backend: Arc<dyn StorageBackend>) -> Arc<Self> {
        Arc::new(Self { backend })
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

    /// Run `op` on `origin`'s area (blocks when the area is in another
    /// process).
    pub(crate) fn call(&self, origin: &str, op: StorageOp) -> StorageReply {
        self.backend.call(origin, op)
    }

    /// HTML §12.2.1 `getItem()`.
    pub(crate) fn get(&self, origin: &str, key: &str) -> Option<String> {
        match self.call(origin, StorageOp::Get(key.to_owned())) {
            StorageReply::Text(text) => text,
            _ => None,
        }
    }

    /// HTML §12.2.1 `length`.
    pub(crate) fn len(&self, origin: &str) -> usize {
        match self.call(origin, StorageOp::Len) {
            StorageReply::Count(count) => usize::try_from(count).unwrap_or(usize::MAX),
            _ => 0,
        }
    }

    /// HTML §12.2.1 `key(index)`.
    pub(crate) fn key(&self, origin: &str, index: usize) -> Option<String> {
        match self.call(origin, StorageOp::Key(index as u64)) {
            StorageReply::Text(text) => text,
            _ => None,
        }
    }

    /// The origin's keys in order (the supported property names).
    pub(crate) fn keys(&self, origin: &str) -> Vec<String> {
        match self.call(origin, StorageOp::Keys) {
            StorageReply::Keys(keys) => keys,
            _ => Vec::new(),
        }
    }

    /// HTML §12.2.1 `setItem()`, as [`LocalStorage::set`].
    pub(crate) fn set(
        &self,
        origin: &str,
        key: &str,
        value: &str,
    ) -> Result<Option<StorageChange>, StorageError> {
        match self.call(origin, StorageOp::Set(key.to_owned(), value.to_owned())) {
            StorageReply::Changed(result) => result,
            _ => Ok(None),
        }
    }

    /// HTML §12.2.1 `removeItem()`: `None` if the key was absent.
    pub(crate) fn remove(&self, origin: &str, key: &str) -> Option<StorageChange> {
        match self.call(origin, StorageOp::Remove(key.to_owned())) {
            StorageReply::Changed(Ok(change)) => change,
            _ => None,
        }
    }

    /// HTML §12.2.1 `clear()`: `None` if the area was already empty.
    pub(crate) fn clear(&self, origin: &str) -> Option<StorageChange> {
        match self.call(origin, StorageOp::Clear) {
            StorageReply::Changed(Ok(change)) => change,
            _ => None,
        }
    }

    /// Start sending `tab`'s notices to `receiver`, replacing an earlier
    /// registration of the same tab. Until [`set_origin`](Self::set_origin)
    /// says otherwise the tab has no document that can receive them.
    pub(crate) fn register(&self, tab: TabId, receiver: NoticeReceiver) {
        self.backend.register(tab, receiver);
    }

    /// Stop sending to `tab` (it is shutting down).
    pub(crate) fn unregister(&self, tab: TabId) {
        self.backend.unregister(tab);
    }

    /// Record the serialized origin of the document `tab` has just
    /// committed (`None` when it has no `localStorage`). Only tabs whose
    /// document has the origin of a change are told about it.
    pub(crate) fn set_origin(&self, tab: TabId, origin: Option<String>) {
        self.backend.set_origin(tab, origin);
    }

    /// Tell every tab but `from` whose document has the notice's origin
    /// about `notice` (HTML §12.2.4). What waits for a tab is bounded
    /// ([`NoticeGate::admit`]).
    pub(crate) fn broadcast(&self, from: TabId, notice: StorageNotice) {
        self.backend.broadcast(from, notice);
    }
}

/// A receiver that sends a tab's notices to its engine channel, as
/// [`Msg::Storage`] and [`Msg::StorageOverflow`].
pub(crate) fn channel_receiver(channel: Sender<Msg>) -> NoticeReceiver {
    Box::new(move |event| {
        channel
            .send(match event {
                NoticeEvent::Notice(delivery) => Msg::Storage(delivery),
                NoticeEvent::Overflow => Msg::StorageOverflow,
            })
            .is_ok()
    })
}

/// Unregisters a tab from [`WebStorage`] when its engine thread ends.
pub(crate) struct Registration {
    storage: Arc<WebStorage>,
    tab: TabId,
}

impl Registration {
    pub(crate) fn new(storage: &Arc<WebStorage>, tab: TabId, channel: Sender<Msg>) -> Self {
        storage.register(tab, channel_receiver(channel));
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

    /// A storage over a backend the tests can look into.
    fn storage_and_backend() -> (Arc<WebStorage>, Arc<LocalBackend>) {
        let backend = Arc::new(LocalBackend::new(LocalStorage::open_in_memory()));
        (WebStorage::with_backend(backend.clone()), backend)
    }

    fn tab(storage: &WebStorage, id: u64, origin: &str) -> Receiver<Msg> {
        let (tx, rx) = channel();
        storage.register(TabId(id), channel_receiver(tx));
        storage.set_origin(TabId(id), Some(origin.to_string()));
        rx
    }

    fn drain(rx: &Receiver<Msg>) -> Vec<Msg> {
        rx.try_iter().collect()
    }

    #[test]
    fn broadcast_skips_the_sender_and_prunes_dead_channels() {
        let (storage, backend) = storage_and_backend();
        let live_rx = tab(&storage, 3, A);
        let own_rx = tab(&storage, 2, A);
        let dead_rx = tab(&storage, 1, A);
        drop(dead_rx);
        storage.broadcast(TabId(2), notice());
        assert!(matches!(live_rx.try_recv(), Ok(Msg::Storage(d)) if *d.notice() == notice()));
        assert!(own_rx.try_recv().is_err(), "the sender is not told");
        let ids: Vec<TabId> = backend.tabs().iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![TabId(3), TabId(2)]);
    }

    #[test]
    fn registering_twice_replaces_and_unregistering_forgets() {
        let (storage, backend) = storage_and_backend();
        let first_rx = tab(&storage, 1, A);
        let second_rx = tab(&storage, 1, A);
        tab(&storage, 9, A);
        storage.broadcast(TabId(9), notice());
        assert!(first_rx.try_recv().is_err());
        assert!(second_rx.try_recv().is_ok());
        storage.unregister(TabId(1));
        storage.unregister(TabId(1));
        assert_eq!(backend.tabs().len(), 1);
    }

    #[test]
    fn only_tabs_of_the_notices_origin_are_sent_it() {
        let storage = WebStorage::in_memory();
        let same = tab(&storage, 1, A);
        let other = tab(&storage, 2, B);
        let (tx, none) = channel();
        storage.register(TabId(3), channel_receiver(tx)); // no document yet
        let (tx, opaque) = channel();
        storage.register(TabId(4), channel_receiver(tx));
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
        let (storage, backend) = storage_and_backend();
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
        let pending = Arc::clone(&backend.tabs()[0].gate.pending);
        assert_eq!(pending.state().notices, MAX_PENDING_NOTICES);
        drop(notices);
        assert_eq!(pending.state().notices, 0);
        assert_eq!(pending.state().bytes, 0);
    }

    #[test]
    fn a_notice_to_a_closed_channel_gives_its_room_back() {
        let (storage, backend) = storage_and_backend();
        let rx = tab(&storage, 1, A);
        let pending = Arc::clone(&backend.tabs()[0].gate.pending);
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

    #[test]
    fn a_gate_bounds_notices_that_arrive_from_elsewhere() {
        let gate = NoticeGate::new();
        let mut kept = Vec::new();
        let mut overflows = 0;
        // A burst of 1 MB notices, as they would arrive over a pipe.
        for _ in 0..200 {
            match gate.admit(big_notice(1 << 20)) {
                Some(NoticeEvent::Notice(delivery)) => kept.push(delivery),
                Some(NoticeEvent::Overflow) => overflows += 1,
                None => {}
            }
        }
        assert!(!kept.is_empty());
        assert!(kept.len() * (1 << 20) <= MAX_PENDING_BYTES);
        assert_eq!(overflows, 1, "told once per document");
        // Room comes back as deliveries are dropped.
        kept.clear();
        assert!(matches!(gate.admit(notice()), Some(NoticeEvent::Notice(_))));
        // A new document is told again; the count bound works the same.
        gate.new_document();
        let mut held = Vec::new();
        let mut told = 0;
        for _ in 0..MAX_PENDING_NOTICES + 5 {
            match gate.admit(notice()) {
                Some(NoticeEvent::Notice(delivery)) => held.push(delivery),
                Some(NoticeEvent::Overflow) => told += 1,
                None => {}
            }
        }
        assert_eq!(held.len(), MAX_PENDING_NOTICES);
        assert_eq!(told, 1);
        // A shared notice is admitted without a copy.
        let shared = Arc::new(notice());
        drop(held);
        let Some(NoticeEvent::Notice(delivery)) = gate.admit(Arc::clone(&shared)) else {
            panic!("room again");
        };
        assert!(Arc::ptr_eq(&shared, &delivery.notice));
    }

    #[test]
    fn the_local_backend_answers_every_op() {
        let storage = WebStorage::in_memory();
        assert_eq!(storage.len(A), 0);
        assert_eq!(
            storage.set(A, "a", "1").unwrap().unwrap().new.as_deref(),
            Some("1")
        );
        storage.set(A, "b", "2").unwrap();
        assert_eq!(storage.set(A, "b", "2"), Ok(None), "no change");
        assert_eq!(storage.get(A, "a").as_deref(), Some("1"));
        assert_eq!(storage.get(B, "a"), None, "areas are per origin");
        assert_eq!(storage.len(A), 2);
        assert_eq!(storage.key(A, 1).as_deref(), Some("b"));
        assert_eq!(storage.key(A, 2), None);
        assert_eq!(
            storage.call(A, StorageOp::Key(u64::MAX)),
            StorageReply::Text(None)
        );
        assert_eq!(storage.keys(A), ["a", "b"]);
        assert!(storage.remove(A, "a").is_some());
        assert!(storage.remove(A, "a").is_none());
        assert!(storage.clear(A).is_some());
        assert!(storage.clear(A).is_none());
        let huge = "x".repeat(ferrite_store::QUOTA_CODE_UNITS + 1);
        assert_eq!(storage.set(A, "k", &huge), Err(StorageError::QuotaExceeded));
    }

    #[test]
    fn a_reply_of_the_wrong_kind_reads_as_nothing() {
        struct Wrong;
        impl StorageBackend for Wrong {
            fn call(&self, _: &str, _: StorageOp) -> StorageReply {
                StorageReply::Count(u64::MAX)
            }
            fn set_origin(&self, _: TabId, _: Option<String>) {}
            fn broadcast(&self, _: TabId, _: StorageNotice) {}
            fn register(&self, _: TabId, _: NoticeReceiver) {}
            fn unregister(&self, _: TabId) {}
        }
        let storage = WebStorage::with_backend(Arc::new(Wrong));
        assert_eq!(storage.get(A, "k"), None);
        assert_eq!(storage.key(A, 0), None);
        assert!(storage.keys(A).is_empty());
        assert_eq!(storage.set(A, "k", "v"), Ok(None));
        assert_eq!(storage.remove(A, "k"), None);
        assert_eq!(storage.clear(A), None);
        assert_eq!(
            storage.len(A),
            usize::try_from(u64::MAX).unwrap_or(usize::MAX)
        );
    }

    #[test]
    fn notices_ops_and_replies_survive_the_message_format() {
        use ferrite_ipc::{from_bytes, to_bytes};
        for notice in [
            notice(),
            StorageNotice {
                key: None,
                new_value: None,
                ..notice()
            },
        ] {
            let bytes = to_bytes(&notice).unwrap();
            assert_eq!(from_bytes::<StorageNotice>(&bytes).unwrap(), notice);
        }
        let ops = [
            StorageOp::Get("k".into()),
            StorageOp::Len,
            StorageOp::Key(u64::MAX),
            StorageOp::Keys,
            StorageOp::Set("k".into(), "v".into()),
            StorageOp::Remove("k".into()),
            StorageOp::Clear,
        ];
        for op in ops {
            let bytes = to_bytes(&op).unwrap();
            assert_eq!(from_bytes::<StorageOp>(&bytes).unwrap(), op);
        }
        let change = StorageChange {
            key: Some("k".into()),
            old: Some("o".into()),
            new: None,
        };
        let replies = [
            StorageReply::Text(None),
            StorageReply::Text(Some("t".into())),
            StorageReply::Count(7),
            StorageReply::Keys(vec!["a".into(), "b".into()]),
            StorageReply::Changed(Ok(None)),
            StorageReply::Changed(Ok(Some(change))),
            StorageReply::Changed(Err(StorageError::QuotaExceeded)),
        ];
        for reply in replies {
            let bytes = to_bytes(&reply).unwrap();
            assert_eq!(from_bytes::<StorageReply>(&bytes).unwrap(), reply);
        }
        // Hostile bytes are errors, not panics.
        assert!(from_bytes::<StorageOp>(&[200]).is_err());
        assert!(from_bytes::<StorageReply>(&[2, 255, 255, 255, 255, 15]).is_err());
    }
}
