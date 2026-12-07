//! Collections: `NodeList`, `HTMLCollection` (DOM §4.2.10), `DOMTokenList`
//! (DOM §7.1) and `DOMStringMap` (HTML §3.2.6.6 `dataset`), as WebIDL
//! legacy platform objects with indexed and named properties (§3.9).
//!
//! Other areas get collections only through the constructors below, which
//! cache live collections so that `el.children === el.children` and
//! `el.classList === el.classList` hold.
//!
//! A live collection keeps its root and what it filters ([`Source`]) and
//! recomputes its members only when something changed that the filter
//! can see ([`Members::key`]): `childNodes` and `children` follow their
//! root's child list ([`Document::children_changed`]); the filters over a
//! subtree follow the [`ChangeStamps`] of the root's node document that
//! they read (its tree, plus the `class`, `name` or `id` attributes, or
//! any element change for the HTML interfaces' filters). So changes in
//! other documents, and attribute changes a filter does not read, keep
//! the members cached (DOM §4.2.10: a live collection reflects every
//! change; one that cannot change membership needs no recomputation).
//! Caches are per node (like the node wrappers themselves) or bounded
//! ([`Bounded`]) when keyed by a string script chose.
//!
//! Layout: [`node_list`], [`html_collection`], [`token_list`] and
//! [`string_map`] hold one interface each.

mod html_collection;
mod node_list;
mod string_map;
mod token_list;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

use ferrite_dom::collections::{
    LiveList, elements_by_class_name, elements_by_name, elements_by_tag_name,
    elements_by_tag_name_ns,
};
use ferrite_dom::{ChangeStamps, Document, NodeId};
use ferrite_script::{HostData, LegacyHooks, Object, Realm, Throw, Value};

use super::{host, node};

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
    /// `getElementsByTagNameNS(namespace, localName)`; the empty
    /// namespace is null (DOM §4.4).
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

/// Whose named-access rules a named collection follows (the collection a
/// named property returns when several elements share the name).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum NamedScope {
    /// HTML §3.1.6 "named access on the Document object".
    Document,
    /// HTML §7.2.2.3 "named access on the Window object".
    Window,
}

/// The longest string key a collection is cached under; collections for
/// longer keys are still correct, just not shared between calls (the DOM
/// only says the same object "may" be returned).
const MAX_CACHED_KEY: usize = 256;
/// How many `getElementsBy*` collections are kept for reuse.
const QUERY_CACHE: usize = 128;
/// How many named-access collections are kept for reuse.
const NAMED_CACHE: usize = 64;

/// Where a collection's members come from.
#[derive(Clone, Debug)]
enum Source {
    /// A static list (`querySelectorAll`).
    Static(Vec<NodeId>),
    /// `childNodes`: every child of the root.
    ChildNodes,
    /// `children`: the element children of the root.
    Children,
    TagName(Box<str>),
    TagNameNs(Option<Box<str>>, Box<str>),
    ClassNames(Box<str>),
    Custom(ComputeMembers),
    /// `getElementsByName()` (HTML §3.1.5).
    ByName(Box<str>),
    /// The elements a named property of a Document or Window stands for.
    Named(NamedScope, Box<str>),
}

/// A collection's root, filter and cached member list.
struct Members {
    /// `None` for static lists.
    root: Option<NodeId>,
    source: Source,
    cache: RefCell<LiveList>,
}

impl Members {
    /// A live collection of `source` rooted at `root`.
    fn new(root: NodeId, source: Source) -> Self {
        Self {
            root: Some(root),
            source,
            cache: RefCell::new(LiveList::new()),
        }
    }

    /// A static list of `nodes`.
    fn fixed(nodes: Vec<NodeId>) -> Self {
        Self {
            root: None,
            source: Source::Static(nodes),
            cache: RefCell::new(LiveList::new()),
        }
    }

    /// The cache key that changes whenever the members can: a
    /// generation stamp of the latest change the source can see (stamps
    /// only grow, so a later change gives a larger key).
    fn key(&self, doc: &Document) -> u64 {
        let Some(root) = self.root.filter(|&r| doc.get(r).is_some()) else {
            return 0;
        };
        let changes = || doc.changes(doc.node_document(root));
        let ChangeStamps {
            tree,
            elements,
            class,
            id,
            name,
        } = match self.source {
            Source::Static(_) => return 0,
            Source::ChildNodes | Source::Children => return doc.children_changed(root),
            _ => changes(),
        };
        match self.source {
            Source::TagName(_) | Source::TagNameNs(..) => tree,
            Source::ClassNames(_) => tree.max(class),
            Source::ByName(_) => tree.max(name),
            Source::Named(..) => tree.max(id).max(name),
            _ => tree.max(elements),
        }
    }

