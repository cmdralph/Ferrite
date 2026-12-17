//! `MutationObserver` registrations and record queues (DOM §4.3).
//!
//! Everything here is plain data keyed by node and observer id; the
//! JavaScript objects of the observers live in the bindings. The document
//! queues records at mutation time ([`Observers::queue`], DOM §4.3.2
//! "queue a mutation record"), so a document with no registered observer
//! pays one emptiness check per mutation and a document with observers
//! pays an ancestor walk. The journal ([`crate::mutation`]) is a separate
//! consumer: observers do not depend on it being on or having overflowed.
//!
//! The "suppress observers flag" is [`Observers::suppressed`], set while
//! [`Document::without_recording`] runs.
//!
//! Differences from the specification, all invisible to script:
//! - A transient registered observer takes the source of the registration
//!   it was derived from, never another transient one, so re-observing a
//!   node removes every transient observer that came from it.
//! - `disconnect()` also drops the observer's transient registrations
//!   (the specification leaves them until the next notification, where
//!   they could still queue records for a disconnected observer).
//! - Removing a node under a subtree observer asks for a notification
//!   even when the removal queued no record, so the transient observer
//!   it created is cleared promptly.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::Document;
use crate::atom::Atom;
use crate::mutation::Mutation;
use crate::node::{Namespace, Node, NodeId, QualName};

/// Identifies a `MutationObserver` within a document. Allocated by the
/// bindings, in creation order (notifications go in this order).
pub type ObserverId = u64;

/// Records one observer may hold before further records are dropped.
pub const MAX_OBSERVER_RECORDS: usize = 1 << 20;

/// Bytes of old values all the observers' queues of a document may hold
/// before the records of the observers that asked for old values are
/// dropped (the others still get theirs, without one). The records of one
/// mutation share one copy of an old value, counted once.
pub const MAX_OBSERVER_BYTES: usize = 64 << 20;

/// Bytes of node lists all the observers' queues of a document may hold
/// before further `childList` records are dropped. Counted apart from the
/// old values, so that those cannot starve the node lists. The records of
/// one mutation share one copy, counted once.
pub const MAX_OBSERVER_LIST_BYTES: usize = 16 << 20;

/// The options of `observe()` after WebIDL defaulting (DOM §4.3.1
/// "observe" steps 1–4 applied by the caller).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObserveOptions {
    pub child_list: bool,
    pub subtree: bool,
    pub attributes: bool,
    pub attribute_old_value: bool,
    /// Attribute local names (null namespace) to restrict `attributes`
    /// records to; `None`: every attribute.
    pub attribute_filter: Option<HashSet<Box<str>>>,
    pub character_data: bool,
    pub character_data_old_value: bool,
}

/// `MutationRecord.type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordKind {
    Attributes,
    CharacterData,
    ChildList,
}

impl RecordKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RecordKind::Attributes => "attributes",
            RecordKind::CharacterData => "characterData",
            RecordKind::ChildList => "childList",
        }
    }
}

/// A `MutationRecord` (DOM §4.3.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserverRecord {
    pub kind: RecordKind,
    pub target: NodeId,
    /// Shared by the records the mutation queued in every observer.
    pub added: Arc<[NodeId]>,
    pub removed: Arc<[NodeId]>,
    pub previous_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub attribute_name: Option<Atom>,
    /// `None`: the null namespace.
    pub attribute_namespace: Option<Namespace>,
    /// Shared by the records the mutation queued in every observer.
    pub old_value: Option<Arc<str>>,
}

/// A registered observer (DOM §4.3 "registered observer") is one entry of
/// a node's registrations, keyed by the observer and its `source`: `None`
/// for a regular registration, the node whose registration it stands in
/// for for a transient registered observer. A node holds at most one of
/// each, so adding and removing them is a lookup.
type Key = (ObserverId, Option<NodeId>);

/// A queued record, and the shared payload (old value and node lists)
/// it keeps alive.
#[derive(Clone, Debug)]
struct Queued {
    record: ObserverRecord,
    payload: Option<u64>,
}

/// How many bytes a payload holds, which allowance they count against
/// (node lists, or old values), and how many queues still hold it.
#[derive(Clone, Copy, Debug)]
struct Payload {
    bytes: usize,
    list: bool,
    holders: usize,
}

/// One observer's queue and the nodes it is registered on.
#[derive(Clone, Debug, Default)]
struct ObserverState {
    /// Nodes with a (non-transient) registration of this observer.
    nodes: Vec<NodeId>,
    /// Nodes holding a transient registration of this observer, by the
    /// node whose registration each derives from.
    transient: HashMap<NodeId, Vec<NodeId>>,
    queue: Vec<Queued>,
    /// The queue overflowed since it was last emptied.
    full: bool,
}

/// What an old value decision needs to know about the observers that a
/// mutation interests.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Interest {
    pub any: bool,
    pub old_value: bool,
}

