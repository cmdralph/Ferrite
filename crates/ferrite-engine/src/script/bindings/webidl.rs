//! WebIDL value conversions (WebIDL §3.2 "JavaScript type mapping") and the
//! helpers every binding uses: argument access, brand checks, callback
//! conversion and dictionary member access.
//!
//! Bindings convert arguments with these functions in declaration order, so
//! a conversion that throws (a `toString` that throws, a Symbol where a
//! string is expected) aborts the operation before any side effect, as
//! WebIDL §3.7.6 "overload resolution" plus the per-type conversions
//! require.

use std::borrow::Cow;
use std::rc::Rc;

use ferrite_script::{
    CallArgs, ErrorKind, MAX_STRING_LENGTH, Object, OwnProperty, Realm, Throw, Value,
};

use super::body::has_enumerable_symbol;

/// The RangeError for a string beyond [`MAX_STRING_LENGTH`].
pub(crate) fn string_too_long(realm: &mut dyn Realm) -> Throw {
    realm.new_error(ErrorKind::RangeError, "Invalid string length")
}

/// Whether a string can hold `parts` one after the other.
pub(crate) fn fits_string<'a>(parts: impl Iterator<Item = &'a str> + Clone) -> bool {
    // UTF-16 never has more units than UTF-8 has bytes: the units are
    // counted near the limit only.
    parts.clone().map(str::len).sum::<usize>() <= MAX_STRING_LENGTH
        || parts.map(|s| s.encode_utf16().count()).sum::<usize>() <= MAX_STRING_LENGTH
}

/// `text` for script, where it is not the result of a native: the RangeError
/// if it is longer than a string can be.
pub(crate) fn script_string<'a>(
    realm: &mut dyn Realm,
    text: impl Into<Cow<'a, str>>,
) -> Result<Value, Throw> {
    let text = text.into();
    if !fits_string(std::iter::once(&*text)) {
        return Err(string_too_long(realm));
    }
    Ok(Value::String(text.into_owned()))
}

/// `DOMString` (WebIDL §3.2.10): ToString. Lone surrogates are already
/// replaced by the backend, so this is also the `USVString` conversion.
pub(crate) fn dom_string(realm: &mut dyn Realm, v: &Value) -> Result<String, Throw> {
    match v {
        Value::String(s) => Ok(s.clone()),
        _ => realm.to_string(v),
    }
}

/// `DOMString?`: `null` and `undefined` become `None`.
pub(crate) fn nullable_dom_string(
    realm: &mut dyn Realm,
    v: &Value,
) -> Result<Option<String>, Throw> {
    if v.is_nullish() {
        Ok(None)
    } else {
        dom_string(realm, v).map(Some)
    }
}

/// `[LegacyNullToEmptyString] DOMString` (WebIDL §3.3.11): `null` becomes
/// the empty string (used by `innerHTML`, `textContent`-like setters).
pub(crate) fn dom_string_null_empty(realm: &mut dyn Realm, v: &Value) -> Result<String, Throw> {
    if matches!(v, Value::Null) {
        Ok(String::new())
    } else {
        dom_string(realm, v)
    }
}

/// `boolean` (WebIDL §3.2.2): ToBoolean.
pub(crate) fn boolean(v: &Value) -> bool {
    v.to_boolean()
}

/// WebIDL §3.2.4.10 "ConvertToInt" without `[EnforceRange]` or `[Clamp]`:
/// the integer part of the number, as an exact integer. NaN and the
/// infinities become 0. The callers' wrapping casts (`as i32`, `as u64`, …)
/// then perform the "modulo 2^bitLength" step exactly. Doubles of magnitude
/// 2^127 or more are multiples of 2^75, so they are 0 modulo any width we
/// use.
fn integer_part(x: f64) -> i128 {
    if !x.is_finite() || x.abs() >= 2f64.powi(127) {
        return 0;
    }
    // Integral and in range, so the cast is exact.
    x.trunc() as i128
}

/// `long` (WebIDL §3.2.4.4).
pub(crate) fn long(realm: &mut dyn Realm, v: &Value) -> Result<i32, Throw> {
    Ok(integer_part(realm.to_number(v)?) as i32)
}

