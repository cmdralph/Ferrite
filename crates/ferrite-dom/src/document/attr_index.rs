//! Elements by `id` and `name` attribute value.
//!
//! HTML named access (`document.foo`, `window.foo`, HTML §3.1.6 and
//! §7.2.2.3) asks "which elements have this id or name?" on every property
//! lookup that misses, so it must not walk the tree. This index answers in
//! time proportional to the answer: every element of the arena (connected
//! or not, in any document) is listed under its non-empty `id` and `name`
//! attribute values (null namespace; empty values are never looked up).
//! Callers filter by tree and order the answer themselves.
//!
//! [`Document::set_attribute`] and [`Document::remove_attribute`] keep the
//! index exact. [`Document::element_mut`] hands out the attributes for
//! arbitrary change, so the element it returns leaves the index and becomes
//! *pending*: lookups check it directly, and the next change to the
//! document re-indexes it with whatever values it then has. At most one
//! element is pending at a time.
//!
//! Few elements usually share a value, so each value's elements are a
//! list; once more than [`SET_ABOVE`] share one it becomes a set, so that
//! changing the values of many elements that share one (a reused id, a
//! radio group's name) one by one stays linear overall.

use std::collections::{HashMap, HashSet};

use super::Document;
use crate::atom::{Atom, atoms};
use crate::node::{ElementData, Node, NodeId};

/// Above this many elements, a value's [`Bucket`] is a set.
const SET_ABOVE: usize = 16;

/// The elements listed under one value (each at most once).
#[derive(Clone, Debug)]
enum Bucket {
    List(Vec<NodeId>),
    Set(HashSet<NodeId>),
}

impl Bucket {
    fn insert(&mut self, id: NodeId) {
        match self {
            Bucket::List(list) => {
                list.push(id);
                if list.len() > SET_ABOVE {
                    *self = Bucket::Set(list.drain(..).collect());
                }
            }
            Bucket::Set(set) => {
                set.insert(id);
            }
        }
    }

    fn remove(&mut self, id: NodeId) {
        match self {
            Bucket::List(list) => {
                if let Some(pos) = list.iter().position(|&n| n == id) {
                    list.swap_remove(pos);
                }
            }
            Bucket::Set(set) => {
                set.remove(&id);
            }
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Bucket::List(list) => list.is_empty(),
            Bucket::Set(set) => set.is_empty(),
        }
    }

    fn iter(&self) -> impl Iterator<Item = NodeId> + '_ {
        let (list, set) = match self {
            Bucket::List(list) => (Some(list.iter()), None),
            Bucket::Set(set) => (None, Some(set.iter())),
        };
        list.into_iter()
            .flatten()
            .chain(set.into_iter().flatten())
            .copied()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct AttrIndex {
    ids: HashMap<Box<str>, Bucket>,
    names: HashMap<Box<str>, Bucket>,
    /// The element last handed out by `element_mut`, not in the maps.
    pending: Option<NodeId>,
}

fn add(map: &mut HashMap<Box<str>, Bucket>, value: &str, id: NodeId) {
    if value.is_empty() {
        return;
    }
    match map.get_mut(value) {
        Some(bucket) => bucket.insert(id),
        None => {
            map.insert(value.into(), Bucket::List(vec![id]));
        }
    }
}

fn remove(map: &mut HashMap<Box<str>, Bucket>, value: &str, id: NodeId) {
    let Some(bucket) = map.get_mut(value) else {
        return;
    };
    bucket.remove(id);
    if bucket.is_empty() {
        map.remove(value);
    }
}

impl AttrIndex {
    /// List a new element under its values.
    pub(super) fn add_element(&mut self, id: NodeId, element: &ElementData) {
        if let Some(v) = element.get_attr(&atoms::ID) {
            add(&mut self.ids, v, id);
        }
        if let Some(v) = element.get_attr(&atoms::NAME) {
            add(&mut self.names, v, id);
        }
    }

