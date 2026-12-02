//! Harnesses for `ferrite-html`: tokenizer, tree builder (+ serializer) and
//! encoding sniffing/decoding.

use std::collections::HashSet;

use encoding::{
    Confidence, DEFAULT_ENCODING, EncodingChange, PRESCAN_LIMIT, StreamDecoder, bom_sniff,
    change_the_encoding, decode, extract_character_encoding_from_meta, meta_declared_encoding,
    prescan, sniff, xml_encoding,
};
use ferrite_dom::{Atom, Attribute, Document, Namespace, NodeId, QualName, QuirksMode};
use ferrite_html::encoding;
use ferrite_html::tokenizer::{ParseError, State, Token, Tokenizer};
use ferrite_html::{
    ParseOptions, Parser, ParserStatus, SerializeOptions, parse_document, parse_document_bytes,
    parse_fragment, serialize_children_with,
};

use crate::dom_check::check_tree;
use crate::reader::{ByteReader, chunks};

/// The tokenizer states the tree builder may switch to.
const STATES: [State; 6] = [
    State::Data,
    State::Rcdata,
    State::Rawtext,
    State::ScriptData,
    State::Plaintext,
    State::CdataSection,
];

/// Names for `set_last_start_tag` (appropriate end tag checks).
const LAST_START_TAGS: [&str; 10] = [
    "script",
    "style",
    "textarea",
    "title",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
    "a",
];

/// Text for `insert_input` (`document.write`): fragments chosen to land in
/// the middle of tokenizer constructs.
const SNIPPETS: [&str; 16] = [
    "<",
    "</",
    "&",
    "&amp",
    "&#x",
    "\r",
    "\n",
    "<!--",
    "-->",
    "<![CDATA[",
    "]]>",
    "</script>",
    "<script>",
    "<?x ",
    "\"'=>",
    "\u{0}",
];

/// Decodes the fuzzer's payload the way the engine receives text.
fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn check_errors(errors: &[ParseError]) {
    for e in errors {
        assert!(!e.code.is_empty(), "parse error without a code");
        assert!(
            e.line >= 1 && e.column >= 1,
            "parse error {e:?} has a 0 position"
        );
    }
}

/// Checks the documented token contract (tokenizer/token.rs and mod.rs).
fn check_token(token: &Token) {
    match token {
        Token::StartTag(tag) | Token::EndTag(tag) => {
            let name = tag.name.as_str();
            assert!(!name.is_empty(), "tag token with an empty name");
            assert!(
                !name.bytes().any(|b| b.is_ascii_uppercase()),
                "tag name {name:?} is not ASCII-lowercased"
            );
            let mut seen = HashSet::with_capacity(tag.attrs.len());
            for a in &tag.attrs {
                assert!(
                    !a.name.as_str().bytes().any(|b| b.is_ascii_uppercase()),
                    "attribute name {:?} is not ASCII-lowercased",
                    a.name
                );
                assert!(
                    seen.insert(&a.name),
                    "duplicate attribute {:?} survived tokenization",
                    a.name
                );
            }
        }
        Token::Characters(s) => assert!(!s.is_empty(), "empty Characters token"),
        Token::ProcessingInstruction { target, .. } => {
            assert!(
                !target.is_empty(),
                "processing instruction with an empty target"
            );
            assert!(
                !target.eq_ignore_ascii_case("xml")
                    && !target.eq_ignore_ascii_case("xml-stylesheet"),
                "processing instruction target {target:?} should have been a bogus comment"
            );
        }
        Token::Doctype(d) => {
            if let Some(name) = &d.name {
                assert!(
                    !name.bytes().any(|b| b.is_ascii_uppercase()),
                    "DOCTYPE name {name:?} is not ASCII-lowercased"
                );
            }
        }
        Token::Comment(_) | Token::Eof => {}
    }
}

/// Mutable driver state shared by the tokenizer harness' drain loop.
struct TokDriver<'a> {
    ctrl: ByteReader<'a>,
    /// Upper bound on how many more tokens may be produced: the input can
    /// only yield a bounded number of tokens, so exceeding this means the
    /// tokenizer is looping without consuming input.
    budget: usize,
    inserted: usize,
}

