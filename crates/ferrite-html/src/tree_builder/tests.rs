//! Tree builder tests, driven without the real tokenizer.
//!
//! [`MiniTokenizer`] is a deliberately small test-only tokenizer: tags with
//! attributes, comments, simple DOCTYPEs, CDATA sections, the RCDATA /
//! RAWTEXT / script data / PLAINTEXT content models (via
//! [`TokenizerControl`]) and the handful of character references the
//! serializer emits. It is good enough to exercise the tree builder on
//! ordinary markup; tokenizer edge cases are tested with the real tokenizer.

use ferrite_dom::dump::html5lib_tree;
use ferrite_dom::{Atom, Document, Namespace, NodeData, NodeId, QualName, QuirksMode, atoms};

use super::{
    MAX_ACTIVE_FORMATTING_ELEMENTS, MAX_TREE_DEPTH, ProcessResult, Tok, TokenizerControl,
    TreeBuilder,
};
use crate::serialize::{serialize_children, serialize_node};
use crate::tokenizer::{Doctype, State, Tag, TagAttribute, Token};

/// A test-only tokenizer substitute (see the module docs).
pub(super) struct MiniTokenizer {
    input: Vec<char>,
    pos: usize,
    state: State,
    last_start_tag: Option<Atom>,
    cdata_allowed: bool,
    pending: Option<Token>,
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let named = [
            ("&amp;", '&'),
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&apos;", '\''),
            ("&nbsp;", '\u{A0}'),
        ];
        if let Some((name, c)) = named.iter().find(|(n, _)| rest.starts_with(n)) {
            out.push(*c);
            rest = &rest[name.len()..];
            continue;
        }
        if let Some(num) = rest.strip_prefix("&#") {
            let (hex, digits) = match num.strip_prefix(['x', 'X']) {
                Some(h) => (true, h),
                None => (false, num),
            };
            let len = digits
                .bytes()
                .take_while(|b| {
                    if hex {
                        b.is_ascii_hexdigit()
                    } else {
                        b.is_ascii_digit()
                    }
                })
                .count();
            if len > 0 {
                let value = u32::from_str_radix(&digits[..len], if hex { 16 } else { 10 })
                    .unwrap_or(0xFFFD);
                out.push(
                    char::from_u32(value)
                        .filter(|&c| c != '\0')
                        .unwrap_or('\u{FFFD}'),
                );
                let consumed = 2 + usize::from(hex) + len;
                rest = &rest[consumed..];
                rest = rest.strip_prefix(';').unwrap_or(rest);
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

impl MiniTokenizer {
    pub(super) fn new(input: &str) -> Self {
        let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
        Self {
            input: normalized.chars().collect(),
            pos: 0,
            state: State::Data,
            last_start_tag: None,
            cdata_allowed: false,
            pending: None,
        }
    }

    fn rest_starts_with(&self, s: &str, ignore_case: bool) -> bool {
        let mut i = self.pos;
        for c in s.chars() {
            match self.input.get(i) {
                Some(&d) if d == c || (ignore_case && d.eq_ignore_ascii_case(&c)) => i += 1,
                _ => return false,
            }
        }
        true
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.input.get(self.pos + offset).copied()
    }

    fn collect_until(&mut self, end: &str) -> String {
        let mut s = String::new();
        while self.pos < self.input.len() {
            if self.rest_starts_with(end, false) {
                self.pos += end.chars().count();
                return s;
            }
            s.push(self.input[self.pos]);
            self.pos += 1;
        }
        s
    }

    pub(super) fn next_token(&mut self) -> Token {
        if let Some(t) = self.pending.take() {
            return t;
        }
        if self.pos >= self.input.len() {
            return Token::Eof;
        }
        match self.state {
            State::Data | State::CdataSection => self.data(),
            State::Rcdata => self.raw(true),
            State::Rawtext | State::ScriptData => self.raw(false),
            State::Plaintext => {
                let s: String = self.input[self.pos..].iter().collect();
                self.pos = self.input.len();
                Token::Characters(s.replace('\0', "\u{FFFD}"))
            }
        }
    }

    fn raw(&mut self, decode: bool) -> Token {
        let start = self.pos;
        let mut end_tag_at = None;
        if let Some(name) = self.last_start_tag.clone() {
            let pattern = format!("</{name}");
            while self.pos < self.input.len() {
                if self.rest_starts_with(&pattern, true) {
                    let after = self.input.get(self.pos + pattern.chars().count()).copied();
                    if matches!(after, Some('\t' | '\n' | '\x0C' | ' ' | '/' | '>')) {
                        end_tag_at = Some(self.pos);
                        break;
                    }
                }
                self.pos += 1;
            }
        } else {
            self.pos = self.input.len();
        }
        let text: String = self.input[start..self.pos].iter().collect();
        let text = text.replace('\0', "\u{FFFD}");
        let text = if decode { decode_entities(&text) } else { text };
        if end_tag_at.is_some() {
            while self.pos < self.input.len() && self.input[self.pos] != '>' {
                self.pos += 1;
            }
            self.pos += 1;
            self.state = State::Data;
            let end = Token::EndTag(Tag {
                name: self.last_start_tag.clone().unwrap_or_default(),
                self_closing: false,
                attrs: Vec::new(),
            });
            if text.is_empty() {
                return end;
            }
            self.pending = Some(end);
        }
        if text.is_empty() {
            return Token::Eof;
        }
        Token::Characters(text)
    }

    fn data(&mut self) -> Token {
        if self.peek(0) == Some('<') {
            if self.rest_starts_with("<!-->", false) {
                self.pos += 5;
                return Token::Comment(String::new());
            }
            if self.rest_starts_with("<!--->", false) {
                self.pos += 6;
                return Token::Comment(String::new());
            }
            if self.rest_starts_with("<!--", false) {
                self.pos += 4;
                return Token::Comment(self.collect_until("-->"));
            }
            if self.rest_starts_with("<!doctype", true) {
                self.pos += 9;
                let body = self.collect_until(">");
                return Token::Doctype(parse_doctype(&body));
            }
            if self.cdata_allowed && self.rest_starts_with("<![CDATA[", false) {
                self.pos += 9;
                return Token::Characters(self.collect_until("]]>"));
            }
            if self.rest_starts_with("</>", false) {
                self.pos += 3;
                return self.next_token();
            }
            let is_end = self.peek(1) == Some('/');
            let name_at = if is_end { 2 } else { 1 };
            if self.peek(name_at).is_some_and(|c| c.is_ascii_alphabetic()) {
                self.pos += name_at;
                return self.tag(is_end);
            }
            if matches!(self.peek(1), Some('!' | '?' | '/')) {
                let skip = if self.peek(1) == Some('?') { 1 } else { 2 };
                self.pos += skip;
                return Token::Comment(self.collect_until(">"));
            }
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.input.len() && self.input[self.pos] != '<' {
            self.pos += 1;
        }
        let text: String = self.input[start..self.pos].iter().collect();
        Token::Characters(decode_entities(&text))
    }

    fn tag(&mut self, is_end: bool) -> Token {
        let is_sep = |c: char| matches!(c, '\t' | '\n' | '\x0C' | ' ' | '/' | '>');
        let mut name = String::new();
        while let Some(c) = self.peek(0) {
            if is_sep(c) {
                break;
            }
            name.push(c.to_ascii_lowercase());
            self.pos += 1;
        }
        let mut attrs: Vec<TagAttribute> = Vec::new();
        let mut self_closing = false;
        loop {
            match self.peek(0) {
                None => return Token::Eof,
                Some('>') => {
                    self.pos += 1;
                    break;
                }
                Some('/') => {
                    self.pos += 1;
                    if self.peek(0) == Some('>') {
                        self_closing = true;
                    }
                }
                Some('\t' | '\n' | '\x0C' | ' ') => self.pos += 1,
                Some(_) => {
                    let mut attr = String::new();
                    while let Some(c) = self.peek(0) {
                        if is_sep(c) || (c == '=' && !attr.is_empty()) {
                            break;
                        }
                        attr.push(c.to_ascii_lowercase());
                        self.pos += 1;
                    }
                    while matches!(self.peek(0), Some('\t' | '\n' | '\x0C' | ' ')) {
                        self.pos += 1;
                    }
                    let mut value = String::new();
                    if self.peek(0) == Some('=') {
                        self.pos += 1;
                        while matches!(self.peek(0), Some('\t' | '\n' | '\x0C' | ' ')) {
                            self.pos += 1;
                        }
                        match self.peek(0) {
                            Some(q @ ('"' | '\'')) => {
                                self.pos += 1;
                                value = self.collect_until(&q.to_string());
                            }
                            _ => {
                                while let Some(c) = self.peek(0) {
                                    if matches!(c, '\t' | '\n' | '\x0C' | ' ' | '>') {
                                        break;
                                    }
                                    value.push(c);
                                    self.pos += 1;
                                }
                            }
                        }
                    }
                    if !attrs.iter().any(|a| a.name.as_str() == attr) {
                        attrs.push(TagAttribute {
                            name: Atom::from(attr),
                            value: decode_entities(&value),
                        });
                    }
                }
            }
        }
        let tag = Tag {
            name: Atom::from(name),
            self_closing,
            attrs,
        };
        if is_end {
            Token::EndTag(tag)
        } else {
            Token::StartTag(tag)
        }
    }
}

/// `html PUBLIC "a" "b"` / `html SYSTEM "b"` / `html`.
fn parse_doctype(body: &str) -> Doctype {
    let body = body.trim();
    let mut d = Doctype::default();
    if body.is_empty() {
        d.force_quirks = true;
        return d;
    }
    let (name, rest) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
    d.name = Some(name.to_ascii_lowercase());
    let quoted: Vec<String> = rest
        .split(['"', '\''])
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect();
    let keyword = rest
        .trim_start()
        .get(..6)
        .unwrap_or("")
        .to_ascii_lowercase();
    match keyword.as_str() {
        "public" => {
            d.public_id = quoted.first().cloned();
            d.system_id = quoted.get(1).cloned();
        }
        "system" => d.system_id = quoted.first().cloned(),
        _ => {}
    }
    d
}

impl TokenizerControl for MiniTokenizer {
    fn set_state(&mut self, state: State) {
        self.state = state;
    }
    fn set_last_start_tag(&mut self, name: Option<Atom>) {
        self.last_start_tag = name;
    }
    fn position(&self) -> (u32, u32) {
        (1, u32::try_from(self.pos + 1).unwrap_or(u32::MAX))
    }
}

/// Drive `tb` with the mini tokenizer until parsing stops.
fn drive(doc: &mut Document, tb: &mut TreeBuilder, tok: &mut MiniTokenizer) -> Vec<NodeId> {
    let mut scripts = Vec::new();
    for _ in 0..1_000_000 {
        tok.cdata_allowed = tb.cdata_allowed(doc);
        let t = tok.next_token();
        match tb.process_token(doc, t, tok) {
            ProcessResult::Continue => {}
            ProcessResult::Script(s) => scripts.push(s),
            ProcessResult::Stopped => return scripts,
        }
    }
    panic!("tree builder did not stop");
}

pub(super) fn parse(input: &str, scripting: bool) -> Document {
    let mut doc = Document::new();
    let mut tb = TreeBuilder::new(scripting);
    let mut tok = MiniTokenizer::new(input);
    drive(&mut doc, &mut tb, &mut tok);
    doc
}

pub(super) fn parse_fragment_in(
    doc: &mut Document,
    context: NodeId,
    input: &str,
    scripting: bool,
) -> NodeId {
    let mut tok = MiniTokenizer::new(input);
    let mut tb = TreeBuilder::new_fragment(doc, context, scripting, &mut tok);
    drive(doc, &mut tb, &mut tok);
    tb.fragment().unwrap()
}

fn dump(input: &str) -> String {
    let doc = parse(input, true);
    html5lib_tree(&doc, doc.root())
}

fn dump_fragment(context: QualName, input: &str) -> String {
    let mut doc = Document::new();
    let ctx = doc.create_element(context, Vec::new());
    let frag = parse_fragment_in(&mut doc, ctx, input, true);
    html5lib_tree(&doc, frag)
}

/// Expected dumps are written as `|`-prefixed lines with a fixed indent.
fn tree(lines: &str) -> String {
    let mut s = String::new();
    for l in lines.lines() {
        let l = l.trim_start();
        if l.is_empty() {
            continue;
        }
        s.push_str(l);
        s.push('\n');
    }
    s
}

#[test]
fn minimal_document() {
    assert_eq!(
        dump("<!DOCTYPE html><title>T</title><p>Hi"),
        tree(
            r#"
            | <!DOCTYPE html>
            | <html>
            |   <head>
            |     <title>
            |       "T"
            |   <body>
            |     <p>
            |       "Hi"
            "#
        )
    );
}

#[test]
fn missing_doctype_sets_quirks() {
    let doc = parse("<p>x", true);
    assert_eq!(doc.quirks_mode(), QuirksMode::Quirks);
    let doc = parse("<!DOCTYPE html><p>x", true);
    assert_eq!(doc.quirks_mode(), QuirksMode::NoQuirks);
    let doc = parse(
        r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN" "x"><p>"#,
        true,
    );
    assert_eq!(doc.quirks_mode(), QuirksMode::LimitedQuirks);
}

#[test]
fn quirks_mode_table_does_not_close_p() {
    // In quirks mode a <table> start tag does not close an open <p>.
    assert_eq!(
        dump("<p><table></table>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <p>
            |       <table>
            "#
        )
    );
    assert_eq!(
        dump("<!DOCTYPE html><p><table></table>"),
        tree(
            r#"
            | <!DOCTYPE html>
            | <html>
            |   <head>
            |   <body>
            |     <p>
            |     <table>
            "#
        )
    );
}

#[test]
fn adoption_agency_misnested_formatting() {
    // adoption01.dat #1 and #3.
    assert_eq!(
        dump("<a><p></a></p>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <a>
            |     <p>
            |       <a>
            "#
        )
    );
    assert_eq!(
        dump("<a><p>X</a>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <a>
            |     <p>
            |       <a>
            |         "X"
            "#
        )
    );
    assert_eq!(
        dump("<b>1<p>2</b>3</p>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <b>
            |       "1"
            |     <p>
            |       <b>
            |         "2"
            |       "3"
            "#
        )
    );
}

#[test]
fn adoption_agency_inner_loop() {
    // tests1.dat: "<a><div><b><a>X" style inner loop with clones.
    assert_eq!(
        dump("<b><em><foo><foo><aside></b>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <b>
            |       <em>
            |         <foo>
            |           <foo>
            |     <em>
            |       <aside>
            |         <b>
            "#
        )
    );
}

#[test]
fn nested_a_is_closed() {
    assert_eq!(
        dump("<a href=a>a<table><a href=b>b</table>x"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <a>
            |       href="a"
            |       "a"
            |       <a>
            |         href="b"
            |         "b"
            |       <table>
            |     <a>
            |       href="b"
            |       "x"
            "#
        )
    );
}

#[test]
fn noahs_ark_limits_identical_entries() {
    assert_eq!(
        dump("<b><b><b><b>x</b></b></b></b><p>y"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <b>
            |       <b>
            |         <b>
            |           <b>
            |             "x"
            |     <p>
            |       "y"
            "#
        )
    );
    // Four unclosed identical <b>s: only three are reconstructed.
    assert_eq!(
        dump("<p><b><b><b><b></p>x"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <p>
            |       <b>
            |         <b>
            |           <b>
            |             <b>
            |     <b>
            |       <b>
            |         <b>
            |           "x"
            "#
        )
    );
}

#[test]
fn foster_parenting() {
    assert_eq!(
        dump("<table>A<tr>B</tr>C</table>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     "ABC"
            |     <table>
            |       <tbody>
            |         <tr>
            "#
        )
    );
    assert_eq!(
        dump("<table><tr><td>1</td></tr> </table>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <table>
            |       <tbody>
            |         <tr>
            |           <td>
            |             "1"
            |         " "
            "#
        )
    );
    // Formatting elements reconstructed while foster parenting.
    assert_eq!(
        dump("<table><b>x<tr><td>y"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <b>
            |       "x"
            |     <table>
            |       <tbody>
            |         <tr>
            |           <td>
            |             "y"
            "#
        )
    );
}

#[test]
fn table_structure_is_implied() {
    assert_eq!(
        dump("<table><td>a<td>b<tr><th>c</table>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <table>
            |       <tbody>
            |         <tr>
            |           <td>
            |             "a"
            |           <td>
            |             "b"
            |         <tr>
            |           <th>
            |             "c"
            "#
        )
    );
    assert_eq!(
        dump("<table><col><caption>x</caption><colgroup>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <table>
            |       <colgroup>
            |         <col>
            |       <caption>
            |         "x"
            |       <colgroup>
            "#
        )
    );
}

#[test]
fn templates() {
    assert_eq!(
        dump("<template><td>x</td></template><p>"),
        tree(
            r#"
            | <html>
            |   <head>
            |     <template>
            |       content
            |         <td>
            |           "x"
            |   <body>
            |     <p>
            "#
        )
    );
    assert_eq!(
        dump("<body><template><div><template><tr></template></div></template>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <template>
            |       content
            |         <div>
            |           <template>
            |             content
            |               <tr>
            "#
        )
    );
}

#[test]
fn foreign_content() {
    assert_eq!(
        dump(
            r##"<svg viewbox="0 0 1 1" xlink:href="#a"><foreignobject><p>x</p></foreignobject><lineargradient/></svg>y"##
        ),
        tree(
            r##"
            | <html>
            |   <head>
            |   <body>
            |     <svg svg>
            |       viewBox="0 0 1 1"
            |       xlink href="#a"
            |       <svg foreignObject>
            |         <p>
            |           "x"
            |       <svg linearGradient>
            |     "y"
            "##
        )
    );
    // A breakout tag pops back to HTML.
    assert_eq!(
        dump("<math><mi>x</mi><p>y"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <math math>
            |       <math mi>
            |         "x"
            |     <p>
            |       "y"
            "#
        )
    );
    // MathML attribute adjustment and the annotation-xml HTML integration
    // point.
    assert_eq!(
        dump(
            r#"<math definitionurl=u><annotation-xml encoding="text/html"><div>d</div></annotation-xml></math>"#
        ),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <math math>
            |       definitionURL="u"
            |       <math annotation-xml>
            |         encoding="text/html"
            |         <div>
            |           "d"
            "#
        )
    );
}

#[test]
fn cdata_only_in_foreign_content() {
    assert_eq!(
        dump("<svg><![CDATA[a<b]]></svg>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <svg svg>
            |       "a<b"
            "#
        )
    );
}

#[test]
fn foreign_nul_becomes_replacement_character() {
    let doc = parse("<svg>a\0b</svg><p>c\0d", true);
    assert_eq!(
        html5lib_tree(&doc, doc.root()),
        tree(
            "
            | <html>
            |   <head>
            |   <body>
            |     <svg svg>
            |       \"a\u{FFFD}b\"
            |     <p>
            |       \"cd\"
            "
        )
    );
}

#[test]
fn raw_text_and_rcdata() {
    assert_eq!(
        dump(
            "<title>a<b>&amp;</title><style>p<q>&amp;</style><textarea>\nx</textarea><pre>\n\ny</pre>"
        ),
        tree(
            r#"
            | <html>
            |   <head>
            |     <title>
            |       "a<b>&"
            |     <style>
            |       "p<q>&amp;"
            |   <body>
            |     <textarea>
            |       "x"
            |     <pre>
            |       "
            y"
            "#
        )
    );
}

#[test]
fn script_end_tag_is_surfaced() {
    let mut doc = Document::new();
    let mut tb = TreeBuilder::new(true);
    let mut tok = MiniTokenizer::new("<script>a()</script><svg><script>b()</script></svg><p>");
    let scripts = drive(&mut doc, &mut tb, &mut tok);
    assert_eq!(scripts.len(), 2);
    assert!(doc.is_html_element(scripts[0], &atoms::SCRIPT));
    assert!(doc.is_element_named(scripts[1], &Namespace::Svg, &atoms::SCRIPT));
    assert_eq!(doc.text_content(scripts[0]), "a()");
}

/// `<html>`/`<body>` start tags merge attributes through an index of the
/// element's names; a script running in between (which may change the
/// attributes) invalidates it.
#[test]
fn repeated_html_start_tags_merge_attributes() {
    let mut doc = Document::new();
    let mut tb = TreeBuilder::new(true);
    let mut tok = MiniTokenizer::new(
        "<html a=1><body x=1><html b=2 a=9><body x=9 y=2><script></script><html a=3 b=4 c=5>",
    );
    let mut script_seen = false;
    for _ in 0..1_000 {
        tok.cdata_allowed = tb.cdata_allowed(&doc);
        let t = tok.next_token();
        match tb.process_token(&mut doc, t, &mut tok) {
            ProcessResult::Continue => {}
            ProcessResult::Script(_) => {
                // What a script could do: swap `a` for `z`, keeping the
                // attribute count the same.
                let html = doc.document_element().unwrap();
                let e = doc.element_mut(html).unwrap();
                e.remove_attr(&Atom::from("a"));
                e.set_attr(Atom::from("z"), "script");
                script_seen = true;
            }
            ProcessResult::Stopped => break,
        }
    }
    assert!(script_seen);
    let html = doc.element(doc.document_element().unwrap()).unwrap();
    let attrs: Vec<(&str, &str)> = html
        .attrs
        .iter()
        .map(|a| (a.name.local.as_str(), a.value.as_str()))
        .collect();
    assert_eq!(
        attrs,
        vec![("b", "2"), ("z", "script"), ("a", "3"), ("c", "5")]
    );
    let body = doc.element(doc.body().unwrap()).unwrap();
    assert_eq!(body.get_attr(&Atom::from("x")), Some("1"));
    assert_eq!(body.get_attr(&Atom::from("y")), Some("2"));
}

#[test]
fn noscript_depends_on_scripting() {
    let on = parse("<head><noscript><p>x</p></noscript>", true);
    assert_eq!(
        html5lib_tree(&on, on.root()),
        tree(
            r#"
            | <html>
            |   <head>
            |     <noscript>
            |       "<p>x</p>"
            |   <body>
            "#
        )
    );
    let off = parse("<head><noscript><link></noscript>", false);
    assert_eq!(
        html5lib_tree(&off, off.root()),
        tree(
            r#"
            | <html>
            |   <head>
            |     <noscript>
            |       <link>
            |   <body>
            "#
        )
    );
}

#[test]
fn customizable_select() {
    assert_eq!(
        dump("<select><div>x</div><hr><optgroup><option>a<option>b</select>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <select>
            |       <div>
            |         "x"
            |       <hr>
            |       <optgroup>
            |         <option>
            |           "a"
            |         <option>
            |           "b"
            "#
        )
    );
    // A nested <select> closes the open one; <input> does too.
    assert_eq!(
        dump("<select><option>a<select>b<select><input>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <select>
            |       <option>
            |         "a"
            |     "b"
            |     <select>
            |     <input>
            "#
        )
    );
}

#[test]
fn selectedcontent_mirrors_selected_option() {
    assert_eq!(
        dump(
            "<select><button><selectedcontent></button><option>X<option selected>Y<script>s</script></select>"
        ),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <select>
            |       <button>
            |         <selectedcontent>
            |           "Y"
            |       <option>
            |         "X"
            |       <option>
            |         selected=""
            |         "Y"
            |         <script>
            |           "s"
            "#
        )
    );
}

#[test]
fn form_pointer_and_owner() {
    let doc = parse("<form id=f><div><input></div></form><input>", true);
    let form = doc.get_element_by_id(doc.root(), "f").unwrap();
    let inputs: Vec<NodeId> = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &atoms::INPUT))
        .collect();
    assert_eq!(inputs.len(), 2);
    assert_eq!(doc.element(inputs[0]).unwrap().form_owner, Some(form));
    assert_eq!(doc.element(inputs[1]).unwrap().form_owner, None);
    // A nested <form> start tag is ignored while the pointer is set; the
    // owner follows the pointer, not the tree.
    let doc = parse("<form id=a><div><form id=b><input>", true);
    let a = doc.get_element_by_id(doc.root(), "a").unwrap();
    assert!(doc.get_element_by_id(doc.root(), "b").is_none());
    let input = doc
        .descendants(doc.root())
        .find(|&n| doc.is_html_element(n, &atoms::INPUT))
        .unwrap();
    assert_eq!(doc.element(input).unwrap().form_owner, Some(a));
    // "</form>" clears the pointer even though the form stays open (the
    // §13.3 serialization example): the inner form is created inside the
    // outer one and owns the input.
    let doc = parse("<form id=a><div></form><form id=b><input>", true);
    let a = doc.get_element_by_id(doc.root(), "a").unwrap();
    let b = doc.get_element_by_id(doc.root(), "b").unwrap();
    assert!(doc.is_inclusive_ancestor(a, b));
    let input = doc
        .descendants(doc.root())
        .find(|&n| doc.is_html_element(n, &atoms::INPUT))
        .unwrap();
    assert_eq!(doc.element(input).unwrap().form_owner, Some(b));
}