/// The document's registered observers and their queues.
#[derive(Clone, Debug, Default)]
pub(crate) struct Observers {
    registrations: HashMap<NodeId, HashMap<Key, Arc<ObserveOptions>>>,
    /// In creation order.
    observers: BTreeMap<ObserverId, ObserverState>,
    /// Payloads of the queued records, by id; their bytes make `bytes`
    /// (old values) and `list_bytes` (node lists).
    payloads: HashMap<u64, Payload>,
    next_payload: u64,
    /// Bytes of old values held by `payloads`.
    bytes: usize,
    /// Bytes of node lists held by `payloads`.
    list_bytes: usize,
    /// DOM's "suppress observers flag".
    pub(crate) suppressed: bool,
    /// DOM's surrounding agent's "mutation observer microtask queued".
    scheduled: bool,
    /// A notification is wanted and none is scheduled yet.
    schedule_request: bool,
    /// A queue overflowed and the host has not been told yet.
    overflow_note: bool,
    /// Ancestor walks made for mutations (see
    /// [`Document::observer_ancestor_walks`]).
    walks: u64,
}

/// What the host should do after a mutation ([`Document::take_observer_events`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObserverEvents {
    /// Queue a mutation observer microtask.
    pub schedule: bool,
    /// An observer's queue overflowed: log a compatibility note.
    pub overflow: bool,
}

impl Observers {
    /// Whether any observer is registered anywhere.
    #[inline]
    pub(crate) fn live(&self) -> bool {
        !self.registrations.is_empty()
    }

    /// Whether mutations are queued now: observers exist and the
    /// suppress observers flag is unset.
    #[inline]
    pub(crate) fn queuing(&self) -> bool {
        !self.suppressed && !self.registrations.is_empty()
    }

    /// Whether the host has something to do ([`ObserverEvents`]).
    #[inline]
    pub(crate) fn attention(&self) -> bool {
        self.schedule_request || self.overflow_note
    }

    fn request_schedule(&mut self) {
        if !self.scheduled {
            self.schedule_request = true;
        }
    }

    /// DOM §4.3.1 "observe" steps 7–8 for an already validated call:
    /// register `observer` on `target`, or replace its options there
    /// (dropping the transient registered observers derived from the
    /// replaced registration).
    pub(crate) fn observe(
        &mut self,
        observer: ObserverId,
        target: NodeId,
        options: Arc<ObserveOptions>,
    ) {
        let registered = self.registrations.entry(target).or_default();
        if let Some(existing) = registered.get_mut(&(observer, None)) {
            *existing = options;
            self.remove_transients(observer, Some(target));
            return;
        }
        registered.insert((observer, None), options);
        self.observers
            .entry(observer)
            .or_default()
            .nodes
            .push(target);
    }

    /// DOM §4.3.1 "disconnect": drop every registration of `observer`
    /// (and the transient ones) and empty its queue.
    pub(crate) fn disconnect(&mut self, observer: ObserverId) {
        let Some(state) = self.observers.remove(&observer) else {
            return;
        };
        for node in state.nodes {
            self.drop_registration(node, (observer, None));
        }
        for (source, nodes) in state.transient {
            for node in nodes {
                self.drop_registration(node, (observer, Some(source)));
            }
        }
        for queued in state.queue {
            self.release(queued.payload);
        }
    }

    /// DOM §4.3.1 "takeRecords": empty `observer`'s queue and return it.
    pub(crate) fn take_records(&mut self, observer: ObserverId) -> Vec<ObserverRecord> {
        let Some(state) = self.observers.get_mut(&observer) else {
            return Vec::new();
        };
        state.full = false;
        let queue = std::mem::take(&mut state.queue);
        queue
            .into_iter()
            .map(|queued| {
                self.release(queued.payload);
                queued.record
            })
            .collect()
    }

    /// A queue no longer holds `payload`; its bytes are free once no queue
    /// does.
    fn release(&mut self, payload: Option<u64>) {
        let Some(id) = payload else { return };
        let Some(entry) = self.payloads.get_mut(&id) else {
            return;
        };
        entry.holders -= 1;
        if entry.holders == 0 {
            if entry.list {
                self.list_bytes -= entry.bytes;
            } else {
                self.bytes -= entry.bytes;
            }
            self.payloads.remove(&id);
        }
    }

    /// DOM §4.3.3 "notify mutation observers" steps 1–2: allow the next
    /// microtask to be queued, and list the observers with something to
    /// do (records queued or transient registrations to drop), in
    /// creation order.
    pub(crate) fn begin_notification(&mut self) -> Vec<ObserverId> {
        self.scheduled = false;
        self.observers
            .iter()
            .filter(|(_, s)| !s.queue.is_empty() || !s.transient.is_empty())
            .map(|(id, _)| *id)
            .collect()
    }

