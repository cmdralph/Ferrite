//! Named properties: HTML §3.1.6 "named access on the Document object"
//! (`document.myForm`) and HTML §7.2.2.3 "named access on the Window
//! object" (`window.someId`), the latter through the Window's named
//! properties object (WebIDL §3.7.4), which sits between
//! `Window.prototype` and `EventTarget.prototype`.
//!
//! Lookups run on every property access of a `Document` (its named
//! properties override built-ins), so the getters start from the
//! document's id/name attribute index ([`Document::elements_with_id`],
//! [`Document::elements_with_name`]) and stop once two elements match;
//! only the supported property names (enumeration) and the collections
//! for shared names walk the tree.
//!
//! Deviations: iframes have no content navigable here, so a name never
//! resolves to a nested window; `embed` and `object` elements always count
//! as exposed (objects show their fallback content); the named properties
//! object accepts property definitions and keeps `EventTarget`'s
//! `@@toStringTag` (WebIDL's [[DefineOwnProperty]] refusal and the
//! "WindowProperties" class string need a dedicated exotic object).

use std::rc::Rc;

use ferrite_dom::{Document, DocumentKind, ElementData, Namespace, NodeId, atoms};
use ferrite_script::{HostData, LegacyHooks, Realm, Throw, Value};

use crate::script::bindings::collections::{self, NamedScope};
use crate::script::bindings::with_doc;
use crate::script::bindings::wrap::{NodeRef, node_object};

/// The host data of the Window's named properties object.
struct WindowProperties;

static DOCUMENT_HOOKS: LegacyHooks = LegacyHooks {
    index_count: None,
    index_get: None,
    index_set: None,
    names: Some(document_names),
    named_get: Some(document_named_get),
    named_set: None,
    named_delete: None,
    override_builtins: true,
    unenumerable_names: false,
};

static WINDOW_HOOKS: LegacyHooks = LegacyHooks {
    index_count: None,
    index_get: None,
    index_set: None,
    names: Some(window_names),
    named_get: Some(window_named_get),
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: true,
};

/// The hooks of `document`'s wrapper: HTML documents only.
pub(super) fn document_hooks(doc: &Document, document: NodeId) -> Option<&'static LegacyHooks> {
    (doc.document_info(document).kind == DocumentKind::Html).then_some(&DOCUMENT_HOOKS)
}

/// Create the realm's named properties object and insert it into the
/// global's prototype chain. Runs after `Window` is installed.
pub(crate) fn install_window_named_properties(realm: &mut dyn Realm) -> Result<(), Throw> {
    let (Some(window), Some(event_target)) = (
        realm.interface_prototype("Window"),
        realm.interface_prototype("EventTarget"),
    ) else {
        return Ok(());
    };
    let properties = realm.new_legacy_platform_object_with_proto(
        &event_target,
        Rc::new(WindowProperties),
        &WINDOW_HOOKS,
    );
    realm.set_prototype(&window, Some(&properties))
}

fn html(e: &ElementData) -> bool {
    e.name.ns == Namespace::Html
}

fn non_empty<'a>(e: &'a ElementData, attr: &ferrite_dom::Atom) -> Option<&'a str> {
    e.get_attr(attr).filter(|v| !v.is_empty())
}

/// HTML §3.1.6: whether `e` is a named element of a Document with the
/// name `name` (exposed `embed`, `form`, `iframe`, `img` and exposed
/// `object` elements by `name`; exposed `object` elements by `id`; `img`
/// elements by `id` when they also have a non-empty `name`).
fn document_named(e: &ElementData, name: &str) -> bool {
    if !html(e) {
        return false;
    }
    let local = e.local_name();
    let by_name = (*local == atoms::EMBED
        || *local == atoms::FORM
        || *local == atoms::IFRAME
        || *local == atoms::IMG
        || *local == atoms::OBJECT)
        && e.get_attr(&atoms::NAME) == Some(name);
    let by_id = e.get_attr(&atoms::ID) == Some(name)
        && (*local == atoms::OBJECT
            || (*local == atoms::IMG && non_empty(e, &atoms::NAME).is_some()));
    by_name || by_id
}

/// HTML §7.2.2.3: whether `e` is a named object of a Window with the name
/// `name` (`embed`, `form`, `img` and `object` elements by `name`; any
/// HTML element by `id`).
fn window_named(e: &ElementData, name: &str) -> bool {
    if !html(e) {
        return false;
    }
    let local = e.local_name();
    let by_name = (*local == atoms::EMBED
        || *local == atoms::FORM
        || *local == atoms::IMG
        || *local == atoms::OBJECT)
        && e.get_attr(&atoms::NAME) == Some(name);
    by_name || e.get_attr(&atoms::ID) == Some(name)
}

fn is_named(e: &ElementData, scope: NamedScope, name: &str) -> bool {
    match scope {
        NamedScope::Document => document_named(e, name),
        NamedScope::Window => window_named(e, name),
    }
}

/// The elements of `document`'s tree named `name` for `scope`, in tree
/// order (the members of the collection a shared name returns).
pub(crate) fn named_elements(
    doc: &Document,
    document: NodeId,
    scope: NamedScope,
    name: &str,
) -> Vec<NodeId> {
    if name.is_empty() {
        return Vec::new();
    }
    doc.descendants(document)
        .filter(|&n| doc.element(n).is_some_and(|e| is_named(e, scope, name)))
        .collect()
}

