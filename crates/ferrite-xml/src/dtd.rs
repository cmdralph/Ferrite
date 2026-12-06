//! The internal DTD subset (XML 1.0 §2.8 production \[28b\] `intSubset`):
//! every markup declaration is checked for well-formedness, and the ones a
//! non-validating processor must use are kept (§5.1): general and
//! parameter entity declarations (§4.2), and attribute-list declarations
//! for defaults and normalization (§3.3). Element and notation
//! declarations, comments and processing instructions in the DTD are
//! checked and dropped (the DOM does not represent them).
//!
//! No external entity is ever read (HTML "Parsing XML documents": user
//! agents must not fetch external entities other than the XHTML DTDs, whose
//! entities are built in). After a reference to a parameter entity that is
//! not read, later entity and attribute-list declarations are checked but
//! not processed, unless the document is standalone (§5.1).
//!
//! Parameter entities referenced between declarations are expanded through
//! the parser's frame stack; their replacement text may also hold
//! conditional sections (production \[31\] `extSubsetDecl`), which the
//! internal subset itself may not. Parameter entity references inside
//! markup declarations are a well-formedness error in the internal subset
//! (WFC: PEs in Internal Subset), including inside entity values.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::chars::{first_invalid_char, split_qname};
use crate::cursor::Cur;
use crate::parser::{EntityRef, Frame, MAX_ENTITY_NESTING, Parser, R, Ref, collapse_spaces};

/// Most entity and attribute declarations processed per document.
const MAX_DECLARATIONS: usize = 1 << 16;
/// Deepest nesting of parentheses in an element content model.
const MAX_GROUP_NESTING: usize = 256;

/// What a declared entity stands for.
#[derive(Clone, Debug)]
pub(crate) enum EntityValue {
    /// An internal entity's replacement text (§4.5).
    Internal(Rc<str>),
    /// An external parsed entity (never read).
    External,
    /// An unparsed entity (`NDATA`).
    Unparsed,
}

/// One attribute of an attribute-list declaration.
#[derive(Debug)]
pub(crate) struct AttDecl {
    pub name: Box<str>,
    /// Declared type CDATA (normalization stops after step 4 of §3.3.3).
    pub cdata: bool,
    /// The normalized default value, if any.
    pub default: Option<Box<str>>,
}

#[derive(Debug, Default)]
pub(crate) struct Dtd {
    pub general: HashMap<Box<str>, EntityValue>,
    pub parameter: HashMap<Box<str>, EntityValue>,
    /// Attribute declarations per element name (as written).
    pub attlists: HashMap<Box<str>, Vec<AttDecl>>,
    /// `(element, attribute)` pairs declared so far (the first binds).
    declared_attributes: HashSet<(Box<str>, Box<str>)>,
    declarations: usize,
    /// The internal subset referenced a parameter entity.
    pub has_pe_refs: bool,
    /// An unread parameter entity was referenced (module docs).
    pub skip_decls: bool,
}

/// What the subset loop does after a declaration.
enum Flow {
    Continue,
    Done,
}

fn is_predefined(name: &str) -> bool {
    matches!(name, "lt" | "gt" | "amp" | "apos" | "quot")
}

impl Parser {
    /// Parse the internal subset; the document frame is just after `[`,
    /// and is left just after the closing `]`.
    pub(crate) fn internal_subset(&mut self) -> R<()> {
        loop {
            let idx = self.frames.len().saturating_sub(1);
            let Some(frame) = self.frames.get(idx) else {
                return Ok(());
            };
            let text = frame.text.clone();
            let cond_depth = frame.cond_depth;
            let mut c = Cur::new(&text, frame.pos);
            c.skip_s();
            if c.eof() {
                if idx == 0 {
                    return Err(self.fail(
                        c.i,
                        "unexpected end of input in the DOCTYPE internal subset",
                    ));
                }
                if cond_depth > 0 {
                    return Err(self.fail(
                        c.i,
                        "conditional section not closed in its parameter entity",
                    ));
                }
                self.frames.pop();
                continue;
            }
            let result = self.subset_token(&mut c, idx);
            if let Some(f) = self.frames.get_mut(idx) {
                f.pos = c.i;
            }
            if let Flow::Done = result? {
                return Ok(());
            }
        }
    }

