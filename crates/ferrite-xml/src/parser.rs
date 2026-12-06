//! The document parser: XML 1.0 §2.1 `document` (prolog, one element,
//! epilog) with Namespaces in XML 1.0, building the DOM as it goes.
//!
//! # Input and entities
//!
//! The input is a stack of [`Frame`]s: the document entity at the bottom,
//! then the replacement text of every internal entity being expanded
//! (general entities in content, parameter entities between declarations
//! of the internal subset). A token never spans two frames: an entity's
//! replacement text must consist of whole tokens (XML 1.0 §4.3.2
//! "well-formed parsed entities", WFC: PE Between Declarations), so
//! running out of text in the middle of a token is an error. When a
//! general entity's frame ends, the elements it opened must all be closed
//! again (production \[43\] `content` must match the replacement text).
//!
//! Hostile-input bounds: at most [`MAX_ENTITY_NESTING`] expansions are
//! active at once; every expansion (in content and in attribute values) and
//! every defaulted attribute is charged to an expansion budget that grows
//! with the input ([`EXPANSION_BUDGET_BASE`] plus
//! [`EXPANSION_BUDGET_FACTOR`] times its length), so "billion laughs" and
//! default-attribute amplification stop with a fatal error; the DOM is at
//! most [`MAX_DOM_DEPTH`] elements deep (see there); every scan is linear.
//!
//! # DOM construction (HTML "Parsing XML documents")
//!
//! Elements and attributes get namespaced names from the in-scope `xmlns`
//! declarations, which stay in the DOM as attributes in the XMLNS
//! namespace. Character data (including CDATA sections and entity
//! expansions) is merged into one Text node per run, since the DOM here
//! has no CDATASection nodes. Comments and processing instructions become
//! nodes wherever they appear outside the DTD, and the doctype becomes a
//! DocumentType node. White space outside the document element is not
//! represented. Children of an XHTML `template` element go into its
//! template contents (the willful violation of XML in HTML). The parser
//! sets no form owners: an element the XML parser inserts is not
//! "parser-inserted" in the HTML sense, so its form owner is the one HTML
//! §4.10.17.3 "reset the form owner" finds (its `form` attribute or nearest
//! ancestor `form`), which is what consumers compute when `form_owner` is
//! unset.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ferrite_dom::{Atom, Attribute, Document, DocumentKind, Namespace, NodeId, QualName};

use crate::chars::{first_invalid_char, is_ncname, is_space, is_xml_char, split_qname};
use crate::cursor::Cur;
use crate::dtd::{Dtd, EntityValue};

/// Most entity expansions active at once (content, attribute values and
/// parameter entities together).
pub const MAX_ENTITY_NESTING: usize = 64;
/// Characters every document may produce by entity expansion and
/// defaulted attributes, whatever its size.
pub const EXPANSION_BUDGET_BASE: usize = 8 << 20;
/// Additional expansion budget per input byte.
pub const EXPANSION_BUDGET_FACTOR: usize = 8;
/// Deepest element nesting represented in the DOM. Deeper elements are
/// still parsed and checked (their end tags must match), but each is
/// inserted, empty, into the element at the limit, and its content goes
/// there too: the same rule, and the same limit, as the HTML parser's
/// (`ferrite_html::MAX_TREE_DEPTH`), so recursive consumers downstream see
/// the same bound for both kinds of document.
pub const MAX_DOM_DEPTH: usize = 512;
/// Interned names remembered by one parse.
const MAX_ATOM_CACHE: usize = 1 << 16;
/// Attribute lists up to this length are checked for duplicates pairwise.
const PAIRWISE_UNIQUE_LIMIT: usize = 16;

/// The public identifiers whose external subset is the HTML named character
/// references DTD (HTML "Parsing XML documents").
pub const XHTML_PUBLIC_IDS: &[&str] = &[
    "-//W3C//DTD XHTML 1.0 Transitional//EN",
    "-//W3C//DTD XHTML 1.1//EN",
    "-//W3C//DTD XHTML 1.0 Strict//EN",
    "-//W3C//DTD XHTML 1.0 Frameset//EN",
    "-//W3C//DTD XHTML Basic 1.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0//EN",
    "-//W3C//DTD XHTML 1.1 plus MathML 2.0 plus SVG 1.1//EN",
    "-//W3C//DTD MathML 2.0//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.0//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.1//EN",
    "-//WAPFORUM//DTD XHTML Mobile 1.2//EN",
];

/// A fatal error: where (a byte offset into the document text) and why.
#[derive(Debug)]
pub(crate) struct Fail {
    pub offset: usize,
    pub message: String,
}

pub(crate) type R<T> = Result<T, Fail>;

/// The entity a frame expands.
#[derive(Clone, Debug)]
pub(crate) struct EntityRef {
    pub parameter: bool,
    pub name: Rc<str>,
}

/// One entity's text being read (module docs).
#[derive(Debug)]
pub(crate) struct Frame {
    pub text: Rc<str>,
    pub pos: usize,
    /// `None` for the document entity.
    pub entity: Option<EntityRef>,
    /// Open elements when a general entity's expansion started.
    pub open_at_start: usize,
    /// `INCLUDE` sections opened in this (parameter entity) frame.
    pub cond_depth: usize,
}

/// An element whose end tag has not been seen.
#[derive(Debug)]
struct Open {
    /// The name as written (end tags must repeat it exactly).
    name: Atom,
    /// Namespace bindings to restore at the end tag.
    ns_mark: usize,
    /// Where the element's children go: the element, its template
    /// contents, or (beyond [`MAX_DOM_DEPTH`]) its parent's target.
    children_to: NodeId,
    /// Whether the element is represented as a DOM ancestor of its content.
    nested: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Before the document element.
    Prolog,
    /// Inside the document element.
    Content,
    /// After the document element.
    Epilog,
}

