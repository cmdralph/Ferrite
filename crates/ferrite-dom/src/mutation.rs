//! The mutation journal: a record of every tree, attribute and character
//! data change, kept while recording is on ([`Document::set_recording`]).
//!
//! Two consumers drain it ([`Document::take_mutations`]): the engine, which
//! turns records into incremental style invalidation and resource discovery
//! (a script inserting a `<link rel=stylesheet>` or changing an `<img src>`),
//! and `MutationObserver` (DOM §4.3), which needs the same facts in the
//! shape of DOM §4.3.2 "queue a mutation record".
//!
//! The primitive mutations ([`Document::insert_before`],
//! [`Document::detach`], text insertion, [`Document::set_attribute`], …)
//! record one entry each. The spec-level algorithms that move several nodes
//! at once record one combined [`Mutation::ChildList`], as DOM §4.2.3 does.
//! Consecutive character data changes to the same node (the parser appending
//! text run by run) coalesce into one record that keeps the oldest value, so
//! parsing a large text node stays linear.
//!
//! The journal is bounded: past [`MAX_JOURNAL`] records, or past
//! [`MAX_JOURNAL_BYTES`] of old values, it stops recording and reports
//! [`Mutations::overflowed`]; consumers then treat the whole document as
//! changed. Callers ask [`Journal::accepts`] (or
//! [`Journal::wants_character_data`]) before copying an old value, so a
//! script that keeps growing a large text node or attribute costs no
//! copies once the journal has given up or would coalesce the record.

use crate::document::Document;
use crate::document::observers::RecordKind;
use crate::node::{NodeData, NodeId, QualName};

/// Records kept between drains before the journal gives up and reports
/// overflow.
pub const MAX_JOURNAL: usize = 1 << 20;

/// Bytes of old values (character data, attribute values) kept between
/// drains before the journal gives up and reports overflow.
pub const MAX_JOURNAL_BYTES: usize = 64 << 20;

/// One change to the document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mutation {
    /// Children of `parent` were added and/or removed (DOM "childList").
    /// `prev`/`next` are the siblings around the change at the time it
    /// happened.
    ChildList {
        parent: NodeId,
        added: Vec<NodeId>,
        removed: Vec<NodeId>,
        prev: Option<NodeId>,
        next: Option<NodeId>,
    },
    /// An attribute of `element` was set, changed or removed. `old` is the
    /// previous value (`None`: the attribute was absent).
    Attribute {
        element: NodeId,
        name: QualName,
        old: Option<String>,
    },
    /// The data of a Text, Comment or ProcessingInstruction node changed.
    CharacterData { node: NodeId, old: String },
}

/// What [`Document::take_mutations`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mutations {
    pub records: Vec<Mutation>,
    /// More than [`MAX_JOURNAL`] records accumulated since the last drain
    /// and the rest were dropped: treat everything as changed.
    pub overflowed: bool,
}

/// Journal state stored in the [`Document`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Journal {
    pub(crate) recording: bool,
    pub(crate) records: Vec<Mutation>,
    pub(crate) overflowed: bool,
    /// Old-value bytes held by `records`.
    pub(crate) bytes: usize,
}

impl Journal {
    /// Whether a record pushed now would be kept (recording, and not
    /// overflowed). Check before copying an old value.
    pub(crate) fn accepts(&self) -> bool {
        self.recording && !self.overflowed
    }

    /// Whether [`Journal::push`] would keep a CharacterData record for
    /// `node` (it coalesces into a preceding record for the same node).
    pub(crate) fn wants_character_data(&self, node: NodeId) -> bool {
        self.accepts()
            && !matches!(
                self.records.last(),
                Some(Mutation::CharacterData { node: last, .. }) if *last == node
            )
    }

    pub(crate) fn push(&mut self, m: Mutation) {
        if let Mutation::CharacterData { node, .. } = &m
            && !self.wants_character_data(*node)
        {
            return;
        }
        self.push_exact(m);
    }