    /// DOM §4.3.3 steps 5.1–5.3 for `observer`: its records, with its
    /// queue emptied and its transient registered observers removed.
    pub(crate) fn take_for_notification(&mut self, observer: ObserverId) -> Vec<ObserverRecord> {
        self.remove_transients(observer, None);
        self.take_records(observer)
    }

    /// Remove `observer`'s transient registrations (those derived from
    /// `source` only, when given).
    fn remove_transients(&mut self, observer: ObserverId, source: Option<NodeId>) {
        let Some(state) = self.observers.get_mut(&observer) else {
            return;
        };
        let removed: Vec<(NodeId, Vec<NodeId>)> = match source {
            Some(source) => state
                .transient
                .remove(&source)
                .map(|n| (source, n))
                .into_iter()
                .collect(),
            None => std::mem::take(&mut state.transient).into_iter().collect(),
        };
        for (source, nodes) in removed {
            for node in nodes {
                self.drop_registration(node, (observer, Some(source)));
            }
        }
    }

    /// Remove the registration `key` of `node`.
    fn drop_registration(&mut self, node: NodeId, key: Key) {
        if let Some(list) = self.registrations.get_mut(&node) {
            list.remove(&key);
            if list.is_empty() {
                self.registrations.remove(&node);
            }
        }
    }

    /// DOM §4.2.3 "remove" step 15: `removed` leaves `parent`; every
    /// registered observer on an inclusive ancestor of `parent` that
    /// observes the subtree gets a transient registered observer on
    /// `removed`, so changes inside the detached subtree still reach it
    /// until the next notification. Runs even when observers are
    /// suppressed.
    pub(crate) fn add_transients(&mut self, nodes: &[Node], parent: NodeId, removed: NodeId) {
        let mut added: Vec<(Key, Arc<ObserveOptions>)> = Vec::new();
        let mut cur = Some(parent);
        while let Some(n) = cur {
            if let Some(list) = self.registrations.get(&n) {
                for (&(observer, source), options) in list.iter().filter(|(_, o)| o.subtree) {
                    added.push(((observer, Some(source.unwrap_or(n))), Arc::clone(options)));
                }
            }
            cur = nodes.get(n.index()).and_then(|node| node.parent);
        }
        if added.is_empty() {
            return;
        }
        let list = self.registrations.entry(removed).or_default();
        for (key, options) in added {
            // A node removed and reinserted again and again before the
            // next notification must not pile up identical entries.
            if list.insert(key, options).is_some() {
                continue;
            }
            let (observer, source) = key;
            if let (Some(state), Some(source)) = (self.observers.get_mut(&observer), source) {
                state.transient.entry(source).or_default().push(removed);
            }
        }
        self.request_schedule();
    }

    /// What the observers registered on `target` and its ancestors want
    /// of a mutation of `kind` on `target` (`name`: the attribute).
    pub(crate) fn interest(
        &mut self,
        nodes: &[Node],
        kind: RecordKind,
        target: NodeId,
        name: Option<&QualName>,
    ) -> Interest {
        let mut interest = Interest::default();
        self.for_interested(nodes, kind, target, name, |_, old| {
            interest.any = true;
            interest.old_value |= old;
        });
        interest
    }

    /// Call `f(observer, wants_old_value)` for every registration that
    /// DOM §4.3.2 "queue a mutation record" steps 2–3 select, in
    /// ancestor order (an observer may be reported more than once).
    fn for_interested(
        &mut self,
        nodes: &[Node],
        kind: RecordKind,
        target: NodeId,
        name: Option<&QualName>,
        mut f: impl FnMut(ObserverId, bool),
    ) {
        self.walks += 1;
        let mut cur = Some(target);
        while let Some(n) = cur {
            if let Some(list) = self.registrations.get(&n) {
                for (&(observer, _), options) in list {
                    let o = &**options;
                    if n != target && !o.subtree {
                        continue;
                    }
                    let (wanted, old) = match kind {
                        RecordKind::ChildList => (o.child_list, false),
                        RecordKind::Attributes => (
                            o.attributes
                                && name.is_some_and(|name| {
                                    o.attribute_filter.as_ref().is_none_or(|filter| {
                                        name.ns == Namespace::None
                                            && filter.contains(name.local.as_str())
                                    })
                                }),
                            o.attribute_old_value,
                        ),
                        RecordKind::CharacterData => (o.character_data, o.character_data_old_value),
                    };
                    if wanted {
                        f(observer, old);
                    }
                }
            }
            cur = nodes.get(n.index()).and_then(|node| node.parent);
        }
    }

