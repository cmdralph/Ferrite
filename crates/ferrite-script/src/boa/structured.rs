//! Built-in objects for the host's structured clone (HTML §2.7): what an
//! object is by its internal slots, and constructors for the objects a
//! clone builds.
//!
//! Nothing here runs page script. Readers look at internal slots (never at
//! `constructor`, `flags` or other properties a page can replace), and
//! constructors use the realm's intrinsics rather than the global names.

use boa_engine::bigint::JsBigInt;
use boa_engine::builtins::error::Error as ErrorData;
use boa_engine::builtins::object::OrdinaryObject;
use boa_engine::builtins::typed_array::TypedArrayKind;
use boa_engine::object::builtins::{
    JsArrayBuffer, JsDataView, JsDate, JsMap, JsRegExp, JsSet, JsTypedArray,
};
use boa_engine::{Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue};

use crate::api::{Builtin, ErrorKind, Object, Throw, Value, ViewKind};

use super::convert::{expect_object, js_to_throw, new_error, object, rust_string, to_js, to_value};
use super::guard;
use super::state::shared;

fn view_kind(kind: TypedArrayKind) -> Option<ViewKind> {
    Some(match kind {
        TypedArrayKind::Int8 => ViewKind::Int8,
        TypedArrayKind::Uint8 => ViewKind::Uint8,
        TypedArrayKind::Uint8Clamped => ViewKind::Uint8Clamped,
        TypedArrayKind::Int16 => ViewKind::Int16,
        TypedArrayKind::Uint16 => ViewKind::Uint16,
        TypedArrayKind::Int32 => ViewKind::Int32,
        TypedArrayKind::Uint32 => ViewKind::Uint32,
        TypedArrayKind::BigInt64 => ViewKind::BigInt64,
        TypedArrayKind::BigUint64 => ViewKind::BigUint64,
        TypedArrayKind::Float32 => ViewKind::Float32,
        TypedArrayKind::Float64 => ViewKind::Float64,
        // Float16Array is not in the contract.
        _ => return None,
    })
}

/// What `target` is (ECMA-262 internal slots; see [`Builtin`]).
pub(crate) fn builtin(target: &JsObject, context: &mut Context) -> Builtin {
    if target.is::<OrdinaryObject>() {
        return Builtin::Ordinary;
    }
    if target.is_array() {
        return Builtin::Array;
    }
    if target.is::<ErrorData>() {
        return Builtin::Error;
    }
    if let Some(b) = target.downcast_ref::<bool>().as_deref().copied() {
        return Builtin::Boolean(b);
    }
    if let Some(n) = target.downcast_ref::<f64>().as_deref().copied() {
        return Builtin::Number(n);
    }
    if let Some(s) = target.downcast_ref::<JsString>().as_deref() {
        return Builtin::String(rust_string(s));
    }
    if let Some(n) = target.downcast_ref::<JsBigInt>().as_deref() {
        return Builtin::BigInt(n.to_string_radix(16));
    }
    if let Ok(date) = JsDate::from_object(target.clone()) {
        let time = date
            .get_time(context)
            .ok()
            .and_then(|t| t.as_number())
            .unwrap_or(f64::NAN);
        return Builtin::Date(time);
    }
    if let Ok(regexp) = JsRegExp::from_object(target.clone()) {
        return regexp_parts(&regexp, context).unwrap_or(Builtin::Other);
    }
    if JsMap::from_object(target.clone()).is_ok() {
        return Builtin::Map;
    }
    if JsSet::from_object(target.clone()).is_ok() {
        return Builtin::Set;
    }
    if let Ok(buffer) = JsArrayBuffer::from_object(target.clone()) {
        return match buffer_len(&buffer) {
            Some(byte_length) => Builtin::ArrayBuffer { byte_length },
            None => Builtin::Other,
        };
    }
    view(target, context).unwrap_or(Builtin::Other)
}