    /// The latest change to an `id` or `name` attribute in the root's
    /// node document: what the members' names depend on, besides the
    /// members themselves.
    fn names_key(&self, doc: &Document) -> u64 {
        let Some(root) = self.root.filter(|&r| doc.get(r).is_some()) else {
            return 0;
        };
        let changes = doc.changes(doc.node_document(root));
        changes.id.max(changes.name)
    }

    fn compute(&self, doc: &Document) -> Vec<NodeId> {
        let Some(root) = self.root.filter(|&r| doc.get(r).is_some()) else {
            return Vec::new();
        };
        match &self.source {
            Source::Static(nodes) => nodes.clone(),
            Source::ChildNodes => doc.children(root).collect(),
            Source::Children => doc.element_children(root).collect(),
            Source::TagName(q) => elements_by_tag_name(doc, root, q),
            Source::TagNameNs(ns, local) => {
                elements_by_tag_name_ns(doc, root, ns.as_deref(), local)
            }
            Source::ClassNames(names) => elements_by_class_name(doc, root, names),
            Source::Custom(compute) => compute(doc, root),
            Source::ByName(name) => elements_by_name(doc, root, name),
            Source::Named(scope, name) => node::named_elements(doc, root, *scope, name),
        }
    }

    /// Run `f` on the current members.
    fn with<R>(&self, doc: &Document, f: impl FnOnce(&[NodeId]) -> R) -> R {
        if let Source::Static(nodes) = &self.source {
            return f(nodes);
        }
        let key = self.key(doc);
        let mut cache = self.cache.borrow_mut();
        f(cache.get_keyed(key, doc, |doc| self.compute(doc)))
    }

    fn len(&self, doc: &Document) -> u32 {
        self.with(doc, |m| u32::try_from(m.len()).unwrap_or(u32::MAX))
    }

    fn get(&self, doc: &Document, index: u32) -> Option<NodeId> {
        let index = usize::try_from(index).ok()?;
        self.with(doc, |m| m.get(index).copied())
    }
}

/// A key that changes whenever `element`'s attribute list may have: its
/// node document and the latest tree or element change there
/// ([`ChangeStamps`]). Moving the element to another document and back
/// is a tree change of the document it returns to. For caches over one
/// element's attributes (the named properties of `dataset` and
/// `attributes`, which `Object.keys()` looks up one by one).
pub(crate) fn attributes_key(doc: &Document, element: NodeId) -> (NodeId, u64) {
    let document = doc.node_document(element);
    let changes = doc.changes(document);
    (document, changes.tree.max(changes.elements))
}

/// A map that forgets its oldest entry beyond `cap` entries.
struct Bounded<K, V> {
    cap: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Clone + Eq + Hash, V: Clone> Bounded<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &K) -> Option<V> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.insert(key.clone(), value).is_some() {
            return;
        }
        self.order.push_back(key);
        while self.order.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

/// A named-access collection's key: (document, scope, name).
type NamedKey = (NodeId, NamedScope, Box<str>);

/// The string-keyed collections of a root.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum QueryKey {
    TagName(Box<str>),
    TagNameNs(Option<Box<str>>, Box<str>),
    ClassNames(Box<str>),
}

impl QueryKey {
    /// The length of the strings in the key.
    fn len(&self) -> usize {
        match self {
            QueryKey::TagName(s) | QueryKey::ClassNames(s) => s.len(),
            QueryKey::TagNameNs(ns, local) => local.len() + ns.as_ref().map_or(0, |n| n.len()),
        }
    }
}

