//! MIME type records, parsing and serialization (WHATWG MIME Sniffing §4)
//! and Fetch §3.5 "extract a MIME type" from `Content-Type` headers.

use std::fmt;

use http::HeaderMap;

use crate::util::{
    get_decode_split, is_http_quoted_string_token_char, is_http_token_char, is_http_whitespace,
    isomorphic_decode,
};

/// A MIME type record (MIME Sniffing §4.1): a lowercase type and subtype
/// plus an ordered map of parameters with lowercase names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MimeType {
    type_: String,
    subtype: String,
    parameters: Vec<(String, String)>,
}

/// Collects an HTTP quoted string (Fetch §2.2 "collect an HTTP quoted
/// string" with extract-value true) starting at the `"` at byte offset
/// `start`. Returns the value and the offset just past the consumed input.
fn collect_http_quoted_string(input: &str, start: usize) -> (String, usize) {
    let mut value = String::new();
    // Skip the opening quote (ASCII, one byte).
    let mut position = start + 1;
    loop {
        let rest = input.get(position..).unwrap_or("");
        let run = rest.find(['"', '\\']).unwrap_or(rest.len());
        value.push_str(rest.get(..run).unwrap_or(""));
        position += run;
        let Some(quote_or_backslash) = input.get(position..).and_then(|r| r.chars().next()) else {
            break;
        };
        position += 1;
        if quote_or_backslash == '\\' {
            match input.get(position..).and_then(|r| r.chars().next()) {
                None => {
                    value.push('\\');
                    break;
                }
                Some(c) => {
                    value.push(c);
                    position += c.len_utf8();
                }
            }
        } else {
            // The closing quote.
            break;
        }
    }
    (value, position)
}

impl MimeType {
    /// A MIME type with no parameters. Returns `None` unless both parts are
    /// non-empty HTTP tokens.
    pub fn new(type_: &str, subtype: &str) -> Option<Self> {
        let valid = |s: &str| !s.is_empty() && s.chars().all(is_http_token_char);
        if !valid(type_) || !valid(subtype) {
            return None;
        }
        Some(Self {
            type_: type_.to_ascii_lowercase(),
            subtype: subtype.to_ascii_lowercase(),
            parameters: Vec::new(),
        })
    }

    /// `text/plain;charset=US-ASCII`, the fallback MIME type of `data:`
    /// URLs (Fetch §6 step 13).
    pub(crate) fn text_plain_us_ascii() -> Self {
        Self {
            type_: "text".to_string(),
            subtype: "plain".to_string(),
            parameters: vec![("charset".to_string(), "US-ASCII".to_string())],
        }
    }