/// `[[OriginalSource]]` (as `source` shows it) and `[[OriginalFlags]]`,
/// read through the built-in getters of the slots (`flags` would look the
/// flag properties up, which a page can replace).
fn regexp_parts(regexp: &JsRegExp, context: &mut Context) -> Option<Builtin> {
    let source = unescape_slashes(&regexp.source(context).ok()?);
    let mut flags = String::new();
    for (set, letter) in [
        (regexp.has_indices(context).ok()?, 'd'),
        (regexp.global(context).ok()?, 'g'),
        (regexp.ignore_case(context).ok()?, 'i'),
        (regexp.multiline(context).ok()?, 'm'),
        (regexp.dot_all(context).ok()?, 's'),
        (regexp.unicode(context).ok()?, 'u'),
    ] {
        if set {
            flags.push(letter);
        }
    }
    if let Some(getter) = shared(context)
        .originals()
        .and_then(|o| o.regexp_unicode_sets)
    {
        let this = JsValue::from(JsObject::from(regexp.clone()));
        if getter.call(&this, &[], context).ok()?.to_boolean() {
            flags.push('v');
        }
    }
    if regexp.sticky(context).ok()? {
        flags.push('y');
    }
    Some(Builtin::RegExp { source, flags })
}

/// `source` with the backslash Boa inserted before every `/` removed again.
/// Boa's EscapeRegExpPattern (ECMA-262 §22.2.6.13.1) escapes each `/`
/// without checking for a backslash already there, so `/a\/b/.source` is
/// `a\\/b` and a regexp built from it would match something else; every
/// `/` of its result has exactly one inserted backslash before it. (Boa's
/// escaping of line terminators as `\n`, `\r`, `\u2028` and `\u2029`
/// matches the same characters as the originals.)
fn unescape_slashes(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for c in source.chars() {
        if c == '/' && out.ends_with('\\') {
            out.pop();
        }
        out.push(c);
    }
    out
}

/// The length of an attached buffer; `None` when it is detached.
fn buffer_len(buffer: &JsArrayBuffer) -> Option<u64> {
    let data = buffer.data()?;
    u64::try_from(data.len()).ok()
}

/// A typed array or `DataView` on an attached buffer, within its bounds.
fn view(target: &JsObject, context: &mut Context) -> Option<Builtin> {
    let (kind, buffer, byte_offset, byte_length) =
        if let Ok(array) = JsTypedArray::from_object(target.clone()) {
            let kind = view_kind(array.kind()?)?;
            let buffer = array.buffer(context).ok()?;
            let offset = u64::try_from(array.byte_offset(context).ok()?).ok()?;
            let length = u64::try_from(array.byte_length(context).ok()?).ok()?;
            (kind, buffer, offset, length)
        } else if let Ok(data_view) = JsDataView::from_object(target.clone()) {
            let buffer = data_view.buffer(context).ok()?;
            let offset = data_view.byte_offset(context).ok()?;
            let length = data_view.byte_length(context).ok()?;
            (ViewKind::DataView, buffer, offset, length)
        } else {
            return None;
        };
    let buffer = buffer.as_object()?;
    let len = buffer_len(&JsArrayBuffer::from_object(buffer.clone()).ok()?)?;
    if byte_offset.checked_add(byte_length)? > len {
        return None;
    }
    Some(Builtin::View {
        kind,
        buffer: object(buffer.clone()),
        byte_offset,
        byte_length,
    })
}

pub(crate) fn map_entries(target: &JsObject) -> Vec<(Value, Value)> {
    let mut out = Vec::new();
    if let Ok(map) = JsMap::from_object(target.clone()) {
        let _ = map.for_each_native(|key, value| {
            out.push((to_value(&key), to_value(&value)));
            Ok(())
        });
    }
    out
}

pub(crate) fn set_values(target: &JsObject) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(set) = JsSet::from_object(target.clone()) {
        let _ = set.for_each_native(|value| {
            out.push(to_value(&value));
            Ok(())
        });
    }
    out
}

/// The hexadecimal digits of a BigInt value, with a leading `-` when
/// negative; `None` for a Symbol. (Hexadecimal, because a power-of-two
/// radix converts in linear time: a script can make a BigInt of millions
/// of bits, and a decimal conversion is quadratic.)
pub(crate) fn bigint_digits(value: &JsValue) -> Option<String> {
    value.as_bigint().map(|n| n.to_string_radix(16))
}

pub(crate) fn new_bigint(digits: &str, context: &mut Context) -> Result<Value, Throw> {
    match JsBigInt::from_string_radix(digits, 16) {
        Some(n) => Ok(to_value(&JsValue::from(n))),
        None => Err(new_error(
            ErrorKind::SyntaxError,
            "invalid BigInt digits",
            context,
        )),
    }
}

