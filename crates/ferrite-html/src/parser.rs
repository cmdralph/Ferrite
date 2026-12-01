//! The HTML parser driver: ties the tokenizer (§13.2.5) to the tree builder
//! (§13.2.6), and the public `parse_*` entry points, including the HTML
//! fragment parsing algorithm (§13.4).
//!
//! Input arrives in chunks through [`Parser::feed`] (already decoded to
//! UTF-8; see [`crate::encoding`]) and [`Parser::end`]. [`Parser::run`]
//! processes as many tokens as the input allows and reports why it stopped:
//! the input is exhausted ([`ParserStatus::NeedsInput`]), parsing finished
//! ([`ParserStatus::Done`]), or a parser-inserted script's end tag was just
//! processed ([`ParserStatus::PendingScript`]). In Milestone 1 nothing
//! executes scripts; callers simply call `run` again. Script execution
//! (Milestone 4) will run the script at that point and may use
//! [`Parser::insert_input`] for `document.write`.

use ferrite_dom::{Document, NodeId};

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
    /// A parser-inserted script element's end tag was processed. The script
    /// would be prepared and run now (Milestone 4); call `run` again to
    /// continue parsing.
    PendingScript(NodeId),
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

    /// Tokenize and build until the input is exhausted, parsing finishes,
    /// or a script end tag is processed.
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
            match self.tree.process_token(doc, token, &mut self.tokenizer) {
                ProcessResult::Continue => {}
                ProcessResult::Script(script) => return ParserStatus::PendingScript(script),
                ProcessResult::Stopped => return ParserStatus::Done,
            }
        }
    }

    /// Run to completion after [`Parser::end`], ignoring pending scripts
    /// (none execute in Milestone 1). If the tokenizer ever stops producing
    /// tokens before its end-of-file token, the end of the input is
    /// processed anyway so the tree is always complete.
    pub fn finish(&mut self, doc: &mut Document) {
        self.end();
        loop {
            match self.run(doc) {
                ParserStatus::Done => return,
                ParserStatus::PendingScript(_) => {}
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