/// `unsigned long` (WebIDL §3.2.4.5).
pub(crate) fn unsigned_long(realm: &mut dyn Realm, v: &Value) -> Result<u32, Throw> {
    Ok(integer_part(realm.to_number(v)?) as u32)
}

/// `unsigned short` (WebIDL §3.2.4.3).
pub(crate) fn unsigned_short(realm: &mut dyn Realm, v: &Value) -> Result<u16, Throw> {
    Ok(integer_part(realm.to_number(v)?) as u16)
}

/// `double` (WebIDL §3.2.6): TypeError for NaN and infinities.
pub(crate) fn double(realm: &mut dyn Realm, v: &Value) -> Result<f64, Throw> {
    let x = realm.to_number(v)?;
    if x.is_finite() {
        Ok(x)
    } else {
        Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided double value is non-finite.",
        ))
    }
}

/// A callback function type (WebIDL §3.2.20), e.g. `TimerHandler`'s
/// function branch or `FrameRequestCallback`: TypeError unless callable.
pub(crate) fn callback_function(realm: &mut dyn Realm, v: &Value) -> Result<Object, Throw> {
    match v {
        Value::Object(o) if realm.is_callable(v) => Ok(o.clone()),
        _ => Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided value is not a function.",
        )),
    }
}

/// A callback interface value (WebIDL §3.2.19), e.g. `EventListener`: any
/// object (callable, or with a `handleEvent` method looked up at call
/// time); `null`/`undefined` are `None`; anything else is a TypeError.
pub(crate) fn callback_interface(
    realm: &mut dyn Realm,
    v: &Value,
) -> Result<Option<Object>, Throw> {
    match v {
        Value::Undefined | Value::Null => Ok(None),
        Value::Object(o) => Ok(Some(o.clone())),
        _ => Err(realm.new_error(ErrorKind::TypeError, "The provided value is not an object.")),
    }
}

/// Call a callback interface value (WebIDL §3.11 "call a user object's
/// operation"): a callable object is called with `this_arg`; otherwise its
/// `op` property is looked up at call time and called with the object as
/// `this`; TypeError when that isn't callable.
pub(crate) fn call_user_object_operation(
    realm: &mut dyn Realm,
    object: &Object,
    op: &str,
    this_arg: &Value,
    args: &[Value],
) -> Result<Value, Throw> {
    let f = Value::Object(object.clone());
    if realm.is_callable(&f) {
        return realm.call(&f, this_arg, args);
    }
    let method = realm.get(object, op)?;
    if !realm.is_callable(&method) {
        let message = format!("'{op}' is not a function.");
        return Err(realm.new_error(ErrorKind::TypeError, &message));
    }
    realm.call(&method, &f, args)
}

/// Read dictionary member `key` (WebIDL §3.2.17): `undefined`/`null`
/// dictionaries have no members; other non-objects are a TypeError.
pub(crate) fn dictionary_member(
    realm: &mut dyn Realm,
    dict: &Value,
    key: &str,
) -> Result<Value, Throw> {
    match dict {
        Value::Undefined | Value::Null => Ok(Value::Undefined),
        Value::Object(o) => realm.get(o, key),
        _ => Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided value is not of type dictionary.",
        )),
    }
}

/// `sequence<T>` (WebIDL §3.2.25): the values of an iterable, at most
/// `max` of them (RangeError beyond, protecting memory). Non-objects are a
/// TypeError.
pub(crate) fn sequence(realm: &mut dyn Realm, v: &Value, max: usize) -> Result<Vec<Value>, Throw> {
    if !matches!(v, Value::Object(_)) {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided value cannot be converted to a sequence.",
        ));
    }
    realm.iterate(v, max)
}

/// The errors of a [`record`] conversion that depend on the interface.
pub(crate) struct RecordErrors<'a> {
    /// The error for an object with more than `max` keys.
    pub too_many: (ErrorKind, &'a str),
    /// The TypeError message for an enumerable Symbol key.
    pub symbol: &'a str,
}

