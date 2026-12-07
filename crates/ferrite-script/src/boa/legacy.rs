//! Legacy platform objects (WebIDL §3.9): `NodeList`, `HTMLCollection`,
//! `DOMStringMap` and the other objects with indexed or named properties.
//!
//! Their internal methods are not ECMAScript's ordinary ones. Boa keeps
//! custom internal methods private to the engine, so a legacy platform
//! object is a Proxy (ECMA-262 §10.5) whose traps run WebIDL's algorithms:
//!
//! - the **target** is an ordinary object carrying the host data and the
//!   [`LegacyHooks`] ([`LegacyTarget`]); its prototype is the interface
//!   prototype object and its own properties are the object's expandos;
//! - the **handler** is one null-prototype object per realm whose traps are
//!   the native functions below. Page script never sees the handler or the
//!   target.
//!
//! Without `getPrototypeOf`/`setPrototypeOf`/`isExtensible` traps those
//! operations reach the target, so `instanceof`, `Object.getPrototypeOf`
//! and `typeof` behave as for any platform object; `Object.prototype
//! .toString` finds the interface's `@@toStringTag` through the `get` trap.
//! The traps never break a Proxy invariant: indexed and named properties
//! are reported configurable, and the target stays extensible (the
//! `preventExtensions` trap refuses, as WebIDL §3.9.5 does).
//!
//! [`Realm::host_data`](crate::Realm::host_data) must see through these
//! proxies (brand checks on `this`) and through nothing else, so `new
//! Proxy(list, {})` from the page is no `NodeList`. Each of our proxies
//! records its target in its own property storage — which a Proxy never
//! consults, since every operation on it goes to the handler — under a
//! symbol private to the realm. A page proxy has no such entry; an
//! ordinary object cannot share a proxy's storage layout because page
//! script cannot name the symbol.
//!
//! Deviations from WebIDL, forced by Proxy invariants:
//! - `[[DefineOwnProperty]]` with `configurable: false` on an indexed or
//!   named property still runs the setter (§3.9.3) but reports failure,
//!   so `Object.defineProperty` throws where WebIDL would succeed;
//! - property names that are not valid UTF-16 (lone surrogates) are never
//!   supported property names: they behave as ordinary properties.
//!
//! And one inherited from Boa: `for-in` walks a Proxy's own [[Prototype]]
//! slot (%Object.prototype% for every Proxy) instead of calling
//! [[GetPrototypeOf]], so it lists a legacy platform object's own keys but
//! not its interface's prototype members. Pointing that slot at the
//! interface prototype would fix the listing but let a page build a
//! prototype cycle Boa's `for-in` never leaves (ordinary cycle checks stop
//! at a Proxy), so the slot keeps Boa's value.

use std::collections::HashSet;

use boa_engine::builtins::object::OrdinaryObject;
use boa_engine::builtins::proxy::Proxy;
use boa_engine::error::RuntimeLimitError;
use boa_engine::object::FunctionObjectBuilder;
use boa_engine::object::builtins::JsArray;
use boa_engine::property::{PropertyDescriptor, PropertyKey};
use boa_engine::{
    Context, JsData, JsNativeError, JsObject, JsResult, JsSymbol, JsValue, NativeFunction,
    js_string,
};
use boa_gc::{Finalize, Trace};

use crate::api::{HostData, LegacyHooks};

use super::convert::{js_string, throw_to_js, to_js, to_value};
use super::guard;
use super::interfaces::enter_native;
use super::realm::BoaRealm;
use super::state::{HostSlot, Originals, shared};

/// How many prototypes the named property visibility algorithm visits
/// before giving up (only a chain of page proxies reporting ever-new
/// prototypes is this long). Exceeding it is the uncatchable
/// recursion-limit error.
const MAX_PROTOTYPE_CHAIN: usize = 10_000;

