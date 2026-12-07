//! `btoa()` and `atob()` (HTML §8.3 "Base64 utility methods").

use ferrite_script::{CallArgs, Realm, Throw, Value};

use super::super::dom_exception::dom_exception;
use super::super::webidl::{dom_string, require_args};
use super::this_window;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// WHATWG Infra "forgiving-base64 encode": RFC 4648 §4 base64 with
/// padding.
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let n = (b0 << 16) | (b1 << 8) | b2;
        let digit = |shift: u32| char::from(ALPHABET[((n >> shift) & 63) as usize]);
        out.push(digit(18));
        out.push(digit(12));
        out.push(if chunk.len() > 1 { digit(6) } else { '=' });
        out.push(if chunk.len() > 2 { digit(0) } else { '=' });
    }
    out
}

/// The bytes of an isomorphic string (every code point at most U+00FF),
/// or `None` if it is not one.
fn isomorphic_bytes(s: &str) -> Option<Vec<u8>> {
    s.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect()
}

/// `btoa(data)`: InvalidCharacterError if `data` has a code point above
/// U+00FF, else the forgiving-base64 encoding of its code points as bytes.
pub(super) fn btoa(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "btoa")?;
    let data = dom_string(realm, args.arg(0))?;
    match isomorphic_bytes(&data) {
        Some(bytes) => Ok(Value::String(encode(&bytes))),
        None => Err(dom_exception(
            realm,
            "InvalidCharacterError",
            "Failed to execute 'btoa': The string to be encoded contains characters outside of the Latin1 range.",
        )),
    }
}

/// `atob(data)`: the forgiving-base64 decoding of `data` as a string of
/// code points U+0000–U+00FF; InvalidCharacterError on failure.
pub(super) fn atob(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "atob")?;
    let data = dom_string(realm, args.arg(0))?;
    let decoded =
        isomorphic_bytes(&data).and_then(|bytes| ferrite_net::forgiving_base64_decode(&bytes));
    match decoded {
        Some(bytes) => Ok(Value::String(bytes.into_iter().map(char::from).collect())),
        None => Err(dom_exception(
            realm,
            "InvalidCharacterError",
            "Failed to execute 'atob': The string to be decoded is not correctly encoded.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_with_padding() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"foob"), "Zm9vYg==");
        assert_eq!(encode(&[0xff, 0xfe, 0xfd]), "//79");
        assert_eq!(encode(&[0]), "AA==");
    }

    #[test]
    fn isomorphic_strings_only() {
        assert_eq!(isomorphic_bytes("a\u{ff}"), Some(vec![b'a', 0xff]));
        assert_eq!(isomorphic_bytes("\u{100}"), None);
        assert_eq!(isomorphic_bytes("\u{1F600}"), None);
    }
}
