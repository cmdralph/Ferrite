//! The HTML parser driver: ties the tokenizer (§13.2.5) to the tree builder
//! (§13.2.6), and the public `parse_*` entry points, including the HTML
//! fragment parsing algorithm (§13.4).
//!
//! Input arrives in chunks through [`Parser::feed`] (already decoded to
//! UTF-8; see [`crate::encoding`]) and [`Parser::end`];
//! [`parse_document_bytes`] does the sniffing, decoding and `<meta>`
//! encoding changes for a complete byte buffer. [`Parser::run`]
//! processes as many tokens as the input allows and reports why it stopped:
//! the input is exhausted ([`ParserStatus::NeedsInput`]), parsing finished
//! ([`ParserStatus::Done`]), or a parser-inserted script's end tag was just
//! processed ([`ParserStatus::PendingScript`]). A caller that runs no
//! scripts simply calls `run` again; the engine's script loader prepares
//! and runs the script at that point and uses [`Parser::insert_input`] for
//! `document.write`.

use encoding_rs::Encoding;
use ferrite_dom::{Document, NodeId};

use crate::encoding::{self, Confidence, EncodingChange};
use crate::tokenizer::{ParseError, Token, Tokenizer};
use crate::tree_builder::{ProcessResult, TreeBuilder};

/// Options for a parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseOptions {
    /// Whether scripting is enabled for the document (the inverse of the
    /// parser's "parser scripting disabled", §13.2.4.5). Affects `noscript`
    /// parsing. Default: `true`.
    pub scripting: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self { scripting: true }
    }
}

impl From<&ParseOptions> for ParseOptions {
    fn from(opts: &ParseOptions) -> Self {
        *opts
    }
}

/// Why [`Parser::run`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParserStatus {
    /// The end-of-file token has been processed; the tree is complete.
    Done,
    /// All fed input has been consumed and [`Parser::end`] has not been
    /// called: feed more input, then call `run` again.
    NeedsInput,
    /// A parser-inserted script element's end tag was processed. A scripting
    /// caller prepares and runs the script now (HTML §13.2.6.4.4, "an end
    /// tag whose tag name is 'script'"); call `run` again to continue
    /// parsing.
    PendingScript(NodeId),
    /// While the encoding confidence was tentative (see
    /// [`Parser::set_encoding_confidence_tentative`]), a `<meta>` declared
    /// this encoding (§13.2.6.4.4). The confidence is now certain. The
    /// caller runs "change the encoding" (§13.2.3.4,
    /// [`crate::encoding::change_the_encoding`]): on
    /// [`EncodingChange::Keep`](crate::encoding::EncodingChange::Keep) it
    /// calls `run` again; on `Switch` it discards this parse and re-parses
    /// the bytes in the new encoding with confidence certain.
    EncodingDeclared(&'static Encoding),
}

/// A streaming HTML parser for one document or fragment.
pub struct Parser {
    tokenizer: Tokenizer,
    tree: TreeBuilder,
    fragment: Option<NodeId>,
}

impl Parser {
    /// A parser for a whole document. The [`Document`] to build is passed
    /// to [`Parser::run`]; it should be empty.
    pub fn new(opts: impl Into<ParseOptions>) -> Self {
        let opts = opts.into();
        Self {
            tokenizer: Tokenizer::new(),
            tree: TreeBuilder::new(opts.scripting),
            fragment: None,
        }
    }

    /// A fragment parser (§13.4) with context element `context` in `doc`
    /// (which may be detached). The parsed nodes are created in `doc` and end
    /// up as the children of a new detached DocumentFragment, available from
    /// [`Parser::fragment`]. Pass the same `doc` to [`Parser::run`].
    pub fn new_fragment(
        doc: &mut Document,
        context: NodeId,
        opts: impl Into<ParseOptions>,
    ) -> Self {
        let opts = opts.into();
        let mut tokenizer = Tokenizer::new();
        let tree = TreeBuilder::new_fragment(doc, context, opts.scripting, &mut tokenizer);
        let fragment = tree.fragment();
        Self {
            tokenizer,
            tree,
            fragment,
        }
    }