/// In-scope namespace bindings (Namespaces in XML §6), with O(1) lookup
/// however deep the nesting.
#[derive(Debug, Default)]
struct NsScope {
    bindings: HashMap<Option<Atom>, Vec<Namespace>>,
    undo: Vec<Option<Atom>>,
}

impl NsScope {
    fn new() -> Self {
        let mut s = Self::default();
        // §3: the prefix `xml` is bound to the XML namespace by definition.
        s.bindings
            .insert(Some(Atom::from("xml")), vec![Namespace::Xml]);
        s
    }

    fn mark(&self) -> usize {
        self.undo.len()
    }

    fn bind(&mut self, prefix: Option<Atom>, ns: Namespace) {
        self.bindings.entry(prefix.clone()).or_default().push(ns);
        self.undo.push(prefix);
    }

    fn pop_to(&mut self, mark: usize) {
        while self.undo.len() > mark {
            if let Some(prefix) = self.undo.pop()
                && let Some(stack) = self.bindings.get_mut(&prefix)
            {
                stack.pop();
            }
        }
    }

    fn lookup(&self, prefix: &Option<Atom>) -> Option<&Namespace> {
        self.bindings.get(prefix).and_then(|s| s.last())
    }
}

/// A parsed reference (productions \[66\]–\[68\]).
pub(crate) enum Ref<'t> {
    Char(char),
    Named(&'t str),
}

/// What an entity reference stands for.
enum Expansion {
    /// Parse the replacement text.
    Text(Rc<str>, Rc<str>),
    /// Literal characters (predefined and HTML named references).
    Chars(&'static str),
    /// Nothing: an external entity that is not read, or an undeclared
    /// entity where that is not a well-formedness error.
    Skip,
}

pub(crate) struct Parser {
    pub doc: Document,
    pub frames: Vec<Frame>,
    open: Vec<Open>,
    ns: NsScope,
    /// Character data not yet inserted.
    text: String,
    phase: Phase,
    pub dtd: Dtd,
    pub standalone: bool,
    pub has_external_subset: bool,
    /// The doctype names an XHTML public identifier: HTML named character
    /// references are declared (HTML "Parsing XML documents").
    pub html_entities: bool,
    expanded: usize,
    budget: usize,
    atoms: HashMap<Box<str>, Atom>,
    /// The first encoding error: its offset in the document text and a
    /// message (reported once parsing reaches it).
    pub decode_error: Option<(usize, String)>,
}

fn predefined(name: &str) -> Option<&'static str> {
    // XML 1.0 §4.6.
    Some(match name {
        "lt" => "<",
        "gt" => ">",
        "amp" => "&",
        "apos" => "'",
        "quot" => "\"",
        _ => return None,
    })
}

impl Parser {
    pub fn new(text: String, decode_error: Option<(usize, String)>) -> Self {
        let mut doc = Document::new();
        doc.kind = DocumentKind::Xml;
        let budget = EXPANSION_BUDGET_BASE
            .saturating_add(text.len().saturating_mul(EXPANSION_BUDGET_FACTOR));
        Self {
            doc,
            frames: vec![Frame {
                text: Rc::from(text),
                pos: 0,
                entity: None,
                open_at_start: 0,
                cond_depth: 0,
            }],
            open: Vec::new(),
            ns: NsScope::new(),
            text: String::new(),
            phase: Phase::Prolog,
            dtd: Dtd::default(),
            standalone: false,
            has_external_subset: false,
            html_entities: false,
            expanded: 0,
            budget,
            atoms: HashMap::new(),
            decode_error,
        }
    }

    /// The document text (the bottom frame).
    pub fn document_text(&self) -> Rc<str> {
        self.frames
            .first()
            .map_or_else(|| Rc::from(""), |f| f.text.clone())
    }

    /// A fatal error at byte `at` of the current frame. Errors inside an
    /// entity's replacement text are reported where the document entity
    /// stopped (just after the outermost reference).
    pub fn fail(&self, at: usize, message: impl Into<String>) -> Fail {
        let mut message = message.into();
        let offset = match self.frames.as_slice() {
            [] => 0,
            [only] => at.min(only.text.len()),
            [first, ..] => {
                if let Some(e) = self.frames.last().and_then(|f| f.entity.as_ref()) {
                    let sigil = if e.parameter { '%' } else { '&' };
                    message.push_str(&format!(" (in entity {sigil}{};)", e.name));
                }
                first.pos
            }
        };
        Fail { offset, message }
    }

    /// Charge `n` characters of expansion to the budget.
    pub fn charge(&mut self, n: usize, at: usize) -> R<()> {
        self.expanded = self.expanded.saturating_add(n.max(1));
        if self.expanded > self.budget {
            return Err(self.fail(
                at,
                "entity expansion limit exceeded (too much text produced by entities or default attributes)",
            ));
        }
        Ok(())
    }

    fn atom(&mut self, s: &str) -> Atom {
        if let Some(a) = self.atoms.get(s) {
            return a.clone();
        }
        let a = Atom::from(s);
        if self.atoms.len() < MAX_ATOM_CACHE {
            self.atoms.insert(s.into(), a.clone());
        }
        a
    }

    /// Whether an undeclared general entity is a well-formedness error
    /// (WFC: Entity Declared) rather than a validity error.
    pub fn undeclared_entity_is_fatal(&self) -> bool {
        self.standalone || (!self.has_external_subset && !self.dtd.has_pe_refs)
    }

    // ------------------------------------------------------------------
    // Driver
    // ------------------------------------------------------------------

