//! Collections: `NodeList`, `HTMLCollection` (DOM §4.2.10), `DOMTokenList`
//! (DOM §7.1) and `DOMStringMap` (HTML §3.2.6.6 `dataset`), as WebIDL
//! legacy platform objects with indexed and named properties (§3.9).
//!
//! Other areas get collections only through the constructors below, which
//! cache live collections so that `el.children === el.children` and
//! `el.classList === el.classList` hold.

use ferrite_dom::{Document, NodeId};
use ferrite_script::{ErrorKind, Object, Realm, Throw};

/// The members of a fixed HTML collection (`document.images`,
/// `table.rows`, …), in collection order, for `root`.
pub(crate) type ComputeMembers = fn(&Document, NodeId) -> Vec<NodeId>;

/// What a live `HTMLCollection` contains (DOM §4.2.10.2).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Filter<'a> {
    /// `ParentNode.children`: the element children of the root.
    Children,
    /// `getElementsByTagName(qualifiedName)` (DOM §4.4 "list of elements
    /// with qualified name").
    TagName(&'a str),
    /// `getElementsByTagNameNS(namespace, localName)`.
    TagNameNs(Option<&'a str>, &'a str),
    /// `getElementsByClassName(classNames)`.
    ClassNames(&'a str),
    /// A collection an HTML interface defines; `name` identifies it (one
    /// collection object per root and name).
    Custom {
        name: &'static str,
        compute: ComputeMembers,
    },
}

/// A static `NodeList` of `nodes` (`querySelectorAll`).
pub(crate) fn static_node_list(realm: &mut dyn Realm, nodes: Vec<NodeId>) -> Result<Object, Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-A before merge.
    let _ = nodes;
    Err(realm.new_error(ErrorKind::TypeError, "NodeList is not implemented"))
}

/// The live `HTMLCollection` of `filter` rooted at `root`, created on
/// first use and cached per (root, filter).
pub(crate) fn html_collection(
    realm: &mut dyn Realm,
    root: NodeId,
    filter: Filter<'_>,
) -> Result<Object, Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-A before merge.
    let _ = (root, filter);
    Err(realm.new_error(ErrorKind::TypeError, "HTMLCollection is not implemented"))
}

/// The `DOMTokenList` for `element`'s `attribute` (`classList`, `relList`,
/// …), cached per (element, attribute). `supported`: the attribute's
/// supported tokens (DOM §7.1 "supported tokens"; `supports()` throws a
/// TypeError when `None`).
pub(crate) fn token_list(
    realm: &mut dyn Realm,
    element: NodeId,
    attribute: &'static str,
    supported: Option<&'static [&'static str]>,
) -> Result<Object, Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-A before merge.
    let _ = (element, attribute, supported);
    Err(realm.new_error(ErrorKind::TypeError, "DOMTokenList is not implemented"))
}

/// `element.dataset`: its `DOMStringMap`, cached per element.
pub(crate) fn dataset(realm: &mut dyn Realm, element: NodeId) -> Result<Object, Throw> {
    // CONTRACT STUB (M4 pass 2): replaced by worker P2-A before merge.
    let _ = element;
    Err(realm.new_error(ErrorKind::TypeError, "DOMStringMap is not implemented"))
}

pub(crate) fn install(_realm: &mut dyn Realm) -> Result<(), Throw> {
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct CollectionsState {}