/// What a named property stands for.
enum Found {
    None,
    One(NodeId),
    Several,
}

/// Look `name` up through the attribute index: the elements with that
/// `name` or `id` attribute anywhere in the arena, kept when they are
/// named for `scope` and in `document`'s tree.
fn find(doc: &Document, document: NodeId, scope: NamedScope, name: &str) -> Found {
    if name.is_empty() {
        return Found::None;
    }
    let mut first = None;
    let candidates = doc
        .elements_with_name(name)
        .chain(doc.elements_with_id(name));
    for el in candidates {
        if first == Some(el) {
            continue;
        }
        let named = doc.element(el).is_some_and(|e| is_named(e, scope, name));
        if !named || doc.root_node(el) != document {
            continue;
        }
        if first.is_some() {
            return Found::Several;
        }
        first = Some(el);
    }
    match first {
        Some(el) => Found::One(el),
        None => Found::None,
    }
}

/// The value of named property `name`: the element, or the collection
/// of every element when several share the name.
fn value_of(
    realm: &mut dyn Realm,
    document: NodeId,
    scope: NamedScope,
    name: &str,
    found: Found,
) -> Result<Option<Value>, Throw> {
    match found {
        Found::None => Ok(None),
        Found::One(el) => Ok(Some(Value::Object(node_object(realm, el)?))),
        Found::Several => Ok(Some(Value::Object(collections::named_collection(
            realm, document, scope, name,
        )?))),
    }
}

/// The supported property names, in tree order without duplicates; an
/// element's `id` comes before its `name`.
fn supported_names(doc: &Document, document: NodeId, scope: NamedScope) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for n in doc.descendants(document) {
        let Some(e) = doc.element(n) else { continue };
        let id = non_empty(e, &atoms::ID).filter(|id| is_named(e, scope, id));
        let name = non_empty(e, &atoms::NAME).filter(|name| is_named(e, scope, name));
        for v in [id, name].into_iter().flatten() {
            if seen.insert(v) {
                out.push(v.to_owned());
            }
        }
    }
    out
}

fn document_of(data: &HostData) -> Option<NodeId> {
    data.downcast_ref::<NodeRef>().map(|r| r.0)
}

fn document_names(realm: &mut dyn Realm, data: &HostData) -> Result<Vec<String>, Throw> {
    let Some(document) = document_of(data) else {
        return Ok(Vec::new());
    };
    with_doc(realm, |doc| {
        supported_names(doc, document, NamedScope::Document)
    })
}

fn document_named_get(
    realm: &mut dyn Realm,
    data: &HostData,
    name: &str,
) -> Result<Option<Value>, Throw> {
    let Some(document) = document_of(data) else {
        return Ok(None);
    };
    let found = with_doc(realm, |doc| find(doc, document, NamedScope::Document, name))?;
    value_of(realm, document, NamedScope::Document, name, found)
}

fn window_names(realm: &mut dyn Realm, _data: &HostData) -> Result<Vec<String>, Throw> {
    with_doc(realm, |doc| {
        supported_names(doc, doc.root(), NamedScope::Window)
    })
}

fn window_named_get(
    realm: &mut dyn Realm,
    _data: &HostData,
    name: &str,
) -> Result<Option<Value>, Throw> {
    let (document, found) = with_doc(realm, |doc| {
        let document = doc.root();
        (document, find(doc, document, NamedScope::Window, name))
    })?;
    value_of(realm, document, NamedScope::Window, name, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_elements_follow_each_scope() {
        let mut doc = Document::new();
        let root = doc.root();
        let html = doc.create_html_element("html", &[]);
        doc.append_child(root, html).unwrap();
        let form = doc.create_html_element("form", &[("name", "a")]);
        let div = doc.create_html_element("div", &[("id", "a"), ("name", "b")]);
        let img = doc.create_html_element("img", &[("id", "c"), ("name", "d")]);
        let iframe = doc.create_html_element("iframe", &[("name", "e")]);
        for el in [form, div, img, iframe] {
            doc.append_child(html, el).unwrap();
        }
        // Elements outside the document's tree are never named.
        doc.create_html_element("form", &[("name", "a")]);

        assert!(matches!(find(&doc, root, NamedScope::Document, "a"), Found::One(f) if f == form));
        assert!(matches!(
            find(&doc, root, NamedScope::Window, "a"),
            Found::Several
        ));
        assert!(matches!(
            find(&doc, root, NamedScope::Document, "b"),
            Found::None
        ));
        assert!(matches!(find(&doc, root, NamedScope::Document, "c"), Found::One(i) if i == img));
        assert!(matches!(
            find(&doc, root, NamedScope::Window, "e"),
            Found::None
        ));
        assert!(matches!(
            find(&doc, root, NamedScope::Document, ""),
            Found::None
        ));
        assert_eq!(
            supported_names(&doc, root, NamedScope::Document),
            ["a", "c", "d", "e"]
        );
        assert_eq!(
            supported_names(&doc, root, NamedScope::Window),
            ["a", "c", "d"]
        );
        assert_eq!(
            named_elements(&doc, root, NamedScope::Window, "a"),
            vec![form, div]
        );
    }
}
