//! XML parsing for Ferrite: XML 1.0 (Fifth Edition) with Namespaces in XML
//! 1.0, building the same arena DOM as the HTML parser, per HTML §13.4
//! ("Parsing XML documents"): the XML parser used for XHTML
//! (`application/xhtml+xml`), SVG (`image/svg+xml`) and other XML
//! documents.
//!
//! CONTRACT used by `ferrite-engine` (document creation by MIME type) and the
//! reftest harness (`.xht`/`.xhtml`/`.svg` tests). PLACEHOLDER body until
//! Milestone 3 implements it.
//!
//! Behaviour the implementation must provide:
//! - Encoding detection per XML 1.0 Appendix F (BOM, the encoding
//!   declaration, the transport charset when present, UTF-8 default),
//!   decoded with `encoding_rs`.
//! - Namespace-aware element and attribute names (`QualName` with the
//!   namespace from in-scope `xmlns` declarations); no case folding.
//! - The five predefined entities and character references; for documents
//!   whose doctype public identifier is one of the XHTML identifiers listed
//!   in HTML §13.4, the HTML named character references (as browsers do);
//!   internal-subset general entities with expansion limits (no external
//!   entity loading, no billion-laughs amplification).
//! - CDATA sections, comments, processing instructions (`<?xml-stylesheet?>`
//!   is kept as a ProcessingInstruction node), the doctype node.
//! - Well-formedness errors stop parsing (XML 1.0 §1.2): the result keeps
//!   the nodes built so far and reports the error; the engine decides how to
//!   present it (browsers show an error page or the partial document with an
//!   error banner).
//! - The resulting `Document` has `kind == DocumentKind::Xml` and no quirks
//!   mode.
//! - Bounded depth and size: never panic or overflow the stack on hostile
//!   input.

use ferrite_dom::{Document, DocumentKind};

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
///
/// PLACEHOLDER: returns an empty XML document.
pub fn parse_xml_document(_bytes: &[u8], _options: &XmlParseOptions) -> XmlParseResult {
    let mut document = Document::new();
    document.kind = DocumentKind::Xml;
    XmlParseResult {
        document,
        error: None,
        encoding: encoding_rs::UTF_8,
    }
}