    /// Take the element out of the index while its attributes are handed
    /// out (see the module docs). The previous pending element must have
    /// been settled.
    pub(super) fn suspect(&mut self, id: NodeId, element: &ElementData) {
        if let Some(v) = element.get_attr(&atoms::ID) {
            remove(&mut self.ids, v, id);
        }
        if let Some(v) = element.get_attr(&atoms::NAME) {
            remove(&mut self.names, v, id);
        }
        self.pending = Some(id);
    }

    /// Record a change of the null-namespace attribute `local` (only `id`
    /// and `name` matter). The element must not be pending.
    pub(super) fn attribute_changed(
        &mut self,
        id: NodeId,
        local: &Atom,
        old: Option<&str>,
        new: Option<&str>,
    ) {
        let map = if *local == atoms::ID {
            &mut self.ids
        } else if *local == atoms::NAME {
            &mut self.names
        } else {
            return;
        };
        if old == new {
            return;
        }
        if let Some(v) = old {
            remove(map, v, id);
        }
        if let Some(v) = new {
            add(map, v, id);
        }
    }
}

impl Document {
    /// Re-index the pending element (see the module docs). Called by every
    /// change that touches the index.
    pub(super) fn settle_attr_index(&mut self) {
        let Some(id) = self.attr_index.pending.take() else {
            return;
        };
        if let Some(e) = self.nodes.get(id.index()).and_then(Node::as_element) {
            self.attr_index.add_element(id, e);
        }
    }

    fn indexed<'a>(
        &'a self,
        list: Option<&'a Bucket>,
        local: &Atom,
        value: &str,
    ) -> impl Iterator<Item = NodeId> + use<'a> {
        let pending = self.attr_index.pending.filter(|&p| {
            !value.is_empty()
                && self
                    .element(p)
                    .and_then(|e| e.get_attr(local))
                    .is_some_and(|v| v == value)
        });
        list.into_iter().flat_map(Bucket::iter).chain(pending)
    }

    /// Every element in the arena (connected or not, any document) whose
    /// `id` attribute is `value`, in no particular order. Empty for the
    /// empty string. Time is proportional to the number of such elements.
    pub fn elements_with_id<'a>(&'a self, value: &str) -> impl Iterator<Item = NodeId> + use<'a> {
        self.indexed(self.attr_index.ids.get(value), &atoms::ID, value)
    }

    /// Every element in the arena whose (null-namespace) `name` attribute
    /// is `value`, in no particular order; as [`Self::elements_with_id`].
    pub fn elements_with_name<'a>(&'a self, value: &str) -> impl Iterator<Item = NodeId> + use<'a> {
        self.indexed(self.attr_index.names.get(value), &atoms::NAME, value)
    }
}

#[cfg(test)]
mod tests {
    use crate::Document;
    use crate::atom::{Atom, atoms};
    use crate::node::{Namespace, NodeId, QualName};