    /// Append decoded input.
    pub fn feed(&mut self, input: &str) {
        self.tokenizer.feed(input);
    }

    /// Mark the end of the input.
    pub fn end(&mut self) {
        self.tokenizer.end();
    }

    /// Insert input at the current position, ahead of not-yet-tokenized
    /// input (`document.write`, §8.4.3).
    pub fn insert_input(&mut self, input: &str) {
        self.tokenizer.insert_input(input);
    }

    /// The bytes of consumed input that are in no node yet because what they
    /// begin has not ended: a comment, a tag, the text in a table (the
    /// "pending table character tokens", §13.2.6.4.10)… In constant time.
    /// Input without an end can make them grow without limit, unlike the
    /// text of a node (see [`Document::insert_text_before`]).
    pub fn unfinished_bytes(&self) -> usize {
        self.tokenizer
            .unfinished_bytes()
            .saturating_add(self.tree.pending_table_text_bytes())
    }

    /// The DocumentFragment receiving the nodes of a fragment parse.
    pub fn fragment(&self) -> Option<NodeId> {
        self.fragment
    }

    /// The tree construction stage (insertion mode, stack of open elements).
    pub fn tree_builder(&self) -> &TreeBuilder {
        &self.tree
    }

    /// Whether parsing has finished.
    pub fn is_done(&self) -> bool {
        self.tree.is_stopped()
    }

    /// Set whether the confidence in the input's encoding is tentative
    /// (§13.2.3.1: the encoding came from the prescan or the default). While
    /// it is, [`Parser::run`] stops with [`ParserStatus::EncodingDeclared`]
    /// at the first `<meta>` that declares an encoding. Default: not
    /// tentative, as for input that was never bytes.
    pub fn set_encoding_confidence_tentative(&mut self, tentative: bool) {
        self.tree.set_encoding_tentative(tentative);
    }

    /// Tokenize and build until the input is exhausted, parsing finishes,
    /// a script end tag is processed, or a `<meta>` declares an encoding
    /// while the confidence is tentative.
    pub fn run(&mut self, doc: &mut Document) -> ParserStatus {
        if self.tree.is_stopped() {
            return ParserStatus::Done;
        }
        loop {
            self.tokenizer
                .set_cdata_allowed(self.tree.cdata_allowed(doc));
            let Some(token) = self.tokenizer.next_token() else {
                return ParserStatus::NeedsInput;
            };
            let result = self.tree.process_token(doc, token, &mut self.tokenizer);
            if let Some(encoding) = self.tree.take_declared_encoding() {
                return ParserStatus::EncodingDeclared(encoding);
            }
            match result {
                ProcessResult::Continue => {}
                ProcessResult::Script(script) => return ParserStatus::PendingScript(script),
                ProcessResult::Stopped => return ParserStatus::Done,
            }
        }
    }

    /// Run to completion after [`Parser::end`], ignoring pending scripts
    /// (for callers that run no script). If the tokenizer ever stops producing
    /// tokens before its end-of-file token, the end of the input is
    /// processed anyway so the tree is always complete.
    pub fn finish(&mut self, doc: &mut Document) {
        self.end();
        loop {
            match self.run(doc) {
                ParserStatus::Done => return,
                // Nothing executes scripts, and the caller kept the
                // encoding by calling `finish`.
                ParserStatus::PendingScript(_) | ParserStatus::EncodingDeclared(_) => {}
                ParserStatus::NeedsInput => break,
            }
        }
        // End-of-file always stops parsing; the bound only guards against a
        // logic error looping forever.
        for _ in 0..4 {
            if self.tree.is_stopped() {
                break;
            }
            self.tree
                .process_token(doc, Token::Eof, &mut self.tokenizer);
        }
    }

    /// Take the parse errors recorded so far, tokenizer and tree builder
    /// errors merged in input order.
    pub fn take_errors(&mut self) -> Vec<ParseError> {
        let mut errors = self.tokenizer.take_errors();
        errors.extend(self.tree.take_errors());
        errors.sort_by_key(|e| (e.line, e.column));
        errors
    }
}

