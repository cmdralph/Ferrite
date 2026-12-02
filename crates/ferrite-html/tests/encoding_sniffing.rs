//! html5lib encoding sniffing tests (`tests/data/html5lib-tests/encoding/*.dat`).
//!
//! Each test is `#data` (raw bytes) followed by `#encoding` (the expected
//! document encoding, resolved with the Encoding standard's "get an
//! encoding"). Two levels are checked:
//!
//! - **Prescan level**: [`sniff`] with no transport-layer charset. As in the
//!   html5lib reference harness, only tests whose data fits in the prescan
//!   window ([`PRESCAN_LIMIT`]) count here; longer ones can only be decided
//!   while parsing.
//! - **Parse level**, all tests: [`sniff`], then — while the confidence is
//!   tentative — decode, tokenize, and apply every `<meta>` start tag with
//!   [`meta_declared_encoding`] / [`change_the_encoding`], as tree
//!   construction does (§13.2.6.4.4, §13.2.3.4). The tokenizer is switched
//!   into RCDATA/RAWTEXT/script data/PLAINTEXT after the corresponding start
//!   tags so markup inside them is not mistaken for a `<meta>` (scripting
//!   disabled).
//!
//! The `scripted/` subdirectory needs `document.write` and is reported as
//! skipped.

// Test harness: malformed test data is a test failure, so panicking helpers
// are intended here.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

use encoding_rs::Encoding;
use ferrite_html::encoding::{
    Confidence, EncodingChange, PRESCAN_LIMIT, change_the_encoding, decode, meta_declared_encoding,
    sniff,
};
use ferrite_html::tokenizer::{State, Token, Tokenizer};
use ferrite_html::{ParseOptions, parse_document_bytes};

/// Achieved counts, recorded so they can never silently regress.
const PRESCAN_PASS_FLOOR: usize = 75;
const PARSE_PASS_FLOOR: usize = 82;

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/html5lib-tests/encoding")
}

/// Splits a `.dat` file into `(data, expected encoding label)` pairs.
fn parse_dat(bytes: &[u8]) -> Vec<(Vec<u8>, String)> {
    #[derive(PartialEq)]
    enum Section {
        None,
        Data,
        Encoding,
    }
    let mut tests = Vec::new();
    let mut section = Section::None;
    let mut data: Vec<&[u8]> = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        match line {
            b"#data" => {
                section = Section::Data;
                data.clear();
            }
            b"#encoding" => section = Section::Encoding,
            _ => match section {
                Section::Data => data.push(line),
                Section::Encoding if !line.is_empty() => {
                    let label = String::from_utf8_lossy(line).trim().to_string();
                    tests.push((data.join(&b'\n'), label));
                    section = Section::None;
                }
                _ => {}
            },
        }
    }
    tests
}

