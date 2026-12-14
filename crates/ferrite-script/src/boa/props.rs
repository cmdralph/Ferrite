//! Reading properties without running script.
//!
//! Most objects a host touches are ordinary: their [[GetOwnProperty]],
//! [[GetPrototypeOf]] and [[OwnPropertyKeys]] (ECMA-262 §10.1) read the
//! object's own storage. Along a chain of such objects, a data property can
//! be read straight from storage, which is both cheaper than a guarded call
//! into Boa ([`super::guard`]) and free of page code. Only a getter, a
//! setter or a proxy trap runs script; the reads here stop short of them.
//!
//! Exotic objects other than proxies (typed arrays, String objects,
//! arguments objects, module namespaces) have their own [[GetOwnProperty]],
//! which runs no script either; they are read through Boa's
//! `Object.getOwnPropertyDescriptor`.

use std::collections::BinaryHeap;

use boa_engine::builtins::error::Error as ErrorData;
use boa_engine::builtins::object::OrdinaryObject;
use boa_engine::builtins::proxy::Proxy;
use boa_engine::builtins::typed_array::TypedArray;
use boa_engine::object::builtins::JsTypedArray;
use boa_engine::property::{PropertyDescriptor, PropertyKey};
use boa_engine::{Context, JsObject, JsString, JsSymbol, JsValue, js_string};

use crate::api::SNAPSHOT_ITEM_BYTES;

use super::convert::{rust_string, rust_string_within};
use super::interfaces::PlatformData;
use super::legacy;

/// Prototype links followed before a lookup gives up (a longer chain is
/// left to Boa, or reported as opaque).
const MAX_CHAIN: usize = 256;

/// An own property as stored.
pub(crate) enum Own {
    Data {
        value: JsValue,
        enumerable: bool,
    },
    Accessor {
        get: Option<JsObject>,
        set: Option<JsObject>,
        enumerable: bool,
    },
}

/// What a lookup along the prototype chain found without running script.
pub(crate) enum Lookup {
    /// A data property with this value.
    Data(JsValue),
    /// No object on the chain has the property.
    Absent,
    /// An accessor, a proxy, or a chain too long: only running script
    /// would tell.
    Opaque,
}

/// The answer needed a proxy trap.
pub(crate) struct Opaque;

/// Whether `object`'s [[GetOwnProperty]], [[GetPrototypeOf]] and
/// [[OwnPropertyKeys]] are the ordinary ones over its own storage:
/// ordinary objects, arrays (exotic only in [[DefineOwnProperty]]),
/// errors, platform objects and functions other than proxies.
pub(crate) fn is_plain(object: &JsObject) -> bool {
    object.is::<OrdinaryObject>()
        || object.is_array()
        || object.is::<ErrorData>()
        || object.is::<PlatformData>()
        || (object.is_callable() && !object.is::<Proxy>())
}

/// Whether `object` is a Proxy exotic object (ECMA-262 §10.5) created by
/// script. Legacy platform objects are proxies too, but with the host's
/// traps.
pub(crate) fn is_page_proxy(object: &JsObject, context: &Context) -> bool {
    object.is::<Proxy>() && !legacy::is_legacy(object, context)
}

/// A property key for `key` (array indices canonicalized).
pub(crate) fn key(key: &str) -> PropertyKey {
    PropertyKey::from(super::convert::js_string(key))
}

fn from_descriptor(descriptor: &PropertyDescriptor) -> Own {
    let enumerable = descriptor.enumerable().unwrap_or(false);
    if descriptor.is_accessor_descriptor() {
        Own::Accessor {
            get: descriptor.get().and_then(JsValue::as_object),
            set: descriptor.set().and_then(JsValue::as_object),
            enumerable,
        }
    } else {
        Own::Data {
            value: descriptor.value().cloned().unwrap_or_default(),
            enumerable,
        }
    }
}

/// A descriptor object made by `Object.getOwnPropertyDescriptor` (an
/// ordinary object with data properties only) → [`Own`].
pub(crate) fn from_descriptor_object(descriptor: &JsObject) -> Option<Own> {
    let descriptor = descriptor.try_borrow().ok()?;
    let field = |name: JsString| {
        descriptor
            .properties()
            .get(&PropertyKey::from(name))
            .and_then(|p| p.value().cloned())
    };
    let enumerable = field(js_string!("enumerable")).is_some_and(|v| v.to_boolean());
    if let Some(value) = field(js_string!("value")) {
        return Some(Own::Data { value, enumerable });
    }
    Some(Own::Accessor {
        get: field(js_string!("get")).and_then(|v| v.as_object()),
        set: field(js_string!("set")).and_then(|v| v.as_object()),
        enumerable,
    })
}