    /// Append without coalescing, for the spec-level CharacterData
    /// algorithms (DOM §4.10 "replace data" queues one record per call).
    pub(crate) fn push_exact(&mut self, m: Mutation) {
        if !self.accepts() {
            return;
        }
        let bytes = match &m {
            Mutation::ChildList { .. } => 0,
            Mutation::Attribute { old, .. } => old.as_ref().map_or(0, String::len),
            Mutation::CharacterData { old, .. } => old.len(),
        };
        if self.records.len() >= MAX_JOURNAL || self.bytes + bytes > MAX_JOURNAL_BYTES {
            self.overflowed = true;
            self.records = Vec::new();
            self.bytes = 0;
            return;
        }
        self.bytes += bytes;
        self.records.push(m);
    }

    fn clear(&mut self) {
        self.records = Vec::new();
        self.bytes = 0;
        self.overflowed = false;
    }
}

impl Document {
    /// Start or stop recording mutations. Stopping discards what was
    /// recorded.
    pub fn set_recording(&mut self, on: bool) {
        self.journal.recording = on;
        if !on {
            self.journal.clear();
        }
    }

    pub fn is_recording(&self) -> bool {
        self.journal.recording
    }

    /// Whether records are waiting to be drained.
    pub fn has_mutations(&self) -> bool {
        !self.journal.records.is_empty() || self.journal.overflowed
    }

    /// Drain the journal (recording stays on).
    pub fn take_mutations(&mut self) -> Mutations {
        let mutations = Mutations {
            records: std::mem::take(&mut self.journal.records),
            overflowed: self.journal.overflowed,
        };
        self.journal.clear();
        mutations
    }

    /// Whether a record made now would reach the journal or a
    /// `MutationObserver` queue. Check before building a record.
    #[inline]
    pub(crate) fn wants_records(&self) -> bool {
        self.journal.accepts() || self.observers.queuing()
    }

    /// Record a change (DOM §4.3.2 "queue a mutation record"): append it
    /// to the queue of every interested `MutationObserver`, and to the
    /// journal (no-op while not recording; consecutive CharacterData
    /// records for one node coalesce there). For the mutation algorithms
    /// layered on the primitives, which record combined records
    /// themselves.
    pub fn record(&mut self, m: Mutation) {
        self.queue_for_observers(&m);
        self.journal.push(m);
    }

    /// [`Document::record`] without coalescing a CharacterData record into
    /// a preceding one for the same node in the journal.
    pub(crate) fn record_exact(&mut self, m: Mutation) {
        self.queue_for_observers(&m);
        self.journal.push_exact(m);
    }

    /// Record that attribute `name` of `element` changed from `old` (`None`:
    /// it was absent). The old value is copied only if the journal or an
    /// interested observer wants it.
    pub(crate) fn record_attribute(&mut self, element: NodeId, name: QualName, old: Option<&str>) {
        let journal = self.journal.accepts();
        let interest = self.observer_interest(RecordKind::Attributes, element, Some(&name));
        if !(journal || interest.any) {
            return;
        }
        let old = if journal || interest.old_value {
            old.map(str::to_owned)
        } else {
            None
        };
        self.record(Mutation::Attribute { element, name, old });
    }

    /// Record that the data of `node` is about to change, copying the old
    /// data only if the journal (which coalesces unless `exact`) or an
    /// interested observer wants it.
    pub(crate) fn record_character_data(&mut self, node: NodeId, exact: bool) {
        let journal = if exact {
            self.journal.accepts()
        } else {
            self.journal.wants_character_data(node)
        };
        let interest = self.observer_interest(RecordKind::CharacterData, node, None);
        if !(journal || interest.any) {
            return;
        }
        let Some(data) = self.character_data(node) else {
            return;
        };
        let old = if journal || interest.old_value {
            data.to_owned()
        } else {
            String::new()
        };
        let m = Mutation::CharacterData { node, old };
        if exact {
            self.record_exact(m);
        } else {
            self.record(m);
        }
    }

