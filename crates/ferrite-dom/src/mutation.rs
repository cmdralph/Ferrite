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
//! The journal is bounded: past [`MAX_JOURNAL`] records it stops recording
//! and reports [`Mutations::overflowed`]; consumers then treat the whole
//! document as changed.

use crate::document::Document;
use crate::node::{NodeData, NodeId, QualName};

/// Records kept between drains before the journal gives up and reports
/// overflow.
pub const MAX_JOURNAL: usize = 1 << 20;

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
}

impl Journal {
    pub(crate) fn push(&mut self, m: Mutation) {
        if !self.recording || self.overflowed {
            return;
        }
        if let Mutation::CharacterData { node, .. } = &m
            && let Some(Mutation::CharacterData { node: last, .. }) = self.records.last()
            && last == node
        {
            return;
        }
        self.push_exact(m);
    }

    /// Append without coalescing, for the spec-level CharacterData
    /// algorithms (DOM §4.10 "replace data" queues one record per call).
    pub(crate) fn push_exact(&mut self, m: Mutation) {
        if !self.recording || self.overflowed {
            return;
        }
        if self.records.len() >= MAX_JOURNAL {
            self.overflowed = true;
            self.records.clear();
            return;
        }
        self.records.push(m);
    }
}

impl Document {
    /// Start or stop recording mutations. Stopping discards what was
    /// recorded.
    pub fn set_recording(&mut self, on: bool) {
        self.journal.recording = on;
        if !on {
            self.journal.records.clear();
            self.journal.overflowed = false;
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
        Mutations {
            records: std::mem::take(&mut self.journal.records),
            overflowed: std::mem::replace(&mut self.journal.overflowed, false),
        }
    }

    /// Append a record (no-op while not recording). For the mutation
    /// algorithms layered on the primitives, which record combined
    /// records themselves.
    pub fn record(&mut self, m: Mutation) {
        self.journal.push(m);
    }

    /// Append a record without coalescing it into a preceding
    /// CharacterData record for the same node (no-op while not recording).
    pub(crate) fn record_exact(&mut self, m: Mutation) {
        self.journal.push_exact(m);
    }

    /// Run `f` with recording suspended (DOM's "suppress observers flag"),
    /// for algorithms that record one combined record for several
    /// primitive steps.
    pub fn without_recording<R>(&mut self, f: impl FnOnce(&mut Document) -> R) -> R {
        let was = std::mem::replace(&mut self.journal.recording, false);
        let r = f(self);
        self.journal.recording = was;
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
