//! HTML §3.2.6.6 `DOMStringMap` (`element.dataset`): the element's
//! `data-*` attributes as `[LegacyOverrideBuiltIns]` named properties.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ferrite_dom::error::DomError;
use ferrite_dom::names::is_valid_attribute_local_name;
use ferrite_dom::{Atom, Document, Namespace, NodeId, QualName};
use ferrite_script::{HostData, InterfaceDef, LegacyHooks, Object, Realm, Throw, Value};

use crate::script::bindings::dom_exception::throw_dom_error;
use crate::script::bindings::webidl::dom_string;
use crate::script::bindings::{attribute_changed, with_doc};

/// The host data of a `DOMStringMap`: its element, and where each
/// supported property name's attribute is.
pub(super) struct StringMapData {
    element: NodeId,
    index: RefCell<Option<PairIndex>>,
}

/// The position in the element's attribute list of each name-value pair's
/// attribute, by property name, built for one [`super::attributes_key`]:
/// looking each name up (as `Object.keys(dataset)` does, once per name)
/// then costs O(1), not a pass over every attribute.
struct PairIndex {
    key: (NodeId, u64),
    positions: HashMap<String, usize>,
}

impl PairIndex {
    fn build(doc: &Document, element: NodeId) -> Self {
        let mut positions = HashMap::new();
        if let Some(e) = doc.element(element) {
            for (i, a) in e.attrs.iter().enumerate() {
                if let Some(name) = pair_name(a) {
                    positions.entry(name).or_insert(i);
                }
            }
        }
        Self {
            key: super::attributes_key(doc, element),
            positions,
        }
    }
}

const DOM_STRING_MAP: InterfaceDef = InterfaceDef {
    name: "DOMStringMap",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

static HOOKS: LegacyHooks = LegacyHooks {
    index_count: None,
    index_get: None,
    index_set: None,
    names: Some(names),
    named_get: Some(named_get),
    named_set: Some(named_set),
    named_delete: Some(named_delete),
    override_builtins: true,
    unenumerable_names: false,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&DOM_STRING_MAP)
}

pub(super) fn new(realm: &mut dyn Realm, element: NodeId) -> Result<Object, Throw> {
    let data = StringMapData {
        element,
        index: RefCell::new(None),
    };
    realm.new_legacy_platform_object("DOMStringMap", Rc::new(data), &HOOKS)
}

/// The property name of the attribute `a` if it forms a name-value pair
/// (see [`pairs`]).
fn pair_name(a: &ferrite_dom::Attribute) -> Option<String> {
    if a.name.ns != Namespace::None {
        return None;
    }
    let rest = a.name.local.as_str().strip_prefix("data-")?;
    if rest.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    Some(attribute_to_property(rest))
}

/// HTML §3.2.6.6 "get the DOMStringMap's name-value pairs": for each
/// attribute (in no namespace) named `data-` followed by no ASCII upper
/// alpha, in attribute order, the camel-cased rest of the name and the
/// value.
fn pairs(doc: &Document, element: NodeId) -> Vec<(String, String)> {
    let Some(e) = doc.element(element) else {
        return Vec::new();
    };
    e.attrs
        .iter()
        .filter_map(|a| Some((pair_name(a)?, a.value.clone())))
        .collect()
}

