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
use boa_engine::object::builtins::{
    AlignedVec, JsArray, JsArrayBuffer, JsDataView, JsPromise, JsTypedArray, JsUint8Array,
};
use boa_engine::property::PropertyDescriptor;
use boa_engine::{Context, JsObject, JsSymbol, JsValue, Script, Source, js_string};

use crate::api::{
    Deferred, ErrorKind, ErrorReport, HostData, InterfaceDef, LegacyHooks, Microtask, NativeFn,
    Object, PropertyDef, Realm, ScriptOrigin, Throw, Value,
};

use super::convert::{
    expect_object, js_object, js_string, js_to_throw, new_error, object, rust_string, to_js,
    to_value,
};
use super::state::{Pending, shared};
use super::{errors, interfaces, jobs, legacy, nesting};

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

/// Run a Boa operation, converting its abrupt completion.
fn attempt<T>(
    context: &mut Context,
    f: impl FnOnce(&mut Context) -> boa_engine::JsResult<T>,
) -> Result<T, Throw> {
    f(context).map_err(|e| js_to_throw(e, context))
}

/// Frames a host call needs: the trampoline's and the callee's.
const HOST_CALL_FRAMES: usize = 2;

/// Fail with Boa's recursion-limit error when a host call would exceed
/// the recursion limit. Boa counts every frame plus every nested host
/// call; frames are visible ([`Context::stack_trace`]), and the host calls
/// in progress are at least the natives that made them (their nesting
/// depth). Boa-internal host calls (accessors, array callbacks) are not
/// visible, so this can let a call through that Boa then refuses; see
/// [`host_call`] for what that costs.
fn check_host_call_depth(context: &mut Context) -> boa_engine::JsResult<()> {
    let frames = context.stack_trace().count();
    let natives = shared(context).native_depth();
    let limit = context.runtime_limits_mut().recursion_limit();
    if frames
        .saturating_add(natives)
        .saturating_add(HOST_CALL_FRAMES)
        > limit
    {
        return Err(boa_engine::error::RuntimeLimitError::Recursion.into());
    }
    Ok(())
}

