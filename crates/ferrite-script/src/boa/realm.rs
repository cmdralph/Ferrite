//! The [`Realm`] implementation.
//!
//! [`BoaRealm`] is generic over how it reaches its [`Context`]: the realm
//! the host owns holds the context ([`super::OwnedContext`]); a native gets
//! a `BoaRealm<&mut Context>` over the context Boa lent it. Both see the
//! same realm, because everything the realm keeps lives in the context or
//! its [`super::state::Shared`] state.

use std::borrow::{BorrowMut, Cow};
use std::path::Path;

use boa_engine::builtins::object::OrdinaryObject;
use boa_engine::builtins::proxy::Proxy;
use boa_engine::object::builtins::{
    AlignedVec, JsArray, JsArrayBuffer, JsDataView, JsPromise, JsTypedArray, JsUint8Array,
};
use boa_engine::property::PropertyDescriptor;
use boa_engine::{
    Context, JsError, JsObject, JsResult, JsSymbol, JsValue, Script, Source, js_string,
};

use crate::api::{
    Builtin, Deferred, ErrorKind, ErrorMessage, ErrorReport, HostData, InterfaceDef, LegacyHooks,
    MAX_STRING_LENGTH, Microtask, NativeFn, Object, Opaque, OwnProperty, PropertyDef, Realm,
    SNAPSHOT_ITEM_BYTES, ScriptOrigin, Throw, Value, ViewKind,
};

use super::convert::{
    PrimitiveHandle, expect_object, js_object, js_string, js_to_throw, new_error, object,
    rust_string, throw_to_js, to_js, to_value,
};
use super::state::{Pending, shared};
use super::{errors, guard, interfaces, jobs, legacy, nesting, props, structured};

/// Inline scripts deeper into a document than this many lines report
/// positions relative to this line (the newline padding that shifts Boa's
/// positions is capped so a bogus `start_line` cannot allocate gigabytes).
const MAX_LINE_PADDING: u32 = 1_000_000;

/// A realm over a Boa [`Context`].
pub(crate) struct BoaRealm<C> {
    context: C,
}

impl<C: BorrowMut<Context>> BoaRealm<C> {
    pub(crate) fn new(context: C) -> Self {
        Self { context }
    }

    fn cx(&mut self) -> &mut Context {
        self.context.borrow_mut()
    }

    fn cx_ref(&self) -> &Context {
        self.context.borrow()
    }
}

/// Run a Boa operation that runs no script, converting its abrupt
/// completion.
fn attempt<T>(
    context: &mut Context,
    f: impl FnOnce(&mut Context) -> JsResult<T>,
) -> Result<T, Throw> {
    f(context).map_err(|e| js_to_throw(e, context))
}

/// Run a Boa operation that may run script inside the guard frame
/// ([`guard::guarded`]: whatever a failing call leaves on Boa's value
/// stack is cleared when it returns), converting its abrupt completion.
fn guarded<T: 'static>(
    context: &mut Context,
    work: impl FnOnce(&mut Context) -> JsResult<T> + 'static,
) -> Result<T, Throw> {
    guard::guarded(context, work).map_err(|e| js_to_throw(e, context))
}

/// A TypeError for operations that run inside the guard frame.
fn type_error(message: &str, context: &mut Context) -> JsError {
    throw_to_js(&new_error(ErrorKind::TypeError, message, context), context)
}

/// ECMA-262 §7.4.2 GetIterator(iterable, sync) and §7.4.8
/// IteratorStepValue, closing the iterator (§7.4.11) when `max` is
/// exceeded.
fn iterate_values(value: &JsValue, max: usize, context: &mut Context) -> JsResult<Vec<JsValue>> {
    let target = value.to_object(context)?;
    let method = target.get(JsSymbol::iterator(), context)?;
    let Some(method) = method.as_callable() else {
        return Err(type_error("value is not iterable", context));
    };
    let iterator = method.call(value, &[], context)?;
    let Some(iterator) = iterator.as_object() else {
        return Err(type_error(
            "Result of the Symbol.iterator method is not an object",
            context,
        ));
    };
    let next = iterator.get(js_string!("next"), context)?;
    let Some(next) = next.as_callable() else {
        return Err(type_error("iterator.next is not a function", context));
    };
    let receiver = JsValue::from(iterator.clone());
    let mut out = Vec::new();
    loop {
        let result = next.call(&receiver, &[], context)?;
        let Some(result) = result.as_object() else {
            return Err(type_error("iterator result is not an object", context));
        };
        if result.get(js_string!("done"), context)?.to_boolean() {
            return Ok(out);
        }
        let item = result.get(js_string!("value"), context)?;
        if out.len() >= max {
            // IteratorClose with a throw completion: errors from `return`
            // are discarded in favour of ours.
            if let Ok(close) = iterator.get(js_string!("return"), context)
                && let Some(close) = close.as_callable()
            {
                let _ = close.call(&receiver, &[], context);
            }
            let thrown = new_error(
                ErrorKind::RangeError,
                &format!("iterable yields more than {max} values"),
                context,
            );
            return Err(throw_to_js(&thrown, context));
        }
        out.push(item);
    }
}