/// ECMA-262 §7.1.18 ToObject of a Boolean, Number, String or BigInt.
pub(crate) fn new_wrapper(primitive: &Value, context: &mut Context) -> JsResult<Object> {
    let value = to_js(primitive);
    if value.is_object() || value.is_symbol() || value.is_null_or_undefined() {
        return Err(JsNativeError::typ()
            .with_message("not a Boolean, Number, String or BigInt")
            .into());
    }
    Ok(object(value.to_object(context)?))
}

pub(crate) fn new_date(time: f64, context: &mut Context) -> JsResult<Object> {
    let date = JsDate::new(context);
    date.set_time(time, context)?;
    Ok(object(date.into()))
}

pub(crate) fn new_regexp(source: &str, flags: &str, context: &mut Context) -> JsResult<Object> {
    let source = JsString::from(source);
    let flags = JsString::from(flags);
    Ok(object(JsRegExp::new(source, flags, context)?.into()))
}

/// A typed array or `DataView` on `buffer`. Runs in the guard frame
/// (constructing pushes values on Boa's stack).
pub(crate) fn new_view(
    kind: ViewKind,
    buffer: &Object,
    byte_offset: u64,
    byte_length: u64,
    context: &mut Context,
) -> Result<Object, Throw> {
    let buffer = expect_object(buffer, context)?;
    let work = move |cx: &mut Context| -> JsResult<JsObject> {
        let buffer = JsArrayBuffer::from_object(buffer)?;
        if kind == ViewKind::DataView {
            let view =
                JsDataView::from_js_array_buffer(buffer, Some(byte_offset), Some(byte_length), cx)?;
            return Ok(view.into());
        }
        let size = kind.element_size();
        if !byte_offset.is_multiple_of(size) || !byte_length.is_multiple_of(size) {
            return Err(JsNativeError::range()
                .with_message("view is not aligned to its element size")
                .into());
        }
        let constructors = cx.intrinsics().constructors();
        let constructor = match kind {
            ViewKind::Int8 => constructors.typed_int8_array(),
            ViewKind::Uint8 => constructors.typed_uint8_array(),
            ViewKind::Uint8Clamped => constructors.typed_uint8clamped_array(),
            ViewKind::Int16 => constructors.typed_int16_array(),
            ViewKind::Uint16 => constructors.typed_uint16_array(),
            ViewKind::Int32 => constructors.typed_int32_array(),
            ViewKind::Uint32 => constructors.typed_uint32_array(),
            ViewKind::Float32 => constructors.typed_float32_array(),
            ViewKind::Float64 => constructors.typed_float64_array(),
            ViewKind::BigInt64 => constructors.typed_bigint64_array(),
            ViewKind::BigUint64 => constructors.typed_biguint64_array(),
            ViewKind::DataView => return Err(JsError::from_opaque(JsValue::undefined())),
        }
        .constructor();
        // Byte offsets and lengths of a buffer are far below 2^53.
        let args = [
            JsValue::from(buffer),
            JsValue::from(byte_offset as f64),
            JsValue::from((byte_length / size) as f64),
        ];
        constructor.construct(&args, None, cx)
    };
    match guard::guarded(context, work) {
        Ok(view) => Ok(object(view)),
        Err(e) => Err(js_to_throw(e, context)),
    }
}

pub(crate) fn new_map(context: &mut Context) -> Object {
    object(JsMap::new(context).into())
}

pub(crate) fn map_insert(
    map: &Object,
    key: &Value,
    value: &Value,
    context: &mut Context,
) -> JsResult<()> {
    if let Some(map) = super::convert::js_object(map)
        && let Ok(map) = JsMap::from_object(map)
    {
        map.set(to_js(key), to_js(value), context)?;
    }
    Ok(())
}

pub(crate) fn new_set(context: &mut Context) -> Object {
    object(JsSet::new(context).into())
}

pub(crate) fn set_insert(set: &Object, value: &Value, context: &mut Context) -> JsResult<()> {
    if let Some(set) = super::convert::js_object(set)
        && let Ok(set) = JsSet::from_object(set)
    {
        set.add(to_js(value), context)?;
    }
    Ok(())
}