    /// DOM §4.3.2 "queue a mutation record" for the journal-shaped record
    /// `m`: append one record to each interested observer's queue.
    /// `old` values in `m` are used for the observers that asked for
    /// them, so the caller copies one only when [`Observers::interest`]
    /// or the journal wants it. The records share one copy of the old
    /// value and the node lists, counted once against
    /// [`MAX_OBSERVER_BYTES`] (old values) or [`MAX_OBSERVER_LIST_BYTES`]
    /// (node lists) before it is made.
    pub(crate) fn queue(&mut self, nodes: &[Node], m: &Mutation) {
        let (kind, target, name) = match m {
            Mutation::ChildList { parent, .. } => (RecordKind::ChildList, *parent, None),
            Mutation::Attribute { element, name, .. } => {
                (RecordKind::Attributes, *element, Some(name))
            }
            Mutation::CharacterData { node, .. } => (RecordKind::CharacterData, *node, None),
        };
        // Observer → whether any of its matching registrations wants the
        // old value, in the order they were first found.
        let mut interested: Vec<(ObserverId, bool)> = Vec::new();
        let mut index: HashMap<ObserverId, usize> = HashMap::new();
        self.for_interested(nodes, kind, target, name, |observer, old| {
            match index.entry(observer) {
                Entry::Occupied(at) => interested[*at.get()].1 |= old,
                Entry::Vacant(slot) => {
                    slot.insert(interested.len());
                    interested.push((observer, old));
                }
            }
        });
        if interested.is_empty() {
            return;
        }
        self.request_schedule();
        // The observers with room in their queue.
        interested.retain(|(observer, _)| {
            let Some(state) = self.observers.get_mut(observer) else {
                return false;
            };
            if state.queue.len() < MAX_OBSERVER_RECORDS {
                return true;
            }
            if !state.full {
                state.full = true;
                self.overflow_note = true;
            }
            false
        });
        if interested.is_empty() {
            return;
        }
        let flag_full = |observers: &mut BTreeMap<ObserverId, ObserverState>,
                         overflow_note: &mut bool,
                         observer: &ObserverId| {
            if let Some(state) = observers.get_mut(observer)
                && !state.full
            {
                state.full = true;
                *overflow_note = true;
            }
        };
        let (list, weight) = match m {
            Mutation::ChildList { added, removed, .. } => {
                let weight = (added.len() + removed.len()) * size_of::<NodeId>();
                if self.list_bytes.saturating_add(weight) > MAX_OBSERVER_LIST_BYTES {
                    for (observer, _) in &interested {
                        flag_full(&mut self.observers, &mut self.overflow_note, observer);
                    }
                    return;
                }
                (true, weight)
            }
            Mutation::Attribute { old, .. } => (false, old.as_ref().map_or(0, String::len)),
            Mutation::CharacterData { old, .. } => (false, old.len()),
        };
        if !list && self.bytes.saturating_add(weight) > MAX_OBSERVER_BYTES {
            // Only the observers that asked for the old value lose the
            // record; the others get it without one.
            interested.retain(|(observer, old)| {
                if !*old {
                    return true;
                }
                flag_full(&mut self.observers, &mut self.overflow_note, observer);
                false
            });
            if interested.is_empty() {
                return;
            }
        }
        let wants_old = interested.iter().any(|(_, old)| *old);
        // The payload is held by the records that keep the shared copy.
        let holders = if list {
            interested.len()
        } else {
            interested.iter().filter(|(_, old)| *old).count()
        };
        let payload = (weight > 0 && holders > 0).then(|| {
            self.next_payload += 1;
            self.payloads.insert(
                self.next_payload,
                Payload {
                    bytes: weight,
                    list,
                    holders,
                },
            );
            if list {
                self.list_bytes += weight;
            } else {
                self.bytes += weight;
            }
            self.next_payload
        });
        let (added, removed): (Arc<[NodeId]>, Arc<[NodeId]>) = match m {
            Mutation::ChildList { added, removed, .. } => {
                (Arc::from(added.as_slice()), Arc::from(removed.as_slice()))
            }
            _ => (Arc::from([]), Arc::from([])),
        };
        let old_value: Option<Arc<str>> = match m {
            Mutation::Attribute { old, .. } if wants_old => old.as_deref().map(Arc::from),
            Mutation::CharacterData { old, .. } if wants_old => Some(Arc::from(old.as_str())),
            _ => None,
        };
        for (observer, old) in interested {
            let record = match m {
                Mutation::ChildList {
                    parent, prev, next, ..
                } => ObserverRecord {
                    kind,
                    target: *parent,
                    added: Arc::clone(&added),
                    removed: Arc::clone(&removed),
                    previous_sibling: *prev,
                    next_sibling: *next,
                    attribute_name: None,
                    attribute_namespace: None,
                    old_value: None,
                },
                Mutation::Attribute { element, name, .. } => ObserverRecord {
                    kind,
                    target: *element,
                    added: Arc::clone(&added),
                    removed: Arc::clone(&removed),
                    previous_sibling: None,
                    next_sibling: None,
                    attribute_name: Some(name.local.clone()),
                    attribute_namespace: (name.ns != Namespace::None).then(|| name.ns.clone()),
                    old_value: if old { old_value.clone() } else { None },
                },
                Mutation::CharacterData { node, .. } => ObserverRecord {
                    kind,
                    target: *node,
                    added: Arc::clone(&added),
                    removed: Arc::clone(&removed),
                    previous_sibling: None,
                    next_sibling: None,
                    attribute_name: None,
                    attribute_namespace: None,
                    old_value: if old { old_value.clone() } else { None },
                },
            };
            if let Some(state) = self.observers.get_mut(&observer) {
                let payload = if list || old { payload } else { None };
                state.queue.push(Queued { record, payload });
            }
        }
    }
}

