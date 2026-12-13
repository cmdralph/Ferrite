//! Native functions, WebIDL interface objects and platform objects.
//!
//! Every Rust function exposed to JavaScript goes through [`trampoline`]: a
//! `Copy` Boa closure whose captures ([`NativeCaptures`]) carry the
//! [`NativeFn`] pointer and the function's host data. The trampoline
//! converts the arguments, hands the native a [`BoaRealm`] view over the
//! `&mut Context` Boa passed in — the same realm, re-entrantly — and
//! converts the result back.

use boa_engine::builtins::object::OrdinaryObject;
use boa_engine::error::RuntimeLimitError;
use boa_engine::object::FunctionObjectBuilder;
use boa_engine::property::PropertyDescriptor;
use boa_engine::{
    Context, JsData, JsError, JsObject, JsResult, JsString, JsSymbol, JsValue, NativeFunction,
};
use boa_gc::{Finalize, Trace};

use crate::api::{
    CallArgs, ErrorKind, HostData, InterfaceDef, MethodDef, NativeFn, Object, Throw, Value,
};

use super::convert::{
    js_object, js_string, js_to_throw, new_error, object, throw_to_js, to_js, to_value,
};
use super::realm::BoaRealm;
use super::state::{HostSlot, InterfaceEntry, shared};

/// How deeply natives may nest (native → JavaScript → native …). Boa
/// counts these re-entries against `Limits::recursion` too, but each level
/// costs far more Rust stack than a JavaScript call (the native's own
/// frames plus a nested interpreter loop), so this tighter bound keeps a
/// recursion through natives inside the tab thread's 16 MiB stack.
/// Exceeding it is Boa's uncatchable recursion-limit error.
pub(crate) const MAX_NATIVE_DEPTH: usize = 256;

/// What a native function is.
#[derive(Clone, Copy)]
enum NativeKind {
    /// A plain function (`new_function`, operations, accessors).
    Function,
    /// A WebIDL interface object (WebIDL §3.7.1): throws when called
    /// without `new`, and when it has no constructor operation.
    Interface(&'static str),
}

/// The captures of a native function.
///
/// Nothing in here is traced: the function pointer and kind hold no `Gc`
/// handles, and the host data is opaque to the collector (see
/// [`HostSlot`] for what that means for cycles).
#[derive(Trace, Finalize)]
struct NativeCaptures {
    #[unsafe_ignore_trace]
    f: Option<NativeFn>,
    #[unsafe_ignore_trace]
    data: Option<HostSlot>,
    #[unsafe_ignore_trace]
    kind: NativeKind,
}

/// The internal slot of a platform object holding its host
/// data (WebIDL §3.9 "platform objects").
#[derive(Trace, Finalize, JsData)]
pub(crate) struct PlatformData {
    #[unsafe_ignore_trace]
    slot: HostSlot,
}

/// Restores the native call depth when a native returns (or unwinds).
pub(crate) struct DepthGuard {
    state: std::rc::Rc<super::state::Shared>,
    depth: usize,
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        self.state.set_native_depth(self.depth);
    }
}

/// Count one more level of native nesting ([`MAX_NATIVE_DEPTH`]) until the
/// guard drops; past the bound, Boa's uncatchable recursion-limit error.
pub(crate) fn enter_native(context: &Context) -> JsResult<DepthGuard> {
    let state = shared(context);
    let depth = state.native_depth();
    if depth >= MAX_NATIVE_DEPTH {
        return Err(RuntimeLimitError::Recursion.into());
    }
    state.set_native_depth(depth + 1);
    Ok(DepthGuard { state, depth })
}