    /// Parses a MIME type (MIME Sniffing §4.4 "parse a MIME type").
    pub fn parse(input: &str) -> Option<Self> {
        // Step 1: remove leading and trailing HTTP whitespace.
        let input = input.trim_matches(is_http_whitespace);
        // Steps 3-4: type is everything up to '/'.
        let slash = input.find('/')?;
        let type_ = input.get(..slash)?;
        if type_.is_empty() || !type_.chars().all(is_http_token_char) {
            return None;
        }
        // Steps 5-9: subtype up to ';', trailing whitespace removed.
        let mut position = slash + 1;
        let rest = input.get(position..)?;
        let subtype_end = rest.find(';').unwrap_or(rest.len());
        let subtype = rest
            .get(..subtype_end)?
            .trim_end_matches(is_http_whitespace);
        if subtype.is_empty() || !subtype.chars().all(is_http_token_char) {
            return None;
        }
        position += subtype_end;
        // Step 10.
        let mut mime = Self {
            type_: type_.to_ascii_lowercase(),
            subtype: subtype.to_ascii_lowercase(),
            parameters: Vec::new(),
        };
        // Step 11: parameters.
        while position < input.len() {
            // 11.1: skip the ';'.
            position += 1;
            // 11.2: skip HTTP whitespace.
            let rest = input.get(position..).unwrap_or("");
            position += rest.len() - rest.trim_start_matches(is_http_whitespace).len();
            // 11.3-11.4: parameter name up to ';' or '='.
            let rest = input.get(position..).unwrap_or("");
            let name_end = rest.find([';', '=']).unwrap_or(rest.len());
            let name = rest.get(..name_end).unwrap_or("").to_ascii_lowercase();
            position += name_end;
            // 11.5.
            if position < input.len() {
                if input.get(position..).is_some_and(|r| r.starts_with(';')) {
                    continue;
                }
                // Skip the '='.
                position += 1;
            }
            // 11.6.
            if position >= input.len() {
                break;
            }
            // 11.7-11.9: the value.
            let value;
            if input.get(position..).is_some_and(|r| r.starts_with('"')) {
                let (v, after) = collect_http_quoted_string(input, position);
                value = v;
                position = after;
                // Discard everything up to the next ';'.
                let rest = input.get(position..).unwrap_or("");
                position += rest.find(';').unwrap_or(rest.len());
            } else {
                let rest = input.get(position..).unwrap_or("");
                let end = rest.find(';').unwrap_or(rest.len());
                let raw = rest.get(..end).unwrap_or("");
                position += end;
                let trimmed = raw.trim_end_matches(is_http_whitespace);
                if trimmed.is_empty() {
                    continue;
                }
                value = trimmed.to_string();
            }
            // 11.10.
            if !name.is_empty()
                && name.chars().all(is_http_token_char)
                && value.chars().all(is_http_quoted_string_token_char)
                && !mime.parameters.iter().any(|(n, _)| *n == name)
            {
                mime.parameters.push((name, value));
            }
        }
        Some(mime)
    }

    /// Parses a MIME type from header bytes (isomorphic decode first).
    pub fn parse_bytes(input: &[u8]) -> Option<Self> {
        Self::parse(&isomorphic_decode(input))
    }

    /// Fetch §3.5 "extract a MIME type" from the `Content-Type` headers,
    /// including the rule that a later value with the same essence inherits
    /// an earlier `charset`.
    pub fn extract_from_headers(headers: &HeaderMap) -> Option<Self> {
        let values = get_decode_split(headers, "content-type")?;
        let mut charset: Option<String> = None;
        let mut essence: Option<String> = None;
        let mut mime_type: Option<Self> = None;
        for value in values {
            let Some(mut temporary) = Self::parse(&value) else {
                continue;
            };
            if temporary.essence() == "*/*" {
                continue;
            }
            let temporary_essence = temporary.essence();
            if essence.as_deref() != Some(temporary_essence.as_str()) {
                charset = temporary.parameter("charset").map(str::to_string);
                essence = Some(temporary_essence);
            } else if temporary.parameter("charset").is_none()
                && let Some(c) = &charset
            {
                temporary
                    .parameters
                    .push(("charset".to_string(), c.clone()));
            }
            mime_type = Some(temporary);
        }
        mime_type
    }

    /// The type, e.g. `text`.
    pub fn type_(&self) -> &str {
        &self.type_
    }

    /// The subtype, e.g. `html`.
    pub fn subtype(&self) -> &str {
        &self.subtype
    }

    /// The essence: `type/subtype`.
    pub fn essence(&self) -> String {
        format!("{}/{}", self.type_, self.subtype)
    }

    /// The parameters in insertion order.
    pub fn parameters(&self) -> &[(String, String)] {
        &self.parameters
    }

    /// The value of parameter `name` (ASCII case-insensitive).
    pub fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The `charset` parameter, if any.
    pub fn charset(&self) -> Option<&str> {
        self.parameter("charset")
    }

    /// Sets (or replaces) a parameter. Returns `false` if the name is not
    /// an HTTP token or the value contains code points outside the HTTP
    /// quoted-string token set.
    pub fn set_parameter(&mut self, name: &str, value: &str) -> bool {
        if name.is_empty()
            || !name.chars().all(is_http_token_char)
            || !value.chars().all(is_http_quoted_string_token_char)
        {
            return false;
        }
        let name = name.to_ascii_lowercase();
        if let Some(existing) = self.parameters.iter_mut().find(|(n, _)| *n == name) {
            existing.1 = value.to_string();
        } else {
            self.parameters.push((name, value.to_string()));
        }
        true
    }

