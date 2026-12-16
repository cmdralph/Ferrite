//! Conversions between the contract's values and Boa's.

use std::any::Any;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use boa_engine::error::{EngineError, RuntimeLimitError};
use boa_engine::string::CodePoint;
use boa_engine::value::JsVariant;
use boa_engine::{Context, JsError, JsNativeError, JsObject, JsString, JsValue};

use crate::api::{ErrorKind, Handle, Object, Opaque, SNAPSHOT_ITEM_BYTES, Throw, Value};

use super::state::shared;
use super::{errors, guard};

/// A Boa object behind an [`Object`] handle.
pub(crate) struct ObjectHandle(pub(crate) JsObject);

impl Handle for ObjectHandle {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn same(&self, other: &dyn Handle) -> bool {
        other
            .as_any()
            .downcast_ref::<ObjectHandle>()
            .is_some_and(|o| JsObject::equals(&self.0, &o.0))
    }

    fn hash_identity(&self, mut state: &mut dyn Hasher) {
        self.0.hash(&mut state);
    }
}

/// A Boa Symbol or BigInt behind an [`Opaque`] handle.
pub(crate) struct PrimitiveHandle(pub(crate) JsValue);

impl Handle for PrimitiveHandle {
    fn as_any(&self) -> &dyn Any {
        self
    }

    /// Symbols by identity, BigInts by value (ECMA-262 §7.2.15).
    fn same(&self, other: &dyn Handle) -> bool {
        other
            .as_any()
            .downcast_ref::<PrimitiveHandle>()
            .is_some_and(|o| self.0.strict_equals(&o.0))
    }

    /// Symbols and BigInts compare by identity or value, which a hash
    /// cannot follow cheaply: one bucket is correct, and primitives are
    /// not hash keys anywhere.
    fn hash_identity(&self, _state: &mut dyn Hasher) {}
}

/// Wrap a Boa object as an [`Object`] handle.
pub(crate) fn object(o: JsObject) -> Object {
    Object(Rc::new(ObjectHandle(o)))
}

/// The Boa object behind `o`; `None` for a handle of another backend.
pub(crate) fn js_object(o: &Object) -> Option<JsObject> {
    o.handle()
        .as_any()
        .downcast_ref::<ObjectHandle>()
        .map(|h| h.0.clone())
}

/// The Boa object behind `o`, or a TypeError for a foreign handle.
pub(crate) fn expect_object(o: &Object, context: &mut Context) -> Result<JsObject, Throw> {
    js_object(o).ok_or_else(|| {
        new_error(
            ErrorKind::TypeError,
            "object handle from another script engine",
            context,
        )
    })
}

/// A JavaScript string from Rust (ECMA-262 §6.1.4: UTF-8 re-encoded as
/// UTF-16).
pub(crate) fn js_string(s: &str) -> JsString {
    JsString::from(s)
}

/// A Rust string from JavaScript; lone surrogates become U+FFFD (WebIDL
/// §3.2.11 USVString conversion).
pub(crate) fn rust_string(s: &JsString) -> String {
    s.to_std_string_lossy()
}

/// How many bytes [`rust_string`] of `s` takes (UTF-8), counted without
/// building it.
pub(crate) fn rust_len(s: &JsString) -> usize {
    s.code_points()
        .map(|c| match c {
            CodePoint::Unicode(c) => c.len_utf8(),
            // U+FFFD.
            CodePoint::UnpairedSurrogate(_) => 3,
        })
        .sum()
}

/// [`rust_string`], unless the result would take more than `*budget`
/// bytes: `None` then, with nothing copied. The result's length comes off
/// the budget.
///
/// A string's UTF-8 form is never shorter than its length in UTF-16 code
/// units and at most three times that, so the exact count (a pass over the
/// string, without building it) is only needed in between.
pub(crate) fn rust_string_within(s: &JsString, budget: &mut usize) -> Option<String> {
    let units = s.len();
    if units > *budget {
        return None;
    }
    let len = if units.saturating_mul(3) <= *budget {
        None
    } else {
        let len = rust_len(s);
        if len > *budget {
            return None;
        }
        Some(len)
    };
    let text = rust_string(s);
    *budget -= len.unwrap_or(text.len());
    Some(text)
}

/// [`to_value`] of a value held in a snapshot of a container: it counts
/// [`SNAPSHOT_ITEM_BYTES`] and, for a string, its length against `*budget`;
/// `None` when that is more than is left (no string is copied then).
pub(crate) fn to_value_within(v: &JsValue, budget: &mut usize) -> Option<Value> {
    *budget = budget.checked_sub(SNAPSHOT_ITEM_BYTES)?;
    match v.as_string() {
        Some(s) => rust_string_within(&s, budget).map(Value::String),
        None => Some(to_value(v)),
    }
}

/// Boa value → contract value.
pub(crate) fn to_value(v: &JsValue) -> Value {
    match v.variant() {
        JsVariant::Undefined => Value::Undefined,
        JsVariant::Null => Value::Null,
        JsVariant::Boolean(b) => Value::Bool(b),
        JsVariant::Integer32(i) => Value::Number(f64::from(i)),
        JsVariant::Float64(n) => Value::Number(n),
        JsVariant::String(s) => Value::String(rust_string(&s)),
        JsVariant::Object(o) => Value::Object(object(o)),
        JsVariant::Symbol(_) | JsVariant::BigInt(_) => {
            Value::Other(Opaque(Rc::new(PrimitiveHandle(v.clone()))))
        }
    }
}