    fn sorted(it: impl Iterator<Item = NodeId>) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = it.collect();
        v.sort_by_key(|n| n.to_u32());
        v
    }

    #[test]
    fn index_follows_set_and_remove() {
        let mut d = Document::new();
        let a = d.create_html_element("div", &[("id", "x"), ("name", "n")]);
        let b = d.create_html_element("img", &[("id", "x")]);
        assert_eq!(sorted(d.elements_with_id("x")), vec![a, b]);
        assert_eq!(sorted(d.elements_with_name("n")), vec![a]);
        assert!(d.elements_with_id("").next().is_none());
        d.set_attribute(b, QualName::attr(atoms::ID), "y".into());
        assert_eq!(sorted(d.elements_with_id("x")), vec![a]);
        assert_eq!(sorted(d.elements_with_id("y")), vec![b]);
        d.remove_attribute(a, &Namespace::None, &atoms::ID);
        assert!(d.elements_with_id("x").next().is_none());
        d.remove_attribute(a, &Namespace::None, &atoms::NAME);
        assert!(d.elements_with_name("n").next().is_none());
        // Namespaced attributes are not ids.
        let xlink = Namespace::from_url("http://www.w3.org/1999/xlink");
        d.set_attribute(a, QualName::new(None, xlink, Atom::from("id")), "z".into());
        assert!(d.elements_with_id("z").next().is_none());
        // An empty id is never listed.
        d.set_attribute(a, QualName::attr(atoms::ID), String::new());
        assert!(d.elements_with_id("").next().is_none());
    }

    #[test]
    fn element_mut_changes_are_seen() {
        let mut d = Document::new();
        let a = d.create_html_element("form", &[("name", "f")]);
        let b = d.create_html_element("form", &[]);
        if let Some(e) = d.element_mut(a) {
            e.set_attr(atoms::NAME, "g");
        }
        // Pending: found through the direct check.
        assert!(d.elements_with_name("f").next().is_none());
        assert_eq!(sorted(d.elements_with_name("g")), vec![a]);
        // Handing out another element settles the first.
        if let Some(e) = d.element_mut(b) {
            e.set_attr(atoms::NAME, "g");
        }
        assert_eq!(sorted(d.elements_with_name("g")), vec![a, b]);
        // Recorded changes settle too, and never list an element twice.
        d.set_attribute(b, QualName::attr(atoms::NAME), "g".into());
        d.set_attribute(a, QualName::attr(atoms::NAME), "h".into());
        assert_eq!(sorted(d.elements_with_name("g")), vec![b]);
        assert_eq!(sorted(d.elements_with_name("h")), vec![a]);
        // Clones are indexed.
        let c = d.clone_node(a, false);
        assert_eq!(sorted(d.elements_with_name("h")), vec![a, c]);
    }

    #[test]
    fn renaming_elements_sharing_a_value_scales_linearly() {
        let mut d = Document::new();
        let els: Vec<NodeId> = (0..100)
            .map(|_| d.create_html_element("div", &[("id", "dup")]))
            .collect();
        assert_eq!(sorted(d.elements_with_id("dup")), els);
        for (i, &e) in els.iter().enumerate() {
            d.set_attribute(e, QualName::attr(atoms::ID), format!("u{i}"));
        }
        assert!(d.elements_with_id("dup").next().is_none());
        assert_eq!(sorted(d.elements_with_id("u42")), vec![els[42]]);
        // Renaming many elements that share an id, in creation order,
        // costs about what renaming as many with distinct ids does (each
        // removal used to scan the rest of the list: quadratic).
        let n = 40_000;
        let rename = |d: &mut Document, ids: &dyn Fn(usize) -> String| {
            let els: Vec<NodeId> = (0..n)
                .map(|i| d.create_html_element("div", &[("id", ids(i).as_str())]))
                .collect();
            let started = std::time::Instant::now();
            for (i, &e) in els.iter().enumerate() {
                d.set_attribute(e, QualName::attr(atoms::ID), format!("v{i}"));
            }
            started.elapsed()
        };
        let distinct = rename(&mut d, &|i| format!("d{i}"));
        let shared = rename(&mut d, &|_| "same".to_string());
        assert!(
            shared < distinct * 4 + std::time::Duration::from_millis(50),
            "distinct: {distinct:?}, shared: {shared:?}"
        );
        assert!(d.elements_with_id("same").next().is_none());
    }

    #[test]
    fn appended_attributes_are_indexed() {
        use crate::node::Attribute;
        let mut d = Document::new();
        let a = d.create_html_element("html", &[("lang", "en")]);
        let b = d.create_html_element("form", &[]);
        // A pending element is settled first.
        if let Some(e) = d.element_mut(b) {
            e.set_attr(atoms::NAME, "f");
        }
        d.append_new_attributes(
            a,
            vec![
                Attribute::new(QualName::attr(atoms::ID), "root"),
                Attribute::new(QualName::attr(atoms::NAME), "f"),
                Attribute::new(QualName::attr(Atom::from("x")), "1"),
            ],
        );
        assert_eq!(sorted(d.elements_with_id("root")), vec![a]);
        assert_eq!(sorted(d.elements_with_name("f")), vec![a, b]);
        assert_eq!(
            d.element(a).and_then(|e| e.get_attr(&atoms::ID)),
            Some("root")
        );
    }
}