/// The target of a legacy platform object's proxy.
#[derive(Trace, Finalize, JsData)]
pub(crate) struct LegacyTarget {
    #[unsafe_ignore_trace]
    slot: HostSlot,
    #[unsafe_ignore_trace]
    hooks: &'static LegacyHooks,
}

/// The realm's handler object and private link symbol.
#[derive(Clone)]
pub(crate) struct LegacySetup {
    handler: JsObject,
    link: JsSymbol,
}

type Trap = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;

/// The handler's traps: (name, length, function).
const TRAPS: [(&str, usize, Trap); 8] = [
    (
        "getOwnPropertyDescriptor",
        2,
        trap_get_own_property_descriptor,
    ),
    ("defineProperty", 3, trap_define_property),
    ("has", 2, trap_has),
    ("get", 3, trap_get),
    ("set", 4, trap_set),
    ("deleteProperty", 2, trap_delete_property),
    ("ownKeys", 1, trap_own_keys),
    ("preventExtensions", 1, trap_prevent_extensions),
];

/// The realm's [`LegacySetup`], created on first use. `None` only when Boa
/// has run out of symbols.
fn setup(context: &mut Context) -> Option<LegacySetup> {
    let state = shared(context);
    if let Some(setup) = state.legacy_setup() {
        return Some(setup);
    }
    let link = JsSymbol::new(Some(js_string!("legacy platform object")))?;
    let handler = JsObject::with_null_proto();
    for (name, length, trap) in TRAPS {
        let function =
            FunctionObjectBuilder::new(context.realm(), NativeFunction::from_fn_ptr(trap))
                .name(js_string(name))
                .length(length)
                .build();
        handler.insert_property(
            js_string(name),
            PropertyDescriptor::builder()
                .value(function)
                .writable(false)
                .enumerable(false)
                .configurable(false)
                .build(),
        );
    }
    let setup = LegacySetup { handler, link };
    state.set_legacy_setup(setup.clone());
    Some(setup)
}

/// A new legacy platform object with `prototype`. `Ok(None)` when the
/// proxy cannot be built (Boa out of symbols); the caller reports or falls
/// back. Fails with Boa's limit error at the recursion or value stack
/// limit: Boa checks those limits before it takes a native constructor's
/// operands off the value stack, so the check runs first
/// ([`guard::headroom`]).
pub(crate) fn new_object(
    context: &mut Context,
    prototype: JsObject,
    data: HostData,
    hooks: &'static LegacyHooks,
) -> JsResult<Option<JsObject>> {
    let Some(setup) = setup(context) else {
        return Ok(None);
    };
    guard::headroom(context, 0, guard::CONSTRUCT_VALUES)?;
    let slot = shared(context).new_slot(data);
    let target = JsObject::from_proto_and_data(Some(prototype), LegacyTarget { slot, hooks });
    let constructor = context.intrinsics().constructors().proxy().constructor();
    let Ok(proxy) = constructor.construct(
        &[target.clone().into(), setup.handler.into()],
        None,
        context,
    ) else {
        return Ok(None);
    };
    proxy.insert_property(
        setup.link,
        PropertyDescriptor::builder()
            .value(target)
            .writable(false)
            .enumerable(false)
            .configurable(false)
            .build(),
    );
    Ok(Some(proxy))
}

/// Whether `object` is one of this realm's legacy platform objects.
pub(crate) fn is_legacy(object: &JsObject, context: &Context) -> bool {
    target_of(object, context).is_some()
}

/// The target of `object` if it is one of this realm's legacy platform
/// objects.
pub(crate) fn target_of(object: &JsObject, context: &Context) -> Option<JsObject> {
    if !object.is::<Proxy>() {
        return None;
    }
    let link = shared(context).legacy_setup()?.link;
    let target = object
        .try_borrow()
        .ok()?
        .properties()
        .get(&PropertyKey::Symbol(link))?
        .value()?
        .as_object()?;
    target.is::<LegacyTarget>().then_some(target)
}

