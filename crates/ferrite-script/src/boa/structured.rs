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
use boa_engine::builtins::typed_array::{TypedArray, TypedArrayKind};
use boa_engine::object::builtins::{
    AlignedVec, JsArrayBuffer, JsDataView, JsDate, JsMap, JsRegExp, JsSet, JsTypedArray,
};
use boa_engine::property::PropertyKey;
use boa_engine::{
    Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue, js_string,
};

use crate::api::{Builtin, ErrorKind, ErrorMessage, Object, Throw, Value, ViewKind};

use super::convert::{
    expect_object, js_to_throw, new_error, object, rust_string_within, to_js, to_value,
    to_value_within,
};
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

/// What `target` is (ECMA-262 internal slots; see [`Builtin`]), copying
/// at most `budget` bytes of its text.
pub(crate) fn builtin(target: &JsObject, mut budget: usize, context: &mut Context) -> Builtin {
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
        return rust_string_within(s, &mut budget).map_or(Builtin::TooLarge, Builtin::String);
    }
    if let Some(n) = target.downcast_ref::<JsBigInt>().as_deref() {
        if hex_digits_of(n.as_inner().bits()) > budget {
            return Builtin::TooLarge;
        }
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
        return regexp_parts(&regexp, budget, context).unwrap_or(Builtin::Other);
    }
    if JsMap::from_object(target.clone()).is_ok() {
        return Builtin::Map;
    }
    if JsSet::from_object(target.clone()).is_ok() {
        return Builtin::Set;
    }
    if let Ok(buffer) = JsArrayBuffer::from_object(target.clone()) {
        return buffer_parts(target, &buffer, context).unwrap_or(Builtin::Other);
    }
    view(target, context).unwrap_or(Builtin::Other)
}

/// An upper bound of the length of the hexadecimal digits (and sign) of a
/// BigInt of `bits` bits.
fn hex_digits_of(bits: u64) -> usize {
    usize::try_from(bits.div_ceil(4)).map_or(usize::MAX, |digits| digits.saturating_add(2))
}

/// `[[OriginalSource]]` (as `source` shows it) and `[[OriginalFlags]]`,
/// read through the built-in getters of the slots (`flags` would look the
/// flag properties up, which a page can replace).
///
/// Boa builds `source` as a Rust string itself, so a source over `budget`
/// is only caught after that one copy (and before a second is made).
fn regexp_parts(regexp: &JsRegExp, budget: usize, context: &mut Context) -> Option<Builtin> {
    let source = regexp.source(context).ok()?;
    if source.len() > budget {
        return Some(Builtin::TooLarge);
    }
    let source = unescape_slashes(&source);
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

/// `[[ArrayBufferMaxByteLength]]` of `buffer`: `Some(None)` for a
/// fixed-length buffer, `None` when it cannot be told (Boa has no reader
/// for it: the original `resizable` and `maxByteLength` getters of the
/// realm's `ArrayBuffer.prototype` are called, which run no script).
fn max_byte_length(buffer: &JsObject, context: &mut Context) -> Option<Option<u64>> {
    let originals = shared(context).originals()?;
    let this = JsValue::from(buffer.clone());
    let resizable = originals
        .array_buffer_resizable?
        .call(&this, &[], context)
        .ok()?
        .as_boolean()?;
    if !resizable {
        return Some(None);
    }
    let max = originals
        .array_buffer_max_byte_length?
        .call(&this, &[], context)
        .ok()?
        .as_number()?;
    // A length is an integer below 2^53.
    (max.is_finite() && max >= 0.0).then_some(Some(max as u64))
}

/// An attached `ArrayBuffer`: its length and, when it is resizable, its
/// maximum length.
fn buffer_parts(
    target: &JsObject,
    buffer: &JsArrayBuffer,
    context: &mut Context,
) -> Option<Builtin> {
    Some(Builtin::ArrayBuffer {
        byte_length: buffer_len(buffer)?,
        max_byte_length: max_byte_length(target, context)?,
    })
}

/// A typed array or `DataView` on an attached buffer, within its bounds.
///
/// A typed array is length-tracking when its length depends on the
/// buffer's: [`TypedArray::array_length`] gives the stored length for any
/// buffer length when it is fixed and follows the buffer length when it is
/// not (the lengths probed are far beyond any real buffer, but in bounds).
/// The raw offset and length are used, not the `byteOffset` and `length`
/// getters, which say 0 for a view that is out of bounds.
///
/// Whether a `DataView` tracks the length is not readable, so one on a
/// resizable buffer is not cloned.
fn view(target: &JsObject, context: &mut Context) -> Option<Builtin> {
    let (kind, buffer, byte_offset, byte_length) =
        if let Some(raw) = target.downcast_ref::<TypedArray>() {
            let kind = view_kind(raw.kind())?;
            let buffer = JsTypedArray::from_object(target.clone())
                .ok()?
                .buffer(context)
                .ok()?;
            let buffer = buffer.as_object()?;
            let len = buffer_len(&JsArrayBuffer::from_object(buffer.clone()).ok()?)?;
            let byte_offset = raw.byte_offset();
            let probe = usize::MAX / 2;
            let length = raw.array_length(probe);
            let tracking = length != raw.array_length(usize::MAX);
            let byte_length = if tracking {
                if byte_offset > len {
                    return None;
                }
                None
            } else {
                let byte_length = length.checked_mul(kind.element_size())?;
                if byte_offset.checked_add(byte_length)? > len {
                    return None;
                }
                Some(byte_length)
            };
            (kind, buffer.clone(), byte_offset, byte_length)
        } else if let Ok(data_view) = JsDataView::from_object(target.clone()) {
            let buffer = data_view.buffer(context).ok()?;
            let buffer = buffer.as_object()?.clone();
            let len = buffer_len(&JsArrayBuffer::from_object(buffer.clone()).ok()?)?;
            if max_byte_length(&buffer, context)?.is_some() {
                return None;
            }
            let offset = data_view.byte_offset(context).ok()?;
            let length = data_view.byte_length(context).ok()?;
            if offset.checked_add(length)? > len {
                return None;
            }
            (ViewKind::DataView, buffer, offset, Some(length))
        } else {
            return None;
        };
    Some(Builtin::View {
        kind,
        buffer: object(buffer),
        byte_offset,
        byte_length,
    })
}

/// A snapshot of a map's entries, at most `budget` (see
/// [`crate::api::Realm::map_entries`]); `None` beyond it, which stops the
/// walk.
pub(crate) fn map_entries(target: &JsObject, mut budget: usize) -> Option<Vec<(Value, Value)>> {
    let mut out = Vec::new();
    let mut over = false;
    if let Ok(map) = JsMap::from_object(target.clone()) {
        let _ = map.for_each_native(|key, value| {
            match (
                to_value_within(&key, &mut budget),
                to_value_within(&value, &mut budget),
            ) {
                (Some(key), Some(value)) => {
                    out.push((key, value));
                    Ok(())
                }
                _ => {
                    over = true;
                    Err(JsError::from_opaque(JsValue::undefined()))
                }
            }
        });
    }
    (!over).then_some(out)
}

/// A snapshot of a set's values, as [`map_entries`].
pub(crate) fn set_values(target: &JsObject, mut budget: usize) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    let mut over = false;
    if let Ok(set) = JsSet::from_object(target.clone()) {
        let _ = set.for_each_native(|value| match to_value_within(&value, &mut budget) {
            Some(value) => {
                out.push(value);
                Ok(())
            }
            None => {
                over = true;
                Err(JsError::from_opaque(JsValue::undefined()))
            }
        });
    }
    (!over).then_some(out)
}

