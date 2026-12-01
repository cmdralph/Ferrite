//! Unit tests for the tokenizer: chunk-boundary streaming, the tree-builder
//! contract, and robustness against arbitrary input.

use super::{State, Token, Tokenizer};
use ferrite_dom::Atom;

/// Tokens (with adjacent `Characters` merged) and `(code, line, col)` errors.
type Outcome = (Vec<Token>, Vec<(&'static str, u32, u32)>);

fn push_coalesced(out: &mut Vec<Token>, token: Token) {
    if let Token::Characters(s) = &token
        && let Some(Token::Characters(prev)) = out.last_mut()
    {
        prev.push_str(s);
        return;
    }
    out.push(token);
}

/// Mimics the tree builder's tokenizer state switches for the elements that
/// change it (scripting disabled).
fn switch_state(tokenizer: &mut Tokenizer, token: &Token) {
    if let Token::StartTag(tag) = token {
        match tag.name.as_str() {
            "title" | "textarea" => tokenizer.set_state(State::Rcdata),
            "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                tokenizer.set_state(State::Rawtext)
            }
            "script" => tokenizer.set_state(State::ScriptData),
            "plaintext" => tokenizer.set_state(State::Plaintext),
            _ => {}
        }
    }
}

/// Drains available tokens; returns true once EOF was returned. Panics if a
/// call budget is exceeded (non-termination).
fn drain(tokenizer: &mut Tokenizer, out: &mut Vec<Token>, budget: &mut usize) -> bool {
    loop {
        assert!(*budget > 0, "tokenizer did not terminate");
        *budget -= 1;
        match tokenizer.next_token() {
            None => return false,
            Some(Token::Eof) => return true,
            Some(token) => {
                switch_state(tokenizer, &token);
                push_coalesced(out, token);
            }
        }
    }
}

/// Tokenizes `chunks` in order, with tree-builder-like state switching.
fn tokenize_chunks(chunks: &[&str], initial: State, cdata: bool) -> Outcome {
    let mut tokenizer = Tokenizer::new();
    tokenizer.set_state(initial);
    tokenizer.set_cdata_allowed(cdata);
    let total: usize = chunks.iter().map(|c| c.len()).sum();
    let mut budget = 64 + 8 * total;
    let mut out = Vec::new();
    for chunk in chunks {
        tokenizer.feed(chunk);
        assert!(
            !drain(&mut tokenizer, &mut out, &mut budget),
            "EOF before end()"
        );
    }
    tokenizer.end();
    assert!(
        drain(&mut tokenizer, &mut out, &mut budget),
        "no EOF after end()"
    );
    assert_eq!(tokenizer.next_token(), Some(Token::Eof), "EOF not sticky");
    let errors = tokenizer
        .take_errors()
        .into_iter()
        .map(|e| (e.code, e.line, e.column))
        .collect();
    (out, errors)
}

fn tokenize(input: &str) -> Outcome {
    tokenize_chunks(&[input], State::Data, false)
}

/// Every split of `input` into two chunks, and the one-char-per-chunk
/// split, must give the same result as feeding it whole.
fn assert_split_invariant(input: &str, initial: State) {
    let whole = tokenize_chunks(&[input], initial, false);
    for (i, _) in input.char_indices().skip(1) {
        let (a, b) = input.split_at(i);
        assert_eq!(
            tokenize_chunks(&[a, b], initial, false),
            whole,
            "split {a:?} | {b:?}"
        );
    }
    let chars: Vec<String> = input.chars().map(String::from).collect();
    let refs: Vec<&str> = chars.iter().map(String::as_str).collect();
    assert_eq!(
        tokenize_chunks(&refs, initial, false),
        whole,
        "per-char {input:?}"
    );
}

fn chars(s: &str) -> Token {
    Token::Characters(s.to_string())
}

fn start(name: &str) -> Token {
    Token::StartTag(super::Tag {
        name: Atom::from(name),
        self_closing: false,
        attrs: Vec::new(),
    })
}

fn end(name: &str) -> Token {
    Token::EndTag(super::Tag {
        name: Atom::from(name),
        self_closing: false,
        attrs: Vec::new(),
    })
}

#[test]
fn split_invariance_on_tricky_inputs() {
    for input in [
        "a&notin;b",
        "a&notit;b",
        "&amp&ampx&amp;",
        "&CounterClockwiseContourIntegral;",
        "<a href='x&notit;y' title=\"&amp=\" b=&ltx>",
        "x&#x41;y&#65z&#;&#x;&#xZ&#99999999999;",
        "a\r\nb\rc\n\rd\r\r\n",
        "<!-- x --><!---><!-- a -- b --!><!--<!---->",
        "<!DOCTYPE html PUBLIC \"-//W3C//DTD\" 'sys'><!doctypex><!DOCTYPE a SYSTEM>",
        "<?target data??><?xml x?><?#",
        "<![CDATA[x]]>",
        "<p a=1 b='2' c=\"3\" a=4/><br/></p x>",
        "<script>a<!--b<script>c</script>d-->e</script>f",
        "\u{1}\u{FFFE}é😀\u{7F}\u{9F}",
        "<title>&amp;</title><textarea></textarea x></textarea>",
        "<plaintext></plaintext>&amp;",
    ] {
        assert_split_invariant(input, State::Data);
    }
    assert_split_invariant("<![CDATA[a]]b]]]>c", State::Data);
    assert_split_invariant("x]]y]]]>z", State::CdataSection);
    assert_split_invariant("foo</scr ipt></script >bar", State::ScriptData);
}

#[test]
fn named_reference_split_mid_name() {
    let out = tokenize_chunks(&["I'm &no", "tin; it"], State::Data, false);
    assert_eq!(out, (vec![chars("I'm \u{2209} it")], vec![]));
    let out = tokenize_chunks(&["I'm &not", "it; it"], State::Data, false);
    assert_eq!(
        out,
        (
            vec![chars("I'm \u{AC}it; it")],
            vec![("missing-semicolon-after-character-reference", 1, 9)]
        )
    );
}

#[test]
fn named_reference_in_attribute_waits_for_next_char() {
    // "&not" followed by "=" in an attribute is left alone; the decision
    // needs the character after the match even when it arrives later.
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed("<a href=\"?x&not");
    assert_eq!(tokenizer.next_token(), None);
    tokenizer.feed("=1\">");
    match tokenizer.next_token() {
        Some(Token::StartTag(tag)) => assert_eq!(tag.attr("href"), Some("?x&not=1")),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn crlf_split_across_chunks() {
    let out = tokenize_chunks(&["a\r", "\nb\r", "", "\n", "c"], State::Data, false);
    assert_eq!(out, (vec![chars("a\nb\nc")], vec![]));
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed("a\r");
    assert_eq!(tokenizer.next_token(), Some(chars("a\n")));
    assert_eq!(tokenizer.position(), (2, 1));
    tokenizer.feed("\nb");
    assert_eq!(tokenizer.next_token(), Some(chars("b")));
    assert_eq!(tokenizer.position(), (2, 2));
}

#[test]
fn markup_declaration_split() {
    let out = tokenize_chunks(&["<!-", "-x-->"], State::Data, false);
    assert_eq!(out, (vec![Token::Comment("x".into())], vec![]));
    let out = tokenize_chunks(&["<!DOC", "TYPE html>"], State::Data, false);
    assert!(matches!(out.0.as_slice(), [Token::Doctype(d)] if d.name.as_deref() == Some("html")));
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed("<!-");
    assert_eq!(tokenizer.next_token(), None, "must wait for the second '-'");
    tokenizer.feed("x");
    tokenizer.end();
    assert_eq!(tokenizer.next_token(), Some(Token::Comment("-x".into())));
}

#[test]
fn script_end_tag_split() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.set_state(State::ScriptData);
    tokenizer.set_last_start_tag(Some(Atom::from("script")));
    tokenizer.feed("foo</scr");
    assert_eq!(tokenizer.next_token(), Some(chars("foo")));
    assert_eq!(tokenizer.next_token(), None);
    tokenizer.feed("ipt>bar");
    assert_eq!(tokenizer.next_token(), Some(end("script")));
    tokenizer.end();
    assert_eq!(tokenizer.next_token(), Some(chars("bar")));
    assert_eq!(tokenizer.next_token(), Some(Token::Eof));
}

#[test]
fn nothing_consumed_after_start_tag() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed("x<title>&amp;<b></title>");
    tokenizer.end();
    assert_eq!(tokenizer.next_token(), Some(chars("x")));
    assert_eq!(tokenizer.next_token(), Some(start("title")));
    assert_eq!(tokenizer.position(), (1, 9));
    tokenizer.set_state(State::Rcdata);
    assert_eq!(tokenizer.next_token(), Some(chars("&<b>")));
    assert_eq!(tokenizer.next_token(), Some(end("title")));
    assert_eq!(tokenizer.next_token(), Some(Token::Eof));
    assert_eq!(tokenizer.next_token(), Some(Token::Eof));
}

#[test]
fn cdata_flag_read_after_preceding_tokens() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed("a<![CDATA[x]]>");
    tokenizer.end();
    assert_eq!(tokenizer.next_token(), Some(chars("a")));
    tokenizer.set_cdata_allowed(true);
    assert_eq!(tokenizer.next_token(), Some(chars("x")));
    assert_eq!(tokenizer.next_token(), Some(Token::Eof));

    let (tokens, errors) = tokenize("<![CDATA[x]]>");
    assert_eq!(tokens, vec![Token::Comment("[CDATA[x]]".into())]);
    assert_eq!(errors, vec![("cdata-in-html-content", 1, 9)]);
}