/// The host data of `object` if it is one of this realm's legacy platform
/// objects (`None` too once the realm is torn down).
pub(crate) fn host_data(object: &JsObject, context: &Context) -> Option<HostData> {
    let target = target_of(object, context)?;
    let legacy = target.downcast_ref::<LegacyTarget>()?;
    legacy.slot.borrow().clone()
}

/// Argument `i` of a trap.
fn arg(args: &[JsValue], i: usize) -> JsValue {
    args.get(i).cloned().unwrap_or_default()
}

/// The canonical array index (ECMA-262 §6.1.7) `key` is.
fn array_index(key: &PropertyKey) -> Option<u32> {
    match key {
        PropertyKey::Index(i) => Some(i.get()),
        PropertyKey::String(_) | PropertyKey::Symbol(_) => None,
    }
}

/// The property name `key` is, for named properties: any string key that
/// is valid UTF-16 (array indices included); `None` for symbols.
fn property_name(key: &PropertyKey) -> Option<String> {
    match key {
        PropertyKey::Index(i) => Some(i.get().to_string()),
        PropertyKey::String(s) => s.to_std_string().ok(),
        PropertyKey::Symbol(_) => None,
    }
}

fn originals(context: &Context) -> JsResult<Originals> {
    shared(context).originals().ok_or_else(|| {
        JsNativeError::typ()
            .with_message("built-ins unavailable")
            .into()
    })
}

/// ECMA-262 §6.2.6.4 FromPropertyDescriptor.
fn descriptor_object(desc: &PropertyDescriptor, context: &mut Context) -> JsResult<JsValue> {
    let object = JsObject::with_object_proto(context.intrinsics());
    if let Some(value) = desc.value() {
        object.create_data_property_or_throw(js_string!("value"), value.clone(), context)?;
    }
    if let Some(writable) = desc.writable() {
        object.create_data_property_or_throw(js_string!("writable"), writable, context)?;
    }
    if let Some(get) = desc.get() {
        object.create_data_property_or_throw(js_string!("get"), get.clone(), context)?;
    }
    if let Some(set) = desc.set() {
        object.create_data_property_or_throw(js_string!("set"), set.clone(), context)?;
    }
    if let Some(enumerable) = desc.enumerable() {
        object.create_data_property_or_throw(js_string!("enumerable"), enumerable, context)?;
    }
    if let Some(configurable) = desc.configurable() {
        object.create_data_property_or_throw(js_string!("configurable"), configurable, context)?;
    }
    Ok(object.into())
}

/// The prototype of `object` ([[GetPrototypeOf]], which only a Proxy can
/// intercept).
fn prototype_of(object: &JsObject, context: &mut Context) -> JsResult<Option<JsObject>> {
    if object.is::<Proxy>() {
        let proto = OrdinaryObject::get_prototype_of(
            &JsValue::undefined(),
            &[object.clone().into()],
            context,
        )?;
        return Ok(proto.as_object());
    }
    Ok(object.prototype())
}

/// A legacy platform object, as its traps see it.
struct Legacy {
    target: JsObject,
    /// `None` once the realm is torn down: no indexed or named properties.
    data: Option<HostData>,
    hooks: &'static LegacyHooks,
}

impl Legacy {
    /// The object behind a trap's target argument.
    fn of(args: &[JsValue]) -> JsResult<Self> {
        let not_legacy = || -> boa_engine::JsError {
            JsNativeError::typ()
                .with_message("not a legacy platform object")
                .into()
        };
        let target = args
            .first()
            .and_then(JsValue::as_object)
            .ok_or_else(not_legacy)?;
        let (data, hooks) = {
            let legacy = target
                .downcast_ref::<LegacyTarget>()
                .ok_or_else(not_legacy)?;
            (legacy.slot.borrow().clone(), legacy.hooks)
        };
        Ok(Self {
            target,
            data,
            hooks,
        })
    }