impl TokDriver<'_> {
    /// Between tokens, do what a tree builder (and `document.write`) may do.
    fn between_tokens(&mut self, tok: &mut Tokenizer) {
        // An exhausted control stream leaves the tokenizer alone (it is
        // re-armed at the next chunk boundary).
        if self.ctrl.is_empty() {
            return;
        }
        let op = self.ctrl.u8();
        match op >> 5 {
            0 => {
                if let Some(&state) = self.ctrl.pick(&STATES) {
                    tok.set_state(state);
                }
            }
            1 => {
                let name = self.ctrl.pick(&LAST_START_TAGS).copied();
                tok.set_last_start_tag(if op & 1 == 1 {
                    None
                } else {
                    name.map(Atom::from)
                });
            }
            2 => tok.set_cdata_allowed(op & 1 == 1),
            3 if self.inserted < 64 => {
                if let Some(snippet) = self.ctrl.pick(&SNIPPETS) {
                    self.inserted += 1;
                    self.budget = self.budget.saturating_add(4 * snippet.len() + 4);
                    tok.insert_input(snippet);
                }
            }
            _ => {}
        }
    }

    /// Pulls tokens until the tokenizer needs input (or, after `end()`,
    /// until `Eof`).
    fn drain(&mut self, tok: &mut Tokenizer, ended: bool) {
        loop {
            self.between_tokens(tok);
            assert!(self.budget > 0, "tokenizer keeps producing tokens: {tok:?}");
            self.budget -= 1;
            match tok.next_token() {
                None => {
                    assert!(!ended, "next_token returned None after end()");
                    return;
                }
                Some(Token::Eof) => {
                    assert!(ended, "Eof token before end() was called");
                    return;
                }
                Some(token) => check_token(&token),
            }
        }
    }
}

/// `html_tokenizer`: byte 0 = length of a control stream that follows;
/// the rest is the document (lossy UTF-8). The control stream (cycled)
/// gives chunk lengths for `feed` and the between-token operations
/// (`set_state`, `set_last_start_tag`, `set_cdata_allowed`, `insert_input`).
pub fn tokenizer(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let ctrl_len = usize::from(r.u8() % 64);
    let ctrl = r.take(ctrl_len);
    let text = lossy(r.rest());

    // Chunk lengths: the low 6 bits of each control byte (1..=64), scaled
    // up occasionally so long inputs are not fed one byte at a time.
    let lengths: Vec<u8> = ctrl
        .iter()
        .map(|&b| {
            if b & 0xc0 == 0xc0 {
                255
            } else {
                (b & 0x3f) + 1
            }
        })
        .collect();

    let mut tok = Tokenizer::new();
    let mut driver = TokDriver {
        // A repeating control stream; an empty one leaves every state alone.
        ctrl: ByteReader::new(ctrl),
        budget: 4 * text.len() + 64,
        inserted: 0,
    };
    for chunk in chunks(&text, &lengths) {
        tok.feed(chunk);
        if driver.ctrl.is_empty() {
            driver.ctrl = ByteReader::new(ctrl);
        }
        driver.drain(&mut tok, false);
    }
    tok.feed("");
    tok.end();
    // Input after end() is ignored.
    tok.feed("<late>");
    driver.ctrl = ByteReader::new(ctrl);
    driver.drain(&mut tok, true);
    for _ in 0..3 {
        assert_eq!(tok.next_token(), Some(Token::Eof), "Eof is not sticky");
    }
    check_errors(&tok.take_errors());
    let (line, column) = tok.position();
    assert!(line >= 1 && column >= 1, "position ({line}, {column})");
}

/// Fragment parsing context elements: (namespace, local name).
const CONTEXTS: &[(u8, &str)] = &[
    (0, "body"),
    (0, "html"),
    (0, "head"),
    (0, "table"),
    (0, "tbody"),
    (0, "thead"),
    (0, "tfoot"),
    (0, "tr"),
    (0, "td"),
    (0, "th"),
    (0, "caption"),
    (0, "colgroup"),
    (0, "col"),
    (0, "select"),
    (0, "option"),
    (0, "optgroup"),
    (0, "template"),
    (0, "textarea"),
    (0, "title"),
    (0, "style"),
    (0, "script"),
    (0, "xmp"),
    (0, "iframe"),
    (0, "noembed"),
    (0, "noframes"),
    (0, "noscript"),
    (0, "plaintext"),
    (0, "frameset"),
    (0, "frame"),
    (0, "form"),
    (0, "p"),
    (0, "div"),
    (0, "a"),
    (0, "button"),
    (0, "li"),
    (0, "dd"),
    (0, "pre"),
    (0, "listing"),
    (0, "ul"),
    (0, "h1"),
    (0, "object"),
    (0, "marquee"),
    (0, "ruby"),
    (0, "rt"),
    (0, "selectedcontent"),
    (0, "input"),
    (0, "br"),
    (0, "nobr"),
    (0, "applet"),
    (0, "dialog"),
    (0, "label"),
    (0, "fieldset"),
    (0, "datalist"),
    (0, "image"),
    (0, "menu"),
    (0, "svg"),
    (0, "math"),
    (0, "xyz"),
    (1, "svg"),
    (1, "foreignObject"),
    (1, "desc"),
    (1, "title"),
    (1, "path"),
    (1, "g"),
    (1, "script"),
    (1, "style"),
    (2, "math"),
    (2, "mi"),
    (2, "mo"),
    (2, "mn"),
    (2, "ms"),
    (2, "mtext"),
    (2, "annotation-xml"),
    (2, "malignmark"),
    (2, "mglyph"),
];