#[test]
fn insert_input_at_cursor() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.set_state(State::ScriptData);
    tokenizer.set_last_start_tag(Some(Atom::from("script")));
    tokenizer.feed("</script>b\r\n");
    assert_eq!(tokenizer.next_token(), Some(end("script")));
    tokenizer.insert_input("<p>\r\x01");
    assert_eq!(tokenizer.next_token(), Some(start("p")));
    tokenizer.end();
    assert_eq!(tokenizer.next_token(), Some(chars("\n\x01b\n")));
    assert_eq!(tokenizer.next_token(), Some(Token::Eof));
    let errors = tokenizer.take_errors();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].code, "control-character-in-input-stream");
}

#[test]
fn incomplete_input_returns_none() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed("<di");
    assert_eq!(tokenizer.next_token(), None);
    assert_eq!(tokenizer.next_token(), None);
    tokenizer.feed("v class=a>");
    match tokenizer.next_token() {
        Some(Token::StartTag(tag)) => {
            assert_eq!(tag.name, "div");
            assert_eq!(tag.attr("class"), Some("a"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(tokenizer.next_token(), None);
    tokenizer.end();
    assert_eq!(tokenizer.next_token(), Some(Token::Eof));
    tokenizer.feed("ignored");
    assert_eq!(tokenizer.next_token(), Some(Token::Eof));
}

#[test]
fn many_attributes_and_duplicates() {
    let mut html = String::from("<x");
    for i in 0..200 {
        html.push_str(&format!(" a{}={i}", i % 150));
    }
    html.push('>');
    let (tokens, errors) = tokenize(&html);
    let [Token::StartTag(tag)] = tokens.as_slice() else {
        panic!("expected one start tag, got {tokens:?}");
    };
    assert_eq!(tag.attrs.len(), 150);
    assert_eq!(tag.attr("a0"), Some("0"));
    assert_eq!(tag.attr("a49"), Some("49"));
    assert_eq!(errors.len(), 50);
    assert!(errors.iter().all(|e| e.0 == "duplicate-attribute"));
}

#[test]
fn numeric_references() {
    assert_eq!(
        tokenize("&#99999999999999999999;&#x110000;&#128;&#0;").0,
        vec![chars("\u{FFFD}\u{FFFD}\u{20AC}\u{FFFD}")]
    );
}

#[test]
fn lowercases_names_and_preserves_values() {
    let (tokens, _) = tokenize("<DiV CLASS=FooBar>");
    let [Token::StartTag(tag)] = tokens.as_slice() else {
        panic!("{tokens:?}");
    };
    assert_eq!(tag.name, "div");
    assert_eq!(tag.attr("class"), Some("FooBar"));
}

#[test]
fn positions_count_lines_and_utf16_columns() {
    let (_, errors) = tokenize("ab\n😀\u{1}");
    assert_eq!(errors, vec![("control-character-in-input-stream", 2, 3)]);
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed("a\nbc");
    while tokenizer.next_token().is_some() {}
    assert_eq!(tokenizer.position(), (2, 3));
}

#[test]
fn processing_instructions() {
    let (tokens, errors) = tokenize("<?php echo 1 ?><?xml-stylesheet href='a'?>");
    assert_eq!(
        tokens,
        vec![
            Token::ProcessingInstruction {
                target: "php".into(),
                data: "echo 1 ".into()
            },
            Token::Comment("?xml-stylesheet href='a'?".into()),
        ]
    );
    assert_eq!(
        errors,
        vec![("disallowed-processing-instruction-target", 1, 32)]
    );
}

#[test]
fn large_text_is_one_token() {
    let text = "lorem ipsum dolor sit amet ".repeat(40_000);
    let (tokens, errors) = tokenize(&text);
    assert_eq!(tokens, vec![chars(&text)]);
    assert!(errors.is_empty());
}

/// Deterministic linear congruential generator (Numerical Recipes).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n.max(1)
    }
}

const FRAGMENTS: &[&str] = &[
    "<",
    ">",
    "/",
    "!",
    "-",
    "&",
    "#",
    ";",
    "x",
    "X",
    "a",
    "Z",
    "0",
    "9",
    "=",
    "'",
    "\"",
    " ",
    "\t",
    "\n",
    "\r",
    "\r\n",
    "\0",
    "?",
    "[",
    "]",
    "`",
    "\u{1}",
    "\u{B}",
    "\u{7F}",
    "\u{85}",
    "é",
    "😀",
    "\u{FFFE}",
    "\u{FDD0}",
    "\u{10FFFF}",
    "amp",
    "amp;",
    "notin",
    "not",
    "#x",
    "#X1F",
    "#128;",
    "<!--",
    "-->",
    "--!>",
    "<!-",
    "<script>",
    "</script>",
    "<script",
    "</scr",
    "<!DOCTYPE",
    "doctype",
    " PUBLIC ",
    " SYSTEM ",
    "<![CDATA[",
    "]]>",
    "<?",
    "?>",
    "xml",
    "<title>",
    "</title>",
    "<textarea>",
    "<style>",
    "</style>",
    "<plaintext>",
    "<a ",
    "href=",
    "<b>",
    "</b>",
    "<svg>",
    "</svg>",
];

fn random_input(rng: &mut Lcg) -> String {
    let len = rng.below(48);
    let mut s = String::new();
    for _ in 0..len {
        if rng.below(8) == 0 {
            // Arbitrary bytes, decoded lossily as a real decoder would.
            let bytes: Vec<u8> = (0..1 + rng.below(6)).map(|_| rng.next() as u8).collect();
            s.push_str(&String::from_utf8_lossy(&bytes));
        } else {
            s.push_str(FRAGMENTS[rng.below(FRAGMENTS.len())]);
        }
    }
    s
}

fn random_chunks<'a>(rng: &mut Lcg, s: &'a str) -> Vec<&'a str> {
    let boundaries: Vec<usize> = s.char_indices().map(|(i, _)| i).skip(1).collect();
    let mut cuts: Vec<usize> = boundaries
        .iter()
        .copied()
        .filter(|_| rng.below(3) == 0)
        .collect();
    cuts.push(s.len());
    let mut chunks = Vec::new();
    let mut prev = 0;
    for cut in cuts {
        chunks.push(&s[prev..cut]);
        prev = cut;
    }
    chunks
}