    fn supports_indexed(&self) -> bool {
        self.hooks.index_get.is_some()
    }

    fn supports_named(&self) -> bool {
        self.hooks.named_get.is_some()
    }

    // ----- hooks -----

    fn index_count(&self, context: &mut Context) -> JsResult<u32> {
        let (Some(f), Some(data)) = (self.hooks.index_count, &self.data) else {
            return Ok(0);
        };
        let result = f(&mut BoaRealm::new(&mut *context), data);
        result.map_err(|t| throw_to_js(&t, context))
    }

    fn index_get(&self, index: u32, context: &mut Context) -> JsResult<Option<JsValue>> {
        let (Some(f), Some(data)) = (self.hooks.index_get, &self.data) else {
            return Ok(None);
        };
        let result = f(&mut BoaRealm::new(&mut *context), data, index);
        result
            .map(|v| v.map(|v| to_js(&v)))
            .map_err(|t| throw_to_js(&t, context))
    }

    fn index_set(&self, index: u32, value: &JsValue, context: &mut Context) -> JsResult<()> {
        let (Some(f), Some(data)) = (self.hooks.index_set, &self.data) else {
            return Ok(());
        };
        let value = to_value(value);
        let result = f(&mut BoaRealm::new(&mut *context), data, index, &value);
        result.map_err(|t| throw_to_js(&t, context))
    }

    fn names(&self, context: &mut Context) -> JsResult<Vec<String>> {
        let (Some(f), Some(data)) = (self.hooks.names, &self.data) else {
            return Ok(Vec::new());
        };
        let result = f(&mut BoaRealm::new(&mut *context), data);
        result.map_err(|t| throw_to_js(&t, context))
    }

    fn named_get(&self, name: &str, context: &mut Context) -> JsResult<Option<JsValue>> {
        let (Some(f), Some(data)) = (self.hooks.named_get, &self.data) else {
            return Ok(None);
        };
        let result = f(&mut BoaRealm::new(&mut *context), data, name);
        result
            .map(|v| v.map(|v| to_js(&v)))
            .map_err(|t| throw_to_js(&t, context))
    }

    fn named_set(&self, name: &str, value: &JsValue, context: &mut Context) -> JsResult<()> {
        let (Some(f), Some(data)) = (self.hooks.named_set, &self.data) else {
            return Ok(());
        };
        let value = to_value(value);
        let result = f(&mut BoaRealm::new(&mut *context), data, name, &value);
        result.map_err(|t| throw_to_js(&t, context))
    }

    fn named_delete(&self, name: &str, context: &mut Context) -> JsResult<bool> {
        let (Some(f), Some(data)) = (self.hooks.named_delete, &self.data) else {
            return Ok(false);
        };
        let result = f(&mut BoaRealm::new(&mut *context), data, name);
        result.map_err(|t| throw_to_js(&t, context))
    }

    // ----- ordinary parts -----

    /// The target's own (expando) property `key`: OrdinaryGetOwnProperty,
    /// the target being an ordinary object.
    fn ordinary_own(&self, key: &PropertyKey) -> JsResult<Option<PropertyDescriptor>> {
        let target = self.target.try_borrow().map_err(|_| {
            boa_engine::JsError::from(
                JsNativeError::typ().with_message("legacy platform object is busy"),
            )
        })?;
        Ok(target.properties().get(key))
    }

    /// Whether a prototype of the object has an own property `key` (step 5
    /// of the named property visibility algorithm).
    fn prototype_chain_has(&self, key: &PropertyKey, context: &mut Context) -> JsResult<bool> {
        let mut proto = self.target.prototype();
        let mut visited = 0;
        while let Some(p) = proto {
            visited += 1;
            if visited > MAX_PROTOTYPE_CHAIN {
                return Err(RuntimeLimitError::Recursion.into());
            }
            if p.has_own_property(key.clone(), context)? {
                return Ok(true);
            }
            proto = prototype_of(&p, context)?;
        }
        Ok(false)
    }