/// The Boa entry point of every native function.
fn trampoline(
    this: &JsValue,
    args: &[JsValue],
    captures: &NativeCaptures,
    context: &mut Context,
) -> JsResult<JsValue> {
    let _guard = enter_native(context)?;

    // Boa passes NewTarget as `this` when a constructor is constructed,
    // and `undefined` when it is merely called (ECMA-262 §10.3.1, §10.3.2).
    let (this, new_target) = match captures.kind {
        NativeKind::Function => (to_value(this), None),
        NativeKind::Interface(name) => {
            let Some(new_target) = this.as_object() else {
                let message = if captures.f.is_some() {
                    format!("Failed to construct '{name}': Please use the 'new' operator")
                } else {
                    "Illegal constructor".to_string()
                };
                return Err(native_error(ErrorKind::TypeError, &message, context));
            };
            if captures.f.is_none() {
                return Err(native_error(
                    ErrorKind::TypeError,
                    "Illegal constructor",
                    context,
                ));
            }
            (Value::Undefined, Some(object(new_target)))
        }
    };
    let Some(f) = captures.f else {
        return Ok(JsValue::undefined());
    };
    let data: Option<HostData> = captures
        .data
        .as_ref()
        .and_then(|slot| slot.borrow().clone());
    let args: Vec<Value> = args.iter().map(to_value).collect();
    let call = CallArgs {
        this: &this,
        args: &args,
        new_target: new_target.as_ref(),
        data: data.as_ref(),
    };
    let result = f(&mut BoaRealm::new(&mut *context), &call);
    match result {
        Ok(value) => Ok(to_js(&value)),
        Err(thrown) => Err(throw_to_js(&thrown, context)),
    }
}

/// A new error of `kind` as a Boa completion.
fn native_error(kind: ErrorKind, message: &str, context: &mut Context) -> JsError {
    let thrown = new_error(kind, message, context);
    throw_to_js(&thrown, context)
}

/// A built-in function object (ECMA-262 §10.3) running `f`.
fn build_function(
    context: &mut Context,
    name: JsString,
    length: u32,
    f: Option<NativeFn>,
    data: Option<HostSlot>,
    kind: NativeKind,
) -> JsObject {
    let captures = NativeCaptures { f, data, kind };
    let function = NativeFunction::from_copy_closure_with_captures(trampoline, captures);
    let realm = context.realm().clone();
    FunctionObjectBuilder::new(&realm, function)
        .name(name)
        .length(usize::try_from(length).unwrap_or(usize::MAX))
        .constructor(matches!(kind, NativeKind::Interface(_)))
        .build()
        .into()
}

/// `Realm::new_function`: a non-constructor built-in function.
pub(crate) fn new_function(
    context: &mut Context,
    name: &str,
    length: u32,
    f: NativeFn,
    data: Option<HostData>,
) -> JsObject {
    let slot = data.map(|data| shared(context).new_slot(data));
    build_function(
        context,
        js_string(name),
        length,
        Some(f),
        slot,
        NativeKind::Function,
    )
}

/// An accessor function named `"get key"` / `"set key"` (WebIDL §3.7.6).
pub(crate) fn accessor_function(
    context: &mut Context,
    prefix: &str,
    key: &str,
    f: NativeFn,
    data: Option<HostSlot>,
) -> JsObject {
    let length = u32::from(prefix == "set");
    build_function(
        context,
        js_string(&format!("{prefix} {key}")),
        length,
        Some(f),
        data,
        NativeKind::Function,
    )
}

/// Define `key` on `target` or throw.
fn define(
    target: &JsObject,
    key: impl Into<boa_engine::property::PropertyKey>,
    descriptor: PropertyDescriptor,
    context: &mut Context,
) -> Result<(), Throw> {
    target
        .define_property_or_throw(key, descriptor, context)
        .map(drop)
        .map_err(|e| js_to_throw(e, context))
}

/// A data property descriptor.
fn data(
    value: JsValue,
    writable: bool,
    enumerable: bool,
    configurable: bool,
) -> PropertyDescriptor {
    PropertyDescriptor::builder()
        .value(value)
        .writable(writable)
        .enumerable(enumerable)
        .configurable(configurable)
        .build()
}