/// The bits of a BigInt value; `None` for a Symbol.
pub(crate) fn bigint_bits(value: &JsValue) -> Option<u64> {
    value.as_bigint().map(|n| n.as_inner().bits())
}

/// The own data property `message` of an error as text (ECMA-262 §20.5.3.4
/// ToString), copying at most `budget` bytes of it. Reads the property
/// slot directly: no getter runs, but the ToString of a non-string value
/// may.
pub(crate) fn error_message(
    target: &JsObject,
    budget: usize,
    context: &mut Context,
) -> Result<ErrorMessage, Throw> {
    let value = match super::props::own(target, &PropertyKey::from(js_string!("message")), context)
    {
        Ok(Some(super::props::Own::Data { value, .. })) => value,
        _ => return Ok(ErrorMessage::Absent),
    };
    let text = match value.as_string() {
        Some(text) => text,
        None => {
            let work = move |cx: &mut Context| value.to_string(cx);
            match guard::guarded(context, work) {
                Ok(text) => text,
                Err(e) => return Err(js_to_throw(e, context)),
            }
        }
    };
    let mut budget = budget;
    Ok(rust_string_within(&text, &mut budget).map_or(ErrorMessage::TooLarge, ErrorMessage::Text))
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

/// A typed array or `DataView` on `buffer`: `byte_length` bytes from
/// `byte_offset`, or (a typed array on a resizable buffer) to the end of
/// the buffer for `None`. Runs in the guard frame (constructing pushes
/// values on Boa's stack).
pub(crate) fn new_view(
    kind: ViewKind,
    buffer: &Object,
    byte_offset: u64,
    byte_length: Option<u64>,
    context: &mut Context,
) -> Result<Object, Throw> {
    let buffer = expect_object(buffer, context)?;
    let work = move |cx: &mut Context| -> JsResult<JsObject> {
        let buffer = JsArrayBuffer::from_object(buffer)?;
        if kind == ViewKind::DataView {
            let Some(byte_length) = byte_length else {
                return Err(JsNativeError::typ()
                    .with_message("a DataView cannot track the length of a buffer")
                    .into());
            };
            let view =
                JsDataView::from_js_array_buffer(buffer, Some(byte_offset), Some(byte_length), cx)?;
            return Ok(view.into());
        }
        let size = kind.element_size();
        if !byte_offset.is_multiple_of(size) || byte_length.is_some_and(|n| !n.is_multiple_of(size))
        {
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
        // Byte offsets and lengths of a buffer are far below 2^53. Without
        // a length argument a typed array on a resizable buffer tracks its
        // length (ECMA-262 §23.2.5.1.3 InitializeTypedArrayFromArrayBuffer).
        let mut args = vec![JsValue::from(buffer), JsValue::from(byte_offset as f64)];
        if let Some(byte_length) = byte_length {
            args.push(JsValue::from((byte_length / size) as f64));
        }
        constructor.construct(&args, None, cx)
    };
    match guard::guarded(context, work) {
        Ok(view) => Ok(object(view)),
        Err(e) => Err(js_to_throw(e, context)),
    }
}

/// A resizable `ArrayBuffer` holding `bytes` that can grow to
/// `max_byte_length`.
pub(crate) fn new_resizable_array_buffer(
    bytes: Vec<u8>,
    max_byte_length: u64,
    context: &mut Context,
) -> JsResult<Object> {
    if max_byte_length < bytes.len() as u64 {
        return Err(JsNativeError::range()
            .with_message("maxByteLength is less than the byte length")
            .into());
    }
    let block = AlignedVec::from_slice(0, &bytes);
    drop(bytes);
    let buffer =
        JsArrayBuffer::from_byte_block(block, context)?.with_max_byte_length(max_byte_length);
    Ok(object(buffer.into()))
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
