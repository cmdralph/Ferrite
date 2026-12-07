//! Element filters behind live collections (DOM §4.2.10, §4.4 "list of elements with …").
//!
//! Each filter returns the matching descendants (exclusive) of a root in
//! tree order, walking iteratively. A live `HTMLCollection` keeps a
//! [`LiveList`] and recomputes only when the document changed in a way the
//! filter can see: the root's child list ([`Document::children_changed`])
//! or the [`ChangeStamps`](crate::ChangeStamps) of the root's node
//! document that the filter reads ([`Document::changes`]).
//!
//! "Is an HTML document" and the quirks-mode checks look at the root's node
//! document, so collections over a document script created follow its
//! type.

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
    if doc.kind_of(root) == DocumentKind::Html {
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
    let quirks = doc.quirks_mode_of(root) == QuirksMode::Quirks;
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
/// document's [`Document::generation`] (or the key given to
/// [`Self::get_keyed`]) is unchanged. The owner must use one `LiveList`
/// per (document, filter) pair.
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
        self.get_keyed(doc.generation(), doc, compute)
    }

    /// The current list, recomputed with `compute` only when `key` differs
    /// from the key of the last computation. `key` must change whenever
    /// the result can: [`Document::children_changed`] of the root for its
    /// child list, the [`Document::changes`] of the root's node document
    /// that the filter reads (`tree` for tag names; `tree` and `class` for
    /// class names; …), or [`Document::generation`].
    pub fn get_keyed(
        &mut self,
        key: u64,
        doc: &Document,
        compute: impl FnOnce(&Document) -> Vec<NodeId>,
    ) -> &[NodeId] {
        let stale = !matches!(&self.cache, Some((k, _)) if *k == key);
        if stale {
            self.cache = Some((key, compute(doc)));
        }
        self.cache.as_ref().map_or(&[], |(_, v)| v.as_slice())
    }

    /// Drop the cached list.
    pub fn invalidate(&mut self) {
        self.cache = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::DocumentInfo;

    #[test]
    fn tag_names_follow_the_roots_document() {
        let mut d = Document::new();
        let xml = d.create_document(DocumentInfo {
            kind: DocumentKind::Xml,
            ..DocumentInfo::default()
        });
        let root = d.create_html_element("div", &[]);
        let span = d.create_html_element("span", &[]);
        d.append_child(root, span).unwrap();
        // HTML document: the name is lowercased for HTML elements.
        assert_eq!(elements_by_tag_name(&d, root, "SPAN"), vec![span]);
        d.append_child(xml, root).unwrap();
        assert!(elements_by_tag_name(&d, root, "SPAN").is_empty());
        assert_eq!(elements_by_tag_name(&d, root, "span"), vec![span]);
    }

    #[test]
    fn keyed_lists_recompute_only_on_key_change() {
        let mut d = Document::new();
        let root = d.create_html_element("div", &[]);
        let a = d.create_html_element("a", &[]);
        d.append_child(root, a).unwrap();
        let mut list = LiveList::new();
        let mut computed = 0;
        let mut get = |d: &Document, list: &mut LiveList| {
            list.get_keyed(d.tree_generation(), d, |d| {
                computed += 1;
                elements_by_tag_name(d, root, "a")
            })
            .to_vec()
        };
        assert_eq!(get(&d, &mut list), vec![a]);
        d.set_attribute(a, crate::node::QualName::attr(Atom::from("x")), "1".into());
        assert_eq!(get(&d, &mut list), vec![a]);
        let b = d.create_html_element("a", &[]);
        d.append_child(root, b).unwrap();
        assert_eq!(get(&d, &mut list), vec![a, b]);
        drop(get);
        assert_eq!(computed, 2);
    }
}