/// Contract value → Boa value. A handle of another backend (never produced
/// by this one) becomes `undefined`.
pub(crate) fn to_js(v: &Value) -> JsValue {
    match v {
        Value::Undefined => JsValue::undefined(),
        Value::Null => JsValue::null(),
        Value::Bool(b) => JsValue::from(*b),
        Value::Number(n) => JsValue::from(*n),
        Value::String(s) => JsValue::from(js_string(s)),
        Value::Object(o) => js_object(o).map_or_else(JsValue::undefined, JsValue::from),
        Value::Other(o) => {
            o.0.as_any()
                .downcast_ref::<PrimitiveHandle>()
                .map_or_else(JsValue::undefined, |p| p.0.clone())
        }
    }
}

/// A new error object of `kind`, created through the realm's original
/// error constructor so that it records where the running script called
/// the native (Boa's caller position).
///
/// At the recursion or value stack limit, constructing would fail after
/// pushing its operands and leave them on Boa's value stack
/// ([`guard::CONSTRUCT_VALUES`]); the error object is then built directly
/// (without a position).
pub(crate) fn new_error(kind: ErrorKind, message: &str, context: &mut Context) -> Throw {
    let constructors = context.intrinsics().constructors();
    let constructor = match kind {
        ErrorKind::Error => constructors.error(),
        ErrorKind::TypeError => constructors.type_error(),
        ErrorKind::RangeError => constructors.range_error(),
        ErrorKind::SyntaxError => constructors.syntax_error(),
        ErrorKind::ReferenceError => constructors.reference_error(),
        ErrorKind::EvalError => constructors.eval_error(),
        ErrorKind::UriError => constructors.uri_error(),
    }
    .constructor();
    let message_value = JsValue::from(js_string(message));
    let constructed = guard::headroom(context, 0, guard::CONSTRUCT_VALUES)
        .and_then(|()| constructor.construct(std::slice::from_ref(&message_value), None, context));
    match constructed {
        Ok(error) => Throw(Value::Object(object(error))),
        // Constructing can only fail on a runtime limit; build the error
        // object directly instead (it has no position).
        Err(_) => {
            let native = match kind {
                ErrorKind::Error => JsNativeError::error(),
                ErrorKind::TypeError => JsNativeError::typ(),
                ErrorKind::RangeError => JsNativeError::range(),
                ErrorKind::SyntaxError => JsNativeError::syntax(),
                ErrorKind::ReferenceError => JsNativeError::reference(),
                ErrorKind::EvalError => JsNativeError::eval(),
                ErrorKind::UriError => JsNativeError::uri(),
            };
            let error = native
                .with_message(message.to_string())
                .into_opaque(context);
            Throw(Value::Object(object(error)))
        }
    }
}

/// The error for too much recursion, as Boa throws it at
/// [`crate::Limits::recursion`] and [`crate::Limits::native_stack`]:
/// scripts can catch it.
pub(crate) fn stack_overflow() -> JsError {
    JsNativeError::range()
        .with_message("Maximum call stack size exceeded")
        .into()
}

/// An abrupt completion from Boa → the thrown value.
///
/// Boa's uncatchable limit errors (loop iterations, value stack size) are
/// engine errors with no JavaScript value; they become RangeError objects that
/// the realm remembers, so that a native returning one to JavaScript turns
/// it back into the uncatchable engine error ([`throw_to_js`]). Where the
/// value cannot carry its own position (primitives, limit errors), the
/// position from Boa's backtrace is remembered for
/// [`super::errors::report`].
pub(crate) fn js_to_throw(error: JsError, context: &mut Context) -> Throw {
    let state = shared(context);
    match error.as_engine() {
        Some(EngineError::RuntimeLimit(kind)) => {
            let kind = *kind;
            let position = errors::backtrace_position(&error.to_string(), None);
            let range_error = JsNativeError::range()
                .with_message(limit_message(kind))
                .into_opaque(context);
            state.remember_limit_error(range_error.clone(), kind);
            state.remember_position(JsValue::from(range_error.clone()), position);
            return Throw(Value::Object(object(range_error)));
        }
        Some(engine) => {
            let message = engine.to_string();
            let internal = JsNativeError::error()
                .with_message(format!("internal engine error: {message}"))
                .into_opaque(context);
            return Throw(Value::Object(object(internal)));
        }
        None => {}
    }
    // A thrown primitive: remember the throw site from the backtrace that
    // `JsError`'s Display appends to the value's own display.
    let primitive = error.as_opaque().filter(|v| !v.is_object()).cloned();
    let position = primitive.as_ref().map(|value| {
        let head = value.display().to_string();
        errors::backtrace_position(&error.to_string(), Some(&head))
    });
    match error.into_opaque(context) {
        Ok(value) => {
            if let Some(position) = position.filter(|p| p.line > 0) {
                state.remember_position(value.clone(), position);
            }
            Throw(to_value(&value))
        }
        Err(error) => Throw(Value::String(error.to_string())),
    }
}

/// A thrown value → an abrupt completion for Boa (see [`js_to_throw`] for
/// limit errors).
pub(crate) fn throw_to_js(thrown: &Throw, context: &Context) -> JsError {
    if let Value::Object(o) = &thrown.0
        && let Some(error) = js_object(o)
        && let Some(kind) = shared(context).limit_kind(&error)
    {
        return JsError::from(kind);
    }
    JsError::from_opaque(to_js(&thrown.0))
}

/// The message of the RangeError standing for a limit error.
fn limit_message(kind: RuntimeLimitError) -> &'static str {
    match kind {
        RuntimeLimitError::LoopIteration => "Script exceeded the loop iteration limit",
        RuntimeLimitError::Recursion => "Maximum call stack size exceeded",
        RuntimeLimitError::StackSize => "Script exceeded the value stack size limit",
    }
}
