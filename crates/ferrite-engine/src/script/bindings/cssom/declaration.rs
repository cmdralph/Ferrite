//! CSSOM §6.6 `CSSStyleDeclaration`: `element.style` (the parsed `style`
//! attribute, read and written through the attribute) and the declaration
//! `getComputedStyle()` returns (read-only, live).
//!
//! Both are legacy platform objects with an indexed getter over the
//! property names. The IDL attributes of CSSOM §6.6.1 — `cssText`,
//! `length`, `parentRule`, `cssFloat` and one for every supported property
//! (camel-cased, dashed and webkit-cased) — are accessors on the
//! prototype; the property ones share two native functions and carry their
//! property in the accessor function's host data.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use ferrite_css::cssom::{StyleDeclaration, property_names};
use ferrite_css::properties::ParserContext;
use ferrite_dom::{Document, NodeId, QualName, atoms};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, MethodDef, Object,
    PropertyDef, Realm, Throw, Value,
};

use super::computed::{self, Target};
use crate::script::bindings::dom_exception::dom_exception;
use crate::script::bindings::webidl::{
    dom_string, dom_string_null_empty, require_args, this_data, unsigned_long,
};
use crate::script::bindings::{attribute_changed, with_doc};

/// What a `CSSStyleDeclaration` object stands for.
pub(super) struct Declaration {
    pub element: NodeId,
    pub kind: Kind,
}

pub(super) enum Kind {
    /// `element.style`: the declarations of `element`'s `style` attribute,
    /// parsed lazily and cached with the attribute text they came from.
    Inline(RefCell<Option<Parsed>>),
    /// `getComputedStyle(element, pseudo)`.
    Computed(Target),
}

/// A parsed `style` attribute and the text it was parsed from.
pub(super) struct Parsed {
    text: String,
    declaration: StyleDeclaration,
}

/// The property a prototype accessor stands for.
struct PropertyAttribute {
    /// The dashed property name (`background-color`).
    property: &'static str,
}

const CSS_STYLE_DECLARATION: InterfaceDef = InterfaceDef {
    name: "CSSStyleDeclaration",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "item",
            length: 1,
            f: item,
        },
        MethodDef {
            name: "getPropertyValue",
            length: 1,
            f: get_property_value,
        },
        MethodDef {
            name: "getPropertyPriority",
            length: 1,
            f: get_property_priority,
        },
        MethodDef {
            name: "setProperty",
            length: 2,
            f: set_property,
        },
        MethodDef {
            name: "removeProperty",
            length: 1,
            f: remove_property,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "cssText",
            get: get_css_text,
            set: Some(set_css_text),
        },
        AttributeDef {
            name: "length",
            get: get_length,
            set: None,
        },
        AttributeDef {
            name: "parentRule",
            get: get_parent_rule,
            set: None,
        },
        AttributeDef {
            name: "cssFloat",
            get: get_css_float,
            set: Some(set_css_float),
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

static HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(index_count),
    index_get: Some(index_get),
    index_set: None,
    names: None,
    named_get: None,
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

/// Define `CSSStyleDeclaration` and its per-property attributes.
pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&CSS_STYLE_DECLARATION)?;
    realm.define_indexed_iteration("CSSStyleDeclaration", false)?;
    define_property_attributes(realm)
}

/// The IDL attribute names of CSSOM §6.7 for the dashed property name
/// `property`: the camel-cased attribute (for every property), the dashed
/// attribute (properties with a `-` in their name) and, for `-webkit-`
/// properties, the webkit-cased attribute.
fn attribute_names(property: &str) -> Vec<String> {
    let mut names = vec![camel_case(property, false)];
    if property.contains('-') {
        names.push(property.to_owned());
    }
    if property.starts_with("-webkit-") {
        names.push(camel_case(property, true));
    }
    names
}