/// Fuzz-style robustness: thousands of deterministic pseudo-random inputs in
/// every initial state must terminate without panicking, and random
/// chunking must not change the result.
#[test]
fn fuzz_terminates_and_is_chunking_invariant() {
    let states = [
        State::Data,
        State::Rcdata,
        State::Rawtext,
        State::ScriptData,
        State::Plaintext,
        State::CdataSection,
    ];
    let mut rng = Lcg(0x5EED_F3BB_17E0);
    for i in 0..10_000 {
        let input = random_input(&mut rng);
        let state = states[i % states.len()];
        let cdata = rng.below(2) == 0;
        let whole = tokenize_chunks(&[&input], state, cdata);
        let chunks = random_chunks(&mut rng, &input);
        let chunked = tokenize_chunks(&chunks, state, cdata);
        assert_eq!(
            whole, chunked,
            "input {input:?} state {state:?} chunks {chunks:?}"
        );
    }
}

/// Throughput check on a synthetic markup-heavy document. Ignored by
/// default; run with
/// `cargo test -p ferrite-html --release --lib tokenizer_throughput -- --ignored --nocapture`.
#[test]
#[ignore = "timing benchmark"]
fn tokenizer_throughput() {
    let markup = "<div class=\"item\" id='x1' data-a=b><p>Lorem ipsum dolor sit amet, \
                  &amp; consectetur &lt;adipiscing&gt; elit.</p><!-- note --><br/>\n\
                  <script>if (a < b && c) { d(\"</p>\"); }</script></div>\n";
    let text = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do \
                eiusmod tempor incididunt ut labore et dolore magna aliqua. Ünïcödé.\n";
    for (name, unit, repeat) in [("markup", markup, 50_000), ("text", text, 100_000)] {
        let doc = unit.repeat(repeat);
        let started = std::time::Instant::now();
        let mut tokenizer = Tokenizer::new();
        tokenizer.feed(&doc);
        tokenizer.end();
        let mut count = 0usize;
        loop {
            match tokenizer.next_token() {
                Some(Token::Eof) | None => break,
                Some(token) => {
                    switch_state(&mut tokenizer, &token);
                    count += 1;
                }
            }
        }
        let secs = started.elapsed().as_secs_f64();
        println!(
            "{name}: {:.1} MB, {count} tokens in {secs:.3}s: {:.1} MB/s",
            doc.len() as f64 / 1e6,
            doc.len() as f64 / 1e6 / secs
        );
    }
}

/// Raw byte soup (not just HTML-ish fragments), including very long runs of
/// a single special character.
#[test]
fn fuzz_byte_soup_and_pathological_runs() {
    let mut rng = Lcg(42);
    for _ in 0..500 {
        let bytes: Vec<u8> = (0..rng.below(512)).map(|_| rng.next() as u8).collect();
        let input = String::from_utf8_lossy(&bytes);
        let _ = tokenize(&input);
    }
    for unit in [
        "<", "&", "-", "<!--", "&#", "</", "<a ", "a=", "<?a", "]", "\0", "\r",
    ] {
        let input = unit.repeat(20_000);
        let _ = tokenize(&input);
        let _ = tokenize_chunks(&[&input], State::ScriptData, false);
        let _ = tokenize_chunks(&[&input], State::CdataSection, true);
    }
}
