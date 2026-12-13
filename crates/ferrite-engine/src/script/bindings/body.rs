//! Request, response and message bodies: Fetch §2.2.4 "bodies" and the
//! `BodyInit` type, shared by `fetch()`, `Request`, `Response` and
//! `XMLHttpRequest`.

use std::borrow::Cow;

use ferrite_net::Bytes;
use ferrite_script::{Realm, Throw, Value};

use super::webidl::dom_string;

/// Fetch §2.2.4 "body with type".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BodyWithType {
    pub bytes: Bytes,
    /// The `Content-Type` the body implies, if any.
    pub content_type: Option<String>,
}

/// Fetch §5.1 "safely extract"/"extract a body with type" from a
/// `BodyInit` value that is not null. Buffers are copied; anything that is
/// none of the union's object types is converted to a string.
pub(crate) fn extract(realm: &mut dyn Realm, body: &Value) -> Result<BodyWithType, Throw> {
    if let Some(bytes) = realm.buffer_source_bytes(body) {
        return Ok(BodyWithType {
            bytes: bytes.into(),
            content_type: None,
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
    Bytes,
    Json,
    Text,
}

/// Fetch §5.2 "package data": `bytes` as `kind`. JSON that does not parse
/// throws its SyntaxError.
pub(crate) fn package(
    realm: &mut dyn Realm,
    kind: BodyKind,
    bytes: &Bytes,
) -> Result<Value, Throw> {
    match kind {
        BodyKind::ArrayBuffer => Ok(realm.new_array_buffer(bytes.to_vec())?.into()),
        BodyKind::Bytes => Ok(realm.new_uint8_array(bytes.to_vec())?.into()),
        BodyKind::Json => realm.json_parse(&utf8_decode(bytes)),
        BodyKind::Text => Ok(utf8_decode(bytes).into_owned().into()),
    }
}

/// Encoding §6 "UTF-8 decode": malformed sequences become U+FFFD and a
/// byte order mark is dropped.
pub(crate) fn utf8_decode(bytes: &[u8]) -> Cow<'_, str> {
    encoding_rs::UTF_8.decode_with_bom_removal(bytes).0
}
