//! `multipart/form-data`: the encoding algorithm (HTML §4.10.21.8, with the
//! escaping of RFC 7578 as HTML defines it) and a parser for bodies
//! received (Fetch §6.3 "multipart/form-data parser", which is tolerant of
//! what real servers send).
//!
//! The parser finds each delimiter with one forward scan (a delimiter
//! never overlaps itself, because a boundary has no line breaks), so its
//! time is linear in the body; file contents are slices of the input.

use std::borrow::Cow;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use ferrite_net::Bytes;

/// Longest boundary accepted (RFC 2046 §5.1.1), which bounds the work of
/// every delimiter comparison.
const MAX_BOUNDARY: usize = 70;
/// Longest header block of one part.
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Most parts of a body.
const MAX_PARTS: usize = 1 << 20;

/// One field to encode.
pub(crate) enum Field {
    Text {
        name: String,
        value: String,
    },
    File {
        name: String,
        filename: String,
        content_type: String,
        bytes: Bytes,
    },
}

/// One part of a parsed body.
pub(crate) struct Part {
    pub name: String,
    /// `Some` for a file.
    pub filename: Option<String>,
    pub content_type: String,
    pub body: Bytes,
}

/// A boundary for a new body: 24 random alphanumerics after a fixed
/// prefix. The randomness need not be unguessable, only unlikely to occur
/// in the data.
pub(crate) fn random_boundary() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const ALPHABET: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut boundary = String::from("----FerriteFormBoundary");
    let mut state = 0u64;
    for i in 0..24 {
        if i % 8 == 0 {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
            state = hasher.finish();
        }
        boundary.push(char::from(ALPHABET[(state % 62) as usize]));
        state /= 62;
    }
    boundary
}

/// HTML §4.10.21.8: every lone CR and every lone LF becomes CRLF.
pub(crate) fn normalize_newlines(text: &str) -> Cow<'_, str> {
    if !text.contains(['\r', '\n']) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\r\n");
            }
            '\n' => out.push_str("\r\n"),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// HTML §4.10.21.8 "multipart/form-data escape": a field or file name in a
/// header's quoted string.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            '"' => out.push_str("%22"),
            c => out.push(c),
        }
    }
    out
}

/// The `multipart/form-data` encoding of `fields` with `boundary`, or
/// `None` if it would be longer than `max` bytes.
pub(crate) fn encode(fields: &[Field], boundary: &str, max: usize) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut add = |bytes: &[u8]| -> Option<()> {
        if out.len().checked_add(bytes.len())? > max || out.try_reserve(bytes.len()).is_err() {
            return None;
        }
        out.extend_from_slice(bytes);
        Some(())
    };
    for field in fields {
        add(format!("--{boundary}\r\n").as_bytes())?;
        match field {
            Field::Text { name, value } => {
                let name = escape(&normalize_newlines(name));
                add(format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes())?;
                add(normalize_newlines(value).as_bytes())?;
            }
            Field::File {
                name,
                filename,
                content_type,
                bytes,
            } => {
                let name = escape(&normalize_newlines(name));
                let filename = escape(filename);
                let content_type = if content_type.is_empty() {
                    "application/octet-stream"
                } else {
                    content_type
                };
                add(format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n\
                     Content-Type: {content_type}\r\n\r\n"
                )
                .as_bytes())?;
                add(bytes)?;
            }
        }
        add(b"\r\n")?;
    }
    add(format!("--{boundary}--\r\n").as_bytes())?;
    Some(out)
}

/// The first position at or after `from` where `needle` occurs.
fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let rest = haystack.get(from..)?;
    let first = *needle.first()?;
    let mut offset = 0;
    while let Some(i) = rest[offset..].iter().position(|&b| b == first) {
        let at = offset + i;
        if rest[at..].starts_with(needle) {
            return Some(from + at);
        }
        offset = at + 1;
    }
    None
}

