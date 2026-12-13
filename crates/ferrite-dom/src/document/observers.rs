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

/// Bytes of old values (and node lists) one observer's queue may hold
/// before further records are dropped.
pub const MAX_OBSERVER_BYTES: usize = 64 << 20;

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
    pub added: Vec<NodeId>,
    pub removed: Vec<NodeId>,
    pub previous_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub attribute_name: Option<Atom>,
    /// `None`: the null namespace.
    pub attribute_namespace: Option<Namespace>,
    pub old_value: Option<String>,
}

impl ObserverRecord {
    /// Bytes the record holds beyond its fixed size.
    fn weight(&self) -> usize {
        self.old_value.as_ref().map_or(0, String::len)
            + (self.added.len() + self.removed.len()) * size_of::<NodeId>()
    }
}

/// A registered observer (DOM §4.3 "registered observer"); `source` makes
/// it a transient registered observer: the node whose registration it
/// stands in for.
#[derive(Clone, Debug)]
struct Registration {
    observer: ObserverId,
    options: Arc<ObserveOptions>,
    source: Option<NodeId>,
}

/// One observer's queue and the nodes it is registered on.
#[derive(Clone, Debug, Default)]
struct ObserverState {
    /// Nodes with a (non-transient) registration of this observer.
    nodes: Vec<NodeId>,
    /// Nodes holding a transient registration of this observer.
    transient: Vec<NodeId>,
    queue: Vec<ObserverRecord>,
    /// Weight of `queue`.
    bytes: usize,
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
    registrations: HashMap<NodeId, Vec<Registration>>,
    /// In creation order.
    observers: BTreeMap<ObserverId, ObserverState>,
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
        let existing = self.registrations.get_mut(&target).and_then(|list| {
            list.iter_mut()
                .find(|r| r.observer == observer && r.source.is_none())
        });
        if let Some(registered) = existing {
            registered.options = options;
            self.remove_transients(observer, Some(target));
            return;
        }
        self.registrations
            .entry(target)
            .or_default()
            .push(Registration {
                observer,
                options,
                source: None,
            });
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
        for node in state.nodes.iter().chain(&state.transient) {
            self.drop_registrations(*node, |r| r.observer == observer);
        }
    }

    /// DOM §4.3.1 "takeRecords": empty `observer`'s queue and return it.
    pub(crate) fn take_records(&mut self, observer: ObserverId) -> Vec<ObserverRecord> {
        let Some(state) = self.observers.get_mut(&observer) else {
            return Vec::new();
        };
        state.bytes = 0;
        state.full = false;
        std::mem::take(&mut state.queue)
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
        let nodes = std::mem::take(&mut state.transient);
        let mut kept = Vec::new();
        for node in nodes {
            let matches = |r: &Registration| {
                r.observer == observer && r.source.is_some_and(|s| source.is_none_or(|t| t == s))
            };
            self.drop_registrations(node, matches);
            let holds_more = self.registrations.get(&node).is_some_and(|list| {
                list.iter()
                    .any(|r| r.observer == observer && r.source.is_some())
            });
            if holds_more {
                kept.push(node);
            }
        }
        if let Some(state) = self.observers.get_mut(&observer) {
            state.transient = kept;
        }
    }

    /// Remove the registrations of `node` that satisfy `matches`.
    fn drop_registrations(&mut self, node: NodeId, matches: impl Fn(&Registration) -> bool) {
        if let Some(list) = self.registrations.get_mut(&node) {
            list.retain(|r| !matches(r));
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
        let mut added: Vec<Registration> = Vec::new();
        let mut cur = Some(parent);
        while let Some(n) = cur {
            if let Some(list) = self.registrations.get(&n) {
                for r in list.iter().filter(|r| r.options.subtree) {
                    added.push(Registration {
                        observer: r.observer,
                        options: Arc::clone(&r.options),
                        source: Some(r.source.unwrap_or(n)),
                    });
                }
            }
            cur = nodes.get(n.index()).and_then(|node| node.parent);
        }
        if added.is_empty() {
            return;
        }
        for new in added {
            let list = self.registrations.entry(removed).or_default();
            // A node removed and reinserted again and again before the
            // next notification must not pile up identical entries.
            let duplicate = list.iter().any(|r| {
                r.observer == new.observer
                    && r.source == new.source
                    && Arc::ptr_eq(&r.options, &new.options)
            });
            if duplicate {
                continue;
            }
            let observer = new.observer;
            list.push(new);
            if let Some(state) = self.observers.get_mut(&observer)
                && state.transient.last() != Some(&removed)
            {
                state.transient.push(removed);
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
                for r in list {
                    let o = &*r.options;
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
                        f(r.observer, old);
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
    /// or the journal wants it.
    pub(crate) fn queue(&mut self, nodes: &[Node], m: &Mutation) {
        let (kind, target, name) = match m {
            Mutation::ChildList { parent, .. } => (RecordKind::ChildList, *parent, None),
            Mutation::Attribute { element, name, .. } => {
                (RecordKind::Attributes, *element, Some(name))
            }
            Mutation::CharacterData { node, .. } => (RecordKind::CharacterData, *node, None),
        };
        // Observer → whether any of its matching registrations wants the
        // old value.
        let mut interested: Vec<(ObserverId, bool)> = Vec::new();
        self.for_interested(nodes, kind, target, name, |observer, old| match interested
            .iter_mut()
            .find(|(o, _)| *o == observer)
        {
            Some(entry) => entry.1 |= old,
            None => interested.push((observer, old)),
        });
        if interested.is_empty() {
            return;
        }
        for (observer, old) in interested {
            let record = match m {
                Mutation::ChildList {
                    parent,
                    added,
                    removed,
                    prev,
                    next,
                } => ObserverRecord {
                    kind,
                    target: *parent,
                    added: added.clone(),
                    removed: removed.clone(),
                    previous_sibling: *prev,
                    next_sibling: *next,
                    attribute_name: None,
                    attribute_namespace: None,
                    old_value: None,
                },
                Mutation::Attribute {
                    element,
                    name,
                    old: old_value,
                } => ObserverRecord {
                    kind,
                    target: *element,
                    added: Vec::new(),
                    removed: Vec::new(),
                    previous_sibling: None,
                    next_sibling: None,
                    attribute_name: Some(name.local.clone()),
                    attribute_namespace: (name.ns != Namespace::None).then(|| name.ns.clone()),
                    old_value: if old { old_value.clone() } else { None },
                },
                Mutation::CharacterData {
                    node,
                    old: old_value,
                } => ObserverRecord {
                    kind,
                    target: *node,
                    added: Vec::new(),
                    removed: Vec::new(),
                    previous_sibling: None,
                    next_sibling: None,
                    attribute_name: None,
                    attribute_namespace: None,
                    old_value: old.then(|| old_value.clone()),
                },
            };
            let Some(state) = self.observers.get_mut(&observer) else {
                continue;
            };
            let weight = record.weight();
            if state.queue.len() >= MAX_OBSERVER_RECORDS
                || state.bytes.saturating_add(weight) > MAX_OBSERVER_BYTES
            {
                if !state.full {
                    state.full = true;
                    self.overflow_note = true;
                }
                continue;
            }
            state.bytes += weight;
            state.queue.push(record);
        }
        self.request_schedule();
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
            .map(|r| (r.kind, r.target, r.old_value.clone()))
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
        let (mut d, a, _, t) = tree();
        d.observer_observe(1, a, options());
        let chunk = "x".repeat(1 << 20);
        for _ in 0..80 {
            d.append_data(t, &chunk).unwrap();
        }
        let kept = d.observer_take_records(1);
        let bytes: usize = kept
            .iter()
            .map(|r| r.old_value.as_ref().map_or(0, String::len))
            .sum();
        assert!(bytes <= MAX_OBSERVER_BYTES && kept.len() < 80);
        assert!(d.take_observer_events().overflow);
    }
}