/// `Object.keys(target)` as strings.
fn object_keys(target: JsObject, context: &mut Context) -> JsResult<Vec<String>> {
    let keys = OrdinaryObject::keys(&JsValue::undefined(), &[target.into()], context)?;
    let Some(keys) = keys.as_object() else {
        return Ok(Vec::new());
    };
    let keys = JsArray::from_object(keys)?;
    let len = keys.length(context)?;
    let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    for i in 0..len {
        let key = keys.get(i, context)?;
        out.push(key.as_string().map(|s| rust_string(&s)).unwrap_or_default());
    }
    Ok(out)
}

/// Copy `len` bytes at `offset` out of an ArrayBuffer (`None` if it is
/// detached, shared, or too short).
fn buffer_bytes(buffer: &JsValue, offset: u64, len: u64) -> Option<Vec<u8>> {
    let buffer = JsArrayBuffer::from_object(buffer.as_object()?).ok()?;
    let data = buffer.data()?;
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(usize::try_from(len).ok()?)?;
    data.get(start..end).map(<[u8]>::to_vec)
}

impl<C: BorrowMut<Context>> Realm for BoaRealm<C> {
    // ----- running code -----

    /// ECMA-262 §16.1.6 ScriptEvaluation of `source`, parsed with
    /// `origin.name` as its path. Boa's parser has no line offset, so the
    /// source is preceded by `start_line - 1` newlines: line numbers come
    /// out document-relative and columns are unaffected.
    fn eval_script(&mut self, source: &str, origin: &ScriptOrigin) -> Result<Value, Throw> {
        let context = self.cx();
        // The newlines that precede the source below change no reading of
        // it: the scan takes its start for the start of a line, and after a
        // newline a `#!` is a SyntaxError and not a comment.
        let utf16: Vec<u16> = source.encode_utf16().collect();
        if let Err(too_deep) = nesting::check(&utf16, shared(context).source_bounds()) {
            let thrown = new_error(ErrorKind::SyntaxError, nesting::too_deep_message(), context);
            let (line, column) = too_deep.line_column(&utf16);
            let position = super::state::Position {
                filename: origin.name.clone(),
                line: origin.start_line.max(1).saturating_add(line - 1),
                column,
                stack: None,
            };
            shared(context).remember_position(to_js(&thrown.0), position);
            return Err(thrown);
        }
        drop(utf16);
        let padding = origin.start_line.clamp(1, MAX_LINE_PADDING) - 1;
        let text: Cow<'_, str> = if padding == 0 {
            Cow::Borrowed(source)
        } else {
            let padding = usize::try_from(padding).unwrap_or(0);
            let mut text = String::with_capacity(padding + source.len());
            text.extend(std::iter::repeat_n('\n', padding));
            text.push_str(source);
            Cow::Owned(text)
        };
        let path = Path::new(&origin.name);
        let parsed = Script::parse(
            Source::from_bytes(text.as_bytes()).with_path(path),
            None,
            context,
        );
        let script = match parsed {
            Ok(script) => script,
            Err(error) => {
                let message = error.to_string();
                let thrown = js_to_throw(error, context);
                if let Some((line, column)) = errors::parse_error_position(&message) {
                    let position = super::state::Position {
                        filename: origin.name.clone(),
                        line,
                        column,
                        stack: None,
                    };
                    shared(context).remember_position(to_js(&thrown.0), position);
                }
                return Err(thrown);
            }
        };
        drop(text);
        guarded(context, move |cx| script.evaluate(cx)).map(|v| to_value(&v))
    }

    /// ECMA-262 §7.3.14 Call(function, this, args), in the guard frame.
    fn call(&mut self, f: &Value, this: &Value, args: &[Value]) -> Result<Value, Throw> {
        let context = self.cx();
        let Some(function) = to_js(f).as_callable() else {
            return Err(new_error(ErrorKind::TypeError, "not a function", context));
        };
        let this = to_js(this);
        let args: Vec<JsValue> = args.iter().map(to_js).collect();
        guarded(context, move |cx| function.call(&this, &args, cx)).map(|v| to_value(&v))
    }

    /// ECMA-262 §7.3.15 Construct(function, args), in the guard frame.
    fn construct(&mut self, f: &Object, args: &[Value]) -> Result<Object, Throw> {
        let context = self.cx();
        let function = expect_object(f, context)?;
        if !function.is_constructor() {
            return Err(new_error(
                ErrorKind::TypeError,
                "not a constructor",
                context,
            ));
        }
        let args: Vec<JsValue> = args.iter().map(to_js).collect();
        guarded(context, move |cx| function.construct(&args, None, cx)).map(object)
    }

    fn is_callable(&self, v: &Value) -> bool {
        matches!(v, Value::Object(o) if js_object(o).is_some_and(|o| o.is_callable()))
    }

    // ----- microtasks -----

    fn queue_microtask(&mut self, task: Microtask) {
        let context = self.cx();
        let pending = match task {
            Microtask::Callback(callback) => match js_object(&callback) {
                Some(callback) => Pending::Callback(callback),
                None => {
                    tracing::debug!("dropping a microtask callback from another engine");
                    return;
                }
            },
            Microtask::Host(task) => Pending::Host(task),
        };
        shared(context).enqueue(pending);
    }

    fn run_microtasks(&mut self) -> Vec<Throw> {
        jobs::drain(self.cx())
    }

    fn take_unhandled_rejections(&mut self) -> Vec<(Object, Value)> {
        shared(self.cx())
            .take_rejections()
            .into_iter()
            .map(|(promise, reason)| (object(promise), to_value(&reason)))
            .collect()
    }

    fn take_handled_rejections(&mut self) -> Vec<Object> {
        shared(self.cx())
            .take_handled()
            .into_iter()
            .map(object)
            .collect()
    }

    // ----- conversions -----

    /// ECMA-262 §7.1.17 ToString: an object's `toString`/`valueOf` run in
    /// the guard frame.
    fn to_string(&mut self, v: &Value) -> Result<String, Throw> {
        if let Value::String(s) = v {
            return Ok(s.clone());
        }
        let value = to_js(v);
        if value.is_object() {
            guarded(self.cx(), move |cx| value.to_string(cx)).map(|s| rust_string(&s))
        } else {
            attempt(self.cx(), |cx| value.to_string(cx)).map(|s| rust_string(&s))
        }
    }

    /// ECMA-262 §7.1.4 ToNumber, as [`Realm::to_string`].
    fn to_number(&mut self, v: &Value) -> Result<f64, Throw> {
        let value = to_js(v);
        if value.is_object() {
            guarded(self.cx(), move |cx| value.to_number(cx))
        } else {
            attempt(self.cx(), |cx| value.to_number(cx))
        }
    }

    // ----- objects -----

    fn global(&self) -> Object {
        object(self.cx_ref().global_object())
    }

    fn new_object(&mut self) -> Object {
        object(JsObject::with_object_proto(self.cx().intrinsics()))
    }

    fn new_array(&mut self, items: Vec<Value>) -> Object {
        let items: Vec<JsValue> = items.iter().map(to_js).collect();
        object(JsArray::from_iter(items, self.cx()).into())
    }

    /// ECMA-262 §7.2.2 IsArray (sees through proxies; throws for a revoked
    /// one), via the original `Array.isArray`.
    fn is_array(&mut self, v: &Value) -> Result<bool, Throw> {
        let context = self.cx();
        let Some(is_array) = shared(context).originals().map(|o| o.is_array) else {
            return Ok(matches!(v, Value::Object(o) if js_object(o).is_some_and(|o| o.is_array())));
        };
        let value = to_js(v);
        attempt(context, |cx| {
            is_array.call(&JsValue::undefined(), &[value], cx)
        })
        .map(|r| r.to_boolean())
    }

    /// `[[Get]]`: read straight from storage along a chain of ordinary
    /// objects ([`props::fast_get`]), else in the guard frame (getters and
    /// proxy traps run script).
    fn get(&mut self, obj: &Object, key: &str) -> Result<Value, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let key = props::key(key);
        if let Some(value) = props::fast_get(&target, &key) {
            return Ok(to_value(&value));
        }
        guarded(context, move |cx| target.get(key, cx)).map(|v| to_value(&v))
    }

    /// `[[Set]]`: directly when no setter or proxy trap can run
    /// ([`props::can_set_directly`]), else in the guard frame.
    fn set(&mut self, obj: &Object, key: &str, value: Value) -> Result<(), Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let key = props::key(key);
        let value = to_js(&value);
        if props::can_set_directly(&target, &key) {
            return attempt(context, |cx| target.set(key, value, true, cx)).map(drop);
        }
        guarded(context, move |cx| target.set(key, value, true, cx)).map(drop)
    }

    /// `[[HasProperty]]`, as [`Realm::get`].
    fn has(&mut self, obj: &Object, key: &str) -> Result<bool, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let key = props::key(key);
        if let Some(found) = props::fast_has(&target, &key) {
            return Ok(found);
        }
        guarded(context, move |cx| target.has_property(key, cx))
    }

    /// `[[Delete]]` (ECMA-262 §7.3.10 without the throw): `false` when the
    /// property is non-configurable. Uses the original
    /// `Reflect.deleteProperty`; a proxy's trap runs in the guard frame.
    fn delete(&mut self, obj: &Object, key: &str) -> Result<bool, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let Some(delete) = shared(context).originals().map(|o| o.delete_property) else {
            return guarded(context, {
                let key = props::key(key);
                move |cx| target.delete_property_or_throw(key, cx)
            });
        };
        let plain = props::is_plain(&target);
        let args = [JsValue::from(target), JsValue::from(js_string(key))];
        let run = move |cx: &mut Context| delete.call(&JsValue::undefined(), &args, cx);
        if plain {
            attempt(context, run)
        } else {
            guarded(context, run)
        }
        .map(|r| r.to_boolean())
    }

    /// `[[DefineOwnProperty]]`: directly on an ordinary object (no script
    /// runs), else in the guard frame (proxy traps; an array's `length`
    /// converts the value).
    fn define_property(&mut self, obj: &Object, key: &str, def: PropertyDef) -> Result<(), Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let descriptor = match def {
            PropertyDef::Data {
                value,
                writable,
                enumerable,
                configurable,
            } => PropertyDescriptor::builder()
                .value(to_js(&value))
                .writable(writable)
                .enumerable(enumerable)
                .configurable(configurable)
                .build(),
            PropertyDef::Accessor {
                get,
                set,
                enumerable,
                configurable,
            } => {
                let get = get.map(|f| interfaces::accessor_function(context, "get", key, f, None));
                let set = set.map(|f| interfaces::accessor_function(context, "set", key, f, None));
                PropertyDescriptor::builder()
                    .get(get.map_or_else(JsValue::undefined, JsValue::from))
                    .set(set.map_or_else(JsValue::undefined, JsValue::from))
                    .enumerable(enumerable)
                    .configurable(configurable)
                    .build()
            }
            PropertyDef::AccessorWithData {
                get,
                set,
                data,
                enumerable,
                configurable,
            } => {
                let slot = shared(context).new_slot(data);
                let get = get.map(|f| {
                    interfaces::accessor_function(context, "get", key, f, Some(slot.clone()))
                });
                let set = set.map(|f| {
                    interfaces::accessor_function(context, "set", key, f, Some(slot.clone()))
                });
                PropertyDescriptor::builder()
                    .get(get.map_or_else(JsValue::undefined, JsValue::from))
                    .set(set.map_or_else(JsValue::undefined, JsValue::from))
                    .enumerable(enumerable)
                    .configurable(configurable)
                    .build()
            }
        };
        let direct = props::is_plain(&target) && !target.is_array();
        let key = props::key(key);
        let run = move |cx: &mut Context| target.define_property_or_throw(key, descriptor, cx);
        if direct {
            attempt(context, run)
        } else {
            guarded(context, run)
        }
        .map(drop)
    }

    /// `Object.keys` (ECMA-262 §20.1.2.18); a proxy's traps run in the
    /// guard frame.
    fn own_keys(&mut self, obj: &Object) -> Result<Vec<String>, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        if props::is_plain(&target) {
            attempt(context, |cx| object_keys(target, cx))
        } else {
            guarded(context, move |cx| object_keys(target, cx))
        }
    }

    fn is_proxy(&self, obj: &Object) -> bool {
        js_object(obj).is_some_and(|o| props::is_page_proxy(&o, self.cx_ref()))
    }

    fn own_property(&mut self, obj: &Object, key: &str) -> Result<Option<OwnProperty>, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let key = props::key(key);
        let own = if legacy::is_legacy(&target, context) {
            // The host's [[GetOwnProperty]] (WebIDL §3.9.1), through its
            // trap.
            let descriptor = guarded(context, move |cx| {
                OrdinaryObject::get_own_property_descriptor(
                    &JsValue::undefined(),
                    &[target.into(), key.into()],
                    cx,
                )
            })?;
            descriptor
                .as_object()
                .and_then(|d| props::from_descriptor_object(&d))
        } else {
            props::own(&target, &key, context).ok().flatten()
        };
        Ok(own.map(|own| match own {
            props::Own::Data { value, enumerable } => OwnProperty::Data {
                value: to_value(&value),
                enumerable,
            },
            props::Own::Accessor {
                get,
                set,
                enumerable,
            } => OwnProperty::Accessor {
                get: get.is_some(),
                set: set.is_some(),
                enumerable,
            },
        }))
    }

    fn own_keys_within(
        &mut self,
        obj: &Object,
        max: usize,
        budget: usize,
    ) -> Result<Option<(Vec<String>, usize)>, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        if legacy::is_legacy(&target, context) {
            // The host's [[OwnPropertyKeys]] (WebIDL §3.9.6): its supported
            // indices and names, which the host bounds.
            let mut keys = self.own_keys(obj)?;
            let total = keys.len();
            keys.truncate(max);
            let held = keys
                .iter()
                .try_fold(0usize, |sum, key| {
                    sum.checked_add(SNAPSHOT_ITEM_BYTES)?.checked_add(key.len())
                })
                .filter(|&held| held <= budget);
            return Ok(held.map(|_| (keys, total)));
        }
        Ok(props::own_keys_within(&target, max, budget, context).unwrap_or(Some((Vec::new(), 0))))
    }

    fn to_string_tag(&mut self, obj: &Object) -> String {
        let context = self.cx();
        match js_object(obj) {
            Some(target) => props::to_string_tag(&target, context),
            None => "Object".to_string(),
        }
    }

    /// `Object.getPrototypeOf` (ECMA-262 §20.1.2.12): a proxy's trap runs
    /// in the guard frame.
    fn get_prototype(&mut self, obj: &Object) -> Result<Option<Object>, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let run = move |cx: &mut Context| {
            OrdinaryObject::get_prototype_of(&JsValue::undefined(), &[target.into()], cx)
        };
        let proto = if js_object(obj).is_some_and(|o| o.is::<Proxy>()) {
            guarded(context, run)?
        } else {
            attempt(context, run)?
        };
        Ok(proto.as_object().map(object))
    }

    /// `Object.setPrototypeOf` (ECMA-262 §20.1.2.23): throws when
    /// [[SetPrototypeOf]] returns false; a proxy's trap runs in the guard
    /// frame.
    fn set_prototype(&mut self, obj: &Object, proto: Option<&Object>) -> Result<(), Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let proto = match proto {
            Some(p) => JsValue::from(expect_object(p, context)?),
            None => JsValue::null(),
        };
        let is_proxy = target.is::<Proxy>();
        let run = move |cx: &mut Context| {
            OrdinaryObject::set_prototype_of(&JsValue::undefined(), &[target.into(), proto], cx)
        };
        if is_proxy {
            guarded(context, run)
        } else {
            attempt(context, run)
        }
        .map(drop)
    }

    /// ECMA-262 §7.4.2 GetIterator(iterable, sync) and §7.4.8
    /// IteratorStepValue, closing the iterator (§7.4.11) when `max` is
    /// exceeded; in the guard frame.
    fn iterate(&mut self, iterable: &Value, max: usize) -> Result<Vec<Value>, Throw> {
        let value = to_js(iterable);
        let values = guarded(self.cx(), move |cx| iterate_values(&value, max, cx))?;
        Ok(values.iter().map(to_value).collect())
    }

    // ----- functions -----

    fn new_function(
        &mut self,
        name: &str,
        length: u32,
        f: NativeFn,
        data: Option<HostData>,
    ) -> Object {
        object(interfaces::new_function(self.cx(), name, length, f, data))
    }

    // ----- WebIDL interfaces and platform objects -----

    fn define_interface(&mut self, def: &InterfaceDef) -> Result<(), Throw> {
        interfaces::define_interface(self.cx(), def)
    }

    fn define_legacy_factory(
        &mut self,
        name: &'static str,
        interface: &str,
        constructor: NativeFn,
        length: u32,
    ) -> Result<(), Throw> {
        interfaces::define_legacy_factory(self.cx(), name, interface, constructor, length)
    }

    fn interface_object(&self, name: &str) -> Option<Object> {
        shared(self.cx_ref())
            .interface(name)
            .map(|entry| object(entry.interface))
    }

    fn interface_prototype(&self, name: &str) -> Option<Object> {
        shared(self.cx_ref())
            .interface(name)
            .map(|entry| object(entry.prototype))
    }

    fn new_platform_object(&mut self, name: &str, data: HostData) -> Result<Object, Throw> {
        let context = self.cx();
        let Some(entry) = shared(context).interface(name) else {
            return Err(new_error(
                ErrorKind::TypeError,
                &format!("unknown interface '{name}'"),
                context,
            ));
        };
        Ok(object(interfaces::new_platform_object(
            context,
            entry.prototype,
            data,
        )))
    }

    /// A prototype handle of another engine falls back to
    /// %Object.prototype%.
    fn new_platform_object_with_proto(&mut self, proto: &Object, data: HostData) -> Object {
        let context = self.cx();
        let prototype = js_object(proto)
            .unwrap_or_else(|| context.intrinsics().constructors().object().prototype());
        object(interfaces::new_platform_object(context, prototype, data))
    }

    fn host_data(&self, obj: &Object) -> Option<HostData> {
        interfaces::host_data(obj, self.cx_ref())
    }

    /// A Proxy over an ordinary target (see [`legacy`]).
    fn new_legacy_platform_object(
        &mut self,
        name: &str,
        data: HostData,
        hooks: &'static LegacyHooks,
    ) -> Result<Object, Throw> {
        let context = self.cx();
        let Some(entry) = shared(context).interface(name) else {
            return Err(new_error(
                ErrorKind::TypeError,
                &format!("unknown interface '{name}'"),
                context,
            ));
        };
        match legacy::new_object(context, entry.prototype, data, hooks) {
            Ok(Some(proxy)) => Ok(object(proxy)),
            Ok(None) => Err(new_error(
                ErrorKind::RangeError,
                &format!("could not create a '{name}' object"),
                context,
            )),
            Err(error) => Err(js_to_throw(error, context)),
        }
    }

    /// A prototype handle of another engine falls back to
    /// %Object.prototype%. Should Boa be unable to build the proxy (out of
    /// symbols, or at the recursion or value stack limit), the object is a
    /// plain platform object: no named properties, but still branded.
    fn new_legacy_platform_object_with_proto(
        &mut self,
        proto: &Object,
        data: HostData,
        hooks: &'static LegacyHooks,
    ) -> Object {
        let context = self.cx();
        let prototype = js_object(proto)
            .unwrap_or_else(|| context.intrinsics().constructors().object().prototype());
        match legacy::new_object(context, prototype.clone(), HostData::clone(&data), hooks) {
            Ok(Some(proxy)) => object(proxy),
            Ok(None) | Err(_) => {
                tracing::debug!("could not build a legacy platform object proxy");
                object(interfaces::new_platform_object(context, prototype, data))
            }
        }
    }

    fn define_indexed_iteration(&mut self, name: &str, value_iterator: bool) -> Result<(), Throw> {
        interfaces::define_indexed_iteration(self.cx(), name, value_iterator)
    }

    fn new_iterator_prototype(&mut self, tag: &str, next: NativeFn) -> Result<Object, Throw> {
        interfaces::new_iterator_prototype(self.cx(), tag, next).map(object)
    }

    fn define_iterator_method(&mut self, obj: &Object, method: &Object) -> Result<(), Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let method = expect_object(method, context)?;
        interfaces::define_iterator_method(context, &target, method)
    }

    // ----- errors -----

    fn new_error(&mut self, kind: ErrorKind, message: &str) -> Throw {
        new_error(kind, message, self.cx())
    }

    fn error_report(&mut self, thrown: &Throw) -> ErrorReport {
        errors::report(thrown, self.cx())
    }

    // ----- promises -----

    fn new_promise(&mut self) -> Deferred {
        let (promise, resolvers) = JsPromise::new_pending(self.cx());
        Deferred {
            promise: object(promise.into()),
            resolve: object(resolvers.resolve.into()),
            reject: object(resolvers.reject.into()),
        }
    }

    // ----- binary data -----

    fn new_array_buffer(&mut self, bytes: Vec<u8>) -> Result<Object, Throw> {
        let block = AlignedVec::from_slice(0, &bytes);
        drop(bytes);
        attempt(self.cx(), |cx| JsArrayBuffer::from_byte_block(block, cx))
            .map(|buffer| object(buffer.into()))
    }

    fn new_resizable_array_buffer(
        &mut self,
        bytes: Vec<u8>,
        max_byte_length: u64,
    ) -> Result<Object, Throw> {
        attempt(self.cx(), |cx| {
            structured::new_resizable_array_buffer(bytes, max_byte_length, cx)
        })
    }

    fn new_uint8_array(&mut self, bytes: Vec<u8>) -> Result<Object, Throw> {
        let block = AlignedVec::from_slice(0, &bytes);
        drop(bytes);
        attempt(self.cx(), |cx| {
            let buffer = JsArrayBuffer::from_byte_block(block, cx)?;
            JsUint8Array::from_array_buffer(buffer, cx)
        })
        .map(|array| object(array.into()))
    }

    /// WebIDL §3.2.25 BufferSource: the bytes an ArrayBuffer, a typed
    /// array or a DataView views. Shared and detached buffers give `None`.
    fn buffer_source_bytes(&mut self, v: &Value) -> Option<Vec<u8>> {
        let context = self.cx();
        let target = match v {
            Value::Object(o) => js_object(o)?,
            _ => return None,
        };
        if let Ok(buffer) = JsArrayBuffer::from_object(target.clone()) {
            return buffer.to_vec();
        }
        if let Ok(array) = JsTypedArray::from_object(target.clone()) {
            let buffer = array.buffer(context).ok()?;
            let offset = array.byte_offset(context).ok()?;
            let len = array.byte_length(context).ok()?;
            return buffer_bytes(
                &buffer,
                u64::try_from(offset).ok()?,
                u64::try_from(len).ok()?,
            );
        }
        if let Ok(view) = JsDataView::from_object(target) {
            let buffer = view.buffer(context).ok()?;
            let offset = view.byte_offset(context).ok()?;
            let len = view.byte_length(context).ok()?;
            return buffer_bytes(&buffer, offset, len);
        }
        None
    }

    // ----- built-in objects -----

    fn builtin(&mut self, obj: &Object, budget: usize) -> Builtin {
        let context = self.cx();
        match js_object(obj) {
            Some(target) => structured::builtin(&target, budget, context),
            None => Builtin::Other,
        }
    }

    fn map_entries(&mut self, obj: &Object, budget: usize) -> Option<Vec<(Value, Value)>> {
        js_object(obj).map_or_else(
            || Some(Vec::new()),
            |target| structured::map_entries(&target, budget),
        )
    }

    fn set_values(&mut self, obj: &Object, budget: usize) -> Option<Vec<Value>> {
        js_object(obj).map_or_else(
            || Some(Vec::new()),
            |target| structured::set_values(&target, budget),
        )
    }

    fn bigint_bits(&self, v: &Opaque) -> Option<u64> {
        let handle = v.0.as_any().downcast_ref::<PrimitiveHandle>()?;
        structured::bigint_bits(&handle.0)
    }

    fn bigint_digits(&self, v: &Opaque) -> Option<String> {
        let handle = v.0.as_any().downcast_ref::<PrimitiveHandle>()?;
        structured::bigint_digits(&handle.0)
    }

    fn error_message(&mut self, obj: &Object, budget: usize) -> Result<ErrorMessage, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        structured::error_message(&target, budget, context)
    }

    fn new_bigint(&mut self, digits: &str) -> Result<Value, Throw> {
        structured::new_bigint(digits, self.cx())
    }

    fn new_wrapper(&mut self, primitive: &Value) -> Result<Object, Throw> {
        attempt(self.cx(), |cx| structured::new_wrapper(primitive, cx))
    }

    fn new_date(&mut self, time: f64) -> Result<Object, Throw> {
        attempt(self.cx(), |cx| structured::new_date(time, cx))
    }

    fn new_regexp(&mut self, source: &str, flags: &str) -> Result<Object, Throw> {
        attempt(self.cx(), |cx| structured::new_regexp(source, flags, cx))
    }

    fn new_view(
        &mut self,
        kind: ViewKind,
        buffer: &Object,
        byte_offset: u64,
        byte_length: Option<u64>,
    ) -> Result<Object, Throw> {
        structured::new_view(kind, buffer, byte_offset, byte_length, self.cx())
    }

    fn new_map(&mut self) -> Object {
        structured::new_map(self.cx())
    }

    fn map_insert(&mut self, map: &Object, key: Value, value: Value) -> Result<(), Throw> {
        attempt(self.cx(), |cx| {
            structured::map_insert(map, &key, &value, cx)
        })
    }

    fn new_set(&mut self) -> Object {
        structured::new_set(self.cx())
    }

    fn set_insert(&mut self, set: &Object, value: Value) -> Result<(), Throw> {
        attempt(self.cx(), |cx| structured::set_insert(set, &value, cx))
    }

    // ----- JSON -----

    fn json_parse(&mut self, text: &str) -> Result<Value, Throw> {
        let context = self.cx();
        let Some(parse) = shared(context).originals().map(|o| o.json_parse) else {
            return Err(new_error(
                ErrorKind::SyntaxError,
                "JSON is unavailable",
                context,
            ));
        };
        // UTF-16 never has more units than UTF-8 has bytes.
        if text.len() > MAX_STRING_LENGTH && text.encode_utf16().count() > MAX_STRING_LENGTH {
            return Err(new_error(
                ErrorKind::RangeError,
                "Invalid string length",
                context,
            ));
        }
        let text = JsValue::from(js_string(text));
        attempt(context, |cx| parse.call(&JsValue::undefined(), &[text], cx)).map(|v| to_value(&v))
    }

    fn json_stringify(&mut self, v: &Value) -> Result<Option<String>, Throw> {
        let context = self.cx();
        let Some(stringify) = shared(context).originals().map(|o| o.json_stringify) else {
            return Err(new_error(
                ErrorKind::TypeError,
                "JSON is unavailable",
                context,
            ));
        };
        // An object's `toJSON` methods and getters run in the guard frame.
        let value = to_js(v);
        let is_object = value.is_object();
        let run = move |cx: &mut Context| stringify.call(&JsValue::undefined(), &[value], cx);
        let result = if is_object {
            guarded(context, run)?
        } else {
            attempt(context, run)?
        };
        Ok(result.as_string().map(|s| rust_string(&s)))
    }

    // ----- embedder -----

    fn set_embedder_data(&mut self, data: HostData) {
        shared(self.cx()).set_embedder(data);
    }

    fn embedder_data(&self) -> Option<HostData> {
        shared(self.cx_ref()).embedder()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Detached buffers (ECMA-262 §25.1.3.5 DetachArrayBuffer) and views on
    /// them have no bytes. Boa only exposes `ArrayBuffer.prototype.transfer`
    /// with its `experimental` feature, so this detaches from Rust.
    #[test]
    fn detached_buffers_have_no_bytes() {
        let mut context = Context::default();
        let buffer = JsArrayBuffer::new(4, &mut context).expect("buffer");
        let view = JsUint8Array::from_array_buffer(buffer.clone(), &mut context).expect("view");
        let mut realm = BoaRealm::new(&mut context);
        let global = realm.global();
        let buffer_value = Value::Object(object(buffer.clone().into()));
        realm
            .set(&global, "buf", buffer_value.clone())
            .expect("set");
        let data_view = realm
            .eval_script("new DataView(buf, 1)", &ScriptOrigin::new("t.js"))
            .expect("data view");
        let view_value = Value::Object(object(view.into()));
        assert_eq!(realm.buffer_source_bytes(&buffer_value), Some(vec![0; 4]));
        assert_eq!(realm.buffer_source_bytes(&view_value), Some(vec![0; 4]));
        assert_eq!(realm.buffer_source_bytes(&data_view), Some(vec![0; 3]));
        buffer.detach(&JsValue::undefined()).expect("detach");
        assert_eq!(realm.buffer_source_bytes(&buffer_value), None);
        assert_eq!(realm.buffer_source_bytes(&view_value), None);
        assert_eq!(realm.buffer_source_bytes(&data_view), None);
    }
}