/// Creates the fragment context element (optionally under a `form` or
/// `template`, which affect the form element pointer and the stack of
/// template insertion modes) in `doc`.
fn make_context(doc: &mut Document, index: usize, flags: u8) -> NodeId {
    let (ns, local) = CONTEXTS
        .get(index % CONTEXTS.len())
        .copied()
        .unwrap_or((0, "body"));
    let ns = match ns {
        1 => Namespace::Svg,
        2 => Namespace::MathMl,
        _ => Namespace::Html,
    };
    let mut attrs = Vec::new();
    if ns == Namespace::MathMl && local == "annotation-xml" && flags & 0x10 != 0 {
        attrs.push(Attribute::new(
            QualName::attr(Atom::from("encoding")),
            "text/html",
        ));
    }
    let context = doc.create_element(QualName::new(None, ns, Atom::from(local)), attrs);
    if flags & 0x20 != 0
        && let Some(e) = doc.element_mut(context)
    {
        e.mathml_html_integration_point = true;
    }
    let parent = match flags >> 6 {
        1 => Some(doc.create_html_element("form", &[])),
        2 => Some(doc.create_html_element("div", &[])),
        _ => None,
    };
    if let Some(parent) = parent {
        // Detached elements always accept element children.
        let _ = doc.append_child(parent, context);
    }
    context
}

fn quirks(flags: u8) -> QuirksMode {
    match (flags >> 2) & 3 {
        1 => QuirksMode::Quirks,
        2 => QuirksMode::LimitedQuirks,
        _ => QuirksMode::NoQuirks,
    }
}

/// Runs the parser until it needs input, optionally simulating
/// `document.write` at each pending script.
fn drive(
    parser: &mut Parser,
    doc: &mut Document,
    writes: &mut Option<ByteReader<'_>>,
    budget: &mut usize,
) {
    loop {
        match parser.run(doc) {
            ParserStatus::Done | ParserStatus::NeedsInput => return,
            // "change the encoding" decided to keep it (string input has no
            // bytes to re-decode): just continue.
            ParserStatus::EncodingDeclared(_) => {}
            ParserStatus::PendingScript(script) => {
                assert!(
                    doc.is_element(script),
                    "PendingScript({script:?}) is not an element"
                );
                if let Some(w) = writes
                    && *budget > 0
                {
                    *budget -= 1;
                    let text = w.string(48);
                    parser.insert_input(&text);
                }
            }
        }
    }
}

/// A document parse fed in chunks, with `document.write` simulation when
/// `writes` is given.
fn parse_streaming(
    text: &str,
    opts: ParseOptions,
    lengths: &[u8],
    mut writes: Option<ByteReader<'_>>,
    tentative: bool,
) -> Document {
    let mut doc = Document::new();
    let mut parser = Parser::new(opts);
    parser.set_encoding_confidence_tentative(tentative);
    let mut budget = 32usize;
    for chunk in chunks(text, lengths) {
        parser.feed(chunk);
        drive(&mut parser, &mut doc, &mut writes, &mut budget);
    }
    parser.end();
    drive(&mut parser, &mut doc, &mut writes, &mut budget);
    parser.finish(&mut doc);
    assert!(parser.is_done(), "parser not done after finish()");
    check_errors(&parser.take_errors());
    doc
}

fn serialize(doc: &Document, node: NodeId, scripting: bool) -> String {
    serialize_children_with(doc, node, &SerializeOptions { scripting })
}