impl Document {
    /// Register `observer` on `target` (DOM §4.3.1 `observe()`, after the
    /// caller validated and defaulted the options), or replace its
    /// options there.
    pub fn observer_observe(
        &mut self,
        observer: ObserverId,
        target: NodeId,
        options: ObserveOptions,
    ) {
        self.observers.observe(observer, target, Arc::new(options));
    }

    /// DOM §4.3.1 `disconnect()`.
    pub fn observer_disconnect(&mut self, observer: ObserverId) {
        self.observers.disconnect(observer);
    }

    /// DOM §4.3.1 `takeRecords()`.
    pub fn observer_take_records(&mut self, observer: ObserverId) -> Vec<ObserverRecord> {
        self.observers.take_records(observer)
    }

    /// DOM §4.3.3 "notify mutation observers", first part: the observers
    /// to notify, in creation order.
    pub fn observers_begin_notification(&mut self) -> Vec<ObserverId> {
        self.observers.begin_notification()
    }

    /// DOM §4.3.3 steps 5.1–5.3 for one observer.
    pub fn observer_take_for_notification(&mut self, observer: ObserverId) -> Vec<ObserverRecord> {
        self.observers.take_for_notification(observer)
    }

    /// Whether any observer is registered (documents without observers
    /// queue nothing).
    pub fn has_observers(&self) -> bool {
        self.observers.live()
    }

    /// Whether [`Document::take_observer_events`] has something to report
    /// (a field read, cheap enough to ask after every script call).
    #[inline]
    pub fn observer_attention(&self) -> bool {
        self.observers.attention()
    }

    /// What the host must do after mutations: queue the mutation observer
    /// microtask (once, until the notification starts), and log that a
    /// queue overflowed.
    pub fn take_observer_events(&mut self) -> ObserverEvents {
        let o = &mut self.observers;
        let events = ObserverEvents {
            schedule: o.schedule_request && !o.scheduled,
            overflow: std::mem::take(&mut o.overflow_note),
        };
        if events.schedule {
            o.scheduled = true;
        }
        o.schedule_request = false;
        events
    }

    /// How many mutations made a document with observers look up the
    /// registrations of the mutated node's ancestors: 0 for a document
    /// that never had an observer registered. A diagnostic for tests of
    /// what unobserved documents cost.
    pub fn observer_ancestor_walks(&self) -> u64 {
        self.observers.walks
    }

    /// DOM §4.3.2 "queue a mutation record" for `m` (nothing while no
    /// observer is registered or observers are suppressed).
    #[inline]
    pub(crate) fn queue_for_observers(&mut self, m: &Mutation) {
        if self.observers.queuing() {
            self.observers.queue(&self.nodes, m);
        }
    }

