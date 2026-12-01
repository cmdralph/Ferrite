//! `data:` URLs (WHATWG Fetch §6 "data: URL processor") and
//! forgiving-base64 decoding (WHATWG Infra §7 "forgiving-base64 decode").

use url::Url;

use crate::mime::MimeType;
use crate::util::{is_ascii_whitespace, percent_decode};

/// The result of processing a `data:` URL: a MIME type and a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataUrl {
    /// The parsed MIME type (defaults to `text/plain;charset=US-ASCII`).
    pub mime_type: MimeType,
    /// The decoded body bytes.
    pub body: Vec<u8>,
}

fn base64_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Forgiving-base64 decode (WHATWG Infra §7 "forgiving-base64 decode")
/// over the bytes of an isomorphic string. Returns `None` on failure.
pub fn forgiving_base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    // Step 1: remove all ASCII whitespace.
    let mut data: Vec<u8> = input
        .iter()
        .copied()
        .filter(|&b| !is_ascii_whitespace(char::from(b)))
        .collect();
    // Step 2: strip one or two trailing '=' when the length is a multiple
    // of four.
    if data.len().is_multiple_of(4) {
        if data.ends_with(b"==") {
            data.truncate(data.len() - 2);
        } else if data.ends_with(b"=") {
            data.truncate(data.len() - 1);
        }
    }
    // Step 3.
    if data.len() % 4 == 1 {
        return None;
    }
    // Steps 4-8.
    let mut output = Vec::with_capacity(data.len() / 4 * 3 + 2);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &byte in &data {
        let value = base64_value(byte)?;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits == 24 {
            output.extend_from_slice(&[(buffer >> 16) as u8, (buffer >> 8) as u8, buffer as u8]);
            buffer = 0;
            bits = 0;
        }
    }
    // Step 9: 12 or 18 leftover bits.
    match bits {
        12 => output.push((buffer >> 4) as u8),
        18 => {
            let buffer = buffer >> 2;
            output.extend_from_slice(&[(buffer >> 8) as u8, buffer as u8]);
        }
        _ => {}
    }
    Some(output)
}

/// Runs the Fetch §6 "data: URL processor" on `url`. Returns `None` on
/// failure (which a fetch reports as a network error).
pub fn process_data_url(url: &Url) -> Option<DataUrl> {
    if url.scheme() != "data" {
        return None;
    }
    // Step 2: serialize with "exclude fragment" and "exclude scheme".
    let without_fragment = &url[..url::Position::AfterQuery];
    let input = without_fragment.strip_prefix("data:")?;
    // Steps 3-5: the MIME type is everything before the first ','.
    let comma = input.find(',')?;
    let mime_part = input.get(..comma)?;
    let mut mime_type = mime_part.trim_matches(is_ascii_whitespace).to_string();
    // Steps 6-9: the body is the percent-decoded remainder.
    let encoded_body = input.get(comma + 1..)?;
    let mut body = percent_decode(encoded_body.as_bytes());
    // Step 10: base64.
    if let Some(before_base64) = strip_base64_suffix(&mime_type) {
        body = forgiving_base64_decode(&body)?;
        mime_type = before_base64;
    }
    // Step 11.
    if mime_type.starts_with(';') {
        mime_type.insert_str(0, "text/plain");
    }
    // Steps 12-13.
    let mime_type = MimeType::parse(&mime_type).unwrap_or_else(default_mime_type);
    Some(DataUrl { mime_type, body })
}

/// If `mime_type` ends with `;`, zero or more spaces and an ASCII
/// case-insensitive `base64`, returns it with that suffix removed (Fetch §6
/// step 10.4-10.6).
fn strip_base64_suffix(mime_type: &str) -> Option<String> {
    let len = mime_type.len();
    if len < 6 {
        return None;
    }
    let (head, tail) = mime_type.split_at_checked(len - 6)?;
    if !tail.eq_ignore_ascii_case("base64") {
        return None;
    }
    let head = head.trim_end_matches(' ');
    let head = head.strip_suffix(';')?;
    Some(head.to_string())
}

fn default_mime_type() -> MimeType {
    MimeType::text_plain_us_ascii()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(input: &str) -> Option<(String, Vec<u8>)> {
        let url = Url::parse(input).ok()?;
        process_data_url(&url).map(|d| (d.mime_type.to_string(), d.body))
    }

    #[test]
    fn simple() {
        assert_eq!(
            data("data:,Hello%2C%20World!"),
            Some((
                "text/plain;charset=US-ASCII".into(),
                b"Hello, World!".to_vec()
            ))
        );
        assert_eq!(
            data("data:text/html;base64,PGI+aGk8L2I+"),
            Some(("text/html".into(), b"<b>hi</b>".to_vec()))
        );
        assert_eq!(
            data("data:;base64,SGVsbG8="),
            Some(("text/plain;charset=US-ASCII".into(), b"Hello".to_vec()))
        );
        assert_eq!(
            data("data:;charset=utf-8;base64,SGVsbG8="),
            Some(("text/plain;charset=utf-8".into(), b"Hello".to_vec()))
        );
        assert_eq!(data("data:text/plain"), None);
        assert_eq!(data("data:;base64,a"), None);
    }

    #[test]
    fn base64() {
        assert_eq!(forgiving_base64_decode(b"abcd"), Some(vec![105, 183, 29]));
        assert_eq!(
            forgiving_base64_decode(b" ab cd "),
            Some(vec![105, 183, 29])
        );
        assert_eq!(forgiving_base64_decode(b"ab"), Some(vec![105]));
        assert_eq!(forgiving_base64_decode(b"abc"), Some(vec![105, 183]));
        assert_eq!(forgiving_base64_decode(b"a"), None);
        assert_eq!(forgiving_base64_decode(b"ab=="), Some(vec![105]));
        assert_eq!(forgiving_base64_decode(b"ab==="), None);
        assert_eq!(forgiving_base64_decode(b"a\xffcd"), None);
        assert_eq!(forgiving_base64_decode(b""), Some(vec![]));
    }
}