/// `html_tree_builder`: byte 0 = flags (bit 0 scripting, bit 1 chunked
/// differential, bits 2–3 quirks mode for fragments, bit 4 `encoding`
/// attribute on `annotation-xml`, bit 5 integration-point flag, bits 6–7
/// context parent), byte 1 = fragment context element, byte 2 = mode
/// (bit 0 document, bit 1 fragment, bit 2 `document.write` simulation,
/// bit 3 tentative encoding confidence in the streaming parses),
/// bytes 3–6 = chunk lengths; the rest is the document (lossy UTF-8).
///
/// Parses the document whole and in chunks (asserting identical trees),
/// checks DOM invariants, serializes, re-parses the serialization, and does
/// the same for a fragment parse with the chosen context.
pub fn tree_builder(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let flags = r.u8();
    let context = usize::from(r.u8());
    let mode = r.u8();
    let lengths = r.take(4).to_vec();
    let payload = r.rest();
    let text = lossy(payload);
    let scripting = flags & 1 == 1;
    let opts = ParseOptions { scripting };
    let run_document = mode & 3 != 2;
    let run_fragment = mode & 3 != 1;

    if run_document {
        let doc = parse_document(&text, &opts);
        assert!(
            doc.document_element().is_some(),
            "document without a document element"
        );
        check_tree(&doc, doc.root());
        let html = serialize(&doc, doc.root(), scripting);

        if flags & 2 != 0 {
            // Chunk boundaries must not change the result (tokenizer
            // contract: "chunk boundaries may fall anywhere").
            let streamed = parse_streaming(&text, opts, &lengths, None, mode & 8 != 0);
            let streamed_html = serialize(&streamed, streamed.root(), scripting);
            assert_eq!(
                html, streamed_html,
                "chunked parse differs from whole-input parse"
            );
            let a = ferrite_dom::dump::html5lib_tree(&doc, doc.root());
            let b = ferrite_dom::dump::html5lib_tree(&streamed, streamed.root());
            assert_eq!(
                a, b,
                "chunked parse tree differs from whole-input parse tree"
            );
        }
        if mode & 4 != 0 {
            // document.write at script boundaries, fed from the payload.
            let doc = parse_streaming(
                &text,
                opts,
                &lengths,
                Some(ByteReader::new(payload)),
                mode & 8 != 0,
            );
            check_tree(&doc, doc.root());
            let _ = serialize(&doc, doc.root(), scripting);
        }

        // Round trip: the serialization must parse (and serialize) again.
        let reparsed = parse_document(&html, &opts);
        check_tree(&reparsed, reparsed.root());
        let _ = serialize(&reparsed, reparsed.root(), scripting);
    }

    if run_fragment {
        let mut doc = Document::new();
        doc.set_quirks_mode(quirks(flags));
        let ctx = make_context(&mut doc, context, flags);
        let fragment = parse_fragment(&mut doc, ctx, &text, &opts);
        assert_eq!(doc.parent(fragment), None, "fragment is attached");
        check_tree(&doc, fragment);
        let html = serialize(&doc, fragment, scripting);

        let mut doc2 = Document::new();
        doc2.set_quirks_mode(quirks(flags));
        let ctx2 = make_context(&mut doc2, context, flags);
        let fragment2 = parse_fragment(&mut doc2, ctx2, &html, &opts);
        check_tree(&doc2, fragment2);
        let _ = serialize(&doc2, fragment2, scripting);
    }
}

/// Transport-layer charset labels for [`sniff`].
const LABELS: [Option<&str>; 14] = [
    None,
    Some("utf-8"),
    Some("windows-1252"),
    Some("shift_jis"),
    Some("utf-16le"),
    Some("utf-16be"),
    Some("x-user-defined"),
    Some("iso-2022-jp"),
    Some("gb18030"),
    Some("replacement"),
    Some("euc-kr"),
    Some(" UTF-8 "),
    Some("bogus-label"),
    Some(""),
];

