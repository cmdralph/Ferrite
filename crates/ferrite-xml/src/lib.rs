//! XML parsing for Ferrite: XML 1.0 (Fifth Edition) with Namespaces in XML
//! 1.0, building the same arena DOM as the HTML parser, per HTML "Parsing
//! XML documents" (§14.2 of the current standard; §13.4 in older
//! numbering): the XML parser used for XHTML (`application/xhtml+xml`),
//! SVG (`image/svg+xml`) and other XML documents.
//!
//! CONTRACT used by `ferrite-engine` (document creation by MIME type) and
//! the reftest harness (`.xht`/`.xhtml`/`.svg` tests).
//!
//! Behaviour:
//! - Encoding detection per XML 1.0 Appendix F (BOM, the encoding
//!   declaration, the transport charset when present, UTF-8 default),
//!   decoded with `encoding_rs` (module `encoding`).
//! - Namespace-aware element and attribute names (`QualName` with the
//!   namespace from in-scope `xmlns` declarations); no case folding.
//! - The five predefined entities and character references; for documents
//!   whose doctype public identifier is one of the XHTML identifiers listed
//!   in HTML "Parsing XML documents" ([`XHTML_PUBLIC_IDS`]), the HTML named
//!   character references (as browsers do); internal-subset general
//!   entities with expansion limits (no external entity loading, no
//!   billion-laughs amplification). Attribute-list declarations of the
//!   internal subset supply defaults and drive attribute-value
//!   normalization (§3.3), as XML requires of non-validating processors.
//! - CDATA sections (as text: the DOM has no CDATASection nodes), comments,
//!   processing instructions (`<?xml-stylesheet?>` is kept as a
//!   ProcessingInstruction node), the doctype node.
//! - Well-formedness and namespace well-formedness errors stop parsing (XML
//!   1.0 §1.2 "fatal error"): the result keeps the nodes built so far and
//!   reports the first error with its line and column; the engine decides
//!   how to present it.
//! - The resulting `Document` has `kind == DocumentKind::Xml` and no quirks
//!   mode; children of an XHTML `template` go into its template contents.
//! - Iterative (no recursion on nesting or entity depth), linear time,
//!   memory linear in the input: see the bounds in `parser`
//!   ([`MAX_ENTITY_NESTING`], [`MAX_DOM_DEPTH`], the expansion budget).
//!
//! [`serialize_document`] / [`serialize_node`] write DOM trees back as XML;
//! a parsed document serializes to text that reparses to the same tree
//! (checked by the `xml_parser` fuzz target).
//!
//! Module map: `chars` (character classes and names), `cursor` (lexing
//! helpers), `encoding` (detection and decoding), `parser` (prolog,
//! elements, references, namespaces), `dtd` (the internal subset),
//! `serialize`, `pseudo` (`xml-stylesheet` pseudo-attributes).

mod chars;
mod cursor;
mod dtd;
mod encoding;
mod parser;
mod pseudo;
mod serialize;

use ferrite_dom::Document;

pub use parser::{
    EXPANSION_BUDGET_BASE, EXPANSION_BUDGET_FACTOR, MAX_DOM_DEPTH, MAX_ENTITY_NESTING,
    XHTML_PUBLIC_IDS,
};
pub use pseudo::parse_pseudo_attributes;
pub use serialize::{serialize_children, serialize_document, serialize_node};

/// Options for [`parse_xml_document`].
#[derive(Clone, Debug, Default)]
pub struct XmlParseOptions {
    /// Charset from the transport layer (`Content-Type`), if any.
    pub transport_charset: Option<String>,
}

/// A well-formedness error (XML 1.0 §1.2 "fatal error").
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("XML parse error at line {line}, column {column}: {message}")]
pub struct XmlError {
    /// 1-based line of the error.
    pub line: u32,
    /// 1-based column (in characters) of the error.
    pub column: u32,
    pub message: String,
}

/// Result of parsing an XML document.
#[derive(Debug)]
pub struct XmlParseResult {
    /// The document: complete, or up to the first fatal error.
    pub document: Document,
    /// The first fatal error, if the document is not well-formed.
    pub error: Option<XmlError>,
    /// The encoding the bytes were decoded with.
    pub encoding: &'static encoding_rs::Encoding,
}

/// Parse `bytes` as an XML document.
pub fn parse_xml_document(bytes: &[u8], options: &XmlParseOptions) -> XmlParseResult {
    let decoded = encoding::decode_document(bytes, options.transport_charset.as_deref());
    let encoding = decoded.encoding;
    let decode_error = decoded.error;
    let mut parser = parser::Parser::new(decoded.text, decode_error.clone());
    let error = match parser.run() {
        Ok(()) => None,
        Err(mut fail) => {
            parser.flush_text();
            // A parse error at or after an encoding error is that error.
            if let Some((at, message)) = decode_error
                && fail.offset >= at
            {
                fail = parser::Fail {
                    offset: at,
                    message,
                };
            }
            let (line, column) = line_column(&parser.document_text(), fail.offset);
            Some(XmlError {
                line,
                column,
                message: fail.message,
            })
        }
    };
    XmlParseResult {
        document: parser.doc,
        error,
        encoding,
    }
}

/// 1-based line and column (in characters) of byte `offset` of `text`.
fn line_column(text: &str, offset: usize) -> (u32, u32) {
    let mut end = offset.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let before = text.get(..end).unwrap_or("");
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let column = before.get(line_start..).unwrap_or("").chars().count() + 1;
    (
        u32::try_from(line).unwrap_or(u32::MAX),
        u32::try_from(column).unwrap_or(u32::MAX),
    )
}

#[cfg(test)]
mod tests;