    fn subset_token(&mut self, c: &mut Cur<'_>, idx: usize) -> R<Flow> {
        let rest = c.rest();
        if rest.starts_with("]]>") && self.frames.get(idx).is_some_and(|f| f.cond_depth > 0) {
            c.i += 3;
            if let Some(f) = self.frames.get_mut(idx) {
                f.cond_depth -= 1;
            }
            return Ok(Flow::Continue);
        }
        if rest.starts_with(']') {
            if idx > 0 {
                return Err(self.fail(c.i, "unexpected ']' in a parameter entity"));
            }
            c.i += 1;
            return Ok(Flow::Done);
        }
        if rest.starts_with('%') {
            self.pe_reference(c)?;
        } else if rest.starts_with("<!ENTITY") {
            self.entity_decl(c)?;
        } else if rest.starts_with("<!ATTLIST") {
            self.attlist_decl(c)?;
        } else if rest.starts_with("<!ELEMENT") {
            self.element_decl(c)?;
        } else if rest.starts_with("<!NOTATION") {
            self.notation_decl(c)?;
        } else if rest.starts_with("<!--") {
            self.comment_text(c)?;
        } else if rest.starts_with("<?") {
            self.pi_parts(c)?;
        } else if rest.starts_with("<![") {
            if idx == 0 {
                return Err(self.fail(
                    c.i,
                    "conditional sections are not allowed in the internal subset",
                ));
            }
            self.conditional_section(c, idx)?;
        } else {
            return Err(self.fail(c.i, "markup declaration expected in the internal subset"));
        }
        Ok(Flow::Continue)
    }

    fn count_declaration(&mut self, at: usize) -> R<()> {
        self.dtd.declarations += 1;
        if self.dtd.declarations > MAX_DECLARATIONS {
            return Err(self.fail(at, "too many declarations in the internal subset"));
        }
        Ok(())
    }

    /// Production \[69\] `PEReference` between declarations (\[28a\]
    /// `DeclSep`).
    fn pe_reference(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        c.i += 1;
        let Some(name) = c.name() else {
            return Err(self.fail(at, "invalid parameter entity reference"));
        };
        if !c.eat(";") {
            return Err(self.fail(c.i, format!("reference %{name} must end with ';'")));
        }
        self.dtd.has_pe_refs = true;
        match self.dtd.parameter.get(name).cloned() {
            Some(EntityValue::Internal(text)) => {
                let recursive = self.frames.iter().any(|f| {
                    f.entity
                        .as_ref()
                        .is_some_and(|e| e.parameter && &*e.name == name)
                });
                if recursive {
                    return Err(self.fail(
                        at,
                        format!("recursive reference to parameter entity %{name};"),
                    ));
                }
                if self.frames.len() >= MAX_ENTITY_NESTING {
                    return Err(self.fail(at, "entity references nested too deeply"));
                }
                self.charge(text.len(), at)?;
                // Store the position after the reference before the new
                // frame becomes current.
                let idx = self.frames.len().saturating_sub(1);
                if let Some(f) = self.frames.get_mut(idx) {
                    f.pos = c.i;
                }
                self.frames.push(Frame {
                    text,
                    pos: 0,
                    entity: Some(EntityRef {
                        parameter: true,
                        name: Rc::from(name),
                    }),
                    open_at_start: 0,
                    cond_depth: 0,
                });
            }
            Some(_) => {
                if !self.standalone {
                    self.dtd.skip_decls = true;
                }
            }
            None => {
                if self.standalone {
                    return Err(self.fail(at, format!("undefined parameter entity %{name};")));
                }
                self.dtd.skip_decls = true;
            }
        }
        Ok(())
    }