/// `object`'s own property `key`, read without running script; `Err` for
/// a proxy (whose answer needs a trap) or an object Boa is mutating.
pub(crate) fn own(
    object: &JsObject,
    key: &PropertyKey,
    context: &mut Context,
) -> Result<Option<Own>, Opaque> {
    if is_plain(object) {
        let borrowed = object.try_borrow().map_err(|_| Opaque)?;
        return Ok(borrowed.properties().get(key).as_ref().map(from_descriptor));
    }
    if object.is::<Proxy>() {
        return Err(Opaque);
    }
    let descriptor = OrdinaryObject::get_own_property_descriptor(
        &JsValue::undefined(),
        &[object.clone().into(), key.clone().into()],
        context,
    )
    .map_err(|_| Opaque)?;
    match descriptor.as_object() {
        Some(descriptor) => from_descriptor_object(&descriptor).map(Some).ok_or(Opaque),
        None => Ok(None),
    }
}

/// `object`'s [[GetPrototypeOf]] for a non-proxy object.
fn prototype(object: &JsObject) -> Result<Option<JsObject>, Opaque> {
    if object.is::<Proxy>() {
        return Err(Opaque);
    }
    Ok(object.try_borrow().map_err(|_| Opaque)?.prototype())
}

/// ECMA-262 §7.3.2 Get(object, key) as far as it runs no script: the value
/// of a data property found on the prototype chain.
pub(crate) fn lookup(object: &JsObject, key: &PropertyKey, context: &mut Context) -> Lookup {
    let mut current = object.clone();
    for _ in 0..MAX_CHAIN {
        match own(&current, key, context) {
            Ok(Some(Own::Data { value, .. })) => return Lookup::Data(value),
            Ok(Some(Own::Accessor { .. })) | Err(Opaque) => return Lookup::Opaque,
            Ok(None) => {}
        }
        match prototype(&current) {
            Ok(Some(next)) => current = next,
            Ok(None) => return Lookup::Absent,
            Err(Opaque) => return Lookup::Opaque,
        }
    }
    Lookup::Opaque
}

/// What [`walk`] found for a key along a chain of plain objects.
enum Walk {
    Data(JsValue),
    Accessor,
    Absent,
}

/// Look `key` up along `object`'s prototype chain, if every object on the
/// way is plain ([`is_plain`]); `None` otherwise.
fn walk(object: &JsObject, key: &PropertyKey) -> Option<Walk> {
    let mut current = object.clone();
    for _ in 0..MAX_CHAIN {
        if !is_plain(&current) {
            return None;
        }
        let borrowed = current.try_borrow().ok()?;
        if let Some(descriptor) = borrowed.properties().get(key) {
            return Some(if descriptor.is_accessor_descriptor() {
                Walk::Accessor
            } else {
                Walk::Data(descriptor.value().cloned().unwrap_or_default())
            });
        }
        let next = borrowed.prototype();
        drop(borrowed);
        match next {
            Some(next) => current = next,
            None => return Some(Walk::Absent),
        }
    }
    None
}

/// [[Get]] (ECMA-262 §10.1.8.1 OrdinaryGet) when it runs no script: every
/// object up to the property is plain and the property is a data property
/// (or absent). `None` when Boa has to do it.
pub(crate) fn fast_get(object: &JsObject, key: &PropertyKey) -> Option<JsValue> {
    match walk(object, key)? {
        Walk::Data(value) => Some(value),
        Walk::Absent => Some(JsValue::undefined()),
        Walk::Accessor => None,
    }
}

/// [[HasProperty]] (ECMA-262 §10.1.7.1 OrdinaryHasProperty) over plain
/// objects; `None` when Boa has to do it.
pub(crate) fn fast_has(object: &JsObject, key: &PropertyKey) -> Option<bool> {
    Some(!matches!(walk(object, key)?, Walk::Absent))
}

/// Whether [[Set]] (ECMA-262 §10.1.9.2 OrdinarySetWithOwnDescriptor) of
/// `key` on `object` runs no script: every object up to the property is
/// plain and no setter is found. An array's `length` is excluded: defining
/// it converts the value (§10.4.2.4 ArraySetLength).
pub(crate) fn can_set_directly(object: &JsObject, key: &PropertyKey) -> bool {
    if object.is_array() && matches!(key, PropertyKey::String(s) if *s == js_string!("length")) {
        return false;
    }
    matches!(walk(object, key), Some(Walk::Data(_) | Walk::Absent))
}