    /// WebIDL §3.9 "named property visibility algorithm" for `key`
    /// (`name`), returning the named property's value when it is visible.
    ///
    /// The supported-name test (step 1) runs last: it is the only step that
    /// calls the host, and the other steps' answers do not depend on it.
    /// So `collection.length` never asks the host whether "length" is a
    /// name.
    fn visible_named(
        &self,
        key: &PropertyKey,
        name: &str,
        context: &mut Context,
    ) -> JsResult<Option<JsValue>> {
        // Step 2: an own property hides the named property.
        if self.ordinary_own(key)?.is_some() {
            return Ok(None);
        }
        // Steps 3–5: so does a property on the prototype chain, unless the
        // interface has [LegacyOverrideBuiltIns].
        if !self.hooks.override_builtins && self.prototype_chain_has(key, context)? {
            return Ok(None);
        }
        // Step 1.
        self.named_get(name, context)
    }

    /// WebIDL §3.9.1 LegacyPlatformObjectGetOwnProperty(O, P,
    /// ignoreNamedProps).
    fn get_own(
        &self,
        key: &PropertyKey,
        mut ignore_named: bool,
        context: &mut Context,
    ) -> JsResult<Option<PropertyDescriptor>> {
        // Step 1: indexed properties.
        if self.supports_indexed()
            && let Some(index) = array_index(key)
        {
            if let Some(value) = self.index_get(index, context)? {
                return Ok(Some(
                    PropertyDescriptor::builder()
                        .value(value)
                        .writable(self.hooks.index_set.is_some())
                        .enumerable(true)
                        .configurable(true)
                        .build(),
                ));
            }
            ignore_named = true;
        }
        // Step 2: named properties.
        if self.supports_named()
            && !ignore_named
            && let Some(name) = property_name(key)
            && let Some(value) = self.visible_named(key, &name, context)?
        {
            return Ok(Some(
                PropertyDescriptor::builder()
                    .value(value)
                    .writable(self.hooks.named_set.is_some())
                    .enumerable(!self.hooks.unenumerable_names)
                    .configurable(true)
                    .build(),
            ));
        }
        // Step 3.
        self.ordinary_own(key)
    }

    /// Whether `receiver` is this very object (its proxy).
    fn is_receiver(&self, receiver: &JsValue, context: &Context) -> bool {
        receiver
            .as_object()
            .and_then(|r| target_of(&r, context))
            .is_some_and(|t| JsObject::equals(&t, &self.target))
    }

    /// ECMA-262 §10.1.9.2 OrdinarySetWithOwnDescriptor(O, P, V, Receiver,
    /// ownDesc), O being this object.
    fn ordinary_set(
        &self,
        key: &JsValue,
        value: &JsValue,
        receiver: &JsValue,
        own: Option<PropertyDescriptor>,
        context: &mut Context,
    ) -> JsResult<bool> {
        let originals = originals(context)?;
        let own = match own {
            Some(own) => own,
            None => {
                if let Some(parent) = self.target.prototype() {
                    let done = originals.reflect_set.call(
                        &JsValue::undefined(),
                        &[parent.into(), key.clone(), value.clone(), receiver.clone()],
                        context,
                    )?;
                    return Ok(done.to_boolean());
                }
                PropertyDescriptor::builder()
                    .value(JsValue::undefined())
                    .writable(true)
                    .enumerable(true)
                    .configurable(true)
                    .build()
            }
        };
        if own.is_accessor_descriptor() {
            let Some(setter) = own.set().and_then(JsValue::as_object) else {
                return Ok(false);
            };
            setter.call(receiver, std::slice::from_ref(value), context)?;
            return Ok(true);
        }
        if own.writable() != Some(true) {
            return Ok(false);
        }
        let Some(receiver) = receiver.as_object() else {
            return Ok(false);
        };
        let existing = OrdinaryObject::get_own_property_descriptor(
            &JsValue::undefined(),
            &[receiver.clone().into(), key.clone()],
            context,
        )?;
        if existing.is_undefined() {
            let key = key.to_property_key(context)?;
            return receiver.create_data_property(key, value.clone(), context);
        }
        let existing = existing.to_property_descriptor(context)?;
        if existing.is_accessor_descriptor() || existing.writable() != Some(true) {
            return Ok(false);
        }
        let value_only = JsObject::with_object_proto(context.intrinsics());
        value_only.create_data_property_or_throw(js_string!("value"), value.clone(), context)?;
        let done = originals.reflect_define_property.call(
            &JsValue::undefined(),
            &[receiver.into(), key.clone(), value_only.into()],
            context,
        )?;
        Ok(done.to_boolean())
    }
}