/// ECMA-262 Call(function, this, args) from the host.
///
/// Boa's `JsObject::call` pushes `this`, the function and the arguments
/// onto the VM stack and leaves them there when the callee fails before
/// running (a class constructor called without `new`, a revoked proxy, a
/// throwing `apply` trap getter, a runtime limit). Inside bytecode the
/// failing frame's unwinding clears them, but a native that catches the
/// error and returns normally (an event dispatch reporting a listener's
/// exception) would hand its caller a misaligned operand stack. So the
/// call goes through a JavaScript trampoline: the callee's failure unwinds
/// the trampoline's frame, which truncates the stack. The trampoline
/// itself can only fail on the recursion limit, which is checked first
/// ([`check_host_call_depth`]).
fn host_call(
    function: &JsObject,
    this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> boa_engine::JsResult<JsValue> {
    let Some(originals) = shared(context).originals() else {
        return function.call(this, args, context);
    };
    check_host_call_depth(context)?;
    let list = JsArray::from_iter(args.iter().cloned(), context);
    originals.call_trampoline.call(
        &JsValue::undefined(),
        &[function.clone().into(), this.clone(), list.into()],
        context,
    )
}

/// ECMA-262 Construct(function, args) from the host, through a trampoline
/// for the reason [`host_call`] gives.
fn host_construct(
    function: &JsObject,
    args: &[JsValue],
    context: &mut Context,
) -> boa_engine::JsResult<JsObject> {
    let Some(originals) = shared(context).originals() else {
        return function.construct(args, None, context);
    };
    check_host_call_depth(context)?;
    let list = JsArray::from_iter(args.iter().cloned(), context);
    let value = originals.construct_trampoline.call(
        &JsValue::undefined(),
        &[function.clone().into(), list.into()],
        context,
    )?;
    // Reflect.construct returns an object or throws.
    value.as_object().ok_or_else(|| {
        boa_engine::JsNativeError::typ()
            .with_message("the constructor did not return an object")
            .into()
    })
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
        let utf16: Vec<u16> = source.encode_utf16().collect();
        if let Err(too_deep) = nesting::check(&utf16) {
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
        attempt(context, |cx| script.evaluate(cx)).map(|v| to_value(&v))
    }

    fn call(&mut self, f: &Value, this: &Value, args: &[Value]) -> Result<Value, Throw> {
        let context = self.cx();
        let Some(function) = to_js(f).as_callable() else {
            return Err(new_error(ErrorKind::TypeError, "not a function", context));
        };
        let this = to_js(this);
        let args: Vec<JsValue> = args.iter().map(to_js).collect();
        attempt(context, |cx| host_call(&function, &this, &args, cx)).map(|v| to_value(&v))
    }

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
        attempt(context, |cx| host_construct(&function, &args, cx)).map(object)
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

    fn to_string(&mut self, v: &Value) -> Result<String, Throw> {
        if let Value::String(s) = v {
            return Ok(s.clone());
        }
        let value = to_js(v);
        attempt(self.cx(), |cx| value.to_string(cx)).map(|s| rust_string(&s))
    }

    fn to_number(&mut self, v: &Value) -> Result<f64, Throw> {
        let value = to_js(v);
        attempt(self.cx(), |cx| value.to_number(cx))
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

    fn get(&mut self, obj: &Object, key: &str) -> Result<Value, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        attempt(context, |cx| target.get(js_string(key), cx)).map(|v| to_value(&v))
    }

    fn set(&mut self, obj: &Object, key: &str, value: Value) -> Result<(), Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let value = to_js(&value);
        attempt(context, |cx| target.set(js_string(key), value, true, cx)).map(drop)
    }

    fn has(&mut self, obj: &Object, key: &str) -> Result<bool, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        attempt(context, |cx| target.has_property(js_string(key), cx))
    }

    /// `[[Delete]]` (ECMA-262 §7.3.10 without the throw): `false` when the
    /// property is non-configurable. Uses the original
    /// `Reflect.deleteProperty`.
    fn delete(&mut self, obj: &Object, key: &str) -> Result<bool, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let Some(delete) = shared(context).originals().map(|o| o.delete_property) else {
            return attempt(context, |cx| {
                target.delete_property_or_throw(js_string(key), cx)
            });
        };
        let args = [JsValue::from(target), JsValue::from(js_string(key))];
        attempt(context, |cx| delete.call(&JsValue::undefined(), &args, cx)).map(|r| r.to_boolean())
    }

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
                let get = get.map(|f| interfaces::accessor_function(context, "get", key, f));
                let set = set.map(|f| interfaces::accessor_function(context, "set", key, f));
                PropertyDescriptor::builder()
                    .get(get.map_or_else(JsValue::undefined, JsValue::from))
                    .set(set.map_or_else(JsValue::undefined, JsValue::from))
                    .enumerable(enumerable)
                    .configurable(configurable)
                    .build()
            }
        };
        attempt(context, |cx| {
            target.define_property_or_throw(js_string(key), descriptor, cx)
        })
        .map(drop)
    }

    /// `Object.keys` (ECMA-262 §20.1.2.18).
    fn own_keys(&mut self, obj: &Object) -> Result<Vec<String>, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let keys = attempt(context, |cx| {
            OrdinaryObject::keys(&JsValue::undefined(), &[target.into()], cx)
        })?;
        let Some(keys) = keys.as_object() else {
            return Ok(Vec::new());
        };
        let keys = attempt(context, |_| JsArray::from_object(keys))?;
        let len = attempt(context, |cx| keys.length(cx))?;
        let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        for i in 0..len {
            let key = attempt(context, |cx| keys.get(i, cx))?;
            out.push(key.as_string().map(|s| rust_string(&s)).unwrap_or_default());
        }
        Ok(out)
    }

    /// `Object.getPrototypeOf` (ECMA-262 §20.1.2.12): proxy traps run.
    fn get_prototype(&mut self, obj: &Object) -> Result<Option<Object>, Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let proto = attempt(context, |cx| {
            OrdinaryObject::get_prototype_of(&JsValue::undefined(), &[target.into()], cx)
        })?;
        Ok(proto.as_object().map(object))
    }

    /// `Object.setPrototypeOf` (ECMA-262 §20.1.2.23): throws when
    /// [[SetPrototypeOf]] returns false.
    fn set_prototype(&mut self, obj: &Object, proto: Option<&Object>) -> Result<(), Throw> {
        let context = self.cx();
        let target = expect_object(obj, context)?;
        let proto = match proto {
            Some(p) => JsValue::from(expect_object(p, context)?),
            None => JsValue::null(),
        };
        attempt(context, |cx| {
            OrdinaryObject::set_prototype_of(&JsValue::undefined(), &[target.into(), proto], cx)
        })
        .map(drop)
    }

    /// ECMA-262 §7.4.2 GetIterator(iterable, sync) and §7.4.8
    /// IteratorStepValue, closing the iterator (§7.4.11) when `max` is
    /// exceeded.
    fn iterate(&mut self, iterable: &Value, max: usize) -> Result<Vec<Value>, Throw> {
        let context = self.cx();
        let value = to_js(iterable);
        let target = attempt(context, |cx| value.to_object(cx))?;
        let method = attempt(context, |cx| target.get(JsSymbol::iterator(), cx))?;
        let Some(method) = method.as_callable() else {
            return Err(new_error(
                ErrorKind::TypeError,
                "value is not iterable",
                context,
            ));
        };
        let iterator = attempt(context, |cx| method.call(&value, &[], cx))?;
        let Some(iterator) = iterator.as_object() else {
            return Err(new_error(
                ErrorKind::TypeError,
                "Result of the Symbol.iterator method is not an object",
                context,
            ));
        };
        let next = attempt(context, |cx| iterator.get(js_string!("next"), cx))?;
        let Some(next) = next.as_callable() else {
            return Err(new_error(
                ErrorKind::TypeError,
                "iterator.next is not a function",
                context,
            ));
        };
        let receiver = JsValue::from(iterator.clone());
        let mut out = Vec::new();
        loop {
            let result = attempt(context, |cx| next.call(&receiver, &[], cx))?;
            let Some(result) = result.as_object() else {
                return Err(new_error(
                    ErrorKind::TypeError,
                    "iterator result is not an object",
                    context,
                ));
            };
            let done = attempt(context, |cx| result.get(js_string!("done"), cx))?;
            if done.to_boolean() {
                return Ok(out);
            }
            let item = attempt(context, |cx| result.get(js_string!("value"), cx))?;
            if out.len() >= max {
                // IteratorClose with a throw completion: errors from
                // `return` are discarded in favour of ours.
                if let Ok(close) = iterator.get(js_string!("return"), context)
                    && let Some(close) = close.as_callable()
                {
                    let _ = close.call(&receiver, &[], context);
                }
                return Err(new_error(
                    ErrorKind::RangeError,
                    &format!("iterable yields more than {max} values"),
                    context,
                ));
            }
            out.push(to_value(&item));
        }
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
            Some(proxy) => Ok(object(proxy)),
            None => Err(new_error(
                ErrorKind::RangeError,
                &format!("could not create a '{name}' object"),
                context,
            )),
        }
    }

    /// A prototype handle of another engine falls back to
    /// %Object.prototype%. Should Boa be unable to build the proxy (out of
    /// symbols), the object is a plain platform object: no named
    /// properties, but still branded.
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
            Some(proxy) => object(proxy),
            None => {
                tracing::debug!("could not build a legacy platform object proxy");
                object(interfaces::new_platform_object(context, prototype, data))
            }
        }
    }

    fn define_indexed_iteration(&mut self, name: &str, value_iterator: bool) -> Result<(), Throw> {
        interfaces::define_indexed_iteration(self.cx(), name, value_iterator)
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
        let value = to_js(v);
        let result = attempt(context, |cx| {
            stringify.call(&JsValue::undefined(), &[value], cx)
        })?;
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