    /// Whether any observer is interested in a mutation (kind, target,
    /// attribute) and whether one of them wants the old value; nobody
    /// when no observer is queuing.
    pub(crate) fn observer_interest(
        &mut self,
        kind: RecordKind,
        target: NodeId,
        name: Option<&QualName>,
    ) -> Interest {
        if self.observers.queuing() {
            self.observers.interest(&self.nodes, kind, target, name)
        } else {
            Interest::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::Atom;

    fn tree() -> (Document, NodeId, NodeId, NodeId) {
        let mut d = Document::new();
        let root = d.root();
        let a = d.create_html_element("div", &[]);
        d.append_child(root, a).unwrap();
        let b = d.create_html_element("p", &[]);
        d.append_child(a, b).unwrap();
        let t = d.append_text(b, "x").unwrap();
        (d, a, b, t)
    }

    fn options() -> ObserveOptions {
        ObserveOptions {
            child_list: true,
            subtree: true,
            attributes: true,
            attribute_old_value: true,
            character_data: true,
            character_data_old_value: true,
            ..ObserveOptions::default()
        }
    }

    fn name(s: &str) -> QualName {
        QualName::attr(Atom::from(s))
    }

    #[test]
    fn documents_without_observers_do_no_work() {
        let (mut d, a, b, t) = tree();
        d.set_attribute(a, name("k"), "v".into());
        d.append_data(t, "y").unwrap();
        d.detach(b);
        d.append_child(a, b).unwrap();
        assert!(!d.has_observers() && !d.observer_attention());
        assert_eq!(d.observer_ancestor_walks(), 0);
        assert_eq!(d.take_observer_events(), ObserverEvents::default());
    }

    #[test]
    fn records_do_not_depend_on_the_journal() {
        let (mut d, a, b, t) = tree();
        assert!(!d.is_recording());
        d.observer_observe(1, a, options());
        d.set_attribute(b, name("k"), "v".into());
        d.set_attribute(b, name("k"), "w".into());
        d.append_data(t, "y").unwrap();
        d.append_data(t, "z").unwrap();
        let records = d.observer_take_records(1);
        let summary: Vec<_> = records
            .iter()
            .map(|r| (r.kind, r.target, r.old_value.as_deref().map(str::to_string)))
            .collect();
        assert_eq!(
            summary,
            vec![
                (RecordKind::Attributes, b, None),
                (RecordKind::Attributes, b, Some("v".to_string())),
                (RecordKind::CharacterData, t, Some("x".to_string())),
                (RecordKind::CharacterData, t, Some("xy".to_string())),
            ]
        );
        assert!(!d.has_mutations(), "the journal was off");
    }

    #[test]
    fn character_data_records_are_not_coalesced_for_observers() {
        let (mut d, a, _, t) = tree();
        d.set_recording(true);
        d.observer_observe(1, a, options());
        // The parser's text merging coalesces in the journal only.
        d.append_text(d.parent(t).unwrap(), "y").unwrap();
        d.append_text(d.parent(t).unwrap(), "z").unwrap();
        assert_eq!(d.observer_take_records(1).len(), 2);
        let journal = d.take_mutations();
        assert_eq!(journal.records.len(), 1);
    }

    #[test]
    fn suppressed_changes_queue_nothing_but_removals_leave_transients() {
        let (mut d, a, b, _) = tree();
        d.observer_observe(1, a, options());
        d.without_recording(|d| {
            d.set_attribute(a, name("k"), "v".into());
            d.detach(b);
        });
        assert!(d.observer_take_records(1).is_empty());
        // `b` is detached but still observed through a transient observer.
        d.set_attribute(b, name("k"), "v".into());
        assert_eq!(d.observer_take_records(1).len(), 1);
        // Notification drops it.
        assert_eq!(d.observers_begin_notification(), vec![1]);
        assert!(d.observer_take_for_notification(1).is_empty());
        d.set_attribute(b, name("k"), "w".into());
        assert!(d.observer_take_records(1).is_empty());
    }

    #[test]
    fn microtask_requests_are_made_once_until_the_notification_starts() {
        let (mut d, a, _, _) = tree();
        d.observer_observe(1, a, options());
        assert!(!d.observer_attention());
        d.set_attribute(a, name("k"), "1".into());
        d.set_attribute(a, name("k"), "2".into());
        assert!(d.observer_attention());
        assert!(d.take_observer_events().schedule);
        d.set_attribute(a, name("k"), "3".into());
        assert!(!d.take_observer_events().schedule, "one is already queued");
        d.observers_begin_notification();
        d.set_attribute(a, name("k"), "4".into());
        assert!(
            d.take_observer_events().schedule,
            "a new one for later records"
        );
    }

    #[test]
    fn disconnect_forgets_registrations_and_records() {
        let (mut d, a, b, _) = tree();
        d.observer_observe(1, a, options());
        d.observer_observe(1, b, options());
        d.observer_observe(2, a, options());
        d.set_attribute(b, name("k"), "v".into());
        d.observer_disconnect(1);
        assert!(d.observer_take_records(1).is_empty());
        d.set_attribute(b, name("k"), "w".into());
        assert_eq!(d.observer_take_records(2).len(), 2);
        d.observer_disconnect(2);
        assert!(!d.has_observers());
    }

    #[test]
    fn queues_stop_at_the_record_limit() {
        let (mut d, a, _, _) = tree();
        d.observer_observe(
            1,
            a,
            ObserveOptions {
                attributes: true,
                ..ObserveOptions::default()
            },
        );
        for i in 0..MAX_OBSERVER_RECORDS + 10 {
            d.set_attribute(a, name("k"), i.to_string());
        }
        let events = d.take_observer_events();
        assert!(events.overflow, "the host is told once");
        assert!(!d.take_observer_events().overflow);
        assert_eq!(d.observer_take_records(1).len(), MAX_OBSERVER_RECORDS);
        // Reading the queue makes room.
        d.set_attribute(a, name("k"), "again".into());
        assert_eq!(d.observer_take_records(1).len(), 1);
    }

    #[test]
    fn queues_stop_at_the_old_value_limit() {
        let _serial = HEAVY.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, a, _, t) = tree();
        d.observer_observe(1, a, options());
        let chunk = "x".repeat(1 << 20);
        for _ in 0..80 {
            d.append_data(t, &chunk).unwrap();
        }
        let kept = d.observer_take_records(1);
        let bytes: usize = kept
            .iter()
            .map(|r| r.old_value.as_ref().map_or(0, |v| v.len()))
            .sum();
        assert!(bytes <= MAX_OBSERVER_BYTES && kept.len() < 80);
        assert!(d.take_observer_events().overflow);
    }

    /// Time one run of `f`.
    fn timed(mut f: impl FnMut()) -> std::time::Duration {
        let start = std::time::Instant::now();
        f();
        start.elapsed()
    }

    /// Timing tests and the tests of the byte limit run one at a time, so
    /// that they do not disturb each other's measurements.
    static HEAVY: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Work that is linear in `n` must take about four times as long for
    /// `4n`; quadratic work takes sixteen times as long, so ten is the line.
    ///
    /// A busy machine slows a run down at random, and never speeds it up:
    /// the fastest run of each size is the one that is closest to the work
    /// itself. The two sizes run alternately (a burst of load that lasts a
    /// while hits both). The fastest runs are compared after at least
    /// `MIN_ROUNDS` rounds (one round could pass a quadratic by luck, when
    /// only the small run was slowed down) and then after every round up to
    /// `MAX_ROUNDS`: linear work passes as soon as the machine allows it,
    /// and quadratic work is out of proportion in every round.
    fn assert_linear(mut run: impl FnMut(usize)) {
        const MIN_ROUNDS: usize = 5;
        const MAX_ROUNDS: usize = 12;
        let _serial = HEAVY.lock().unwrap_or_else(|e| e.into_inner());
        let mut small = std::time::Duration::MAX;
        let mut large = std::time::Duration::MAX;
        for round in 1..=MAX_ROUNDS {
            small = small.min(timed(|| run(2_000)));
            large = large.min(timed(|| run(8_000)));
            if round >= MIN_ROUNDS && large < small * 10 {
                return;
            }
        }
        panic!("4x the input took {large:?}, 1x took {small:?} (fastest of {MAX_ROUNDS} runs)");
    }

    #[test]
    fn records_of_one_mutation_share_their_old_value() {
        let _serial = HEAVY.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, a, _, t) = tree();
        for id in 1..=64 {
            d.observer_observe(id, a, options());
        }
        d.append_data(t, &"z".repeat(1 << 20)).unwrap();
        d.append_data(t, "y").unwrap();
        let pointers: Vec<_> = (1..=64)
            .map(|id| {
                let records = d.observer_take_records(id);
                assert_eq!(records.len(), 2);
                records[1].old_value.as_deref().map(str::as_ptr)
            })
            .collect();
        assert!(pointers[0].is_some());
        assert!(
            pointers.iter().all(|p| *p == pointers[0]),
            "every observer got its own copy"
        );
    }

