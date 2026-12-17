//! Request, response and message bodies: Fetch §2.2.4 "bodies" and the
//! `BodyInit` type, shared by `fetch()`, `Request`, `Response` and
//! `XMLHttpRequest`; and the installation of the interfaces a body can be
//! made of or turned into: `Blob`, `File`, `FileReader`, `FormData`,
//! `URL`, `URLSearchParams`, `TextEncoder` and `TextDecoder`.

use std::borrow::Cow;
use std::cell::RefCell;

use ferrite_net::{Bytes, MimeType};
use ferrite_script::{ErrorKind, Object, Realm, ScriptOrigin, Throw, Value};

use super::blob::{blob_data, new_blob};
use super::form_data::{self, encode_multipart, entries_of};
use super::url::{search_params_of, serialize};
use super::webidl::{dom_string, script_string};
use super::{blob, encoding, host, url};

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct BodyState {
    /// `function (o) { return o[Symbol.iterator]; }`, captured before any
    /// page script runs: WebIDL's GetMethod(V, @@iterator), which the
    /// realm contract (string property keys only) cannot express.
    iterator_method: RefCell<Option<Object>>,
    /// `function (o) { … }` telling whether `o` has an own enumerable
    /// symbol-keyed property, captured the same way.
    enumerable_symbol: RefCell<Option<Object>>,
}

/// Define the body-related interfaces.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    url::install(realm)?;
    encoding::install(realm)?;
    blob::install(realm)?;
    form_data::install(realm)?;
    let origin = ScriptOrigin::new("ferrite:internal");
    let source = "(function (s) { return function (o) { return o[s]; }; })(Symbol.iterator)";
    if let Value::Object(helper) = realm.eval_script(source, &origin)? {
        *host(realm)?.bindings.body.iterator_method.borrow_mut() = Some(helper);
    }
    let source = "(function (symbols, enumerable, call) { return function (o) { \
                  var keys = symbols(o); \
                  for (var i = 0; i < keys.length; i++) { \
                  if (call.call(enumerable, o, keys[i])) return true; } \
                  return false; }; \
                  })(Object.getOwnPropertySymbols, Object.prototype.propertyIsEnumerable, \
                  Function.prototype.call)";
    if let Value::Object(helper) = realm.eval_script(source, &origin)? {
        *host(realm)?.bindings.body.enumerable_symbol.borrow_mut() = Some(helper);
    }
    Ok(())
}

/// Whether `object` has an own enumerable property keyed by a Symbol,
/// which the realm contract (string property keys only) cannot tell.
/// WebIDL's record conversion throws a TypeError for one (the key cannot
/// be converted to a string).
pub(crate) fn has_enumerable_symbol(realm: &mut dyn Realm, object: &Object) -> Result<bool, Throw> {
    let helper = host(realm)?
        .bindings
        .body
        .enumerable_symbol
        .borrow()
        .clone();
    let Some(helper) = helper else {
        return Ok(false);
    };
    let answer = realm.call(
        &Value::Object(helper),
        &Value::Undefined,
        &[Value::Object(object.clone())],
    )?;
    Ok(matches!(answer, Value::Bool(true)))
}

/// WebIDL GetMethod(`value`, @@iterator) of an object: `None` when it has
/// none (undefined or null); TypeError when it is not callable.
pub(crate) fn iterator_method(
    realm: &mut dyn Realm,
    value: &Value,
) -> Result<Option<Value>, Throw> {
    let helper = host(realm)?.bindings.body.iterator_method.borrow().clone();
    let Some(helper) = helper else {
        return Ok(None);
    };
    let method = realm.call(
        &Value::Object(helper),
        &Value::Undefined,
        std::slice::from_ref(value),
    )?;
    if method.is_nullish() {
        Ok(None)
    } else if realm.is_callable(&method) {
        Ok(Some(method))
    } else {
        Err(realm.new_error(
            ErrorKind::TypeError,
            "The object's Symbol.iterator is not a function.",
        ))
    }
}