/// Install regular (or static) operations: writable, enumerable,
/// configurable methods (WebIDL §3.7.5).
fn install_operations(
    target: &JsObject,
    methods: &[MethodDef],
    context: &mut Context,
) -> Result<(), Throw> {
    for method in methods {
        let function = build_function(
            context,
            js_string(method.name),
            method.length,
            Some(method.f),
            None,
            NativeKind::Function,
        );
        define(
            target,
            js_string(method.name),
            data(function.into(), true, true, true),
            context,
        )?;
    }
    Ok(())
}

/// `Realm::define_legacy_factory` (WebIDL §3.7.2 legacy factory
/// functions).
pub(crate) fn define_legacy_factory(
    context: &mut Context,
    name: &'static str,
    interface: &str,
    constructor: NativeFn,
    length: u32,
) -> Result<(), Throw> {
    let Some(entry) = shared(context).interface(interface) else {
        return Err(new_error(
            ErrorKind::TypeError,
            &format!("legacy factory function '{name}' of unknown interface '{interface}'"),
            context,
        ));
    };
    // A built-in function with %Function.prototype% as [[Prototype]],
    // constructing only under `new`.
    let function = build_function(
        context,
        js_string(name),
        length,
        Some(constructor),
        None,
        NativeKind::Interface(name),
    );
    define(
        &function,
        js_string("prototype"),
        data(entry.prototype.into(), false, false, false),
        context,
    )?;
    let global = context.global_object();
    define(
        &global,
        js_string(name),
        data(function.into(), true, false, true),
        context,
    )
}

/// `Realm::define_interface` (WebIDL §3.7.1 interface object, §3.7.3
/// interface prototype object, §3.7.4–3.7.6 members).
pub(crate) fn define_interface(context: &mut Context, def: &InterfaceDef) -> Result<(), Throw> {
    let state = shared(context);
    if state.has_interface(def.name) {
        return Err(new_error(
            ErrorKind::TypeError,
            &format!("interface '{}' is already defined", def.name),
            context,
        ));
    }
    let parent = match def.parent {
        Some(parent) => match state.interface(parent) {
            Some(entry) => Some(entry),
            None => {
                return Err(new_error(
                    ErrorKind::TypeError,
                    &format!(
                        "interface '{}' inherits from unknown interface '{parent}'",
                        def.name
                    ),
                    context,
                ));
            }
        },
        None => None,
    };

    // The interface prototype object: [[Prototype]] is the parent's
    // interface prototype object, else %Object.prototype% (§3.7.3).
    let prototype_parent = parent.as_ref().map_or_else(
        || context.intrinsics().constructors().object().prototype(),
        |p| p.prototype.clone(),
    );
    let prototype = JsObject::from_proto_and_data(Some(prototype_parent), OrdinaryObject);

    // The interface object: a constructor whose [[Prototype]] is the
    // parent's interface object, else %Function.prototype% (§3.7.1).
    let interface = build_function(
        context,
        js_string(def.name),
        def.constructor_length,
        def.constructor,
        None,
        NativeKind::Interface(def.name),
    );
    if let Some(parent) = &parent {
        interface.set_prototype(Some(parent.interface.clone()));
    }
    define(
        &interface,
        js_string("prototype"),
        data(prototype.clone().into(), false, false, false),
        context,
    )?;
    define(
        &prototype,
        js_string("constructor"),
        data(interface.clone().into(), true, false, true),
        context,
    )?;

    // Constants (§3.7.4): on both, read-only, enumerable, permanent.
    for constant in def.constants {
        for target in [&interface, &prototype] {
            define(
                target,
                js_string(constant.name),
                data(JsValue::from(constant.value), false, true, false),
                context,
            )?;
        }
    }
    install_operations(&prototype, def.methods, context)?;
    install_operations(&interface, def.static_methods, context)?;

    // Attributes (§3.7.6): enumerable, configurable accessors.
    for attribute in def.attributes {
        let get = accessor_function(context, "get", attribute.name, attribute.get, None);
        let set = attribute
            .set
            .map(|set| accessor_function(context, "set", attribute.name, set, None));
        let descriptor = PropertyDescriptor::builder()
            .get(get)
            .set(set.map_or_else(JsValue::undefined, JsValue::from))
            .enumerable(true)
            .configurable(true)
            .build();
        define(&prototype, js_string(attribute.name), descriptor, context)?;
    }

    // @@toStringTag (§3.7.3): the interface name, configurable only.
    define(
        &prototype,
        JsSymbol::to_string_tag(),
        data(js_string(def.name).into(), false, false, true),
        context,
    )?;

    if def.global {
        let global = context.global_object();
        define(
            &global,
            js_string(def.name),
            data(interface.clone().into(), true, false, true),
            context,
        )?;
    }
    state.add_interface(
        def.name,
        InterfaceEntry {
            interface,
            prototype,
        },
    );
    Ok(())
}