/// Parse a complete document from decoded input.
pub fn parse_document(input: &str, opts: &ParseOptions) -> Document {
    let mut doc = Document::new();
    let mut parser = Parser::new(opts);
    parser.feed(input);
    parser.finish(&mut doc);
    doc
}

/// Parse a complete document from its bytes (§13.2.3): run the encoding
/// sniffing algorithm with the transport layer's charset label (e.g. the
/// `charset` parameter of `Content-Type`), decode, and parse. While the
/// confidence is tentative (the encoding came from the `<meta>` prescan or
/// the default), the first `<meta>` the tree builder processes that
/// declares an encoding runs "change the encoding" (§13.2.3.4): the same
/// encoding (or one that does not apply) makes the confidence certain,
/// another one restarts the parse from the bytes in that encoding, with
/// confidence certain (step 6, re-parsing from memory; the optional
/// on-the-fly switch of step 5 would produce the same document). At most
/// one restart happens.
///
/// Returns the document and the encoding it was decoded with.
pub fn parse_document_bytes(
    bytes: &[u8],
    transport_charset: Option<&str>,
    opts: &ParseOptions,
) -> (Document, &'static Encoding) {
    let (encoding, confidence) = encoding::sniff(bytes, transport_charset);
    let tentative = confidence == Confidence::Tentative;
    match parse_bytes_in(bytes, encoding, tentative, opts) {
        Ok(parsed) => parsed,
        Err(new) => match parse_bytes_in(bytes, new, false, opts) {
            Ok(parsed) => parsed,
            // Unreachable: with confidence certain no declaration is
            // reported. Fall back to the first encoding's tree.
            Err(_) => match parse_bytes_in(bytes, encoding, false, opts) {
                Ok(parsed) => parsed,
                Err(_) => (Document::new(), encoding),
            },
        },
    }
}

/// Decode `bytes` as `encoding` (a BOM overrides it, as the Encoding
/// standard's "decode" says) and parse. `Err` carries the encoding to
/// restart with when a `<meta>` declared a different one while
/// `tentative`.
fn parse_bytes_in(
    bytes: &[u8],
    encoding: &'static Encoding,
    tentative: bool,
    opts: &ParseOptions,
) -> Result<(Document, &'static Encoding), &'static Encoding> {
    let (text, used, _had_errors) = encoding.decode(bytes);
    let mut doc = Document::new();
    let mut parser = Parser::new(opts);
    parser.set_encoding_confidence_tentative(tentative);
    parser.feed(&text);
    parser.end();
    loop {
        match parser.run(&mut doc) {
            ParserStatus::Done => return Ok((doc, used)),
            ParserStatus::PendingScript(_) => {}
            ParserStatus::EncodingDeclared(declared) => {
                match encoding::change_the_encoding(used, declared) {
                    EncodingChange::Keep => {}
                    EncodingChange::Switch(new) => return Err(new),
                }
            }
            ParserStatus::NeedsInput => {
                parser.finish(&mut doc);
                return Ok((doc, used));
            }
        }
    }
}

/// The HTML fragment parsing algorithm (§13.4) with context element
/// `context` (an element of `doc`; detached is fine). The parsed nodes are
/// created in `doc` and returned as the children of a new detached
/// DocumentFragment. The context determines the initial tokenizer state
/// (e.g. RCDATA for `textarea`), the insertion mode, the stack of template
/// insertion modes and the form element pointer; `doc`'s quirks mode is
/// honoured.
pub fn parse_fragment(
    doc: &mut Document,
    context: NodeId,
    input: &str,
    opts: &ParseOptions,
) -> NodeId {
    let mut parser = Parser::new_fragment(doc, context, opts);
    parser.feed(input);
    parser.finish(doc);
    match parser.fragment() {
        Some(fragment) => fragment,
        // Unreachable: fragment parsers always create their fragment.
        None => doc.create_fragment(),
    }
}