    /// Run `f` with recording suspended (DOM's "suppress observers flag":
    /// neither the journal nor `MutationObserver`s see the changes), for
    /// algorithms that record one combined record for several primitive
    /// steps. Transient registered observers are still added by removals
    /// (DOM §4.2.3 "remove" step 15).
    pub fn without_recording<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        let was = std::mem::replace(&mut self.journal.recording, false);
        let was_suppressed = std::mem::replace(&mut self.observers.suppressed, true);
        let r = f(self);
        self.journal.recording = was;
        self.observers.suppressed = was_suppressed;
        r
    }

    /// Current character data of a Text/Comment/PI node, for old values.
    pub(crate) fn character_data(&self, id: NodeId) -> Option<&str> {
        match &self.get(id)?.data {
            NodeData::Text(t) | NodeData::Comment(t) => Some(t),
            NodeData::ProcessingInstruction { data, .. } => Some(data),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_values_are_bounded_and_not_copied_after_overflow() {
        let mut d = Document::new();
        let root = d.root();
        let p = d.create_html_element("p", &[]);
        d.append_child(root, p).unwrap();
        let t = d.append_text(p, "").unwrap();
        let small = d.create_text("s");
        d.append_child(p, small).unwrap();
        d.set_recording(true);
        // Each appendData records the whole previous value: 1 + 2 + … + 12
        // MiB passes the 64 MiB bound.
        let chunk = "x".repeat(1 << 20);
        for _ in 0..12 {
            d.append_data(t, &chunk).unwrap();
        }
        assert!(d.journal.overflowed && d.journal.bytes == 0);
        let m = d.take_mutations();
        assert!(m.overflowed, "64 MiB of old values overflow the journal");
        assert!(m.records.is_empty());
        d.append_data(small, "y").unwrap();
        assert_eq!(d.take_mutations().records.len(), 1, "recording resumes");
    }
    use crate::atom::Atom;
    use crate::node::Namespace;

    #[test]
    fn primitives_record_while_recording() {
        let mut d = Document::new();
        let root = d.root();
        let a = d.create_html_element("div", &[]);
        d.append_child(root, a).unwrap();
        assert!(!d.has_mutations(), "nothing recorded while off");

        d.set_recording(true);
        let b = d.create_html_element("p", &[]);
        d.append_child(a, b).unwrap();
        let t = d.append_text(b, "x").unwrap();
        d.append_text(b, "y").unwrap();
        d.append_text(b, "z").unwrap();
        d.set_attribute(b, QualName::attr(Atom::from("title")), "t".into());
        d.remove_attribute(b, &Namespace::None, &Atom::from("title"));
        d.detach(b);
        let m = d.take_mutations();
        assert!(!m.overflowed);
        assert_eq!(
            m.records,
            vec![
                Mutation::ChildList {
                    parent: a,
                    added: vec![b],
                    removed: vec![],
                    prev: None,
                    next: None
                },
                Mutation::ChildList {
                    parent: b,
                    added: vec![t],
                    removed: vec![],
                    prev: None,
                    next: None
                },
                // Two appends to the same text node coalesce.
                Mutation::CharacterData {
                    node: t,
                    old: "x".into()
                },
                Mutation::Attribute {
                    element: b,
                    name: QualName::attr(Atom::from("title")),
                    old: None
                },
                Mutation::Attribute {
                    element: b,
                    name: QualName::attr(Atom::from("title")),
                    old: Some("t".into())
                },
                Mutation::ChildList {
                    parent: a,
                    added: vec![],
                    removed: vec![b],
                    prev: None,
                    next: None
                },
            ]
        );
        assert_eq!(d.text(t), Some("xyz"));
    }

    #[test]
    fn replace_all_records_one_record() {
        let mut d = Document::new();
        let root = d.root();
        let a = d.create_html_element("div", &[]);
        d.append_child(root, a).unwrap();
        let x = d.append_text(a, "x").unwrap();
        d.set_recording(true);
        d.replace_all_with_text(a, "y");
        let m = d.take_mutations();
        assert_eq!(m.records.len(), 1);
        let Mutation::ChildList { removed, added, .. } = &m.records[0] else {
            panic!("expected a childList record");
        };
        assert_eq!(removed, &vec![x]);
        assert_eq!(added.len(), 1);
    }
}