/// This area's per-realm state ([`super::State`]). Every cache is
/// borrowed only while no script runs.
pub(crate) struct CollectionsState {
    /// `childNodes` by node.
    child_nodes: RefCell<HashMap<NodeId, Object>>,
    /// `children` and the HTML interfaces' fixed collections, by root
    /// and name.
    fixed: RefCell<HashMap<(NodeId, &'static str), Object>>,
    /// `getElementsByTagName(NS)`/`getElementsByClassName` collections.
    queries: RefCell<Bounded<(NodeId, QueryKey), Object>>,
    /// Named-access collections by (document, scope, name).
    named: RefCell<Bounded<NamedKey, Object>>,
    /// `DOMTokenList`s by (element, attribute).
    token_lists: RefCell<HashMap<(NodeId, &'static str), Object>>,
    /// `DOMStringMap`s by element.
    datasets: RefCell<HashMap<NodeId, Object>>,
}

impl Default for CollectionsState {
    fn default() -> Self {
        Self {
            child_nodes: RefCell::new(HashMap::new()),
            fixed: RefCell::new(HashMap::new()),
            queries: RefCell::new(Bounded::new(QUERY_CACHE)),
            named: RefCell::new(Bounded::new(NAMED_CACHE)),
            token_lists: RefCell::new(HashMap::new()),
            datasets: RefCell::new(HashMap::new()),
        }
    }
}

/// A static `NodeList` of `nodes` (`querySelectorAll`).
pub(crate) fn static_node_list(realm: &mut dyn Realm, nodes: Vec<NodeId>) -> Result<Object, Throw> {
    node_list::new(realm, Members::fixed(nodes))
}

/// The static `NodeList` behind a `RadioNodeList` (HTML §4.10.3) of
/// `form`'s controls `nodes`. Unlike `querySelectorAll`'s lists it has a
/// root (the form), which is what [`radio_node_list_nodes`] recognizes.
pub(crate) fn radio_node_list(
    realm: &mut dyn Realm,
    form: NodeId,
    nodes: Vec<NodeId>,
) -> Result<Object, Throw> {
    node_list::new(realm, Members::new(form, Source::Static(nodes)))
}

/// The nodes of a list [`radio_node_list`] made (read from its host data,
/// not through its observable properties); `None` for any other value.
pub(crate) fn radio_node_list_nodes(realm: &dyn Realm, value: &Value) -> Option<Vec<NodeId>> {
    let Value::Object(o) = value else {
        return None;
    };
    let data = realm.host_data(o)?;
    let list = data.downcast_ref::<node_list::NodeListData>()?;
    match (&list.0.root, &list.0.source) {
        (Some(_), Source::Static(nodes)) => Some(nodes.clone()),
        _ => None,
    }
}

/// `node.childNodes`: the live `NodeList` of its children, one per node.
pub(crate) fn child_nodes(realm: &mut dyn Realm, node: NodeId) -> Result<Object, Throw> {
    let host = host(realm)?;
    let state = &host.bindings.collections;
    if let Some(list) = state.child_nodes.borrow().get(&node) {
        return Ok(list.clone());
    }
    let list = node_list::new(realm, Members::new(node, Source::ChildNodes))?;
    state.child_nodes.borrow_mut().insert(node, list.clone());
    Ok(list)
}

/// `document.getElementsByName(name)` (HTML §3.1.5): a new live
/// `NodeList` of the HTML elements under `document` whose `name`
/// attribute is `name`.
pub(crate) fn elements_by_name_list(
    realm: &mut dyn Realm,
    document: NodeId,
    name: &str,
) -> Result<Object, Throw> {
    node_list::new(realm, Members::new(document, Source::ByName(name.into())))
}

/// The live `HTMLCollection` of `filter` rooted at `root`, created on
/// first use and cached per (root, filter).
pub(crate) fn html_collection(
    realm: &mut dyn Realm,
    root: NodeId,
    filter: Filter<'_>,
) -> Result<Object, Throw> {
    let (source, query) = match filter {
        Filter::Children => return fixed_collection(realm, root, "children", Source::Children),
        Filter::Custom { name, compute } => {
            return fixed_collection(realm, root, name, Source::Custom(compute));
        }
        Filter::TagName(q) => (Source::TagName(q.into()), QueryKey::TagName(q.into())),
        Filter::TagNameNs(ns, local) => {
            let ns = ns.filter(|n| !n.is_empty());
            (
                Source::TagNameNs(ns.map(Into::into), local.into()),
                QueryKey::TagNameNs(ns.map(Into::into), local.into()),
            )
        }
        Filter::ClassNames(names) => (
            Source::ClassNames(names.into()),
            QueryKey::ClassNames(names.into()),
        ),
    };
    if query.len() > MAX_CACHED_KEY {
        return html_collection::new(realm, Members::new(root, source));
    }
    let host = host(realm)?;
    let state = &host.bindings.collections;
    let key = (root, query);
    if let Some(c) = state.queries.borrow().get(&key) {
        return Ok(c);
    }
    let c = html_collection::new(realm, Members::new(root, source))?;
    state.queries.borrow_mut().insert(key, c.clone());
    Ok(c)
}

/// The collection `name` of `root` (`children`, `document.images`, …),
/// one per root and name.
fn fixed_collection(
    realm: &mut dyn Realm,
    root: NodeId,
    name: &'static str,
    source: Source,
) -> Result<Object, Throw> {
    let host = host(realm)?;
    let state = &host.bindings.collections;
    if let Some(c) = state.fixed.borrow().get(&(root, name)) {
        return Ok(c.clone());
    }
    let c = html_collection::new(realm, Members::new(root, source))?;
    state.fixed.borrow_mut().insert((root, name), c.clone());
    Ok(c)
}

/// An `HTMLCollection` subclass an HTML interface defines over a root
/// (`form.elements`, `select.options`). Each is a `static`: collections
/// recognise their subclass by its address.
pub(crate) struct Subclass {
    /// The subclass interface (inheriting `HTMLCollection`), defined by
    /// its area.
    pub interface: &'static str,
    /// The members, from the root.
    pub compute: ComputeMembers,
    /// Its indexed and named properties: [`HTML_COLLECTION_HOOKS`] or an
    /// extension of them.
    pub hooks: &'static LegacyHooks,
}

/// `HTMLCollection`'s indexed and named properties, for subclasses to
/// extend (`HTMLOptionsCollection`'s indexed setter).
pub(crate) const HTML_COLLECTION_HOOKS: LegacyHooks = html_collection::BASE_HOOKS;

/// The `subclass` collection of `root`, one per root and subclass.
pub(crate) fn subclass_collection(
    realm: &mut dyn Realm,
    root: NodeId,
    subclass: &'static Subclass,
) -> Result<Object, Throw> {
    let host = host(realm)?;
    let state = &host.bindings.collections;
    let key = (root, subclass.interface);
    if let Some(c) = state.fixed.borrow().get(&key) {
        return Ok(c.clone());
    }
    let members = Members::new(root, Source::Custom(subclass.compute));
    let c = html_collection::new_subclass(realm, members, subclass)?;
    state.fixed.borrow_mut().insert(key, c.clone());
    Ok(c)
}

/// The root of `value` when it is a `subclass` collection (`this` of the
/// subclass's members).
pub(crate) fn subclass_root(
    realm: &dyn Realm,
    value: &Value,
    subclass: &'static Subclass,
) -> Option<NodeId> {
    let Value::Object(o) = value else {
        return None;
    };
    html_collection::subclass_root(&realm.host_data(o)?, subclass)
}

/// The root of the `subclass` collection whose host data is `data` (for
/// the subclass's legacy hooks).
pub(crate) fn subclass_data_root(data: &HostData, subclass: &'static Subclass) -> Option<NodeId> {
    html_collection::subclass_root(data, subclass)
}

/// The `HTMLCollection` a named property of `document` (or of its window)
/// returns when several elements carry the name: the elements, under
/// `document`, that [`node::named_elements`] selects for `scope`.
pub(crate) fn named_collection(
    realm: &mut dyn Realm,
    document: NodeId,
    scope: NamedScope,
    name: &str,
) -> Result<Object, Throw> {
    let host = host(realm)?;
    let state = &host.bindings.collections;
    let source = Source::Named(scope, name.into());
    if name.len() > MAX_CACHED_KEY {
        return html_collection::new(realm, Members::new(document, source));
    }
    let key = (document, scope, Box::<str>::from(name));
    if let Some(c) = state.named.borrow().get(&key) {
        return Ok(c);
    }
    let c = html_collection::new(realm, Members::new(document, source))?;
    state.named.borrow_mut().insert(key, c.clone());
    Ok(c)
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
    let host = host(realm)?;
    let state = &host.bindings.collections;
    if let Some(list) = state.token_lists.borrow().get(&(element, attribute)) {
        return Ok(list.clone());
    }
    let list = token_list::new(realm, element, attribute, supported)?;
    state
        .token_lists
        .borrow_mut()
        .insert((element, attribute), list.clone());
    Ok(list)
}

/// `element.dataset`: its `DOMStringMap`, cached per element.
pub(crate) fn dataset(realm: &mut dyn Realm, element: NodeId) -> Result<Object, Throw> {
    let host = host(realm)?;
    let state = &host.bindings.collections;
    if let Some(map) = state.datasets.borrow().get(&element) {
        return Ok(map.clone());
    }
    let map = string_map::new(realm, element)?;
    state.datasets.borrow_mut().insert(element, map.clone());
    Ok(map)
}

/// Define `NodeList`, `HTMLCollection`, `DOMTokenList` and
/// `DOMStringMap`.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    node_list::install(realm)?;
    html_collection::install(realm)?;
    token_list::install(realm)?;
    string_map::install(realm)
}
