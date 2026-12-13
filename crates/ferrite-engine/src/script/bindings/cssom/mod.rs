//! The CSSOM bindings (CSSOM, CSSOM View §4, CSS Conditional, CSS
//! Typed OM's `CSS` namespace functions): `element.style`,
//! `getComputedStyle()`, `matchMedia()` and `CSS.supports()`/`CSS.escape()`.
//!
//! The value model — parsing a declaration block, serializing values and
//! shorthands, resolved values — is [`ferrite_css::cssom`]; this module is
//! the JavaScript side:
//! - [`declaration`]: `CSSStyleDeclaration`, for `element.style` and for
//!   computed styles;
//! - [`computed`]: `getComputedStyle()` and the used values it reads from
//!   layout;
//! - [`media`]: `MediaQueryList` and "evaluate media queries and report
//!   changes".
//!
//! `element.style` is `[SameObject, PutForwards=cssText]`: one object per
//! element, whose reads parse the `style` attribute lazily and whose writes
//! go through the normal attribute change path, so mutation observers,
//! style invalidation and the cached `Attr` all see them.
//!
//! Not here (left undefined so feature detection works): style sheets
//! (`document.styleSheets`, `CSSStyleSheet`, `insertRule`,
//! `HTMLStyleElement.sheet`, `adoptedStyleSheets`) and the CSS rule
//! interfaces.

mod computed;
mod declaration;
mod media;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ferrite_css::cssom::{StyleDeclaration, escape_identifier};
use ferrite_css::properties::ParserContext;
use ferrite_css::supports::evaluate_import_condition;
use ferrite_dom::{Namespace, NodeId};
use ferrite_script::{CallArgs, ErrorKind, Object, PropertyDef, Realm, ScriptOrigin, Throw, Value};

use super::webidl::{dom_string, require_args};
use super::window::define_window_members;
use super::wrap::node_of;
use super::{host, with_doc};

pub(crate) use media::evaluate_media_queries;

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct CssomState {
    /// `element.style` objects, one per element (`[SameObject]`).
    inline: RefCell<HashMap<NodeId, Object>>,
    /// The principal boxes of the last layout, for used values.
    boxes: RefCell<computed::BoxIndex>,
    /// The device the media queries were last evaluated for.
    evaluated: RefCell<media::Evaluated>,
    /// `EventTarget` methods for `addListener`/`removeListener`.
    originals: RefCell<Option<media::Originals>>,
}

/// Define the CSSOM interfaces and members: `CSSStyleDeclaration`,
/// `MediaQueryList`, `HTMLElement.style` (and `SVGElement`'s and
/// `MathMLElement`'s), `window.getComputedStyle`, `window.matchMedia` and
/// the `CSS` namespace.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    declaration::install(realm)?;
    media::install(realm)?;
    for (interface, namespace) in [
        ("HTMLElement", Namespace::Html),
        ("SVGElement", Namespace::Svg),
        ("MathMLElement", Namespace::MathMl),
    ] {
        let Some(proto) = realm.interface_prototype(interface) else {
            continue;
        };
        realm.define_property(
            &proto,
            "style",
            PropertyDef::AccessorWithData {
                get: Some(get_style),
                set: Some(set_style),
                data: Rc::new(namespace),
                enumerable: true,
                configurable: true,
            },
        )?;
    }
    define_window_members(
        realm,
        &[
            ("getComputedStyle", 1, computed::get_computed_style),
            ("matchMedia", 1, media::match_media),
        ],
        &[],
    )?;
    install_css_namespace(realm)
}

/// The element `this` wraps, for `ElementCSSInlineStyle` (CSSOM §6.2): the
/// accessor's data is the namespace of the interface it is defined on
/// (`HTMLElement`, `SVGElement` or `MathMLElement`); TypeError "Illegal
/// invocation" for anything else.
fn this_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    let namespace = args.data.and_then(|d| d.downcast_ref::<Namespace>());
    let node = node_of(realm, args.this);
    if let (Some(node), Some(namespace)) = (node, namespace)
        && with_doc(realm, |d| {
            d.element(node).is_some_and(|e| e.name.ns == *namespace)
        })?
    {
        return Ok(node);
    }
    Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

/// `element.style` (CSSOM §6.2 `[SameObject]`).
fn style_object(realm: &mut dyn Realm, element: NodeId) -> Result<Object, Throw> {
    let host = host(realm)?;
    if let Some(object) = host.bindings.cssom.inline.borrow().get(&element) {
        return Ok(object.clone());
    }
    let object = declaration::new_inline(realm, element)?;
    host.bindings
        .cssom
        .inline
        .borrow_mut()
        .insert(element, object.clone());
    Ok(object)
}

fn get_style(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    Ok(Value::Object(style_object(realm, element)?))
}

/// `[PutForwards=cssText]` (WebIDL §3.7.6): `el.style = v` sets
/// `el.style.cssText = v`.
fn set_style(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args)?;
    let style = style_object(realm, element)?;
    realm.set(&style, "cssText", args.arg(0).clone())?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// The `CSS` namespace
// ----------------------------------------------------------------------

/// Define the `CSS` namespace object (WebIDL §3.13: a writable,
/// configurable, non-enumerable global property whose operations are
/// writable, enumerable, configurable).
fn install_css_namespace(realm: &mut dyn Realm) -> Result<(), Throw> {
    let css = realm.new_object();
    for (name, length, f) in [
        ("supports", 1, supports as ferrite_script::NativeFn),
        ("escape", 1, escape),
    ] {
        let function = realm.new_function(name, length, f, None);
        realm.define_property(
            &css,
            name,
            PropertyDef::Data {
                value: Value::Object(function),
                writable: true,
                enumerable: true,
                configurable: true,
            },
        )?;
    }
    let global = realm.global();
    realm.define_property(
        &global,
        "CSS",
        PropertyDef::Data {
            value: Value::Object(css),
            writable: true,
            enumerable: false,
            configurable: true,
        },
    )?;
    // `Object.prototype.toString.call(CSS)` is `[object CSS]` (WebIDL
    // §3.13 `@@toStringTag`). Run now, before any page script can change
    // `Object` or `Symbol`.
    realm.eval_script(
        "Object.defineProperty(CSS, Symbol.toStringTag, \
         { value: 'CSS', configurable: true });",
        &ScriptOrigin::new("ferrite:cssom"),
    )?;
    Ok(())
}

/// `CSS.supports(property, value)` and `CSS.supports(conditionText)`
/// (CSS Conditional 3 §13).
fn supports(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "supports")?;
    let first = dom_string(realm, args.arg(0))?;
    let cx = ParserContext::default();
    if args.args.len() >= 2 {
        let value = dom_string(realm, args.arg(1))?;
        return Ok(property_supported(&first, &value, &cx).into());
    }
    Ok(evaluate_import_condition(
        &ferrite_css::parser::parse_component_values(&first),
        &cx,
        None,
    )
    .into())
}

/// Whether `property: value` is a supported declaration: the property is a
/// supported (or custom) property and the value parses for it.
fn property_supported(property: &str, value: &str, cx: &ParserContext) -> bool {
    if property.starts_with("--") {
        // A custom property accepts any value, the empty one included.
        return true;
    }
    StyleDeclaration::default().set_property(property, value, false, cx)
}

/// `CSS.escape(ident)` (CSSOM §2.1 "serialize an identifier").
fn escape(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "escape")?;
    let ident = dom_string(realm, args.arg(0))?;
    Ok(escape_identifier(&ident).into())
}