/// `record<K, V>` (WebIDL §3.2.20) of an object: for each key, `key`
/// converts the name to a `K` and then `value` the [[Get]] result to a `V`
/// (both may run script, and both run before the next key is looked at).
///
/// Before each key's conversion the key must still be an own enumerable
/// property (a getter or a conversion may have removed or hidden it), so a
/// deleted key is skipped. A proxy's keys cannot be checked without
/// running traps and are taken as they come. The Symbol keys that follow
/// the string keys cannot be converted to a string: an enumerable one is a
/// TypeError (`errors.symbol`) once the string keys are done. More than
/// `max` keys is `errors.too_many`.
pub(crate) fn record<K, V>(
    realm: &mut dyn Realm,
    object: &Object,
    max: usize,
    errors: &RecordErrors<'_>,
    mut key: impl FnMut(&mut dyn Realm, &str) -> Result<K, Throw>,
    mut value: impl FnMut(&mut dyn Realm, &Value) -> Result<V, Throw>,
) -> Result<Vec<(K, V)>, Throw> {
    let keys = realm.own_keys(object)?;
    if keys.len() > max {
        let (kind, message) = errors.too_many;
        return Err(realm.new_error(kind, message));
    }
    let proxy = realm.is_proxy(object);
    let mut entries = Vec::with_capacity(keys.len());
    for name in keys {
        if !proxy {
            let enumerable = match realm.own_property(object, &name)? {
                Some(
                    OwnProperty::Data { enumerable, .. } | OwnProperty::Accessor { enumerable, .. },
                ) => enumerable,
                None => false,
            };
            if !enumerable {
                continue;
            }
        }
        let typed_key = key(realm, &name)?;
        let got = realm.get(object, &name)?;
        entries.push((typed_key, value(realm, &got)?));
    }
    if has_enumerable_symbol(realm, object)? {
        return Err(realm.new_error(ErrorKind::TypeError, errors.symbol));
    }
    Ok(entries)
}

/// TypeError unless at least `n` arguments were passed (WebIDL §3.7.6:
/// "if fewer than the required arguments were passed, throw a TypeError").
pub(crate) fn require_args(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    n: usize,
    operation: &str,
) -> Result<(), Throw> {
    if args.args.len() >= n {
        return Ok(());
    }
    let plural = if n == 1 { "" } else { "s" };
    let message = format!(
        "Failed to execute '{operation}': {n} argument{plural} required, but only {} present.",
        args.args.len()
    );
    Err(realm.new_error(ErrorKind::TypeError, &message))
}

/// The host data of `this` as `T` (WebIDL §3.7.6 / §3.7.7: operations and
/// attribute accessors throw a TypeError when `this` does not implement
/// the interface): "Illegal invocation" otherwise.
pub(crate) fn this_data<T: 'static>(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Rc<T>, Throw> {
    data_of::<T>(realm, args.this)
        .ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

/// The host data of `v` as `T`, if `v` is a platform object carrying it.
pub(crate) fn data_of<T: 'static>(realm: &dyn Realm, v: &Value) -> Option<Rc<T>> {
    let Value::Object(o) = v else { return None };
    realm.host_data(o)?.downcast::<T>().ok()
}

#[cfg(test)]
mod tests {
    use super::integer_part;

    #[test]
    fn integer_conversions_wrap_like_webidl() {
        assert_eq!(integer_part(f64::NAN), 0);
        assert_eq!(integer_part(f64::NEG_INFINITY), 0);
        assert_eq!(integer_part(-0.0), 0);
        assert_eq!(integer_part(3.9) as i32, 3);
        assert_eq!(integer_part(-3.9) as i32, -3);
        assert_eq!(integer_part(2147483648.0) as i32, i32::MIN);
        assert_eq!(integer_part(4294967295.0) as i32, -1);
        assert_eq!(integer_part(-1.0) as u32, u32::MAX);
        assert_eq!(integer_part(65541.0) as u16, 5);
        assert_eq!(integer_part(1e300) as u32, 0);
        assert_eq!(integer_part(-3.0) as u64, u64::MAX - 2);
        assert_eq!(integer_part(18446744073709551616.0 + 4096.0) as u64, 4096);
        assert_eq!(integer_part(-9007199254740993.0) as i64, -9007199254740992);
    }
}