/// `html_encoding`: byte 0 = transport label selector (values past the
/// table take a fuzzer-provided label), byte 1 = stream chunk size; the rest
/// is the byte stream.
///
/// Runs the sniffing algorithm and checks it against its parts (BOM,
/// prescan, default), parses the bytes with `parse_document_bytes` (meta
/// declarations and restarts included) and checks the tree against the
/// reported encoding, decodes the bytes in one shot and in chunks
/// (asserting identical output), and exercises the `<meta>` helpers.
pub fn encoding(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let selector = usize::from(r.u8());
    let chunk = usize::from(r.u8()).max(1);
    let custom_label;
    let transport = match LABELS.get(selector) {
        Some(label) => *label,
        None => {
            custom_label = r.string(24);
            Some(custom_label.as_str())
        }
    };
    let bytes = r.rest();

    let (enc, confidence) = sniff(bytes, transport);
    let bom = bom_sniff(bytes);
    let transport_enc = transport.and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()));
    let head = bytes.get(..PRESCAN_LIMIT).unwrap_or(bytes);
    match (bom, transport_enc) {
        (Some(b), _) => {
            assert_eq!(enc, b, "BOM must win");
            assert_eq!(confidence, Confidence::Certain);
        }
        (None, Some(t)) => {
            assert_eq!(enc, t, "transport label must win over the prescan");
            assert_eq!(confidence, Confidence::Certain);
        }
        (None, None) => {
            assert_eq!(enc, prescan(head).unwrap_or(DEFAULT_ENCODING));
            assert_eq!(confidence, Confidence::Tentative);
        }
    }

    // The prescan never yields x-user-defined (§13.2.3.2 "processing").
    for e in [prescan(bytes), prescan(head)].into_iter().flatten() {
        assert_ne!(
            e,
            encoding_rs::X_USER_DEFINED,
            "prescan returned x-user-defined"
        );
    }
    let _ = xml_encoding(bytes);

    // Bytes to document (§13.2.3 + "change the encoding" restarts): the
    // tree equals a parse of the bytes decoded with the encoding reported.
    let opts = ParseOptions {
        scripting: chunk & 1 == 1,
    };
    let (doc, used) = parse_document_bytes(bytes, transport, &opts);
    if let Some(b) = bom {
        assert_eq!(used, b, "parse_document_bytes ignored the BOM");
    }
    check_tree(&doc, doc.root());
    let expected = parse_document(&decode(bytes, used), &opts);
    assert_eq!(
        serialize(&doc, doc.root(), opts.scripting),
        serialize(&expected, expected.root(), opts.scripting),
        "parse_document_bytes tree differs from parsing the bytes decoded as {}",
        used.name()
    );

    // One-shot and streaming decoding agree for every chunking.
    let whole = decode(bytes, enc);
    let mut decoder = StreamDecoder::new(enc);
    let mut streamed = String::new();
    for piece in bytes.chunks(chunk) {
        streamed.push_str(&decoder.decode_chunk(piece, false));
    }
    streamed.push_str(&decoder.decode_chunk(&[], true));
    assert_eq!(
        whole, streamed,
        "StreamDecoder output differs from decode()"
    );
    assert_eq!(
        decoder.encoding(),
        bom.unwrap_or(enc),
        "StreamDecoder encoding after BOM sniffing"
    );
    // Feeding after the last chunk must be harmless (a public API must not
    // panic on misuse) and produce nothing.
    assert!(
        decoder
            .decode_chunk(bytes.get(..4).unwrap_or(bytes), true)
            .is_empty()
    );

    // The <meta> helpers on arbitrary text.
    let text = String::from_utf8_lossy(bytes);
    let declared = extract_character_encoding_from_meta(&text);
    let split = text.len() / 2;
    let split = crate::reader::floor_char_boundary(&text, split);
    let (a, b) = text.split_at(split);
    let meta = meta_declared_encoding(Some(a), Some("Content-Type"), Some(b));
    let _ = meta_declared_encoding(None, Some(a), Some(b));
    let _ = meta_declared_encoding(Some(b), None, None);

    // "change the encoding" steps 1–4.
    for new in [declared, meta, Some(enc), transport_enc]
        .into_iter()
        .flatten()
    {
        for current in [enc, new, encoding_rs::UTF_16LE, encoding_rs::UTF_8] {
            match change_the_encoding(current, new) {
                EncodingChange::Keep => {}
                EncodingChange::Switch(to) => {
                    assert_ne!(to, current, "Switch to the current encoding");
                    assert!(
                        to != encoding_rs::UTF_16BE
                            && to != encoding_rs::UTF_16LE
                            && to != encoding_rs::X_USER_DEFINED,
                        "change the encoding switched to {}",
                        to.name()
                    );
                    assert!(
                        current != encoding_rs::UTF_16BE && current != encoding_rs::UTF_16LE,
                        "UTF-16 input must ignore encoding declarations"
                    );
                }
            }
        }
    }
}