#[test]
fn frameset() {
    assert_eq!(
        dump(
            "<frameset><frame><frameset><frame></frameset><noframes>x</noframes></frameset> <!--c-->"
        ),
        tree(
            r#"
            | <html>
            |   <head>
            |   <frameset>
            |     <frame>
            |     <frameset>
            |       <frame>
            |     <noframes>
            |       "x"
            |   " "
            |   <!-- c -->
            "#
        )
    );
    assert_eq!(
        dump("<frameset></frameset></html> <!--c-->"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <frameset>
            |   " "
            | <!-- c -->
            "#
        )
    );
    // frameset-ok is cleared by text, so a later <frameset> is ignored.
    assert_eq!(
        dump("x<frameset>"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     "x"
            "#
        )
    );
}

#[test]
fn after_body_comments_and_text() {
    assert_eq!(
        dump("<p>a</p></body><!--c--> x</html><!--d-->"),
        tree(
            r#"
            | <html>
            |   <head>
            |   <body>
            |     <p>
            |       "a"
            |     " x"
            |   <!-- c -->
            | <!-- d -->
            "#
        )
    );
}

#[test]
fn fragment_contexts() {
    assert_eq!(
        dump_fragment(QualName::html(atoms::TD), "a<td>b"),
        tree(r#"| "ab""#)
    );
    assert_eq!(
        dump_fragment(QualName::html(atoms::TR), "<td>a<td>b"),
        tree(
            r#"
            | <td>
            |   "a"
            | <td>
            |   "b"
            "#
        )
    );
    assert_eq!(
        dump_fragment(QualName::html(atoms::TEXTAREA), "<b>x</textarea>"),
        tree(r#"| "<b>x</textarea>""#)
    );
    assert_eq!(
        dump_fragment(
            QualName::new(None, Namespace::Svg, atoms::PATH),
            "<lineargradient/><p>x"
        ),
        tree(
            r#"
            | <svg linearGradient>
            | <p>
            |   "x"
            "#
        )
    );
    assert_eq!(
        dump_fragment(QualName::html(atoms::TEMPLATE), "<tr><td>x"),
        tree(
            r#"
            | <tr>
            |   <td>
            |     "x"
            "#
        )
    );
    assert_eq!(
        dump_fragment(QualName::html(atoms::HTML), "<head><title>t</title><p>"),
        tree(
            r#"
            | <head>
            |   <title>
            |     "t"
            | <body>
            |   <p>
            "#
        )
    );
}

#[test]
fn fragment_honours_form_ancestor_and_select_context() {
    let mut doc = Document::new();
    let form = doc.create_html_element("form", &[]);
    let div = doc.create_html_element("div", &[]);
    doc.append_child(form, div).unwrap();
    // The form element pointer comes from the context's ancestors, so a
    // nested <form> start tag is ignored.
    let frag = parse_fragment_in(&mut doc, div, "<form><input>", true);
    assert_eq!(html5lib_tree(&doc, frag), tree("| <input>"));
    let select = doc.create_html_element("select", &[]);
    let frag = parse_fragment_in(&mut doc, select, "<option>a<input><select>b", true);
    assert_eq!(
        html5lib_tree(&doc, frag),
        tree(
            r#"
            | <option>
            |   "ab"
            "#
        )
    );
}

#[test]
fn fragment_quirks_from_document() {
    let mut doc = Document::new();
    let body = doc.create_html_element("body", &[]);
    assert_eq!(
        {
            let f = parse_fragment_in(&mut doc, body, "<p><table>", true);
            html5lib_tree(&doc, f)
        },
        tree(
            r#"
            | <p>
            | <table>
            "#
        )
    );
    doc.set_quirks_mode(QuirksMode::Quirks);
    let f = parse_fragment_in(&mut doc, body, "<p><table>", true);
    assert_eq!(
        html5lib_tree(&doc, f),
        tree(
            r#"
            | <p>
            |   <table>
            "#
        )
    );
}

#[test]
fn processing_instructions_insert_like_comments() {
    let mut doc = Document::new();
    let mut tb = TreeBuilder::new(true);
    let mut tok = MiniTokenizer::new("");
    let pi = |t: &str, d: &str| Tok::Pi {
        target: t.to_string(),
        data: d.to_string(),
    };
    for t in [
        pi("a", "1"),
        Tok::StartTag(Tag {
            name: atoms::P,
            self_closing: false,
            attrs: Vec::new(),
        }),
        pi("b", "2"),
        Tok::Eof,
    ] {
        tb.process(&mut doc, t, &mut tok);
    }
    assert_eq!(
        html5lib_tree(&doc, doc.root()),
        tree(
            r#"
            | <?a 1?>
            | <html>
            |   <head>
            |   <body>
            |     <p>
            |       <?b 2?>
            "#
        )
    );
}

/// Depth of the deepest node below `root`.
fn max_depth(doc: &Document, root: NodeId) -> usize {
    doc.descendants(root)
        .map(|n| doc.ancestors(n).count())
        .max()
        .unwrap_or(0)
}

#[test]
fn nesting_depth_is_bounded() {
    let input = "<div>".repeat(5_000) + "x" + &"<table><tr><td>".repeat(500) + "<b><i>y";
    let doc = parse_checking_invariants(&input, true);
    // Document + html + body + MAX_TREE_DEPTH - 2 divs + one unpushed leaf.
    assert!(max_depth(&doc, doc.root()) <= MAX_TREE_DEPTH + 3);
    let html = doc.document_element().unwrap();
    assert!(doc.text_content(html).contains('x'));
    assert!(doc.text_content(html).contains('y'));
    // Deep foreign content and templates are bounded the same way.
    let input = "<svg>".to_string()
        + &"<g>".repeat(3_000)
        + &"<template>".repeat(3_000)
        + "</svg>"
        + &"<template><p><textarea>t</textarea><li><select><option>".repeat(300);
    let doc = parse_checking_invariants(&input, true);
    assert!(max_depth(&doc, doc.root()) <= MAX_TREE_DEPTH + 4);
}

#[test]
fn formatting_reconstruction_is_bounded() {
    // Many distinct unclosed formatting elements, reopened by every <p>.
    let mut input = String::new();
    for i in 0..500 {
        input.push_str(&format!("<b id={i}>"));
    }
    input.push_str(&"<p>x</p>".repeat(200));
    let doc = parse(&input, true);
    let bs = doc
        .descendants(doc.root())
        .filter(|&n| doc.is_html_element(n, &atoms::B))
        .count();
    assert!(
        bs <= 500 + 200 * MAX_ACTIVE_FORMATTING_ELEMENTS,
        "{bs} <b> elements"
    );
}

#[test]
fn hostile_token_streams_do_not_panic() {
    // End tags, stray tokens and EOF in every insertion mode, including
    // token kinds the tokenizer never emits in the current state.
    let tags = [
        "html",
        "head",
        "body",
        "p",
        "table",
        "tbody",
        "tr",
        "td",
        "th",
        "caption",
        "colgroup",
        "col",
        "template",
        "select",
        "option",
        "optgroup",
        "frameset",
        "frame",
        "svg",
        "math",
        "mi",
        "annotation-xml",
        "foreignobject",
        "a",
        "b",
        "nobr",
        "form",
        "li",
        "dd",
        "h1",
        "script",
        "style",
        "textarea",
        "noscript",
        "plaintext",
        "image",
        "hr",
        "br",
        "input",
    ];
    for (i, open) in tags.iter().enumerate() {
        for close in tags.iter().skip(i % 7).step_by(5) {
            for scripting in [true, false] {
                let input = format!(
                    "<{open}><{close}></{open}><{open}/>t</{close}><table>u<{close}>v</{open}>"
                );
                let doc = parse(&input, scripting);
                let _ = serialize_children(&doc, doc.root());
                let mut doc = Document::new();
                let ctx = doc.create_html_element(open, &[]);
                let f = parse_fragment_in(&mut doc, ctx, &input, scripting);
                let _ = serialize_children(&doc, f);
            }
        }
    }
    // Tokens in "text" mode that the tokenizer would never produce there.
    let mut doc = Document::new();
    let mut tb = TreeBuilder::new(true);
    let mut tok = MiniTokenizer::new("");
    let start = |name: Atom| {
        Token::StartTag(Tag {
            name,
            self_closing: true,
            attrs: Vec::new(),
        })
    };
    for t in [
        start(atoms::TITLE),
        start(atoms::DIV),
        Token::Doctype(Doctype::default()),
        Token::Comment("c".into()),
        Token::EndTag(Tag {
            name: atoms::SCRIPT,
            self_closing: false,
            attrs: Vec::new(),
        }),
        Token::Characters("\0\0x".into()),
        Token::Eof,
        Token::Eof,
    ] {
        tb.process_token(&mut doc, t, &mut tok);
    }
    assert!(tb.is_stopped());
}

#[test]
fn round_trip_serialization() {
    let inputs = [
        "<!DOCTYPE html><html lang=en><head><title>a &amp; b</title><style>p > q {}</style></head><body><p class=\"x y\" title='\"q\"'>1 &lt; 2&nbsp;3</p><!--c--><br><table><tbody><tr><td>x</td></tr></tbody></table><template><b>t</b></template><svg viewBox=\"0 0 1 1\"><a xlink:href=\"#h\"/></svg><textarea>&lt;/textarea&gt;</textarea><script>if (a < b && c > d) {}</script></body></html>",
        "<ul><li>a<li>b</ul><dl><dt>x<dd>y</dl><select><option selected>o</select>",
        "<math><mi>x</mi><annotation-xml encoding=\"text/html\"><div>h</div></annotation-xml></math>",
    ];
    for input in inputs {
        let first = parse(input, true);
        let html = serialize_children(&first, first.root());
        let second = parse(&html, true);
        assert_eq!(
            html5lib_tree(&second, second.root()),
            html5lib_tree(&first, first.root()),
            "round trip changed the tree for {input:?}\nserialized: {html}"
        );
        assert_eq!(serialize_children(&second, second.root()), html);
    }
    let doc = parse("<div id=a><p>x</p></div>", true);
    let div = doc.get_element_by_id(doc.root(), "a").unwrap();
    assert_eq!(serialize_node(&doc, div), "<div id=\"a\"><p>x</p></div>");
    assert_eq!(
        serialize_children(&doc, doc.root()),
        "<html><head></head><body><div id=\"a\"><p>x</p></div></body></html>"
    );
}

#[test]
fn serializer_escapes_attribute_and_text_modes() {
    let doc = parse("<p title='a<b>&\"'>a<b>&amp;\u{A0}\"</b></p>", true);
    let p = doc
        .descendants(doc.root())
        .find(|&n| doc.is_html_element(n, &atoms::P))
        .unwrap();
    assert_eq!(
        serialize_node(&doc, p),
        "<p title=\"a&lt;b&gt;&amp;&quot;\">a<b>&amp;&nbsp;\"</b></p>"
    );
}

#[test]
fn doctype_and_comments_before_html() {
    let doc = parse("<!--a--><!DOCTYPE html><!--b--><html><!--c-->", true);
    assert_eq!(
        html5lib_tree(&doc, doc.root()),
        tree(
            r#"
            | <!-- a -->
            | <!DOCTYPE html>
            | <!-- b -->
            | <html>
            |   <!-- c -->
            |   <head>
            |   <body>
            "#
        )
    );
    assert!(matches!(
        doc.data(doc.first_child(doc.root()).unwrap()),
        NodeData::Comment(_)
    ));
}

/// One html5lib tree-construction case: (data, fragment context, scripting
/// mode, expected dump).
type DatCase = (String, Option<String>, Option<bool>, String);

/// A compact `.dat` reader (the integration test has the documented one).
fn read_dat(contents: &str) -> Vec<DatCase> {
    // Split into blocks: a test starts at a `#data` or `#description` line
    // at the start of the file or after a blank line.
    let lines: Vec<&str> = contents.split('\n').collect();
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    for (i, &line) in lines.iter().enumerate() {
        let after_blank = i == 0 || lines[i - 1].is_empty();
        let continues_description = line == "#data"
            && blocks
                .last()
                .is_some_and(|b| b.first() == Some(&"#description"))
            && !blocks.last().is_some_and(|b| b.contains(&"#data"));
        if (line == "#data" || line == "#description") && after_blank && !continues_description {
            blocks.push(Vec::new());
        }
        if let Some(b) = blocks.last_mut() {
            b.push(line);
        }
    }
    let mut out = Vec::new();
    for block in blocks {
        let mut data = Vec::new();
        let mut doc = Vec::new();
        let mut frag = None;
        let mut script = None;
        let mut section = "";
        for line in block {
            if matches!(
                line,
                "#data"
                    | "#description"
                    | "#errors"
                    | "#new-errors"
                    | "#document-fragment"
                    | "#script-on"
                    | "#script-off"
                    | "#document"
            ) {
                section = line;
                match line {
                    "#script-on" => script = Some(true),
                    "#script-off" => script = Some(false),
                    _ => {}
                }
                continue;
            }
            match section {
                "#data" => data.push(line),
                "#document-fragment" => frag = Some(line.trim().to_string()),
                "#document" => doc.push(line),
                _ => {}
            }
        }
        while doc.last().is_some_and(|l| l.is_empty()) {
            doc.pop();
        }
        let expected: String = doc.iter().map(|l| format!("{l}\n")).collect();
        out.push((data.join("\n"), frag, script, expected));
    }
    out
}

/// The vendored html5lib tree-construction suite through the tree builder
/// and [`MiniTokenizer`]. Inputs that need real tokenizer features (named
/// character references, script data escapes, attribute edge cases, …)
/// fail here by design; the floor guards the tree builder against
/// regressions until the full suite runs end to end through the real
/// tokenizer (`tests/html5lib_tree.rs`).
#[test]
fn html5lib_suite_with_mini_tokenizer() {
    // Achieved: 1,759 of 1,973 (every failure is a tokenizer feature the
    // mini tokenizer lacks, or needs script execution).
    const FLOOR: usize = 1759;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data/html5lib-tests/tree-construction");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "dat"))
        .collect();
    files.sort();
    let (mut total, mut passed) = (0, 0);
    for path in files {
        let contents = std::fs::read_to_string(&path).unwrap();
        for (data, frag, script, expected) in read_dat(&contents) {
            let modes: &[bool] = match script {
                Some(true) => &[true],
                Some(false) => &[false],
                None => &[true, false],
            };
            let ok = modes.iter().all(|&scripting| {
                let actual = match &frag {
                    Some(ctx) => {
                        let name = match ctx.split_once(' ') {
                            Some(("svg", l)) => QualName::new(None, Namespace::Svg, Atom::from(l)),
                            Some(("math", l)) => {
                                QualName::new(None, Namespace::MathMl, Atom::from(l))
                            }
                            _ => QualName::html(Atom::from(ctx.as_str())),
                        };
                        let mut doc = Document::new();
                        let ctx = doc.create_element(name, Vec::new());
                        let f = parse_fragment_in(&mut doc, ctx, &data, scripting);
                        html5lib_tree(&doc, f)
                    }
                    None => {
                        let doc = parse(&data, scripting);
                        html5lib_tree(&doc, doc.root())
                    }
                };
                if actual != expected && std::env::var_os("FERRITE_MINI_VERBOSE").is_some() {
                    println!(
                        "FAIL {}\n{data}\n--- expected\n{expected}--- actual\n{actual}",
                        path.display()
                    );
                }
                actual == expected
            });
            total += 1;
            passed += usize::from(ok);
        }
    }
    println!("html5lib via mini tokenizer: {passed}/{total}");
    assert!(passed >= FLOOR, "{passed} < {FLOOR}");
}

/// Parse like [`parse`], checking the tree builder's internal invariants
/// after every token: the tracked open-element counts match the stack, the
/// stack respects the depth limit (plus the one "text" mode element), and
/// it only ever holds elements.
fn parse_checking_invariants(input: &str, scripting: bool) -> Document {
    let mut doc = Document::new();
    let mut tb = TreeBuilder::new(scripting);
    let mut tok = MiniTokenizer::new(input);
    for _ in 0..1_000_000 {
        tok.cdata_allowed = tb.cdata_allowed(&doc);
        let t = tok.next_token();
        let result = tb.process_token(&mut doc, t, &mut tok);
        for (i, name) in super::stack::TRACKED.iter().enumerate() {
            let actual = tb
                .open
                .iter()
                .filter(|&&n| doc.is_html_element(n, &Atom::from(*name)))
                .count();
            assert_eq!(
                tb.open_counts[i] as usize, actual,
                "count of <{name}> for {input:?}"
            );
        }
        assert!(tb.open.len() <= MAX_TREE_DEPTH + 1);
        assert!(tb.open.iter().all(|&n| doc.is_element(n)));
        // The cached stack metadata mirrors the stack.
        assert_eq!(tb.open_meta.len(), tb.open.len(), "{input:?}");
        assert_eq!(tb.open_keys.len(), tb.open.len(), "{input:?}");
        for ((&n, m), k) in tb.open.iter().zip(&tb.open_meta).zip(&tb.open_keys) {
            let name = &doc.element(n).unwrap().name;
            assert_eq!(&m.name, name, "{input:?}");
            assert_eq!(k.flags, super::tags::flags(name), "{input:?}");
            assert_eq!(k.key, super::tags::name_key(&name.local), "{input:?}");
            assert_eq!(k.html, name.ns == Namespace::Html, "{input:?}");
        }
        let mut buckets = vec![0u16; super::stack::KEY_BUCKETS];
        for k in &tb.open_keys {
            buckets[k.key as usize % super::stack::KEY_BUCKETS] += 1;
        }
        assert_eq!(&buckets[..], &tb.key_buckets[..], "{input:?}");
        let on_stack: usize = tb.on_stack.iter().map(|w| w.count_ones() as usize).sum();
        assert_eq!(on_stack, tb.open.len(), "{input:?}");
        assert!(tb.open.iter().all(|&n| tb.stack_contains(n)), "{input:?}");
        if result == ProcessResult::Stopped {
            assert!(tb.open.is_empty());
            return doc;
        }
    }
    panic!("tree builder did not stop");
}

/// xorshift64* — a tiny deterministic generator for the soup test.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        let i = usize::try_from(self.next() % items.len() as u64).unwrap();
        items[i]
    }
}