// ----- traps -----

/// [[GetOwnProperty]] (WebIDL §3.9.1).
fn trap_get_own_property_descriptor(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;
    let o = Legacy::of(args)?;
    let key = arg(args, 1).to_property_key(context)?;
    match o.get_own(&key, false, context)? {
        Some(desc) => descriptor_object(&desc, context),
        None => Ok(JsValue::undefined()),
    }
}

/// [[Get]]: ECMA-262 §10.1.8.1 OrdinaryGet over the legacy
/// [[GetOwnProperty]].
fn trap_get(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;
    let o = Legacy::of(args)?;
    let key_value = arg(args, 1);
    let key = key_value.to_property_key(context)?;
    let receiver = arg(args, 2);
    match o.get_own(&key, false, context)? {
        Some(desc) if desc.is_accessor_descriptor() => {
            match desc.get().and_then(JsValue::as_object) {
                Some(getter) => getter.call(&receiver, &[], context),
                None => Ok(JsValue::undefined()),
            }
        }
        Some(desc) => Ok(desc.value().cloned().unwrap_or_default()),
        None => match o.target.prototype() {
            Some(parent) => originals(context)?.reflect_get.call(
                &JsValue::undefined(),
                &[parent.into(), key_value, receiver],
                context,
            ),
            None => Ok(JsValue::undefined()),
        },
    }
}

/// [[HasProperty]]: ECMA-262 §10.1.7.1 OrdinaryHasProperty over the legacy
/// [[GetOwnProperty]].
fn trap_has(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;
    let o = Legacy::of(args)?;
    let key = arg(args, 1).to_property_key(context)?;
    if o.get_own(&key, false, context)?.is_some() {
        return Ok(true.into());
    }
    match o.target.prototype() {
        Some(parent) => Ok(parent.has_property(key, context)?.into()),
        None => Ok(false.into()),
    }
}

/// [[Set]] (WebIDL §3.9.2).
fn trap_set(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;
    let o = Legacy::of(args)?;
    let key_value = arg(args, 1);
    let key = key_value.to_property_key(context)?;
    let value = arg(args, 2);
    let receiver = arg(args, 3);
    // Step 1: the setters run only when the object is the receiver.
    if o.is_receiver(&receiver, context) {
        if o.hooks.index_set.is_some()
            && let Some(index) = array_index(&key)
        {
            o.index_set(index, &value, context)?;
            return Ok(true.into());
        }
        if o.hooks.named_set.is_some()
            && let Some(name) = property_name(&key)
        {
            o.named_set(&name, &value, context)?;
            return Ok(true.into());
        }
    }
    // Steps 2–3.
    let own = o.get_own(&key, true, context)?;
    Ok(o.ordinary_set(&key_value, &value, &receiver, own, context)?
        .into())
}