/// The value of parameter `name` of a header value like
/// `form-data; name="a"; filename="b"` (quoted or bare), with the
/// `%0A`, `%0D` and `%22` escapes undone.
fn parameter(value: &str, name: &str) -> Option<String> {
    let mut rest = value;
    while let Some(semicolon) = rest.find(';') {
        rest = rest[semicolon + 1..].trim_start_matches([' ', '\t']);
        // A parameter without a value ends at the next `;` and is skipped;
        // looking for `=` past it would rescan the rest for every `;`.
        let equals = rest.find(['=', ';'])?;
        if rest[equals..].starts_with(';') {
            rest = &rest[equals..];
            continue;
        }
        let key = rest[..equals].trim_end_matches([' ', '\t']);
        let after = &rest[equals + 1..];
        let (text, remainder) = if let Some(quoted) = after.strip_prefix('"') {
            match quoted.find('"') {
                Some(end) => (&quoted[..end], &quoted[end + 1..]),
                None => (quoted, ""),
            }
        } else {
            match after.find(';') {
                Some(end) => (after[..end].trim_end_matches([' ', '\t']), &after[end..]),
                None => (after.trim_end_matches([' ', '\t']), ""),
            }
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(
                text.replace("%0A", "\n")
                    .replace("%0D", "\r")
                    .replace("%22", "\""),
            );
        }
        rest = remainder;
    }
    None
}