    /// Parse the whole document; stops at the first fatal error.
    pub fn run(&mut self) -> R<()> {
        self.xml_declaration()?;
        loop {
            let idx = self.frames.len().saturating_sub(1);
            let Some(frame) = self.frames.get(idx) else {
                return Ok(());
            };
            let text = frame.text.clone();
            let mut c = Cur::new(&text, frame.pos);
            if c.eof() {
                if idx == 0 {
                    return self.finish(c.i);
                }
                self.end_entity(c.i)?;
                continue;
            }
            let result = self.token(&mut c);
            if let Some(f) = self.frames.get_mut(idx) {
                f.pos = c.i;
            }
            result?;
            self.check_decode_error()?;
        }
    }

    /// Fail once the document entity has been read past an encoding error.
    fn check_decode_error(&self) -> R<()> {
        if let Some((at, message)) = &self.decode_error
            && self.frames.first().is_some_and(|f| f.pos > *at)
        {
            return Err(Fail {
                offset: *at,
                message: message.clone(),
            });
        }
        Ok(())
    }

    /// End of the document entity.
    fn finish(&mut self, at: usize) -> R<()> {
        if let Some((offset, message)) = self.decode_error.clone() {
            return Err(Fail { offset, message });
        }
        match self.phase {
            Phase::Prolog => Err(self.fail(at, "no document element")),
            Phase::Content => {
                let name = self
                    .open
                    .last()
                    .map_or_else(String::new, |o| o.name.to_string());
                Err(self.fail(
                    at,
                    format!("unexpected end of document: <{name}> is not closed"),
                ))
            }
            Phase::Epilog => Ok(()),
        }
    }

    /// The end of a general entity's replacement text in content.
    fn end_entity(&mut self, at: usize) -> R<()> {
        let balanced = self
            .frames
            .last()
            .is_none_or(|f| f.open_at_start == self.open.len());
        if !balanced {
            return Err(self.fail(
                at,
                "an element started in an entity's replacement text is not closed in it",
            ));
        }
        self.frames.pop();
        Ok(())
    }

    /// One token at `c` (not at the end of its frame).
    fn token(&mut self, c: &mut Cur<'_>) -> R<()> {
        match c.peek_byte() {
            Some(b'<') => self.markup(c),
            Some(b'&') => {
                if self.phase != Phase::Content {
                    return Err(self.fail(
                        c.i,
                        "references are not allowed outside the document element",
                    ));
                }
                self.content_reference(c)
            }
            _ => self.char_data(c),
        }
    }

    fn markup(&mut self, c: &mut Cur<'_>) -> R<()> {
        let rest = c.rest();
        if rest.starts_with("</") {
            if self.phase != Phase::Content {
                return Err(self.fail(c.i, "end tag outside the document element"));
            }
            self.end_tag(c)
        } else if rest.starts_with("<!--") {
            self.comment(c)
        } else if rest.starts_with("<?") {
            self.processing_instruction(c)
        } else if rest.starts_with("<![CDATA[") {
            if self.phase != Phase::Content {
                return Err(self.fail(c.i, "CDATA section outside the document element"));
            }
            self.cdata(c)
        } else if rest.starts_with("<!DOCTYPE") {
            if self.phase != Phase::Prolog || self.frames.len() > 1 {
                return Err(self.fail(c.i, "a DOCTYPE is only allowed before the document element"));
            }
            if self
                .doc
                .children(self.doc.root())
                .any(|n| matches!(self.doc.data(n), ferrite_dom::NodeData::Doctype(_)))
            {
                return Err(self.fail(c.i, "only one DOCTYPE is allowed"));
            }
            self.doctype(c)
        } else if rest.starts_with("<!") {
            Err(self.fail(c.i, "invalid markup declaration"))
        } else {
            if self.phase == Phase::Epilog {
                return Err(self.fail(c.i, "extra content after the document element"));
            }
            self.start_tag(c)
        }
    }

    // ------------------------------------------------------------------
    // XML declaration (§2.8)
    // ------------------------------------------------------------------