/// `Realm::new_platform_object_with_proto`.
pub(crate) fn new_platform_object(
    context: &mut Context,
    prototype: JsObject,
    data: HostData,
) -> JsObject {
    let slot = shared(context).new_slot(data);
    JsObject::from_proto_and_data(Some(prototype), PlatformData { slot })
}

/// `Realm::host_data`: the host data of a platform object, legacy
/// platform objects included (see [`super::legacy`]).
pub(crate) fn host_data(o: &Object, context: &Context) -> Option<HostData> {
    let object = js_object(o)?;
    if let Some(platform) = object.downcast_ref::<PlatformData>() {
        return platform.slot.borrow().clone();
    }
    super::legacy::host_data(&object, context)
}

/// `Realm::new_iterator_prototype`.
pub(crate) fn new_iterator_prototype(
    context: &mut Context,
    tag: &str,
    next: NativeFn,
) -> Result<JsObject, Throw> {
    let parent = context.intrinsics().constructors().iterator().prototype();
    let prototype = JsObject::from_proto_and_data(Some(parent), OrdinaryObject);
    let next = new_function(context, "next", 0, next, None);
    define(
        &prototype,
        js_string("next"),
        data(next.into(), true, true, true),
        context,
    )?;
    define(
        &prototype,
        JsSymbol::to_string_tag(),
        data(js_string(tag).into(), false, false, true),
        context,
    )?;
    Ok(prototype)
}

/// `Realm::define_iterator_method`.
pub(crate) fn define_iterator_method(
    context: &mut Context,
    target: &JsObject,
    method: JsObject,
) -> Result<(), Throw> {
    define(
        target,
        JsSymbol::iterator(),
        data(method.into(), true, false, true),
        context,
    )
}

/// `Realm::define_indexed_iteration`: `@@iterator` (non-enumerable, WebIDL
/// §3.7.9) and, for value iterators, `entries`, `keys`, `values` and
/// `forEach` (enumerable, like operations, §3.7.10) — all
/// %Array.prototype%'s own functions, read before any page script runs.
pub(crate) fn define_indexed_iteration(
    context: &mut Context,
    name: &str,
    value_iterator: bool,
) -> Result<(), Throw> {
    let Some(entry) = shared(context).interface(name) else {
        return Err(new_error(
            ErrorKind::TypeError,
            &format!("unknown interface '{name}'"),
            context,
        ));
    };
    let array_prototype = context.intrinsics().constructors().array().prototype();
    let get = |key: &str, context: &mut Context| {
        array_prototype
            .get(js_string(key), context)
            .map_err(|e| js_to_throw(e, context))
    };
    let values = get("values", context)?;
    define(
        &entry.prototype,
        JsSymbol::iterator(),
        data(values.clone(), true, false, true),
        context,
    )?;
    if value_iterator {
        for key in ["entries", "keys", "forEach"] {
            let f = get(key, context)?;
            define(
                &entry.prototype,
                js_string(key),
                data(f, true, true, true),
                context,
            )?;
        }
        define(
            &entry.prototype,
            js_string("values"),
            data(values, true, true, true),
            context,
        )?;
    }
    Ok(())
}