/// CSSOM §6.7.1 "CSS property to IDL attribute": each `-` is dropped and
/// the letter after it uppercased; `lowercase_first` keeps the first letter
/// of a `-webkit-` property lowercase (`webkitTransform`, not
/// `WebkitTransform`).
fn camel_case(property: &str, lowercase_first: bool) -> String {
    let mut out = String::with_capacity(property.len());
    let mut uppercase_next = false;
    for (i, c) in property.chars().enumerate() {
        if c == '-' {
            if !(lowercase_first && i == 0) {
                uppercase_next = true;
            }
        } else if uppercase_next {
            out.push(c.to_ascii_uppercase());
            uppercase_next = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Define every property's attributes on the prototype (CSSOM §6.7: "for
/// each CSS property that is a supported CSS property"), once per realm.
/// One native getter and setter serve them all; each attribute's accessor
/// functions carry the property they stand for.
fn define_property_attributes(realm: &mut dyn Realm) -> Result<(), Throw> {
    let Some(proto) = realm.interface_prototype("CSSStyleDeclaration") else {
        return Err(realm.new_error(ErrorKind::TypeError, "CSSStyleDeclaration is not defined."));
    };
    let mut seen: HashSet<String> = HashSet::new();
    for &property in property_names() {
        let data: HostData = Rc::new(PropertyAttribute { property });
        for name in attribute_names(property) {
            if !seen.insert(name.clone()) {
                continue;
            }
            realm.define_property(
                &proto,
                &name,
                PropertyDef::AccessorWithData {
                    get: Some(property_get),
                    set: Some(property_set),
                    data: data.clone(),
                    enumerable: true,
                    configurable: true,
                },
            )?;
        }
    }
    Ok(())
}

/// A new `CSSStyleDeclaration` of `element`'s `style` attribute.
pub(super) fn new_inline(realm: &mut dyn Realm, element: NodeId) -> Result<Object, Throw> {
    new_object(realm, element, Kind::Inline(RefCell::new(None)))
}

/// A new read-only declaration of `target`'s computed style.
pub(super) fn new_computed(
    realm: &mut dyn Realm,
    element: NodeId,
    target: Target,
) -> Result<Object, Throw> {
    new_object(realm, element, Kind::Computed(target))
}

fn new_object(realm: &mut dyn Realm, element: NodeId, kind: Kind) -> Result<Object, Throw> {
    let data = Rc::new(Declaration { element, kind });
    realm.new_legacy_platform_object("CSSStyleDeclaration", data, &HOOKS)
}

// ----------------------------------------------------------------------
// The `style` attribute
// ----------------------------------------------------------------------

/// The context `style` attributes are parsed in: the document's base URL
/// for `url()` and its quirks mode.
fn parser_context(doc: &Document) -> ParserContext {
    ParserContext {
        base_url: doc.base_url.clone(),
        quirks: doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks,
        user_agent: false,
    }
}

impl Declaration {
    /// Run `f` on the parsed `style` attribute (re-parsed only when the
    /// attribute changed since it was last parsed) and on the context it
    /// is parsed in. `f` returns its result and whether it changed the
    /// declarations, in which case the attribute is rewritten from them.
    /// The second result says whether the attribute was written.
    fn with_inline<R>(
        &self,
        realm: &mut dyn Realm,
        cache: &RefCell<Option<Parsed>>,
        f: impl FnOnce(&mut StyleDeclaration, &ParserContext) -> (R, bool),
    ) -> Result<R, Throw> {
        let element = self.element;
        let (result, written) = with_doc(realm, |doc| {
            let cx = parser_context(doc);
            let current = doc
                .element(element)
                .and_then(|e| e.get_attr(&atoms::STYLE))
                .unwrap_or("");
            let mut slot = cache.borrow_mut();
            let fresh = matches!(&*slot, Some(parsed) if parsed.text == current);
            if !fresh {
                *slot = Some(Parsed {
                    text: current.to_owned(),
                    declaration: StyleDeclaration::parse(current, &cx),
                });
            }
            let Some(parsed) = slot.as_mut() else {
                // Just filled in above.
                return (None, false);
            };
            let (result, changed) = f(&mut parsed.declaration, &cx);
            if !changed {
                return (Some(result), false);
            }
            let text = parsed.declaration.css_text();
            if text == parsed.text {
                return (Some(result), false);
            }
            parsed.text.clone_from(&text);
            doc.set_attribute(element, QualName::attr(atoms::STYLE.clone()), text);
            (Some(result), true)
        })?;
        if written {
            attribute_changed(realm, element, &atoms::STYLE)?;
        }
        result.ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
    }

    /// Run `f` on the declarations (read-only).
    fn read<R>(
        &self,
        realm: &mut dyn Realm,
        cache: &RefCell<Option<Parsed>>,
        f: impl FnOnce(&StyleDeclaration) -> R,
    ) -> Result<R, Throw> {
        self.with_inline(realm, cache, |d, _| (f(d), false))
    }
}

/// CSSOM §6.6.1: a write to a declaration whose readonly flag is set
/// (`getComputedStyle()`'s) throws `NoModificationAllowedError`.
fn read_only(realm: &mut dyn Realm) -> Throw {
    dom_exception(
        realm,
        "NoModificationAllowedError",
        "These styles are computed, and therefore read-only.",
    )
}

fn this_declaration(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Rc<Declaration>, Throw> {
    this_data::<Declaration>(realm, args)
}

// ----------------------------------------------------------------------
// Operations shared by the methods, the property attributes and the
// indexed getter
// ----------------------------------------------------------------------

/// `getPropertyValue(property)` (CSSOM §6.6.1).
fn value_of(realm: &mut dyn Realm, d: &Declaration, property: &str) -> Result<String, Throw> {
    match &d.kind {
        Kind::Inline(cache) => d.read(realm, cache, |s| s.property_value(property)),
        Kind::Computed(target) => computed::value(realm, d.element, *target, property),
    }
}

/// `setProperty(property, value, priority)` (CSSOM §6.6.1) after the
/// priority has been validated; an empty `value` removes the property.
fn set_value(
    realm: &mut dyn Realm,
    d: &Declaration,
    property: &str,
    value: &str,
    important: bool,
) -> Result<(), Throw> {
    match &d.kind {
        Kind::Inline(cache) => d.with_inline(realm, cache, |s, cx| {
            ((), s.set_property(property, value, important, cx))
        }),
        Kind::Computed(_) => Err(read_only(realm)),
    }
}

// ----------------------------------------------------------------------
// Operations
// ----------------------------------------------------------------------

/// `item(index)`: the property name at `index`, or `""`.
fn item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    require_args(realm, args, 1, "item")?;
    let index = unsigned_long(realm, args.arg(0))?;
    Ok(Value::from(item_at(realm, &d, index)?.unwrap_or_default()))
}

fn item_at(realm: &mut dyn Realm, d: &Declaration, index: u32) -> Result<Option<String>, Throw> {
    let index = index as usize;
    match &d.kind {
        Kind::Inline(cache) => d.read(realm, cache, |s| s.item(index).map(str::to_owned)),
        Kind::Computed(target) => computed::item(realm, d.element, *target, index),
    }
}

fn len_of(realm: &mut dyn Realm, d: &Declaration) -> Result<u32, Throw> {
    let n = match &d.kind {
        Kind::Inline(cache) => d.read(realm, cache, StyleDeclaration::len)?,
        Kind::Computed(target) => computed::length(realm, d.element, *target)?,
    };
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

fn get_property_value(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    require_args(realm, args, 1, "getPropertyValue")?;
    let property = dom_string(realm, args.arg(0))?;
    Ok(value_of(realm, &d, &property)?.into())
}

fn get_property_priority(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    require_args(realm, args, 1, "getPropertyPriority")?;
    let property = dom_string(realm, args.arg(0))?;
    let priority = match &d.kind {
        Kind::Inline(cache) => d.read(realm, cache, |s| s.property_priority(&property))?,
        Kind::Computed(_) => "",
    };
    Ok(priority.into())
}

/// `setProperty(property, [LegacyNullToEmptyString] value, [LegacyNullToEmptyString]
/// priority = "")` (CSSOM §6.6.1).
fn set_property(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    require_args(realm, args, 2, "setProperty")?;
    let property = dom_string(realm, args.arg(0))?;
    let value = dom_string_null_empty(realm, args.arg(1))?;
    let priority = match args.arg(2) {
        Value::Undefined => String::new(),
        v => dom_string_null_empty(realm, v)?,
    };
    if matches!(d.kind, Kind::Computed(_)) {
        return Err(read_only(realm));
    }
    // Step 4: an empty value is `removeProperty()`, whatever the priority.
    let important = priority.eq_ignore_ascii_case("important");
    if value.is_empty() && !priority.is_empty() && !important {
        return remove(realm, &d, &property).map(|_| Value::Undefined);
    }
    // Step 5: a priority other than "" and "important" ignores the call.
    if !priority.is_empty() && !important {
        return Ok(Value::Undefined);
    }
    set_value(realm, &d, &property, &value, important)?;
    Ok(Value::Undefined)
}

/// `removeProperty(property)` (CSSOM §6.6.1): the value it had.
fn remove_property(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    require_args(realm, args, 1, "removeProperty")?;
    let property = dom_string(realm, args.arg(0))?;
    Ok(remove(realm, &d, &property)?.into())
}

fn remove(realm: &mut dyn Realm, d: &Declaration, property: &str) -> Result<String, Throw> {
    let Kind::Inline(cache) = &d.kind else {
        return Err(read_only(realm));
    };
    d.with_inline(realm, cache, |s, _| {
        let old = s.property_value(property);
        (old, s.remove_property(property))
    })
}

fn get_css_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    match &d.kind {
        Kind::Inline(cache) => Ok(d.read(realm, cache, StyleDeclaration::css_text)?.into()),
        // CSSOM §6.6.1: the empty string when the computed flag is set.
        Kind::Computed(_) => Ok(Value::from("")),
    }
}

/// `cssText` setter (CSSOM §6.6.1): replace all declarations with the
/// parsed text.
fn set_css_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    let text = dom_string_null_empty(realm, args.arg(0))?;
    let Kind::Inline(cache) = &d.kind else {
        return Err(read_only(realm));
    };
    d.with_inline(realm, cache, |s, cx| {
        *s = StyleDeclaration::parse(&text, cx);
        ((), true)
    })?;
    Ok(Value::Undefined)
}

fn get_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    Ok(len_of(realm, &d)?.into())
}

fn get_parent_rule(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_declaration(realm, args)?;
    Ok(Value::Null)
}

fn get_css_float(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    Ok(value_of(realm, &d, "float")?.into())
}

fn set_css_float(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let d = this_declaration(realm, args)?;
    let value = dom_string_null_empty(realm, args.arg(0))?;
    set_value(realm, &d, "float", &value, false)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Property attributes
// ----------------------------------------------------------------------

fn property_of(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<&'static str, Throw> {
    args.data
        .and_then(|d| d.downcast_ref::<PropertyAttribute>())
        .map(|p| p.property)
        .ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

/// A property attribute's getter: the property's value (CSSOM §6.7).
fn property_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let property = property_of(realm, args)?;
    let d = this_declaration(realm, args)?;
    Ok(value_of(realm, &d, property)?.into())
}

/// A property attribute's setter: `setProperty(property, value, "")`
/// (CSSOM §6.7); `null` is the empty string.
fn property_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let property = property_of(realm, args)?;
    let d = this_declaration(realm, args)?;
    let value = dom_string_null_empty(realm, args.arg(0))?;
    set_value(realm, &d, property, &value, false)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Indexed properties
// ----------------------------------------------------------------------

fn index_count(realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    match data.downcast_ref::<Declaration>() {
        Some(d) => len_of(realm, d),
        None => Ok(0),
    }
}

fn index_get(realm: &mut dyn Realm, data: &HostData, index: u32) -> Result<Option<Value>, Throw> {
    match data.downcast_ref::<Declaration>() {
        Some(d) => Ok(item_at(realm, d, index)?.map(Value::from)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_names_follow_cssom() {
        assert_eq!(attribute_names("color"), ["color"]);
        assert_eq!(
            attribute_names("background-color"),
            ["backgroundColor", "background-color"]
        );
        assert_eq!(
            attribute_names("-webkit-box-shadow"),
            ["WebkitBoxShadow", "-webkit-box-shadow", "webkitBoxShadow"]
        );
        assert_eq!(camel_case("float", false), "float");
    }
}