    /// Whether this is an HTML MIME type (`text/html`).
    pub fn is_html(&self) -> bool {
        self.type_ == "text" && self.subtype == "html"
    }

    /// Whether this is a JavaScript MIME type essence (MIME Sniffing §4.6).
    pub fn is_javascript(&self) -> bool {
        matches!(
            self.essence().as_str(),
            "application/ecmascript"
                | "application/javascript"
                | "application/x-ecmascript"
                | "application/x-javascript"
                | "text/ecmascript"
                | "text/javascript"
                | "text/javascript1.0"
                | "text/javascript1.1"
                | "text/javascript1.2"
                | "text/javascript1.3"
                | "text/javascript1.4"
                | "text/javascript1.5"
                | "text/jscript"
                | "text/livescript"
                | "text/x-ecmascript"
                | "text/x-javascript"
        )
    }
}

/// Serializes per MIME Sniffing §4.5 "serialize a MIME type".
impl fmt::Display for MimeType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.type_, self.subtype)?;
        for (name, value) in &self.parameters {
            write!(f, ";{name}=")?;
            if value.is_empty() || !value.chars().all(is_http_token_char) {
                f.write_str("\"")?;
                for c in value.chars() {
                    if c == '"' || c == '\\' {
                        f.write_str("\\")?;
                    }
                    write!(f, "{c}")?;
                }
                f.write_str("\"")?;
            } else {
                f.write_str(value)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn round(input: &str) -> Option<String> {
        MimeType::parse(input).map(|m| m.to_string())
    }

    #[test]
    fn basics() {
        assert_eq!(
            round("text/html;charset=gbk").as_deref(),
            Some("text/html;charset=gbk")
        );
        assert_eq!(
            round("TEXT/HTML;CHARSET=GBK").as_deref(),
            Some("text/html;charset=GBK")
        );
        assert_eq!(round(" text/plain ").as_deref(), Some("text/plain"));
        assert_eq!(
            round("text/html;charset=\"gbk\"").as_deref(),
            Some("text/html;charset=gbk")
        );
        assert_eq!(
            round("text/html;charset=gbk(").as_deref(),
            Some("text/html;charset=\"gbk(\"")
        );
        assert_eq!(
            round("text/html;x=\"\\").as_deref(),
            Some("text/html;x=\"\\\\\"")
        );
        assert_eq!(round("text/html;a=1;a=2").as_deref(), Some("text/html;a=1"));
        assert_eq!(round("text/html;=x;y").as_deref(), Some("text/html"));
    }

    #[test]
    fn failures() {
        assert_eq!(round(""), None);
        assert_eq!(round("text"), None);
        assert_eq!(round("/html"), None);
        assert_eq!(round("text/"), None);
        assert_eq!(round("te xt/html"), None);
        assert_eq!(round("text/ht ml"), None);
    }

    #[test]
    fn extract_inherits_charset() {
        let mut headers = HeaderMap::new();
        headers.append(
            "content-type",
            HeaderValue::from_static("text/plain;charset=gbk"),
        );
        headers.append("content-type", HeaderValue::from_static("text/plain"));
        let mime = MimeType::extract_from_headers(&headers).map(|m| m.to_string());
        assert_eq!(mime.as_deref(), Some("text/plain;charset=gbk"));

        let mut headers = HeaderMap::new();
        headers.append(
            "content-type",
            HeaderValue::from_static("text/plain;charset=gbk"),
        );
        headers.append("content-type", HeaderValue::from_static("text/html"));
        let mime = MimeType::extract_from_headers(&headers).map(|m| m.to_string());
        assert_eq!(mime.as_deref(), Some("text/html"));

        let mut headers = HeaderMap::new();
        headers.append("content-type", HeaderValue::from_static("text/html, */*"));
        let mime = MimeType::extract_from_headers(&headers).map(|m| m.to_string());
        assert_eq!(mime.as_deref(), Some("text/html"));
    }
}
