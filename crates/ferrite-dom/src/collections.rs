//! Element filters behind live collections (DOM §4.2.10, §4.4 "list of elements with …").
//!
//! Each filter returns the matching descendants (exclusive) of a root in
//! tree order, walking iteratively. A live `HTMLCollection` keeps a
//! [`LiveList`] and recomputes only when [`Document::generation`] moved.

use crate::atom::Atom;
use crate::document::{Document, DocumentKind};
use crate::node::{ElementData, Namespace, NodeId, QuirksMode};
use crate::tokens::parse_ordered_set;

/// Descendant elements of `root` (exclusive) in tree order for which `f`
/// holds.
fn filter_descendants(
    doc: &Document,
    root: NodeId,
    mut f: impl FnMut(&ElementData) -> bool,
) -> Vec<NodeId> {
    doc.descendants(root)
        .skip(1)
        .filter(|&n| doc.element(n).is_some_and(&mut f))
        .collect()
}

/// Whether `e`'s qualified name (`prefix:local` or `local`) is `q`.
fn qualified_is(e: &ElementData, q: &str) -> bool {
    crate::names::qualified_name_is(&e.name, q)
}

/// DOM §4.4 "list of elements with qualified name `qualified`" for `root`
/// (`getElementsByTagName()`): `*` matches every element; in an HTML
/// document, HTML-namespace elements match the ASCII-lowercased name and
/// others the exact name; in an XML document every element matches the
/// exact name.
pub fn elements_by_tag_name(doc: &Document, root: NodeId, qualified: &str) -> Vec<NodeId> {
    if qualified == "*" {
        return filter_descendants(doc, root, |_| true);
    }
    if doc.kind == DocumentKind::Html {
        let lower = qualified.to_ascii_lowercase();
        return filter_descendants(doc, root, |e| {
            if e.name.ns == Namespace::Html {
                qualified_is(e, &lower)
            } else {
                qualified_is(e, qualified)
            }
        });
    }
    filter_descendants(doc, root, |e| qualified_is(e, qualified))
}

/// DOM §4.4 "list of elements with namespace `namespace` and local name
/// `local`" (`getElementsByTagNameNS()`): `*` is a wildcard for either;
/// an empty namespace is null.
pub fn elements_by_tag_name_ns(
    doc: &Document,
    root: NodeId,
    namespace: Option<&str>,
    local: &str,
) -> Vec<NodeId> {
    let namespace = namespace.unwrap_or("");
    let any_ns = namespace == "*";
    let any_local = local == "*";
    let ns = Namespace::from_url(if any_ns { "" } else { namespace });
    filter_descendants(doc, root, |e| {
        (any_ns || e.name.ns == ns) && (any_local || e.name.local.as_str() == local)
    })
}

/// DOM §4.4 "list of elements with class names `names`"
/// (`getElementsByClassName()`): elements having every class of the
/// ordered set parsed from `names` (none when it is empty); ASCII
/// case-insensitive in quirks mode.
pub fn elements_by_class_name(doc: &Document, root: NodeId, names: &str) -> Vec<NodeId> {
    let classes: Vec<&str> = parse_ordered_set(names);
    if classes.is_empty() {
        return Vec::new();
    }
    let quirks = doc.quirks_mode() == QuirksMode::Quirks;
    if quirks {
        return filter_descendants(doc, root, |e| {
            classes
                .iter()
                .all(|c| e.classes.iter().any(|have| have.eq_ignore_ascii_case(c)))
        });
    }
    let atoms: Vec<Atom> = classes.into_iter().map(Atom::from).collect();
    filter_descendants(doc, root, |e| atoms.iter().all(|c| e.has_class(c)))
}

/// HTML §3.1.5 `getElementsByName(elementName)`: HTML elements whose
/// `name` attribute is exactly `name`.
pub fn elements_by_name(doc: &Document, root: NodeId, name: &str) -> Vec<NodeId> {
    filter_descendants(doc, root, |e| {
        e.name.ns == Namespace::Html && e.get_attr(&crate::atom::atoms::NAME) == Some(name)
    })
}

/// A cached filter result for a live collection: valid while the
/// document's [`Document::generation`] is unchanged. The owner must use
/// one `LiveList` per (document, filter) pair.
#[derive(Clone, Debug, Default)]
pub struct LiveList {
    cache: Option<(u64, Vec<NodeId>)>,
}

impl LiveList {
    pub fn new() -> Self {
        Self::default()
    }

    /// The current list, recomputed with `compute` only when the document
    /// changed since the last call.
    pub fn get(
        &mut self,
        doc: &Document,
        compute: impl FnOnce(&Document) -> Vec<NodeId>,
    ) -> &[NodeId] {
        let generation = doc.generation();
        let stale = !matches!(&self.cache, Some((g, _)) if *g == generation);
        if stale {
            self.cache = Some((generation, compute(doc)));
        }
        self.cache.as_ref().map_or(&[], |(_, v)| v.as_slice())
    }

    /// Drop the cached list.
    pub fn invalidate(&mut self) {
        self.cache = None;
    }
}