/// Each `-` followed by an ASCII lower alpha is removed and the letter
/// uppercased.
fn attribute_to_property(rest: &str) -> String {
    let mut out = String::with_capacity(rest.len());
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(&next) if c == '-' && next.is_ascii_lowercase() => {
                out.push(next.to_ascii_uppercase());
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

/// `data-` and the property name with each ASCII upper alpha replaced by
/// `-` and its lowercase (the setter's and deleter's steps 2–3).
fn property_to_attribute(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    out.push_str("data-");
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The setter's validation (steps 1 and 4): SyntaxError for a `-`
/// followed by an ASCII lower alpha, InvalidCharacterError when the
/// attribute name is not a valid attribute local name.
fn attribute_for_set(name: &str) -> Result<String, DomError> {
    let bytes = name.as_bytes();
    if bytes
        .windows(2)
        .any(|w| w[0] == b'-' && w[1].is_ascii_lowercase())
    {
        return Err(DomError::Syntax);
    }
    let attribute = property_to_attribute(name);
    if !is_valid_attribute_local_name(&attribute) {
        return Err(DomError::InvalidCharacter);
    }
    Ok(attribute)
}

fn element_of(data: &HostData) -> Option<NodeId> {
    data.downcast_ref::<StringMapData>().map(|d| d.element)
}

fn names(realm: &mut dyn Realm, data: &HostData) -> Result<Vec<String>, Throw> {
    let Some(element) = element_of(data) else {
        return Ok(Vec::new());
    };
    with_doc(realm, |doc| {
        pairs(doc, element).into_iter().map(|(n, _)| n).collect()
    })
}

fn named_get(realm: &mut dyn Realm, data: &HostData, name: &str) -> Result<Option<Value>, Throw> {
    let Some(map) = data.downcast_ref::<StringMapData>() else {
        return Ok(None);
    };
    let element = map.element;
    let value = with_doc(realm, |doc| {
        let Ok(mut index) = map.index.try_borrow_mut() else {
            return pairs(doc, element)
                .into_iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v);
        };
        let key = super::attributes_key(doc, element);
        let index = match index.take() {
            Some(i) if i.key == key => index.insert(i),
            _ => index.insert(PairIndex::build(doc, element)),
        };
        let position = *index.positions.get(name)?;
        doc.element(element)?
            .attrs
            .get(position)
            .map(|a| a.value.clone())
    })?;
    Ok(value.map(Value::String))
}

/// HTML §3.2.6.6 "set a new named property" / "set the value of an
/// existing named property".
fn named_set(
    realm: &mut dyn Realm,
    data: &HostData,
    name: &str,
    value: &Value,
) -> Result<(), Throw> {
    let Some(element) = element_of(data) else {
        return Ok(());
    };
    let value = dom_string(realm, value)?;
    let attribute = attribute_for_set(name).map_err(|e| throw_dom_error(realm, &e))?;
    let local = Atom::from(attribute.as_str());
    with_doc(realm, |doc| {
        doc.set_attribute(element, QualName::attr(local.clone()), value);
    })?;
    attribute_changed(realm, element, &local)
}

/// HTML §3.2.6.6 "delete an existing named property": remove the
/// attribute by name.
fn named_delete(realm: &mut dyn Realm, data: &HostData, name: &str) -> Result<bool, Throw> {
    let Some(element) = element_of(data) else {
        return Ok(true);
    };
    let attribute = property_to_attribute(name);
    let removed = with_doc(realm, |doc| {
        doc.remove_attribute_by_name(element, &attribute).is_some()
    })?;
    if removed {
        attribute_changed(realm, element, &Atom::from(attribute.as_str()))?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_convert_between_attributes_and_properties() {
        assert_eq!(attribute_to_property("foo-bar"), "fooBar");
        assert_eq!(attribute_to_property("foo--bar"), "foo-Bar");
        assert_eq!(attribute_to_property("foo-1"), "foo-1");
        assert_eq!(attribute_to_property("-x"), "X");
        assert_eq!(attribute_to_property("x-"), "x-");
        assert_eq!(attribute_to_property(""), "");
        assert_eq!(property_to_attribute("fooBar"), "data-foo-bar");
        assert_eq!(property_to_attribute("FOO"), "data--f-o-o");
        assert_eq!(property_to_attribute(""), "data-");
        assert_eq!(attribute_for_set("fooBar").as_deref(), Ok("data-foo-bar"));
        assert_eq!(attribute_for_set("foo-bar"), Err(DomError::Syntax));
        assert_eq!(attribute_for_set("foo-Bar").as_deref(), Ok("data-foo--bar"));
        assert_eq!(attribute_for_set("a b"), Err(DomError::InvalidCharacter));
        assert_eq!(attribute_for_set("é").as_deref(), Ok("data-é"));
    }
}