/// [[DefineOwnProperty]] (WebIDL §3.9.3).
fn trap_define_property(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;
    let o = Legacy::of(args)?;
    let key_value = arg(args, 1);
    let key = key_value.to_property_key(context)?;
    let desc_value = arg(args, 2);
    let desc = desc_value.to_property_descriptor(context)?;
    // A Proxy may not report a non-configurable property its target lacks:
    // the setter runs, but the definition is reported as failed.
    let permanent = desc.configurable() == Some(false);
    // Step 1: indexed properties.
    if o.supports_indexed()
        && let Some(index) = array_index(&key)
    {
        if !desc.is_data_descriptor() || o.hooks.index_set.is_none() {
            return Ok(false.into());
        }
        let value = desc.value().cloned().unwrap_or_default();
        o.index_set(index, &value, context)?;
        return Ok((!permanent).into());
    }
    // Step 2: named properties.
    if o.supports_named()
        && let Some(name) = property_name(&key)
    {
        let creating = o.named_get(&name, context)?.is_none();
        if o.hooks.override_builtins || o.ordinary_own(&key)?.is_none() {
            if !creating && o.hooks.named_set.is_none() {
                return Ok(false.into());
            }
            if o.hooks.named_set.is_some() {
                if !desc.is_data_descriptor() {
                    return Ok(false.into());
                }
                let value = desc.value().cloned().unwrap_or_default();
                o.named_set(&name, &value, context)?;
                return Ok((!permanent).into());
            }
        }
    }
    // Step 3: OrdinaryDefineOwnProperty on the (ordinary) target.
    originals(context)?.reflect_define_property.call(
        &JsValue::undefined(),
        &[o.target.clone().into(), key_value, desc_value],
        context,
    )
}

/// [[Delete]] (WebIDL §3.9.4).
fn trap_delete_property(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;
    let o = Legacy::of(args)?;
    let key_value = arg(args, 1);
    let key = key_value.to_property_key(context)?;
    // Step 1: an existing indexed property cannot be deleted.
    if o.supports_indexed()
        && let Some(index) = array_index(&key)
    {
        return Ok(o.index_get(index, context)?.is_none().into());
    }
    // Step 2: a visible named property goes through the deleter.
    if o.supports_named()
        && let Some(name) = property_name(&key)
        && o.visible_named(&key, &name, context)?.is_some()
    {
        if o.hooks.named_delete.is_none() {
            return Ok(false.into());
        }
        return Ok(o.named_delete(&name, context)?.into());
    }
    // Steps 3–4: the ordinary deletion on the target.
    originals(context)?.delete_property.call(
        &JsValue::undefined(),
        &[o.target.clone().into(), key_value],
        context,
    )
}

/// [[OwnPropertyKeys]] (WebIDL §3.9.6): supported indices in ascending
/// order, visible supported names in the interface's order, then the
/// expandos (strings, then symbols, as the target orders them).
fn trap_own_keys(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;
    let o = Legacy::of(args)?;
    let mut keys: Vec<JsValue> = Vec::new();
    if o.supports_indexed() {
        let count = o.index_count(context)?;
        keys.reserve(usize::try_from(count).unwrap_or(0));
        keys.extend((0..count).map(|i| JsValue::from(js_string(&i.to_string()))));
    }
    if o.supports_named() {
        let mut seen: HashSet<String> = HashSet::new();
        for name in o.names(context)? {
            let key = PropertyKey::from(js_string(&name));
            // An array index of an object with indexed properties is never
            // a named property (§3.9.1 step 1.3).
            if o.supports_indexed() && array_index(&key).is_some() {
                continue;
            }
            if seen.contains(&name) {
                continue;
            }
            if o.visible_named(&key, &name, context)?.is_some() {
                keys.push(js_string(&name).into());
                seen.insert(name);
            }
        }
    }
    for key in o.target.own_property_keys(context)? {
        keys.push(key.into());
    }
    Ok(JsArray::from_iter(keys, context).into())
}

/// [[PreventExtensions]] (WebIDL §3.9.5): legacy platform objects stay
/// extensible.
fn trap_prevent_extensions(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(false.into())
}