    #[test]
    fn records_of_one_mutation_share_their_node_lists() {
        let (mut d, a, b, _) = tree();
        for id in 1..=8 {
            d.observer_observe(id, a, options());
        }
        d.detach(b);
        let pointers: Vec<_> = (1..=8)
            .map(|id| d.observer_take_records(id)[0].removed.as_ptr())
            .collect();
        assert!(pointers.iter().all(|p| *p == pointers[0]));
    }

    #[test]
    fn the_old_value_limit_covers_the_document_not_each_observer() {
        let _serial = HEAVY.lock().unwrap_or_else(|e| e.into_inner());
        let kept = |observers: u64| {
            let (mut d, a, _, _) = tree();
            for id in 1..=observers {
                d.observer_observe(id, a, options());
            }
            let chunk = "x".repeat(1 << 20);
            for _ in 0..80 {
                d.set_attribute(a, name("k"), chunk.clone());
            }
            let counts: Vec<_> = (1..=observers)
                .map(|id| d.observer_take_records(id).len())
                .collect();
            // Reading everything gives the room back.
            d.set_attribute(a, name("k"), chunk.clone());
            assert_eq!(d.observer_take_records(1).len(), 1);
            counts
        };
        let one = kept(1)[0];
        assert!(one > 1 && one < 80);
        assert_eq!(kept(4), vec![one; 4], "the bytes are counted once");
    }