/// Random tag soup over the names the tree builder treats specially, in
/// both scripting modes and as fragments in random contexts: nothing may
/// panic, the depth bound must hold and the result must serialize.
#[test]
fn random_tag_soup() {
    const NAMES: &[&str] = &[
        "html",
        "head",
        "body",
        "p",
        "div",
        "span",
        "table",
        "caption",
        "colgroup",
        "col",
        "tbody",
        "thead",
        "tfoot",
        "tr",
        "td",
        "th",
        "template",
        "select",
        "option",
        "optgroup",
        "hr",
        "button",
        "selectedcontent",
        "form",
        "input",
        "textarea",
        "frameset",
        "frame",
        "noframes",
        "svg",
        "math",
        "mi",
        "mo",
        "annotation-xml",
        "foreignobject",
        "desc",
        "title",
        "script",
        "style",
        "noscript",
        "plaintext",
        "xmp",
        "iframe",
        "a",
        "b",
        "i",
        "nobr",
        "font",
        "li",
        "ul",
        "dd",
        "dt",
        "h1",
        "h2",
        "pre",
        "listing",
        "image",
        "applet",
        "object",
        "marquee",
        "ruby",
        "rt",
        "rp",
        "rtc",
        "rb",
        "br",
        "img",
        "meta",
        "link",
        "base",
    ];
    const ATTRS: &[&str] = &[
        "",
        " id=x",
        " type=hidden",
        " encoding=text/html",
        " color=red",
        " selected",
        " xlink:href=#a",
        " definitionurl=u",
        " viewbox='0 0 1 1'",
    ];
    for seed in 1..=400u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut input = String::new();
        for _ in 0..120 {
            match rng.next() % 12 {
                0..=4 => {
                    let close = if rng.next().is_multiple_of(6) {
                        "/"
                    } else {
                        ""
                    };
                    input.push_str(&format!("<{}{}{close}>", rng.pick(NAMES), rng.pick(ATTRS)));
                }
                5..=7 => input.push_str(&format!("</{}>", rng.pick(NAMES))),
                8 => input.push_str(rng.pick(&["x", " ", "\n", "\0", "y z", "&amp;"])),
                9 => input.push_str("<!--c-->"),
                10 => input.push_str("<![CDATA[d]]>"),
                _ => input.push_str("<!DOCTYPE html>"),
            }
        }
        for scripting in [true, false] {
            let doc = parse_checking_invariants(&input, scripting);
            assert!(max_depth(&doc, doc.root()) <= MAX_TREE_DEPTH + 4);
            let html = serialize_children(&doc, doc.root());
            let _ = parse(&html, scripting);
            let mut doc = Document::new();
            let context = match rng.next() % 3 {
                0 => QualName::html(Atom::from(rng.pick(NAMES))),
                1 => QualName::new(None, Namespace::Svg, Atom::from(rng.pick(NAMES))),
                _ => QualName::new(None, Namespace::MathMl, Atom::from(rng.pick(NAMES))),
            };
            let ctx = doc.create_element(context, Vec::new());
            let frag = parse_fragment_in(&mut doc, ctx, &input, scripting);
            let _ = serialize_children(&doc, frag);
            let _ = html5lib_tree(&doc, frag);
        }
    }
}