/// `Object.keys(object)` (ECMA-262 §20.1.2.18) without running script and
/// without listing more than `max` keys: the first `max` keys and how many
/// there are. `Err` for a proxy; `Ok(None)` when the names listed take more
/// than `budget` (each counts [`SNAPSHOT_ITEM_BYTES`] and its length), in
/// which case no name beyond the budget was built.
///
/// A typed array or String object counts its integer indices from its
/// length; any other object's index keys are kept to the `max` smallest as
/// they are scanned.
pub(crate) fn own_keys_within(
    object: &JsObject,
    max: usize,
    mut budget: usize,
    context: &mut Context,
) -> Result<Option<(Vec<String>, usize)>, Opaque> {
    if object.is::<Proxy>() {
        return Err(Opaque);
    }
    // Indices an exotic object has beyond its stored properties.
    let exotic_len = if object.is::<TypedArray>() {
        JsTypedArray::from_object(object.clone())
            .and_then(|array| array.length(context))
            .unwrap_or(0)
    } else if let Some(string) = object.downcast_ref::<JsString>() {
        string.len()
    } else {
        0
    };
    // Stored properties: ordinary [[OwnPropertyKeys]] (§10.1.11.1) order,
    // index keys ascending, then string keys in creation order.
    let (indices, index_count, names) = {
        let borrowed = object.try_borrow().map_err(|_| Opaque)?;
        let properties = borrowed.properties();
        let mut smallest: BinaryHeap<u32> = BinaryHeap::new();
        let mut index_count = 0usize;
        for (index, descriptor) in properties.index_properties() {
            if !descriptor.enumerable().unwrap_or(false) {
                continue;
            }
            index_count += 1;
            smallest.push(index);
            if smallest.len() > max {
                smallest.pop();
            }
        }
        let names: Vec<PropertyKey> = borrowed
            .shape()
            .keys()
            .into_iter()
            .filter(|key| matches!(key, PropertyKey::String(_)))
            .collect();
        (smallest.into_sorted_vec(), index_count, names)
    };
    // A typed array's indices are virtual; a String object's stored index
    // properties start after its characters.
    let mut keys: Vec<String> = Vec::with_capacity(max.min(64));
    let exotic_shown = exotic_len.min(max);
    let mut index_names = (0..exotic_shown).map(|i| i.to_string()).chain(
        indices
            .into_iter()
            .filter(|&i| usize::try_from(i).unwrap_or(usize::MAX) >= exotic_len)
            .map(|i| i.to_string()),
    );
    while keys.len() < max
        && let Some(name) = index_names.next()
    {
        budget = match budget.checked_sub(SNAPSHOT_ITEM_BYTES + name.len()) {
            Some(left) => left,
            None => return Ok(None),
        };
        keys.push(name);
    }
    let mut total = exotic_len.saturating_add(index_count);
    for name in names {
        // The plain path reads storage directly; others go through their
        // own [[GetOwnProperty]] (no script for non-proxies).
        let enumerable = match own(object, &name, context) {
            Ok(Some(Own::Data { enumerable, .. } | Own::Accessor { enumerable, .. })) => enumerable,
            Ok(None) | Err(Opaque) => false,
        };
        if !enumerable {
            continue;
        }
        total = total.saturating_add(1);
        if keys.len() < max
            && let PropertyKey::String(name) = &name
        {
            budget = match budget.checked_sub(SNAPSHOT_ITEM_BYTES) {
                Some(left) => left,
                None => return Ok(None),
            };
            match rust_string_within(name, &mut budget) {
                Some(name) => keys.push(name),
                None => return Ok(None),
            }
        }
    }
    Ok(Some((keys, total)))
}

/// The tag `Object.prototype.toString` (ECMA-262 §20.1.3.6) shows for
/// `object`, without running script: an `@@toStringTag` data property found
/// on the prototype chain, else the built-in tag. When the lookup meets a
/// getter or a proxy, the built-in tag is used.
pub(crate) fn to_string_tag(object: &JsObject, context: &mut Context) -> String {
    // A legacy platform object's symbol-keyed properties and prototype are
    // its target's (WebIDL §3.9).
    let subject = legacy::target_of(object, context).unwrap_or_else(|| object.clone());
    match lookup(
        &subject,
        &PropertyKey::from(JsSymbol::to_string_tag()),
        context,
    ) {
        Lookup::Data(tag) => {
            if let Some(tag) = tag.as_string() {
                return rust_string(&tag);
            }
        }
        Lookup::Absent => {
            // No tag on the chain: the original toString only computes the
            // built-in tag (it runs no script for a non-proxy object).
            let original = super::state::shared(context)
                .originals()
                .map(|o| o.object_to_string);
            if !subject.is::<Proxy>()
                && let Some(original) = original
                && let Ok(text) = original.call(&subject.clone().into(), &[], context)
                && let Some(text) = text.as_string()
            {
                let text = rust_string(&text);
                if let Some(tag) = text
                    .strip_prefix("[object ")
                    .and_then(|t| t.strip_suffix(']'))
                {
                    return tag.to_string();
                }
            }
        }
        Lookup::Opaque => {}
    }
    builtin_tag(object)
}

/// The built-in tag of steps 5–14 of `Object.prototype.toString`, for the
/// kinds of object the host can tell apart without script.
fn builtin_tag(object: &JsObject) -> String {
    let tag = if object.is_array() {
        "Array"
    } else if object.is_callable() {
        "Function"
    } else if object.is::<ErrorData>() {
        "Error"
    } else if object.is::<JsString>() {
        "String"
    } else {
        "Object"
    };
    tag.to_string()
}