/// The parts of a `multipart/form-data` body, or `None` if it is not one.
pub(crate) fn parse(input: &Bytes, boundary: &str) -> Option<Vec<Part>> {
    if boundary.is_empty() || boundary.len() > MAX_BOUNDARY {
        return None;
    }
    let delimiter = [b"--", boundary.as_bytes()].concat();
    let next_delimiter = [b"\r\n".as_slice(), &delimiter].concat();
    // The first delimiter is at the start, or after a preamble's line break.
    let mut position = if input.starts_with(&delimiter) {
        delimiter.len()
    } else {
        find(input, &next_delimiter, 0)? + next_delimiter.len()
    };
    let mut parts = Vec::new();
    loop {
        // After a delimiter: `--` closes the body; otherwise padding and a
        // line break, then the part's headers.
        if input.get(position..position + 2) == Some(b"--") {
            return Some(parts);
        }
        while matches!(input.get(position), Some(b' ' | b'\t')) {
            position += 1;
        }
        if input.get(position..position + 2) != Some(b"\r\n") {
            return None;
        }
        // The headers end at the first empty line; the line break that
        // ended the delimiter's line counts, so a part may have no headers.
        let headers_end = find(input, b"\r\n\r\n", position)?;
        if headers_end - position > MAX_HEADER_BYTES || parts.len() >= MAX_PARTS {
            return None;
        }
        // Names and filenames are decoded as UTF-8 with replacement, like
        // the part bodies; the delimiters are ASCII.
        let headers = String::from_utf8_lossy(&input[position..headers_end]);
        let body_start = headers_end + 4;
        let body_end = find(input, &next_delimiter, body_start)?;
        let mut disposition = None;
        let mut content_type = None;
        for line in headers.split("\r\n") {
            let Some((header, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim_matches([' ', '\t']);
            if header.eq_ignore_ascii_case("content-disposition") {
                disposition = Some(value);
            } else if header.eq_ignore_ascii_case("content-type") {
                content_type = Some(value);
            }
        }
        let disposition = disposition?;
        if !disposition
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("form-data"))
        {
            return None;
        }
        let name = parameter(disposition, "name")?;
        let filename = parameter(disposition, "filename");
        parts.push(Part {
            name,
            content_type: match (&filename, content_type) {
                (Some(_), Some(value)) => value.to_string(),
                (Some(_), None) => "text/plain".to_string(),
                (None, _) => String::new(),
            },
            filename,
            body: input.slice(body_start..body_end),
        });
        position = body_end + next_delimiter.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(name: &str, value: &str) -> Field {
        Field::Text {
            name: name.to_string(),
            value: value.to_string(),
        }
    }

    #[test]
    fn boundaries_differ() {
        let (a, b) = (random_boundary(), random_boundary());
        assert_ne!(a, b);
        assert!(a.starts_with("----FerriteFormBoundary") && a.len() == 23 + 24);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'));
    }

    #[test]
    fn newlines_become_crlf() {
        assert_eq!(normalize_newlines("a\nb\rc\r\nd"), "a\r\nb\r\nc\r\nd");
        assert_eq!(normalize_newlines("plain"), "plain");
    }

    #[test]
    fn encoding_escapes_names_and_normalizes_values() {
        let body = encode(
            &[
                text("a\"b\nc", "x\ny"),
                Field::File {
                    name: "f".into(),
                    filename: "q\".txt".into(),
                    content_type: String::new(),
                    bytes: Bytes::from_static(b"\x00\xff"),
                },
            ],
            "B",
            1 << 20,
        )
        .unwrap();
        assert_eq!(
            body,
            b"--B\r\nContent-Disposition: form-data; name=\"a%22b%0D%0Ac\"\r\n\r\nx\r\ny\r\n\
              --B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"q%22.txt\"\r\n\
              Content-Type: application/octet-stream\r\n\r\n\x00\xff\r\n--B--\r\n"
        );
        assert!(encode(&[text("a", "0123456789")], "B", 20).is_none());
    }

    #[test]
    fn parsing_round_trips_and_shares_file_bytes() {
        let fields = [text("a", "1\r\n2"), text("", "empty name")];
        let encoded = encode(&fields, "xyz", 1 << 20).unwrap();
        let input = Bytes::from(encoded);
        let parts = parse(&input, "xyz").unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(
            (parts[0].name.as_str(), &parts[0].body[..]),
            ("a", &b"1\r\n2"[..])
        );
        assert_eq!(parts[1].name, "");
        assert!(parts[1].filename.is_none());

        let file = [Field::File {
            name: "f\"".into(),
            filename: "a\nb.bin".into(),
            content_type: "image/png".into(),
            bytes: Bytes::from_static(b"\x00\r\n\xff"),
        }];
        let input = Bytes::from(encode(&file, "xyz", 1 << 20).unwrap());
        let parts = parse(&input, "xyz").unwrap();
        assert_eq!(parts[0].name, "f\"");
        assert_eq!(parts[0].filename.as_deref(), Some("a\nb.bin"));
        assert_eq!(parts[0].content_type, "image/png");
        assert_eq!(&parts[0].body[..], b"\x00\r\n\xff");
        // The body is a slice of the input, not a copy.
        let start = parts[0].body.as_ptr() as usize - input.as_ptr() as usize;
        assert!(start < input.len());
    }

    #[test]
    fn parsing_tolerates_preambles_and_epilogues_and_rejects_garbage() {
        let input = Bytes::from_static(
            b"ignored\r\n--b\r\nContent-Disposition: form-data; name=n\r\n\r\nv\r\n--b--\r\nepilogue",
        );
        let parts = parse(&input, "b").unwrap();
        assert_eq!(
            (parts[0].name.as_str(), &parts[0].body[..]),
            ("n", &b"v"[..])
        );
        // A part without headers has no name.
        assert!(parse(&Bytes::from_static(b"--b\r\n\r\nv\r\n--b--"), "b").is_none());
        assert!(parse(&Bytes::from_static(b"no boundary here"), "b").is_none());
        // Unterminated: no closing delimiter.
        assert!(
            parse(
                &Bytes::from_static(b"--b\r\nContent-Disposition: form-data; name=n\r\n\r\nv"),
                "b"
            )
            .is_none()
        );
        assert!(parse(&Bytes::from_static(b"--b--"), &"x".repeat(71)).is_none());
        assert!(parse(&Bytes::from_static(b"--b--"), "").is_none());
        assert_eq!(parse(&Bytes::from_static(b"--b--"), "b").unwrap().len(), 0);
    }

    #[test]
    fn hostile_bodies_parse_in_linear_time() {
        // Many near-delimiters and many parts.
        let mut body = b"--b\r\nContent-Disposition: form-data; name=n\r\n\r\n".to_vec();
        for _ in 0..200_000 {
            body.extend_from_slice(b"\r\n--");
        }
        body.extend_from_slice(b"\r\n--b--");
        let start = std::time::Instant::now();
        let parts = parse(&Bytes::from(body), "b").unwrap();
        assert_eq!(parts.len(), 1);
        let mut many = Vec::new();
        for _ in 0..50_000 {
            many.extend_from_slice(b"--b\r\nContent-Disposition: form-data; name=n\r\n\r\nv\r\n");
        }
        many.extend_from_slice(b"--b--");
        assert_eq!(parse(&Bytes::from(many), "b").unwrap().len(), 50_000);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn parameters_without_a_value_are_skipped() {
        assert_eq!(
            parameter("form-data; foo; name=\"f\"", "name").as_deref(),
            Some("f")
        );
        assert_eq!(
            parameter("form-data; foo;; name=n; bar", "name").as_deref(),
            Some("n")
        );
        assert_eq!(parameter("form-data; foo; bar", "name"), None);
        assert_eq!(
            parameter("form-data; name=\"a;b\"; filename=x", "filename").as_deref(),
            Some("x")
        );
    }

    /// The time to parse 8 parts whose `Content-Disposition` has
    /// `semicolons` of them after the name.
    fn time_of_semicolons(semicolons: usize) -> std::time::Duration {
        let mut body = Vec::new();
        for _ in 0..8 {
            body.extend_from_slice(b"--b\r\nContent-Disposition: form-data; name=n");
            body.extend_from_slice(&b";".repeat(semicolons));
            body.extend_from_slice(b"\r\n\r\nv\r\n");
        }
        body.extend_from_slice(b"--b--");
        let input = Bytes::from(body);
        let start = std::time::Instant::now();
        let parts = parse(&input, "b").unwrap();
        let elapsed = start.elapsed();
        assert_eq!(parts.len(), 8);
        assert!(parts.iter().all(|p| p.name == "n"));
        elapsed
    }

    /// Four times the semicolons must take about four times as long, not
    /// sixteen. A busy machine slows a run down at random and never speeds
    /// it up, so the fastest run of each size is compared, the two sizes
    /// run alternately, after at least `MIN_ROUNDS` rounds (one round could
    /// pass quadratic work by luck, when only the small run was slowed
    /// down) and then after every round up to `MAX_ROUNDS`. Quadratic work
    /// is out of proportion in every round.
    #[test]
    fn many_semicolons_in_a_header_cost_linear_time() {
        const MIN_ROUNDS: usize = 5;
        const MAX_ROUNDS: usize = 12;
        let mut small = std::time::Duration::MAX;
        let mut large = std::time::Duration::MAX;
        for round in 1..=MAX_ROUNDS {
            small = small.min(time_of_semicolons(4_000));
            large = large.min(time_of_semicolons(16_000));
            if round >= MIN_ROUNDS && large < small * 10 {
                return;
            }
        }
        panic!(
            "4x the semicolons took {large:?}, 1x took {small:?} (fastest of {MAX_ROUNDS} runs)"
        );
    }

    #[test]
    fn invalid_utf8_in_a_header_becomes_a_replacement_character() {
        let input = Bytes::from_static(
            b"--b\r\nContent-Disposition: form-data; name=\"f\"; filename=\"caf\xE9.txt\"\r\n\r\nx\r\n--b--",
        );
        let parts = parse(&input, "b").unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].filename.as_deref(), Some("caf\u{FFFD}.txt"));
        assert_eq!(&parts[0].body[..], b"x");
        // Also in a header that is not looked at, and in a name.
        let input = Bytes::from_static(
            b"--b\r\nX-Other: \xFF\r\nContent-Disposition: form-data; name=\"n\xE9\"\r\n\r\ny\r\n--b--",
        );
        let parts = parse(&input, "b").unwrap();
        assert_eq!(parts[0].name, "n\u{FFFD}");
    }
}