    #[test]
    fn the_limit_gives_room_back_when_every_holder_has_read() {
        let _serial = HEAVY.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, a, _, _) = tree();
        d.observer_observe(1, a, options());
        d.observer_observe(2, a, options());
        let chunk = "x".repeat(1 << 20);
        for _ in 0..80 {
            d.set_attribute(a, name("k"), chunk.clone());
        }
        // Observer 2 still holds the old values: no room yet.
        let first = d.observer_take_records(1).len();
        assert!(first < 80);
        d.set_attribute(a, name("k"), chunk.clone());
        assert!(d.observer_take_records(1).is_empty());
        d.observer_take_records(2);
        d.set_attribute(a, name("k"), chunk.clone());
        assert_eq!(d.observer_take_records(1).len(), 1);
    }

    /// r2-dom-css-5: at the old value limit only the observers that asked
    /// for old values lose records.
    #[test]
    fn at_the_old_value_limit_other_observers_keep_their_records() {
        let _serial = HEAVY.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, a, _, t) = tree();
        d.append_data(t, &"x".repeat(1 << 20)).unwrap();
        d.observer_observe(
            1,
            t,
            ObserveOptions {
                character_data: true,
                character_data_old_value: true,
                ..ObserveOptions::default()
            },
        );
        d.observer_observe(
            2,
            t,
            ObserveOptions {
                character_data: true,
                ..ObserveOptions::default()
            },
        );
        d.observer_observe(
            3,
            a,
            ObserveOptions {
                child_list: true,
                ..ObserveOptions::default()
            },
        );
        let rounds = MAX_OBSERVER_BYTES / (1 << 20) + 1;
        for _ in 0..rounds {
            d.append_data(t, "y").unwrap();
        }
        let old = d.observer_take_records(1);
        assert!(old.len() < rounds, "observer 1 hit the limit");
        assert!(old.iter().all(|r| r.old_value.is_some()));
        let plain = d.observer_take_records(2);
        assert_eq!(plain.len(), rounds);
        assert!(plain.iter().all(|r| r.old_value.is_none()));
        let c = d.create_html_element("i", &[]);
        d.append_child(a, c).unwrap();
        assert_eq!(d.observer_take_records(3).len(), 1);
    }

    /// r2-dom-css-5: old values that use up their allowance to the byte
    /// do not starve the node lists of other observers.
    #[test]
    fn old_values_do_not_starve_node_lists() {
        let _serial = HEAVY.lock().unwrap_or_else(|e| e.into_inner());
        let (mut d, a, _, _) = tree();
        d.observer_observe(
            1,
            a,
            ObserveOptions {
                attributes: true,
                attribute_old_value: true,
                ..ObserveOptions::default()
            },
        );
        d.observer_observe(
            3,
            a,
            ObserveOptions {
                child_list: true,
                ..ObserveOptions::default()
            },
        );
        let chunk = "x".repeat(1 << 20);
        // The first write has no old value; each later one holds 1 MiB.
        for _ in 0..=MAX_OBSERVER_BYTES / (1 << 20) {
            d.set_attribute(a, name("k"), chunk.clone());
        }
        let c = d.create_html_element("i", &[]);
        d.append_child(a, c).unwrap();
        assert_eq!(d.observer_take_records(3).len(), 1);
        assert!(!d.observer_take_records(1).is_empty());
    }

    #[test]
    fn many_observers_on_one_node_cost_linear_time_per_mutation() {
        assert_linear(|n| {
            let (mut d, a, _, _) = tree();
            for id in 1..=n as u64 {
                d.observer_observe(
                    id,
                    a,
                    ObserveOptions {
                        attributes: true,
                        ..ObserveOptions::default()
                    },
                );
            }
            for i in 0..4 {
                d.set_attribute(a, name("k"), i.to_string());
            }
            assert_eq!(d.observer_take_records(1).len(), 4);
        });
    }

    #[test]
    fn many_observers_with_transients_cost_linear_time_per_removal() {
        assert_linear(|n| {
            let (mut d, a, b, _) = tree();
            for id in 1..=n as u64 {
                d.observer_observe(id, a, options());
            }
            for _ in 0..3 {
                d.detach(b);
                d.append_child(a, b).unwrap();
            }
            for id in d.observers_begin_notification() {
                d.observer_take_for_notification(id);
            }
        });
    }

    #[test]
    fn reobserving_a_node_does_not_rescan_unrelated_transients() {
        assert_linear(|n| {
            let (mut d, a, _, _) = tree();
            let other = d.create_html_element("section", &[]);
            d.append_child(d.root(), other).unwrap();
            let children: Vec<_> = (0..n)
                .map(|_| {
                    let c = d.create_html_element("i", &[]);
                    d.append_child(a, c).unwrap();
                    c
                })
                .collect();
            d.observer_observe(1, a, options());
            d.observer_observe(1, other, options());
            for c in children {
                d.detach(c);
            }
            for _ in 0..n {
                d.observer_observe(1, other, options());
            }
        });
    }

    #[test]
    fn reobserving_a_node_drops_only_the_transients_derived_from_it() {
        let (mut d, a, b, _) = tree();
        let other = d.create_html_element("section", &[]);
        d.append_child(d.root(), other).unwrap();
        let moved = d.create_html_element("i", &[]);
        d.append_child(other, moved).unwrap();
        d.observer_observe(1, a, options());
        d.observer_observe(1, other, options());
        d.detach(b);
        d.detach(moved);
        d.observer_observe(1, a, options());
        d.set_attribute(b, name("k"), "v".into());
        d.set_attribute(moved, name("k"), "v".into());
        let targets: Vec<_> = d
            .observer_take_records(1)
            .iter()
            .filter(|r| r.kind == RecordKind::Attributes)
            .map(|r| r.target)
            .collect();
        assert_eq!(targets, vec![moved]);
    }
}