    /// Productions \[70\]–\[76\] `EntityDecl`.
    fn entity_decl(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        c.i += 8;
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after <!ENTITY"));
        }
        let parameter = c.eat("%");
        if parameter && !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after '%'"));
        }
        let Some(name) = c.name() else {
            return Err(self.fail(c.i, "invalid entity name"));
        };
        if name.contains(':') {
            return Err(self.fail(at, format!("entity names cannot contain ':' ({name})")));
        }
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after the entity name"));
        }
        let value = if matches!(c.peek_byte(), Some(b'"' | b'\'')) {
            EntityValue::Internal(Rc::from(self.entity_value(c)?))
        } else {
            self.external_id(c, false)?;
            let had_space = c.skip_s();
            if c.starts_with("NDATA") {
                if parameter {
                    return Err(self.fail(c.i, "parameter entities cannot be unparsed (NDATA)"));
                }
                if !had_space {
                    return Err(self.fail(c.i, "white space expected before NDATA"));
                }
                c.i += 5;
                if !c.skip_s() || c.name().is_none() {
                    return Err(self.fail(c.i, "notation name expected after NDATA"));
                }
                EntityValue::Unparsed
            } else {
                EntityValue::External
            }
        };
        c.skip_s();
        if !c.eat(">") {
            return Err(self.fail(c.i, "'>' expected to end the entity declaration"));
        }
        if self.dtd.skip_decls || (!parameter && is_predefined(name)) {
            return Ok(());
        }
        self.count_declaration(at)?;
        let table = if parameter {
            &mut self.dtd.parameter
        } else {
            &mut self.dtd.general
        };
        // §4.2: the first declaration is binding.
        table.entry(name.into()).or_insert(value);
        Ok(())
    }

    /// Production \[9\] `EntityValue` → the replacement text (§4.5):
    /// character references expanded, general entity references bypassed.
    fn entity_value(&mut self, c: &mut Cur<'_>) -> R<String> {
        let Some(q) = c.peek_byte().filter(|&b| b == b'"' || b == b'\'') else {
            return Err(self.fail(c.i, "quoted entity value expected"));
        };
        let start = c.i;
        c.i += 1;
        let mut out = String::new();
        loop {
            let rest = c.rest();
            let Some(n) = rest
                .as_bytes()
                .iter()
                .position(|&b| b == q || b == b'%' || b == b'&')
            else {
                return Err(self.fail(start, "unterminated entity value"));
            };
            let run = rest.get(..n).unwrap_or("");
            if let Some(bad) = first_invalid_char(run) {
                return Err(self.fail(c.i + bad, "invalid character in an entity value"));
            }
            out.push_str(run);
            c.i += n;
            match c.peek_byte() {
                Some(b'%') => {
                    return Err(self.fail(
                        c.i,
                        "parameter entity references are not allowed inside declarations in the internal subset",
                    ));
                }
                Some(b'&') => match self.reference(c)? {
                    Ref::Char(ch) => out.push(ch),
                    Ref::Named(name) => {
                        out.push('&');
                        out.push_str(name);
                        out.push(';');
                    }
                },
                _ => {
                    c.i += 1;
                    return Ok(out);
                }
            }
        }
    }

    /// Productions \[52\]–\[60\] `AttlistDecl`.
    fn attlist_decl(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        c.i += 9;
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after <!ATTLIST"));
        }
        let Some(element) = c.name() else {
            return Err(self.fail(c.i, "invalid element name in an attribute-list declaration"));
        };
        if split_qname(element).is_none() {
            return Err(self.fail(
                at,
                format!("element name {element} is not a qualified name"),
            ));
        }
        loop {
            let had_space = c.skip_s();
            if c.eat(">") {
                return Ok(());
            }
            if !had_space {
                return Err(self.fail(
                    c.i,
                    "white space expected in the attribute-list declaration",
                ));
            }
            let Some(attr) = c.name() else {
                return Err(self.fail(
                    c.i,
                    "attribute name expected in the attribute-list declaration",
                ));
            };
            if split_qname(attr).is_none() {
                return Err(self.fail(at, format!("attribute name {attr} is not a qualified name")));
            }
            if !c.skip_s() {
                return Err(self.fail(c.i, "white space expected after the attribute name"));
            }
            let cdata = self.att_type(c)?;
            if !c.skip_s() {
                return Err(self.fail(c.i, "white space expected before the default declaration"));
            }
            let default = if c.eat("#REQUIRED") || c.eat("#IMPLIED") {
                None
            } else {
                if c.eat("#FIXED") && !c.skip_s() {
                    return Err(self.fail(c.i, "white space expected after #FIXED"));
                }
                let mut value = String::new();
                self.att_value(c, &mut value)?;
                Some(value)
            };
            if self.dtd.skip_decls {
                continue;
            }
            self.count_declaration(at)?;
            // §3.3: the first declaration of an attribute is binding.
            if self
                .dtd
                .declared_attributes
                .insert((element.into(), attr.into()))
            {
                let list = self.dtd.attlists.entry(element.into()).or_default();
                let default = default.map(|v| {
                    if cdata {
                        v.into_boxed_str()
                    } else {
                        collapse_spaces(&v).into_boxed_str()
                    }
                });
                list.push(AttDecl {
                    name: attr.into(),
                    cdata,
                    default,
                });
            }
        }
    }

    /// Production \[54\] `AttType`; whether it is `CDATA`.
    fn att_type(&self, c: &mut Cur<'_>) -> R<bool> {
        if c.eat("(") {
            self.token_group(c, true)?;
            return Ok(false);
        }
        let at = c.i;
        let Some(word) = c.name() else {
            return Err(self.fail(at, "attribute type expected"));
        };
        match word {
            "CDATA" => Ok(true),
            "ID" | "IDREF" | "IDREFS" | "ENTITY" | "ENTITIES" | "NMTOKEN" | "NMTOKENS" => Ok(false),
            "NOTATION" => {
                if !c.skip_s() || !c.eat("(") {
                    return Err(self.fail(c.i, "'(' expected after NOTATION"));
                }
                self.token_group(c, false)?;
                Ok(false)
            }
            _ => Err(self.fail(at, format!("unknown attribute type {word}"))),
        }
    }

    /// The `( a | b | … )` list of an enumerated type (after `(`): names,
    /// or name tokens with `nmtokens`.
    fn token_group(&self, c: &mut Cur<'_>, nmtokens: bool) -> R<()> {
        loop {
            c.skip_s();
            let ok = if nmtokens {
                c.nmtoken().is_some()
            } else {
                c.name().is_some()
            };
            if !ok {
                return Err(self.fail(c.i, "name expected in an enumerated attribute type"));
            }
            c.skip_s();
            if c.eat(")") {
                return Ok(());
            }
            if !c.eat("|") {
                return Err(self.fail(c.i, "'|' or ')' expected in an enumerated attribute type"));
            }
        }
    }

    /// Productions \[45\]–\[51\] `elementdecl`.
    fn element_decl(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        c.i += 9;
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after <!ELEMENT"));
        }
        let Some(name) = c.name() else {
            return Err(self.fail(c.i, "invalid element name in an element declaration"));
        };
        if split_qname(name).is_none() {
            return Err(self.fail(at, format!("element name {name} is not a qualified name")));
        }
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after the element name"));
        }
        if !(c.eat("EMPTY") || c.eat("ANY")) {
            if !c.eat("(") {
                return Err(self.fail(c.i, "content specification expected"));
            }
            self.content_model(c)?;
        }
        c.skip_s();
        if !c.eat(">") {
            return Err(self.fail(c.i, "'>' expected to end the element declaration"));
        }
        Ok(())
    }

    /// A content model after its first `(`: \[51\] `Mixed` or \[47\]
    /// `children` (iterative over nested groups).
    fn content_model(&self, c: &mut Cur<'_>) -> R<()> {
        c.skip_s();
        if c.eat("#PCDATA") {
            let mut names = 0usize;
            loop {
                c.skip_s();
                if c.eat(")") {
                    if names > 0 && !c.eat("*") {
                        return Err(self.fail(
                            c.i,
                            "'*' required after a mixed content model with element names",
                        ));
                    }
                    if names == 0 {
                        c.eat("*");
                    }
                    return Ok(());
                }
                if !c.eat("|") {
                    return Err(self.fail(c.i, "'|' or ')' expected in a mixed content model"));
                }
                c.skip_s();
                if c.name().is_none() {
                    return Err(self.fail(c.i, "element name expected in a mixed content model"));
                }
                names += 1;
            }
        }
        // The separator (',' or '|') of each open group.
        let mut groups: Vec<Option<u8>> = vec![None];
        loop {
            c.skip_s();
            if c.eat("(") {
                if groups.len() >= MAX_GROUP_NESTING {
                    return Err(self.fail(c.i, "content model nested too deeply"));
                }
                groups.push(None);
                continue;
            }
            if c.name().is_none() {
                return Err(self.fail(c.i, "element name or '(' expected in a content model"));
            }
            occurrence(c);
            loop {
                c.skip_s();
                if c.eat(")") {
                    groups.pop();
                    occurrence(c);
                    if groups.is_empty() {
                        return Ok(());
                    }
                    continue;
                }
                let Some(sep) = c.peek_byte().filter(|&b| b == b',' || b == b'|') else {
                    return Err(self.fail(c.i, "',', '|' or ')' expected in a content model"));
                };
                c.i += 1;
                match groups.last_mut() {
                    Some(slot @ None) => *slot = Some(sep),
                    Some(Some(prev)) if *prev != sep => {
                        return Err(self.fail(
                            c.i,
                            "',' and '|' cannot be mixed in one content model group",
                        ));
                    }
                    _ => {}
                }
                break;
            }
        }
    }

    /// Production \[82\] `NotationDecl`.
    fn notation_decl(&mut self, c: &mut Cur<'_>) -> R<()> {
        let at = c.i;
        c.i += 10;
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after <!NOTATION"));
        }
        let Some(name) = c.name() else {
            return Err(self.fail(c.i, "invalid notation name"));
        };
        if name.contains(':') {
            return Err(self.fail(at, format!("notation names cannot contain ':' ({name})")));
        }
        if !c.skip_s() {
            return Err(self.fail(c.i, "white space expected after the notation name"));
        }
        self.external_id(c, true)?;
        c.skip_s();
        if !c.eat(">") {
            return Err(self.fail(c.i, "'>' expected to end the notation declaration"));
        }
        Ok(())
    }

    /// Productions \[61\]–\[65\] `conditionalSect`, in a parameter entity.
    fn conditional_section(&mut self, c: &mut Cur<'_>, idx: usize) -> R<()> {
        let at = c.i;
        c.i += 3;
        c.skip_s();
        let include = if c.eat("INCLUDE") {
            true
        } else if c.eat("IGNORE") {
            false
        } else {
            return Err(self.fail(c.i, "INCLUDE or IGNORE expected in a conditional section"));
        };
        c.skip_s();
        if !c.eat("[") {
            return Err(self.fail(c.i, "'[' expected in a conditional section"));
        }
        if include {
            if let Some(f) = self.frames.get_mut(idx) {
                f.cond_depth += 1;
            }
            return Ok(());
        }
        // [63]–[65]: skip the ignored text, honouring nested sections, in
        // one forward scan.
        let mut depth = 1usize;
        let bytes = c.s.as_bytes();
        let start = c.i;
        let mut i = c.i;
        while depth > 0 {
            let Some(b) = bytes.get(i) else {
                return Err(self.fail(at, "unterminated IGNORE section"));
            };
            if *b == b'<' && bytes.get(i + 1..i + 3) == Some(b"![") {
                depth += 1;
                i += 3;
            } else if *b == b']' && bytes.get(i + 1..i + 3) == Some(b"]>") {
                depth -= 1;
                i += 3;
            } else {
                i += 1;
            }
        }
        if let Some(bad) = c.s.get(start..i).and_then(first_invalid_char) {
            return Err(self.fail(start + bad, "invalid character in an IGNORE section"));
        }
        c.i = i;
        Ok(())
    }
}

/// An optional `?`, `*` or `+` after a content particle.
fn occurrence(c: &mut Cur<'_>) {
    let _ = c.eat("?") || c.eat("*") || c.eat("+");
}