    /// Production \[23\] `XMLDecl`, only at the very start of the document.
    fn xml_declaration(&mut self) -> R<()> {
        let text = self.document_text();
        let mut c = Cur::new(&text, 0);
        if !c.starts_with("<?xml") {
            return Ok(());
        }
        let after = c.s.as_bytes().get(5).copied();
        if !after.is_some_and(crate::chars::is_space_byte) {
            if after == Some(b'?') {
                return Err(self.fail(5, "the XML declaration must have a version"));
            }
            // `<?xml-stylesheet …?>` and the like: a processing instruction.
            return Ok(());
        }
        c.i = 5;
        let mut seen = 0u8;
        loop {
            let had_space = c.skip_s();
            if c.eat("?>") {
                break;
            }
            let at = c.i;
            let Some(name) = c.name() else {
                return Err(self.fail(at, "malformed XML declaration"));
            };
            if !had_space {
                return Err(self.fail(at, "white space required in the XML declaration"));
            }
            c.skip_s();
            if !c.eat("=") {
                return Err(self.fail(c.i, "'=' expected in the XML declaration"));
            }
            c.skip_s();
            let Some(q) = c.peek_byte().filter(|&b| b == b'"' || b == b'\'') else {
                return Err(self.fail(c.i, "quoted value expected in the XML declaration"));
            };
            c.i += 1;
            let value_at = c.i;
            let quote = if q == b'"' { "\"" } else { "'" };
            let Some(value) = c.until(quote) else {
                return Err(self.fail(value_at, "unterminated value in the XML declaration"));
            };
            let order = match name {
                "version" => 1,
                "encoding" => 2,
                "standalone" => 3,
                _ => {
                    return Err(
                        self.fail(at, format!("unknown XML declaration attribute '{name}'"))
                    );
                }
            };
            if order <= seen || (seen == 0 && order != 1) {
                return Err(self.fail(
                    at,
                    "the XML declaration must list version, encoding and standalone in that order",
                ));
            }
            seen = order;
            match order {
                1 => {
                    // [26] VersionNum ::= '1.' [0-9]+ (a 1.x document is
                    // processed as 1.0, §2.8).
                    let ok = value
                        .strip_prefix("1.")
                        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
                    if !ok {
                        return Err(
                            self.fail(value_at, format!("unsupported XML version '{value}'"))
                        );
                    }
                }
                2 => {
                    // [81] EncName ::= [A-Za-z] ([A-Za-z0-9._] | '-')*
                    let ok = value
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_alphabetic())
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
                    if !ok {
                        return Err(self.fail(value_at, format!("invalid encoding name '{value}'")));
                    }
                }
                _ => match value {
                    "yes" => self.standalone = true,
                    "no" => {}
                    _ => {
                        return Err(self.fail(value_at, "standalone must be 'yes' or 'no'"));
                    }
                },
            }
        }
        if seen == 0 {
            return Err(self.fail(c.i, "the XML declaration must have a version"));
        }
        if let Some(f) = self.frames.first_mut() {
            f.pos = c.i;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Character data, references
    // ------------------------------------------------------------------

    /// Production \[14\] `CharData` (or white space outside the document
    /// element).
    fn char_data(&mut self, c: &mut Cur<'_>) -> R<()> {
        let rest = c.rest();
        let len = rest
            .as_bytes()
            .iter()
            .position(|&b| b == b'<' || b == b'&')
            .unwrap_or(rest.len());
        let run = rest.get(..len).unwrap_or("");
        if let Some(bad) = first_invalid_char(run) {
            return Err(self.fail(c.i + bad, "invalid character in the document"));
        }
        if self.phase != Phase::Content {
            if let Some(off) = run.find(|ch: char| !is_space(ch)) {
                let msg = if self.phase == Phase::Prolog {
                    "text is not allowed before the document element"
                } else {
                    "extra content after the document element"
                };
                return Err(self.fail(c.i + off, msg));
            }
            c.i += len;
            return Ok(());
        }
        if let Some(off) = run.find("]]>") {
            return Err(self.fail(c.i + off, "']]>' is not allowed in character data"));
        }
        self.text.push_str(run);
        c.i += len;
        Ok(())
    }

    /// Parse a reference at `c` (which is at `&`).
    pub(crate) fn reference<'t>(&self, c: &mut Cur<'t>) -> R<Ref<'t>> {
        let at = c.i;
        c.i += 1;
        if c.eat("#") {
            let hex = c.eat("x");
            let digits_at = c.i;
            let mut value: u32 = 0;
            let mut any = false;
            while let Some(b) = c.peek_byte() {
                let d = if hex {
                    (b as char).to_digit(16)
                } else {
                    (b as char).to_digit(10)
                };
                let Some(d) = d else { break };
                any = true;
                value = value
                    .checked_mul(if hex { 16 } else { 10 })
                    .and_then(|v| v.checked_add(d))
                    .ok_or_else(|| self.fail(at, "character reference out of range"))?;
                c.i += 1;
            }
            if !any || !c.eat(";") {
                return Err(self.fail(digits_at, "malformed character reference"));
            }
            return match char::from_u32(value).filter(|&ch| is_xml_char(ch)) {
                Some(ch) => Ok(Ref::Char(ch)),
                None => Err(self.fail(
                    at,
                    format!("character reference &#{value}; is not a legal XML character"),
                )),
            };
        }
        let Some(name) = c.name() else {
            return Err(self.fail(
                at,
                "'&' must start a reference (write &amp; for a literal '&')",
            ));
        };
        if !c.eat(";") {
            return Err(self.fail(c.i, format!("reference &{name} must end with ';'")));
        }
        Ok(Ref::Named(name))
    }

    /// Resolve the general entity `name` referenced at `at`. `in_attribute`
    /// applies the attribute-value constraints; `active` are the entities
    /// being expanded inside an attribute value.
    fn resolve_general(
        &mut self,
        name: &str,
        at: usize,
        in_attribute: bool,
        active: &[Rc<str>],
    ) -> R<Expansion> {
        if let Some(chars) = predefined(name) {
            return Ok(Expansion::Chars(chars));
        }
        let entity = match self.dtd.general.get(name) {
            Some(e) => e.clone(),
            None => {
                if self.html_entities
                    && let Some(chars) = html_named_reference(name)
                {
                    self.charge(chars.len(), at)?;
                    return Ok(Expansion::Chars(chars));
                }
                if self.undeclared_entity_is_fatal() {
                    return Err(self.fail(at, format!("undefined entity &{name};")));
                }
                tracing::debug!(entity = name, "undeclared entity skipped");
                return Ok(Expansion::Skip);
            }
        };
        match entity {
            EntityValue::Unparsed => {
                Err(self.fail(at, format!("reference to the unparsed entity &{name};")))
            }
            EntityValue::External => {
                if in_attribute {
                    return Err(self.fail(
                        at,
                        format!("reference to the external entity &{name}; in an attribute value"),
                    ));
                }
                tracing::debug!(entity = name, "external entity not loaded");
                Ok(Expansion::Skip)
            }
            EntityValue::Internal(text) => {
                let recursive = active.iter().any(|a| &**a == name)
                    || self.frames.iter().any(|f| {
                        f.entity
                            .as_ref()
                            .is_some_and(|e| !e.parameter && &*e.name == name)
                    });
                if recursive {
                    return Err(self.fail(at, format!("recursive reference to entity &{name};")));
                }
                if self.frames.len() + active.len() >= MAX_ENTITY_NESTING {
                    return Err(self.fail(at, "entity references nested too deeply"));
                }
                if in_attribute && text.contains('<') {
                    return Err(self.fail(
                        at,
                        format!(
                            "entity &{name}; contains '<' and is referenced in an attribute value"
                        ),
                    ));
                }
                self.charge(text.len(), at)?;
                Ok(Expansion::Text(Rc::from(name), text))
            }
        }
    }

    /// A reference in content.
    fn content_reference(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        match self.reference(c)? {
            Ref::Char(ch) => self.text.push(ch),
            Ref::Named(name) => match self.resolve_general(name, at, false, &[])? {
                Expansion::Chars(s) => self.text.push_str(s),
                Expansion::Skip => {}
                Expansion::Text(name, text) => {
                    self.frames.push(Frame {
                        text,
                        pos: 0,
                        entity: Some(EntityRef {
                            parameter: false,
                            name,
                        }),
                        open_at_start: self.open.len(),
                        cond_depth: 0,
                    });
                }
            },
        }
        Ok(())
    }

    /// Production \[10\] `AttValue` with attribute-value normalization
    /// (§3.3.3) for CDATA attributes, appended to `out`.
    pub fn att_value(&mut self, c: &mut Cur<'_>, out: &mut String) -> R<()> {
        let Some(q) = c.peek_byte().filter(|&b| b == b'"' || b == b'\'') else {
            return Err(self.fail(c.i, "attribute value must be quoted"));
        };
        c.i += 1;
        loop {
            let rest = c.rest();
            let Some(n) = rest
                .as_bytes()
                .iter()
                .position(|&b| b == q || matches!(b, b'<' | b'&' | b'\t' | b'\n' | b'\r'))
            else {
                return Err(self.fail(c.s.len(), "unexpected end of input in an attribute value"));
            };
            let run = rest.get(..n).unwrap_or("");
            if let Some(bad) = first_invalid_char(run) {
                return Err(self.fail(c.i + bad, "invalid character in an attribute value"));
            }
            out.push_str(run);
            c.i += n;
            match c.peek_byte() {
                Some(b) if b == q => {
                    c.i += 1;
                    return Ok(());
                }
                Some(b'<') => {
                    return Err(self.fail(c.i, "'<' is not allowed in attribute values"));
                }
                Some(b'&') => {
                    let at = c.i;
                    match self.reference(c)? {
                        Ref::Char(ch) => out.push(ch),
                        Ref::Named(name) => self.expand_in_attribute(name, at, out)?,
                    }
                }
                _ => {
                    out.push(' ');
                    c.i += 1;
                }
            }
        }
    }

    /// Step 3 of §3.3.3 for an entity reference: normalize its replacement
    /// text recursively (an explicit stack, not recursion).
    fn expand_in_attribute(&mut self, name: &str, at: usize, out: &mut String) -> R<()> {
        let mut active: Vec<Rc<str>> = Vec::new();
        let mut stack: Vec<(Rc<str>, usize)> = Vec::new();
        match self.resolve_general(name, at, true, &active)? {
            Expansion::Chars(s) => push_normalized(out, s),
            Expansion::Skip => {}
            Expansion::Text(n, text) => {
                active.push(n);
                stack.push((text, 0));
            }
        }
        while let Some((text, pos)) = stack.last().cloned() {
            let mut c = Cur::new(&text, pos);
            let rest = c.rest();
            if rest.is_empty() {
                stack.pop();
                active.pop();
                continue;
            }
            let n = rest.find('&').unwrap_or(rest.len());
            push_normalized(out, rest.get(..n).unwrap_or(""));
            c.i += n;
            if !c.eof() {
                match self
                    .reference(&mut c)
                    .map_err(|f| self.fail(at, f.message))?
                {
                    Ref::Char(ch) => out.push(ch),
                    Ref::Named(inner) => {
                        let expansion = self.resolve_general(inner, at, true, &active)?;
                        if let Some(top) = stack.last_mut() {
                            top.1 = c.i;
                        }
                        match expansion {
                            Expansion::Chars(s) => push_normalized(out, s),
                            Expansion::Skip => {}
                            Expansion::Text(n, t) => {
                                active.push(n);
                                stack.push((t, 0));
                            }
                        }
                        continue;
                    }
                }
            }
            if let Some(top) = stack.last_mut() {
                top.1 = c.i;
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Elements
    // ------------------------------------------------------------------

    fn insertion_parent(&self) -> NodeId {
        self.open
            .last()
            .map_or_else(|| self.doc.root(), |o| o.children_to)
    }

    /// Insert pending character data.
    pub fn flush_text(&mut self) {
        if self.text.is_empty() {
            return;
        }
        let parent = self.insertion_parent();
        let _ = self.doc.append_text(parent, &self.text);
        self.text.clear();
    }

    fn append(&mut self, node: NodeId) {
        let parent = self.insertion_parent();
        let _ = self.doc.append_child(parent, node);
    }

    /// Production \[40\] `STag` / \[44\] `EmptyElemTag`.
    fn start_tag(&mut self, c: &mut Cur<'_>) -> R<()> {
        let tag_at = c.i;
        c.i += 1;
        let Some(name) = c.name() else {
            return Err(self.fail(c.i, "invalid element name"));
        };
        let mut attrs: Vec<(String, String)> = Vec::new();
        let empty = loop {
            let had_space = c.skip_s();
            match c.peek_byte() {
                Some(b'>') => {
                    c.i += 1;
                    break false;
                }
                Some(b'/') => {
                    if !c.eat("/>") {
                        return Err(self.fail(c.i, "'>' expected after '/' in a tag"));
                    }
                    break true;
                }
                None => {
                    return Err(self.fail(
                        c.i,
                        format!("unexpected end of input in the start tag <{name}>"),
                    ));
                }
                _ => {
                    let at = c.i;
                    let Some(attr) = c.name() else {
                        return Err(self.fail(at, format!("invalid attribute name in <{name}>")));
                    };
                    if !had_space {
                        return Err(self.fail(at, "white space is required between attributes"));
                    }
                    c.skip_s();
                    if !c.eat("=") {
                        return Err(self.fail(c.i, format!("'=' expected after attribute {attr}")));
                    }
                    c.skip_s();
                    let mut value = String::new();
                    self.att_value(c, &mut value)?;
                    attrs.push((attr.to_string(), value));
                }
            }
        };
        self.element_start(name, attrs, empty, tag_at)
    }

    fn element_start(
        &mut self,
        raw_name: &str,
        mut attrs: Vec<(String, String)>,
        empty: bool,
        at: usize,
    ) -> R<()> {
        // WFC: Unique Att Spec.
        if let Some(dup) = first_duplicate(&attrs, |a| a.0.as_str()) {
            return Err(self.fail(at, format!("duplicate attribute {dup} in <{raw_name}>")));
        }
        // §3.3: declared types (normalization) and defaults. Linear in
        // the declarations plus the attributes (an index for long lists),
        // and the declarations are charged to the expansion budget so many
        // elements of a type with many declarations cannot multiply.
        let mut defaults: Vec<(String, String)> = Vec::new();
        let declared = self.dtd.attlists.get(raw_name).map_or(0, Vec::len);
        if declared > 0 {
            self.charge(declared, at)?;
        }
        if let Some(decls) = self.dtd.attlists.get(raw_name) {
            let index: Option<HashMap<&str, usize>> =
                (attrs.len() > PAIRWISE_UNIQUE_LIMIT).then(|| {
                    attrs
                        .iter()
                        .enumerate()
                        .map(|(i, a)| (a.0.as_str(), i))
                        .collect()
                });
            let mut collapse: Vec<usize> = Vec::new();
            for d in decls {
                let found = match &index {
                    Some(index) => index.get(&*d.name).copied(),
                    None => attrs.iter().position(|a| *a.0 == *d.name),
                };
                match found {
                    Some(i) if !d.cdata => collapse.push(i),
                    Some(_) => {}
                    None => {
                        if let Some(v) = &d.default {
                            defaults.push((d.name.to_string(), v.to_string()));
                        }
                    }
                }
            }
            drop(index);
            for i in collapse {
                if let Some(a) = attrs.get_mut(i) {
                    a.1 = collapse_spaces(&a.1);
                }
            }
        }
        for (n, v) in &defaults {
            self.charge(n.len() + v.len(), at)?;
        }
        attrs.extend(defaults);
        // Namespaces in XML §3: declarations first.
        let mark = self.ns.mark();
        let result = self.bind_and_create(raw_name, attrs, at);
        let element = match result {
            Ok(e) => e,
            Err(e) => {
                self.ns.pop_to(mark);
                return Err(e);
            }
        };
        if self.phase == Phase::Prolog {
            self.phase = Phase::Content;
        }
        self.flush_text();
        let parent = self.insertion_parent();
        let _ = self.doc.append_child(parent, element);
        if empty {
            self.ns.pop_to(mark);
            if self.open.is_empty() {
                self.phase = Phase::Epilog;
            }
            return Ok(());
        }
        let parent_nested = self.open.last().is_none_or(|o| o.nested);
        let depth = self.dom_depth();
        let nested = parent_nested && depth < MAX_DOM_DEPTH;
        let children_to = if nested {
            self.doc.template_contents(element).unwrap_or(element)
        } else {
            parent
        };
        let name = self.atom(raw_name);
        self.open.push(Open {
            name,
            ns_mark: mark,
            children_to,
            nested,
        });
        Ok(())
    }

    /// Number of open elements represented as DOM ancestors.
    fn dom_depth(&self) -> usize {
        // Nested elements always form a prefix of the stack.
        self.open.partition_point(|o| o.nested)
    }

    /// Apply the namespace declarations among `attrs`, resolve the element
    /// and attribute names, and create the element.
    fn bind_and_create(
        &mut self,
        raw_name: &str,
        attrs: Vec<(String, String)>,
        at: usize,
    ) -> R<NodeId> {
        for (name, value) in &attrs {
            let prefix = if name == "xmlns" {
                None
            } else if let Some(p) = name.strip_prefix("xmlns:") {
                Some(p)
            } else {
                continue;
            };
            match prefix {
                None => {
                    if value == Namespace::XML_URL || value == Namespace::XMLNS_URL {
                        return Err(
                            self.fail(at, format!("the default namespace cannot be {value}"))
                        );
                    }
                    self.ns.bind(None, Namespace::from_url(value));
                }
                Some(p) => {
                    if !is_ncname(p) {
                        return Err(self.fail(at, format!("invalid namespace prefix '{p}'")));
                    }
                    if p == "xmlns" {
                        return Err(self.fail(at, "the prefix 'xmlns' must not be declared"));
                    }
                    if p == "xml" {
                        if value != Namespace::XML_URL {
                            return Err(self.fail(
                                at,
                                "the prefix 'xml' cannot be bound to another namespace",
                            ));
                        }
                        continue;
                    }
                    if value == Namespace::XML_URL || value == Namespace::XMLNS_URL {
                        return Err(
                            self.fail(at, format!("the prefix '{p}' cannot be bound to {value}"))
                        );
                    }
                    if value.is_empty() {
                        return Err(self.fail(
                            at,
                            format!("namespace prefixes cannot be undeclared in XML 1.0 (xmlns:{p}=\"\")"),
                        ));
                    }
                    let pa = self.atom(p);
                    self.ns.bind(Some(pa), Namespace::from_url(value));
                }
            }
        }
        let qname = self.element_name(raw_name, at)?;
        let mut dom_attrs = Vec::with_capacity(attrs.len());
        for (name, value) in attrs {
            let qn = self.attribute_name(&name, at)?;
            dom_attrs.push(Attribute::new(qn, value));
        }
        // NSC: Attributes Unique (expanded names).
        if dom_attrs.len() > 1
            && let Some(dup) =
                first_duplicate(&dom_attrs, |a| (a.name.ns.clone(), a.name.local.clone()))
        {
            return Err(self.fail(
                at,
                format!(
                    "duplicate attribute {{{}}}{} in <{raw_name}>",
                    dup.0.url(),
                    dup.1
                ),
            ));
        }
        Ok(self.doc.create_element(qname, dom_attrs))
    }

    fn element_name(&mut self, raw: &str, at: usize) -> R<QualName> {
        let Some((prefix, local)) = split_qname(raw) else {
            return Err(self.fail(at, format!("element name {raw} is not a qualified name")));
        };
        let local = self.atom(local);
        match prefix {
            None => {
                let ns = self.ns.lookup(&None).cloned().unwrap_or(Namespace::None);
                Ok(QualName::new(None, ns, local))
            }
            Some("xmlns") => Err(self.fail(at, "element names cannot have the prefix 'xmlns'")),
            Some(p) => {
                let pa = Some(self.atom(p));
                let Some(ns) = self.ns.lookup(&pa).cloned() else {
                    return Err(self.fail(at, format!("namespace prefix {p} is not declared")));
                };
                Ok(QualName::new(pa, ns, local))
            }
        }
    }

    fn attribute_name(&mut self, raw: &str, at: usize) -> R<QualName> {
        if raw == "xmlns" {
            return Ok(QualName::new(None, Namespace::Xmlns, self.atom(raw)));
        }
        let Some((prefix, local)) = split_qname(raw) else {
            return Err(self.fail(at, format!("attribute name {raw} is not a qualified name")));
        };
        let local = self.atom(local);
        match prefix {
            None => Ok(QualName::new(None, Namespace::None, local)),
            Some("xmlns") => Ok(QualName::new(
                Some(self.atom("xmlns")),
                Namespace::Xmlns,
                local,
            )),
            Some(p) => {
                let pa = Some(self.atom(p));
                let Some(ns) = self.ns.lookup(&pa).cloned() else {
                    return Err(self.fail(at, format!("namespace prefix {p} is not declared")));
                };
                Ok(QualName::new(pa, ns, local))
            }
        }
    }

    /// Production \[42\] `ETag`.
    fn end_tag(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        c.i += 2;
        let Some(name) = c.name() else {
            return Err(self.fail(c.i, "invalid end tag"));
        };
        c.skip_s();
        if !c.eat(">") {
            return Err(self.fail(c.i, format!("'>' expected to end </{name}>")));
        }
        let in_entity_start = self.frames.last().map_or(0, |f| f.open_at_start);
        if self.frames.len() > 1 && self.open.len() <= in_entity_start {
            return Err(self.fail(
                at,
                format!("end tag </{name}> closes an element started outside the entity"),
            ));
        }
        let Some(top) = self.open.last() else {
            return Err(self.fail(at, format!("unexpected end tag </{name}>")));
        };
        if top.name.as_str() != name {
            return Err(self.fail(
                at,
                format!(
                    "mismatched end tag: expected </{}>, found </{name}>",
                    top.name
                ),
            ));
        }
        self.flush_text();
        if let Some(o) = self.open.pop() {
            self.ns.pop_to(o.ns_mark);
        }
        if self.open.is_empty() {
            self.phase = Phase::Epilog;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Comments, processing instructions, CDATA (§2.5–§2.7)
    // ------------------------------------------------------------------

    /// Production \[15\] `Comment`; returns its text.
    pub fn comment_text<'t>(&self, c: &mut Cur<'t>) -> R<&'t str> {
        let at = c.i;
        c.i += 4;
        let rest = c.rest();
        let Some(dashes) = rest.find("--") else {
            return Err(self.fail(at, "unterminated comment"));
        };
        if rest.as_bytes().get(dashes + 2) != Some(&b'>') {
            return Err(self.fail(c.i + dashes, "'--' is not allowed inside a comment"));
        }
        let body = rest.get(..dashes).unwrap_or("");
        if let Some(bad) = first_invalid_char(body) {
            return Err(self.fail(c.i + bad, "invalid character in a comment"));
        }
        c.i += dashes + 3;
        Ok(body)
    }

    fn comment(&mut self, c: &mut Cur<'_>) -> R<()> {
        let body = self.comment_text(c)?;
        self.flush_text();
        let node = self.doc.create_comment(body);
        self.append(node);
        Ok(())
    }

    /// Production \[16\] `PI`; returns `(target, data)`.
    pub fn pi_parts<'t>(&self, c: &mut Cur<'t>) -> R<(&'t str, &'t str)> {
        let at = c.i;
        c.i += 2;
        let Some(target) = c.name() else {
            return Err(self.fail(c.i, "invalid processing instruction target"));
        };
        if target.eq_ignore_ascii_case("xml") {
            let msg = if target == "xml" {
                "the XML declaration is only allowed at the start of the document"
            } else {
                "processing instruction targets matching 'xml' are reserved"
            };
            return Err(self.fail(at, msg));
        }
        if target.contains(':') {
            return Err(self.fail(at, "processing instruction targets cannot contain ':'"));
        }
        if c.eat("?>") {
            return Ok((target, ""));
        }
        if !c.skip_s() {
            return Err(self.fail(
                c.i,
                "white space expected after the processing instruction target",
            ));
        }
        let data_at = c.i;
        let Some(data) = c.until("?>") else {
            return Err(self.fail(at, "unterminated processing instruction"));
        };
        if let Some(bad) = first_invalid_char(data) {
            return Err(self.fail(
                data_at + bad,
                "invalid character in a processing instruction",
            ));
        }
        Ok((target, data))
    }

    fn processing_instruction(&mut self, c: &mut Cur<'_>) -> R<()> {
        let (target, data) = self.pi_parts(c)?;
        self.flush_text();
        let node = self.doc.create_processing_instruction(target, data);
        self.append(node);
        Ok(())
    }

    /// Production \[18\] `CDSect`: character data.
    fn cdata(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        c.i += 9;
        let body_at = c.i;
        let Some(body) = c.until("]]>") else {
            return Err(self.fail(at, "unterminated CDATA section"));
        };
        if let Some(bad) = first_invalid_char(body) {
            return Err(self.fail(body_at + bad, "invalid character in a CDATA section"));
        }
        self.text.push_str(body);
        Ok(())
    }

    // ------------------------------------------------------------------
    // Document type declaration (§2.8)
    // ------------------------------------------------------------------

    fn doctype(&mut self, c: &mut Cur<'_>) -> R<()> {
        c.i += 9;
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after <!DOCTYPE"));
        }
        let Some(name) = c.name() else {
            return Err(self.fail(c.i, "invalid DOCTYPE name"));
        };
        let mut had_space = c.skip_s();
        let mut public_id = "";
        let mut system_id = "";
        if c.starts_with("SYSTEM") || c.starts_with("PUBLIC") {
            if !had_space {
                return Err(self.fail(c.i, "white space expected before the external identifier"));
            }
            let (p, s) = self.external_id(c, false)?;
            public_id = p;
            system_id = s.unwrap_or("");
            self.has_external_subset = true;
            had_space = c.skip_s();
        }
        let _ = had_space;
        let normalized_public = public_id
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if XHTML_PUBLIC_IDS.contains(&normalized_public.as_str()) {
            self.html_entities = true;
        }
        if c.eat("[") {
            if let Some(f) = self.frames.first_mut() {
                f.pos = c.i;
            }
            self.internal_subset()?;
            c.i = self.frames.first().map_or(c.i, |f| f.pos);
            c.skip_s();
        }
        if !c.eat(">") {
            return Err(self.fail(c.i, "'>' expected to end the DOCTYPE"));
        }
        let node = self.doc.create_doctype(name, public_id, system_id);
        self.append(node);
        Ok(())
    }

    /// Production \[75\] `ExternalID` (or, with `allow_public_only`, \[83\]
    /// `PublicID` too): `(public id, system id)`.
    pub fn external_id<'t>(
        &self,
        c: &mut Cur<'t>,
        allow_public_only: bool,
    ) -> R<(&'t str, Option<&'t str>)> {
        if c.eat("SYSTEM") {
            if !c.skip_s() {
                return Err(self.fail(c.i, "white space expected after SYSTEM"));
            }
            let system = self.system_literal(c)?;
            return Ok(("", Some(system)));
        }
        if !c.eat("PUBLIC") {
            return Err(self.fail(c.i, "SYSTEM or PUBLIC expected"));
        }
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after PUBLIC"));
        }
        let public = self.pubid_literal(c)?;
        let save = c.i;
        let had_space = c.skip_s();
        if matches!(c.peek_byte(), Some(b'"' | b'\'')) {
            if !had_space {
                return Err(self.fail(c.i, "white space expected before the system literal"));
            }
            let system = self.system_literal(c)?;
            return Ok((public, Some(system)));
        }
        if allow_public_only {
            c.i = save;
            return Ok((public, None));
        }
        Err(self.fail(c.i, "system literal expected after the public identifier"))
    }

    fn quoted<'t>(&self, c: &mut Cur<'t>, what: &str) -> R<&'t str> {
        let at = c.i;
        let q = match c.peek_byte() {
            Some(b'"') => "\"",
            Some(b'\'') => "'",
            _ => return Err(self.fail(at, format!("quoted {what} expected"))),
        };
        c.i += 1;
        let body_at = c.i;
        let Some(body) = c.until(q) else {
            return Err(self.fail(at, format!("unterminated {what}")));
        };
        if let Some(bad) = first_invalid_char(body) {
            return Err(self.fail(body_at + bad, format!("invalid character in a {what}")));
        }
        Ok(body)
    }

    /// Production \[11\] `SystemLiteral`.
    fn system_literal<'t>(&self, c: &mut Cur<'t>) -> R<&'t str> {
        self.quoted(c, "system literal")
    }

    /// Production \[12\] `PubidLiteral`.
    fn pubid_literal<'t>(&self, c: &mut Cur<'t>) -> R<&'t str> {
        let at = c.i;
        let body = self.quoted(c, "public identifier")?;
        if let Some(off) = body.find(|ch| !crate::chars::is_pubid_char(ch)) {
            return Err(self.fail(at + 1 + off, "invalid character in a public identifier"));
        }
        Ok(body)
    }
}