/// The prototype for a constructor's new object: `NewTarget.prototype`
/// when it is an object (subclasses), else `interface`'s prototype
/// (WebIDL "internally create a new object implementing the interface",
/// GetPrototypeFromConstructor).
pub(crate) fn prototype_from(
    realm: &mut dyn Realm,
    args: &ferrite_script::CallArgs<'_>,
    interface: &str,
) -> Result<Option<Object>, Throw> {
    if let Some(new_target) = args.new_target
        && let Value::Object(proto) = realm.get(new_target, "prototype")?
    {
        return Ok(Some(proto));
    }
    Ok(realm.interface_prototype(interface))
}

/// Fetch §2.2.4 "body with type".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BodyWithType {
    pub bytes: Bytes,
    /// The `Content-Type` the body implies, if any.
    pub content_type: Option<String>,
}

/// Fetch §5.1 "safely extract"/"extract a body with type" from a
/// `BodyInit` value that is not null, trying the union's members in
/// the order of the IDL: `Blob` (its bytes are shared, not copied, and its
/// type is the content type unless empty), a buffer source (copied),
/// `FormData` (`multipart/form-data`, RangeError beyond 1 GiB),
/// `URLSearchParams` (`application/x-www-form-urlencoded;charset=UTF-8`);
/// anything else is converted to a string.
pub(crate) fn extract(realm: &mut dyn Realm, body: &Value) -> Result<BodyWithType, Throw> {
    if let Some(blob) = blob_data(realm, body) {
        return Ok(BodyWithType {
            bytes: blob.bytes.clone(),
            content_type: Some(blob.content_type.clone()).filter(|t| !t.is_empty()),
        });
    }
    if let Some(bytes) = realm.buffer_source_bytes(body) {
        return Ok(BodyWithType {
            bytes: bytes.into(),
            content_type: None,
        });
    }
    if let Some(entries) = entries_of(realm, body) {
        let (bytes, boundary) = encode_multipart(realm, &entries)?;
        return Ok(BodyWithType {
            bytes: bytes.into(),
            content_type: Some(format!("multipart/form-data; boundary={boundary}")),
        });
    }
    if let Some(list) = search_params_of(realm, body) {
        return Ok(BodyWithType {
            bytes: serialize(&list).into_bytes().into(),
            content_type: Some("application/x-www-form-urlencoded;charset=UTF-8".to_string()),
        });
    }
    let text = dom_string(realm, body)?;
    Ok(BodyWithType {
        bytes: text.into_bytes().into(),
        content_type: Some("text/plain;charset=UTF-8".to_string()),
    })
}

/// What a body is turned into once it is complete (Fetch §5.2 "package
/// data", the `Body` mixin's operations and XHR's `responseType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BodyKind {
    ArrayBuffer,
    Blob,
    Bytes,
    FormData,
    Json,
    Text,
}

/// Fetch §5.2 "package data": `bytes` as `kind`, for a body whose MIME
/// type is `mime`, which `Blob` (its `type`) and `FormData` (the
/// boundary) need. JSON that does not parse throws its SyntaxError, a text
/// that is too long for a string a RangeError;
/// `FormData` of a body that is not form data throws a TypeError.
pub(crate) fn package(
    realm: &mut dyn Realm,
    kind: BodyKind,
    bytes: &Bytes,
    mime: Option<&MimeType>,
) -> Result<Value, Throw> {
    match kind {
        BodyKind::ArrayBuffer => Ok(realm.new_array_buffer(bytes.to_vec())?.into()),
        BodyKind::Blob => {
            let content_type = mime.map(MimeType::to_string).unwrap_or_default();
            Ok(new_blob(realm, bytes.clone(), &content_type)?.into())
        }
        BodyKind::Bytes => Ok(realm.new_uint8_array(bytes.to_vec())?.into()),
        BodyKind::FormData => Ok(form_data::parse_body(realm, bytes, mime)?.into()),
        BodyKind::Json => realm.json_parse(&utf8_decode(bytes)),
        BodyKind::Text => script_string(realm, utf8_decode(bytes)),
    }
}

/// Encoding §6 "UTF-8 decode": malformed sequences become U+FFFD and a
/// byte order mark is dropped.
pub(crate) fn utf8_decode(bytes: &[u8]) -> Cow<'_, str> {
    encoding_rs::UTF_8.decode_with_bom_removal(bytes).0
}

#[cfg(test)]
mod tests;