/// The document's final encoding: sniffing, then `<meta>` declarations
/// found while parsing (see the module docs).
fn parse_level_encoding(bytes: &[u8]) -> &'static Encoding {
    let (encoding, confidence) = sniff(bytes, None);
    if confidence != Confidence::Tentative {
        return encoding;
    }
    let text = decode(bytes, encoding);
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed(&text);
    tokenizer.end();
    loop {
        let Some(token) = tokenizer.next_token() else {
            return encoding;
        };
        match token {
            Token::Eof => return encoding,
            Token::StartTag(tag) => match tag.name.as_str() {
                "title" | "textarea" => tokenizer.set_state(State::Rcdata),
                "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                    tokenizer.set_state(State::Rawtext)
                }
                "script" => tokenizer.set_state(State::ScriptData),
                "plaintext" => tokenizer.set_state(State::Plaintext),
                "meta" => {
                    let declared = meta_declared_encoding(
                        tag.attr("charset"),
                        tag.attr("http-equiv"),
                        tag.attr("content"),
                    );
                    if let Some(new) = declared {
                        return match change_the_encoding(encoding, new) {
                            EncodingChange::Keep => encoding,
                            EncodingChange::Switch(new) => new,
                        };
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

const SCRIPTING_OFF: ParseOptions = ParseOptions { scripting: false };

fn body_text(bytes: &[u8], transport: Option<&str>) -> (String, &'static Encoding) {
    let (doc, encoding) = parse_document_bytes(bytes, transport, &ParseOptions::default());
    let body = doc.body().expect("body");
    (doc.text_content(body), encoding)
}

/// A `<meta>` past the prescan window that declares another encoding
/// restarts the parse in that encoding (§13.2.3.4 step 6); one that
/// declares the current encoding just makes the confidence certain.
#[test]
fn meta_after_prescan_window_reparses() {
    use encoding_rs::{ISO_8859_2, WINDOWS_1251, WINDOWS_1252};
    let mut doc = b"<!doctype html><html><head><!--".to_vec();
    doc.extend(std::iter::repeat_n(b'x', 2000));
    doc.extend_from_slice(b"--><meta charset=windows-1251></head><body>\xcf\xf0\xe8");
    let (text, encoding) = body_text(&doc, None);
    assert_eq!(encoding, WINDOWS_1251);
    assert_eq!(text, "При");
    // Within the window the prescan finds it; the parser just confirms.
    let (text, encoding) = body_text(b"<meta charset=iso-8859-2><body>\xb1", None);
    assert_eq!(encoding, ISO_8859_2);
    assert_eq!(text, "ą");
    // The transport layer's charset is certain: the meta is ignored.
    let (text, encoding) = body_text(&doc, Some("windows-1252"));
    assert_eq!(encoding, WINDOWS_1252);
    assert_eq!(text, "Ïðè");
    // So is a BOM.
    let mut bom = b"\xef\xbb\xbf".to_vec();
    bom.extend_from_slice(&doc);
    assert_eq!(body_text(&bom, None).1, encoding_rs::UTF_8);
}

/// Only the first declaration that names an encoding counts, wherever the
/// "in head" rules process it (here: in the body), and the content-type
/// pragma form works too.
#[test]
fn meta_declaration_variants() {
    use encoding_rs::{EUC_JP, UTF_8, WINDOWS_1251, WINDOWS_1252};
    let pad = format!("<!--{}-->", "p".repeat(1100));
    let parse = |s: &str| parse_document_bytes(s.as_bytes(), None, &ParseOptions::default()).1;
    assert_eq!(
        parse(&format!("{pad}<body><p>x<meta charset=euc-jp>")),
        EUC_JP
    );
    assert_eq!(
        parse(&format!(
            "{pad}<meta http-equiv=content-type content='text/html; charset=windows-1251'>"
        )),
        WINDOWS_1251
    );
    // An unknown label is no declaration; the next one counts.
    assert_eq!(
        parse(&format!(
            "{pad}<meta charset=bogus><meta charset=euc-jp><meta charset=utf-8>"
        )),
        EUC_JP
    );
    // UTF-16 declarations mean UTF-8; x-user-defined means windows-1252.
    assert_eq!(parse(&format!("{pad}<meta charset=utf-16le>")), UTF_8);
    assert_eq!(
        parse(&format!("{pad}<meta charset=x-user-defined>")),
        WINDOWS_1252
    );
    // Content-type without the pragma, or inside raw text, is not one.
    assert_eq!(
        parse(&format!("{pad}<meta content='text/html; charset=euc-jp'>")),
        WINDOWS_1252
    );
    assert_eq!(
        parse(&format!("{pad}<title><meta charset=euc-jp></title>")),
        WINDOWS_1252
    );
}

#[test]
fn html5lib_encoding_suite() {
    let mut files: Vec<PathBuf> = std::fs::read_dir(data_dir())
        .expect("encoding test directory")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "dat"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no encoding tests found");

    let skipped_scripted: usize = std::fs::read_dir(data_dir().join("scripted"))
        .map(|dir| {
            dir.filter_map(Result::ok)
                .filter_map(|e| std::fs::read(e.path()).ok())
                .map(|b| parse_dat(&b).len())
                .sum()
        })
        .unwrap_or(0);

    let (mut total, mut prescan_total, mut prescan_passed, mut parse_passed) =
        (0usize, 0usize, 0usize, 0usize);
    let mut failures = Vec::new();
    println!("{:<20} {:>14} {:>14}", "file", "prescan", "parse-level");
    for path in &files {
        let name = path
            .file_name()
            .expect("name")
            .to_string_lossy()
            .to_string();
        let bytes = std::fs::read(path).expect("read .dat");
        let tests = parse_dat(&bytes);
        let (mut f_prescan_total, mut f_prescan, mut f_parse) = (0usize, 0usize, 0usize);
        for (i, (data, label)) in tests.iter().enumerate() {
            let expected = Encoding::for_label(label.as_bytes())
                .unwrap_or_else(|| panic!("{name} #{i}: unknown expected label {label}"));
            let snippet = String::from_utf8_lossy(&data[..data.len().min(100)]).to_string();
            if data.len() <= PRESCAN_LIMIT {
                f_prescan_total += 1;
                let (actual, _confidence) = sniff(data, None);
                if actual == expected {
                    f_prescan += 1;
                } else {
                    failures.push(format!(
                        "{name} #{i} prescan: expected {} got {} for {snippet:?}",
                        expected.name(),
                        actual.name()
                    ));
                }
            }
            let actual = parse_level_encoding(data);
            // The real parser must agree with the emulation above.
            let (_doc, parsed) = parse_document_bytes(data, None, &SCRIPTING_OFF);
            if actual == expected && parsed == expected {
                f_parse += 1;
            } else {
                failures.push(format!(
                    "{name} #{i} parse-level: expected {} got {} (parser: {}) for {snippet:?}",
                    expected.name(),
                    actual.name(),
                    parsed.name()
                ));
            }
        }
        println!(
            "{name:<20} {:>14} {:>14}",
            format!("{f_prescan}/{f_prescan_total}"),
            format!("{f_parse}/{}", tests.len())
        );
        total += tests.len();
        prescan_total += f_prescan_total;
        prescan_passed += f_prescan;
        parse_passed += f_parse;
    }
    for f in &failures {
        println!("FAIL {f}");
    }
    let pct = |n: usize, d: usize| 100.0 * n as f64 / d.max(1) as f64;
    println!(
        "TOTAL prescan level: {prescan_passed}/{prescan_total} ({:.2}%) [tests within {PRESCAN_LIMIT} bytes]",
        pct(prescan_passed, prescan_total)
    );
    println!(
        "TOTAL parse level:   {parse_passed}/{total} ({:.2}%)",
        pct(parse_passed, total)
    );
    println!("skipped (scripted, need document.write): {skipped_scripted}");
    assert!(
        prescan_passed >= PRESCAN_PASS_FLOOR,
        "prescan pass count regressed: {prescan_passed} < {PRESCAN_PASS_FLOOR}"
    );
    assert!(
        parse_passed >= PARSE_PASS_FLOOR,
        "parse-level pass count regressed: {parse_passed} < {PARSE_PASS_FLOOR}"
    );
}