/// HTML named character reference `name` (without `&` and `;`).
fn html_named_reference(name: &str) -> Option<&'static str> {
    let mut key = String::with_capacity(name.len() + 1);
    key.push_str(name);
    key.push(';');
    ferrite_html::tokenizer::named_character_reference(&key)
}

/// Append `s` with each white space character replaced by a space
/// (§3.3.3 step 3, for replacement text).
fn push_normalized(out: &mut String, s: &str) {
    out.extend(s.chars().map(|c| if is_space(c) { ' ' } else { c }));
}

/// §3.3.3: for attributes whose declared type is not CDATA, drop leading
/// and trailing spaces and collapse runs of spaces.
pub(crate) fn collapse_spaces(s: &str) -> String {
    s.split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first key that occurs twice (pairwise for short lists, hashed for
/// long ones: linear either way in practice).
fn first_duplicate<'a, T, K: Eq + std::hash::Hash>(
    items: &'a [T],
    key: impl Fn(&'a T) -> K,
) -> Option<K> {
    if items.len() <= PAIRWISE_UNIQUE_LIMIT {
        for (i, a) in items.iter().enumerate() {
            let ka = key(a);
            if items.iter().skip(i + 1).any(|b| key(b) == ka) {
                return Some(ka);
            }
        }
        return None;
    }
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        let k = key(item);
        if seen.contains(&k) {
            return Some(k);
        }
        seen.insert(k);
    }
    None
}
