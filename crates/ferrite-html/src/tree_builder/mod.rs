//! HTML tree construction (WHATWG HTML §13.2.6) and fragment-parser
//! initialization (§13.4).
//!
//! [`TreeBuilder`] consumes [`Token`]s one at a time, independently of where
//! they come from: the [`crate::parser::Parser`] driver feeds it from the
//! tokenizer, and tests can feed hand-built token streams. Feedback to the
//! tokenizer (state switches for RCDATA/RAWTEXT/script data/PLAINTEXT and
//! the "appropriate end tag" name) goes through [`TokenizerControl`]; the
//! driver additionally calls [`TreeBuilder::cdata_allowed`] before every
//! `next_token` (§13.2.5.42 "Markup declaration open state").
//!
//! Implemented: every insertion mode of the current living standard
//! (including the 2025 "customizable select" changes: there is no "in
//! select"/"in select in table" mode, `select` content is parsed by "in
//! body"); the stack of open elements with all scope variants; the list of
//! active formatting elements with markers and the Noah's Ark clause;
//! reconstruction; the adoption agency algorithm; foster parenting; template
//! contents and the stack of template insertion modes; "in table text";
//! foreign content with all name adjustments; quirks-mode determination;
//! the head and form element pointers (including `form_owner`); the
//! frameset-ok and scripting flags; and parse-error reporting.
//!
//! Not implemented because the rest of the engine has no such concept yet
//! (each degrades to the behaviour the spec prescribes when the feature is
//! absent or disabled): declarative shadow roots (the parser's "allow
//! declarative shadow roots" is false, so `<template shadowrootmode>` is an
//! ordinary template), content patching (`<template for>` behaves as if
//! "prepare content patching" failed), the sanitizer (null configuration),
//! custom elements, speculative parsing, and iframe `srcdoc` documents.
//!
//! Hostile-input bounds (documented deviations, matching what shipping
//! engines do): the stack of open elements holds at most [`MAX_TREE_DEPTH`]
//! elements, and the list of active formatting elements at most
//! [`MAX_ACTIVE_FORMATTING_ELEMENTS`] elements per marker section. See the
//! constants for the exact behaviour at the limits. The nodes the parser
//! copies on its own initiative (formatting element reconstruction, the
//! adoption agency algorithm, `selectedcontent` mirroring) are paid from a
//! budget that grows with the input (`TreeBuilder::spend_clone_budget`),
//! so the DOM stays linear in the input size.
//!
//! Cost model: every token does O(1) work plus, in the worst case, a scan of
//! the stack of open elements (at most [`MAX_TREE_DEPTH`] entries). The
//! scans read a compact cache of each entry's name key and category bits
//! (`stack::OpenMeta`, `stack::StackKey`) instead of the DOM, and the
//! "any other end tag" scans first consult a counting filter over the name
//! keys, so a stray end tag for a name that is not open costs O(1).

mod chars;
mod foreign;
mod formatting;
mod insert;
mod quirks;
mod rules_body;
mod rules_foreign;
mod rules_head;
mod rules_other;
mod rules_table;
mod selectedcontent;
mod stack;
mod tags;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use ferrite_dom::{Atom, Document, Namespace, NodeId, QuirksMode, atoms};

use crate::tokenizer::{Doctype, ParseError, State, Tag, Token, Tokenizer};

/// Maximum number of elements on the stack of open elements.
///
/// The spec places no limit on nesting depth but notes that "practical
/// concerns will likely force user agents to impose nesting depth
/// constraints" (§13.2.6). Blink and WebKit cap the parser's DOM depth at
/// 512; we use the same number. When the stack is full, a new element is
/// still created and inserted at the appropriate place, but it is not pushed
/// onto the stack: it stays empty, its would-be content goes to the current
/// node instead, and a formatting element is then not added to the list of
/// active formatting elements (nor is a marker for `applet`, `marquee`,
/// `object`). Start tags whose handling switches the insertion mode on the
/// assumption that the new element is the current node (`table`, `caption`,
/// `colgroup`, `col`, `tbody`, `thead`, `tfoot`, `tr`, `td`, `th`,
/// `template`) are ignored instead. Elements parsed in the "text" insertion
/// mode (`script`, `style`, `title`, `textarea`, …) may exceed the limit by
/// one, because that mode pops them again at their end tag. This bounds both
/// the DOM depth produced by the parser (so recursive consumers downstream
/// cannot overflow their stack) and the cost of the stack's linear scope
/// scans.
pub const MAX_TREE_DEPTH: usize = 512;

/// Maximum number of elements in the list of active formatting elements
/// after its last marker.
///
/// This extends the Noah's Ark clause (§13.2.4.3) for hostile input: without
/// it, many distinct unclosed formatting elements make every "reconstruct
/// the active formatting elements" re-create all of them, multiplying the
/// node count of a crafted document by the list length. When pushing would
/// exceed the limit, the earliest element after the last marker is removed
/// from the list (it stays in the DOM and on the stack).
pub const MAX_ACTIVE_FORMATTING_ELEMENTS: usize = 64;

/// At most this many parse errors are recorded; later ones are dropped.
const MAX_ERRORS: usize = 1 << 16;

/// Initial allowance of the clone budget (see [`TreeBuilder::spend_clone_budget`]),
/// in cost units (roughly bytes).
const CLONE_BUDGET_INITIAL: u64 = 16 << 20;

/// Clone budget earned by every token processed, on top of the token's own
/// payload (attribute names and values of a start tag, character data): a
/// quarter of a node copy, so beyond the initial allowance copies add at
/// most one node per four tokens.
const CLONE_BUDGET_PER_TOKEN: u64 = 64;

/// Cost of copying one node (about the size of a DOM node), on top of the
/// bytes of its strings.
const CLONE_NODE_COST: u64 = 256;

/// Upper bound on reprocessing of one token. Real chains are a handful of
/// steps (e.g. "initial" → "before html" → "before head" → "in head" →
/// "after head" → "in body"); the bound only guards against logic errors
/// looping forever.
const MAX_REPROCESS: usize = 64;

/// The tokenizer feedback interface the tree builder needs (§13.2.6:
/// "switch the tokenizer to the … state").
pub trait TokenizerControl {
    /// Switch the tokenizer to `state`.
    fn set_state(&mut self, state: State);
    /// Set the name of the last start tag emitted, which determines the
    /// "appropriate end tag token" in RCDATA, RAWTEXT and script data states.
    /// `None` means no start tag has been emitted (fragment case).
    fn set_last_start_tag(&mut self, name: Option<Atom>);
    /// Current 1-based (line, column) input position, used to locate tree
    /// construction parse errors.
    fn position(&self) -> (u32, u32);
}

impl TokenizerControl for Tokenizer {
    fn set_state(&mut self, state: State) {
        Tokenizer::set_state(self, state);
    }

    fn set_last_start_tag(&mut self, name: Option<Atom>) {
        Tokenizer::set_last_start_tag(self, name);
    }

    fn position(&self) -> (u32, u32) {
        Tokenizer::position(self)
    }
}

/// The insertion modes of §13.2.4.1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertionMode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    InHeadNoscript,
    AfterHead,
    InBody,
    Text,
    InTable,
    InTableText,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InTemplate,
    AfterBody,
    InFrameset,
    AfterFrameset,
    AfterAfterBody,
    AfterAfterFrameset,
}

/// What the caller must do after [`TreeBuilder::process_token`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessResult {
    /// Feed the next token.
    Continue,
    /// A parser-inserted `script` (HTML or SVG) end tag was processed
    /// (§13.2.6.4.8 "An end tag whose tag name is "script"", §13.2.6.5): the
    /// script would be prepared and possibly executed now, before any further
    /// token is processed. Never returned by fragment parsers, whose scripts
    /// do not run.
    Script(NodeId),
    /// The end-of-file token was processed ("stop parsing"); further tokens
    /// are ignored.
    Stopped,
}

/// The tree builder's internal view of a token. Every rule works on this
/// type; [`Tok::from_token`] is the single place that knows the tokenizer's
/// [`Token`] enum.
enum Tok {
    Doctype(Doctype),
    StartTag(Tag),
    EndTag(Tag),
    Comment(String),
    /// A processing instruction token (§13.2.5.72–§13.2.5.76): inserted
    /// wherever a comment would be ("insert a processing instruction",
    /// §13.2.6.1).
    Pi {
        target: String,
        data: String,
    },
    Characters(String),
    Eof,
}

impl Tok {
    /// Convert a tokenizer token. Returns `None` for token kinds this tree
    /// builder does not know (dropped with a parse error), so the tokenizer
    /// can grow variants without breaking the build.
    #[allow(unreachable_patterns)]
    fn from_token(token: Token) -> Option<Tok> {
        Some(match token {
            Token::Doctype(d) => Tok::Doctype(d),
            Token::StartTag(t) => Tok::StartTag(t),
            Token::EndTag(t) => Tok::EndTag(t),
            Token::Comment(c) => Tok::Comment(c),
            Token::Characters(s) => Tok::Characters(s),
            Token::Eof => Tok::Eof,
            Token::ProcessingInstruction { target, data } => Tok::Pi { target, data },
        })
    }
}

/// Result of processing a token in one set of rules.
enum Step {
    /// The token was fully handled.
    Done,
    /// Reprocess the token through the tree construction dispatcher (the
    /// insertion mode may have changed).
    Reprocess(Tok),
    /// Reprocess the token "according to the rules given in the section
    /// corresponding to the current insertion mode in HTML content",
    /// bypassing the dispatcher (§13.2.6.5).
    ReprocessAsHtml(Tok),
    /// A script end tag was processed; surface it to the driver.
    Script(NodeId),
}

/// The attribute names of an element that `<html>`/`<body>` start tags
/// merge into, valid while it has `len` attributes.
#[derive(Debug, Default)]
struct MergeIndex {
    len: usize,
    names: HashSet<(Namespace, Atom)>,
}

/// An element entry in the list of active formatting elements, with the
/// token it was created for (§13.2.4.3).
#[derive(Clone, Debug)]
struct FormattingElement {
    node: NodeId,
    tag: Tag,
}

#[derive(Clone, Debug)]
enum FormattingEntry {
    Marker,
    Element(FormattingElement),
}

/// The HTML tree construction stage.
pub struct TreeBuilder {
    mode: InsertionMode,
    /// "original insertion mode" for "text" and "in table text".
    original_mode: InsertionMode,
    /// Stack of template insertion modes (§13.2.4.1).
    template_modes: Vec<InsertionMode>,
    /// Stack of open elements; index 0 is the topmost (the `html` element).
    open: Vec<NodeId>,
    /// Cached names and categories of `open`'s entries, index for index
    /// (see `stack::OpenMeta`).
    open_meta: Vec<stack::OpenMeta>,
    /// The compact part of the same (see `stack::StackKey`).
    open_keys: Vec<stack::StackKey>,
    /// Counting filter over `open_keys`' name keys (see
    /// `stack::KEY_BUCKETS`).
    key_buckets: Box<[u16]>,
    /// Bitset over arena indices of the elements on `open` (see
    /// `TreeBuilder::stack_contains`).
    on_stack: Vec<u64>,
    /// Occurrences of a few HTML element names on `open` (see
    /// `stack::TRACKED`), so common scope checks need no linear scan.
    open_counts: [u32; stack::TRACKED_COUNT],
    /// List of active formatting elements (§13.2.4.3).
    active: Vec<FormattingEntry>,
    head: Option<NodeId>,
    form: Option<NodeId>,
    /// Fragment context element (§13.2.4.5), or `None` for a document parser.
    context: Option<NodeId>,
    /// Fragment case: the parser's root `html` element and the
    /// DocumentFragment that insertions into it are redirected to (§13.4,
    /// "insertion target redirection map[root]").
    fragment: Option<(NodeId, NodeId)>,
    /// `true` when "parser scripting disabled" is false.
    scripting: bool,
    frameset_ok: bool,
    foster_parenting: bool,
    /// Drop a leading U+000A from the next token (after `pre`, `listing`,
    /// `textarea` start tags).
    ignore_lf: bool,
    /// The current start tag's self-closing flag is set and not yet
    /// acknowledged.
    ack_pending: bool,
    /// "pending table character tokens" (§13.2.6.4.10).
    pending_table_text: String,
    /// Whether `pending_table_text` contains anything but ASCII whitespace.
    pending_table_text_non_ws: bool,
    stopped: bool,
    errors: Vec<ParseError>,
    /// Tokenizer position when the current token was processed.
    position: (u32, u32),
    /// State of the `option`/`selectedcontent` element steps (see
    /// `selectedcontent.rs`).
    selectedcontent: selectedcontent::SelectedContentState,
    /// Remaining clone budget, see [`TreeBuilder::spend_clone_budget`].
    clone_budget: u64,
    /// Attribute name indexes of the elements `<html>`/`<body>` start tags
    /// merge attributes into (see `TreeBuilder::merge_attributes`).
    merge_index: HashMap<NodeId, MergeIndex>,
    /// Whether the document's encoding confidence is tentative, so a
    /// `<meta>` encoding declaration must be reported (§13.2.6.4.4).
    encoding_tentative: bool,
    /// The encoding a `<meta>` declared while the confidence was tentative,
    /// not yet taken by the driver.
    declared_encoding: Option<&'static encoding_rs::Encoding>,
    /// Memoized roots (see `TreeBuilder::root_of`), valid for the
    /// document's `detach_count` `root_memo_epoch`.
    root_memo: HashMap<NodeId, NodeId>,
    root_memo_epoch: u64,
}

impl TreeBuilder {
    /// A tree builder for parsing a whole document (§13.2.6). `scripting`
    /// is the inverse of "parser scripting disabled".
    pub fn new(scripting: bool) -> Self {
        Self {
            mode: InsertionMode::Initial,
            original_mode: InsertionMode::Initial,
            template_modes: Vec::new(),
            open: Vec::with_capacity(32),
            open_meta: Vec::with_capacity(32),
            open_keys: Vec::with_capacity(32),
            key_buckets: vec![0; stack::KEY_BUCKETS].into_boxed_slice(),
            on_stack: Vec::new(),
            open_counts: [0; stack::TRACKED_COUNT],
            active: Vec::new(),
            head: None,
            form: None,
            context: None,
            fragment: None,
            scripting,
            frameset_ok: true,
            foster_parenting: false,
            ignore_lf: false,
            ack_pending: false,
            pending_table_text: String::new(),
            pending_table_text_non_ws: false,
            stopped: false,
            errors: Vec::new(),
            position: (1, 1),
            selectedcontent: selectedcontent::SelectedContentState::default(),
            clone_budget: CLONE_BUDGET_INITIAL,
            root_memo: HashMap::new(),
            root_memo_epoch: 0,
            encoding_tentative: false,
            declared_encoding: None,
            merge_index: HashMap::new(),
        }
    }

    /// Initialize an HTML fragment parser (§13.4 "initialize an HTML fragment
    /// parser") whose context element is `context`, an element of `doc` (it
    /// may be detached). Creates the parser's root `html` element and the
    /// DocumentFragment that receives the parsed nodes (see
    /// [`TreeBuilder::fragment`]), sets the tokenizer state the context
    /// requires, the stack of template insertion modes, the insertion mode
    /// and the form element pointer. The mode is the context's node
    /// document's (HTML §13.4: the fragment parser's document copies it;
    /// see [`TreeBuilder::quirks_mode`]). A `context` id that does not
    /// belong to `doc` is replaced by a new detached `body` element.
    pub fn new_fragment(
        doc: &mut Document,
        context: NodeId,
        scripting: bool,
        ctl: &mut impl TokenizerControl,
    ) -> Self {
        let context = if doc.get(context).is_some() {
            context
        } else {
            doc.create_element(ferrite_dom::QualName::html(atoms::BODY), Vec::new())
        };
        let mut tb = Self::new(scripting);
        tb.context = Some(context);
        let (ctx_html, ctx_local) = match doc.element(context) {
            Some(e) => (e.name.ns == Namespace::Html, e.name.local.clone()),
            None => (false, Atom::default()),
        };
        if ctx_html {
            let state = match ctx_local.as_str() {
                "title" | "textarea" => Some(State::Rcdata),
                "style" | "xmp" | "iframe" | "noembed" | "noframes" => Some(State::Rawtext),
                "script" => Some(State::ScriptData),
                "noscript" if scripting => Some(State::Rawtext),
                "plaintext" => Some(State::Plaintext),
                _ => None,
            };
            if let Some(state) = state {
                ctl.set_state(state);
                // There is no appropriate end tag token in the fragment case.
                ctl.set_last_start_tag(None);
            }
        }
        let root = doc.create_element(ferrite_dom::QualName::html(atoms::HTML), Vec::new());
        let fragment = doc.create_fragment();
        tb.fragment = Some((root, fragment));
        tb.push(doc, root);
        if ctx_html && ctx_local == atoms::TEMPLATE {
            tb.template_modes.push(InsertionMode::InTemplate);
        }
        tb.reset_insertion_mode(doc);
        tb.form = doc
            .ancestors(context)
            .find(|&n| doc.is_html_element(n, &atoms::FORM));
        tb
    }

    /// Fragment case: the DocumentFragment holding the parsed nodes.
    pub fn fragment(&self) -> Option<NodeId> {
        self.fragment.map(|(_, f)| f)
    }

    /// The current insertion mode.
    pub fn insertion_mode(&self) -> InsertionMode {
        self.mode
    }

    /// The stack of open elements, topmost (the `html` element) first.
    pub fn open_elements(&self) -> &[NodeId] {
        &self.open
    }

    /// Whether the end-of-file token has been processed.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Whether scripting is enabled for this parser.
    pub fn scripting(&self) -> bool {
        self.scripting
    }

    /// Whether the tokenizer may start a CDATA section: true iff there is an
    /// adjusted current node and it is not an element in the HTML namespace
    /// (§13.2.5.42). The driver calls this before every `next_token`.
    pub fn cdata_allowed(&self, doc: &Document) -> bool {
        self.adjusted_current_node()
            .and_then(|n| doc.element(n))
            .is_some_and(|e| e.name.ns != Namespace::Html)
    }

    /// Take the tree construction parse errors recorded so far.
    pub fn take_errors(&mut self) -> Vec<ParseError> {
        std::mem::take(&mut self.errors)
    }

    /// Set whether the confidence in the document's encoding is tentative
    /// (§13.2.3.1). While it is, the first `<meta>` processed with the "in
    /// head" rules whose `charset`, or `http-equiv="Content-Type"` plus
    /// `content`, yields an encoding is recorded for
    /// [`TreeBuilder::take_declared_encoding`] and the confidence becomes
    /// certain (§13.2.6.4.4). Default: not tentative (decoded input).
    pub fn set_encoding_tentative(&mut self, tentative: bool) {
        self.encoding_tentative = tentative;
    }

    /// The encoding the last processed token declared while the confidence
    /// was tentative, if any: the driver then runs "change the encoding"
    /// (§13.2.3.4, see [`crate::encoding::change_the_encoding`]).
    pub fn take_declared_encoding(&mut self) -> Option<&'static encoding_rs::Encoding> {
        self.declared_encoding.take()
    }

    /// The `meta` steps of the "in head" insertion mode (§13.2.6.4.4) that
    /// concern encodings: while the confidence is tentative, a `charset`
    /// attribute naming an encoding, or else `http-equiv="Content-Type"`
    /// with a `content` attribute the meta-extraction algorithm finds an
    /// encoding in, changes the encoding (reported to the driver). There is
    /// no speculative parser, so "the active speculative HTML parser is
    /// null" always holds.
    fn meta_encoding_declaration(&mut self, tag: &Tag) {
        if !self.encoding_tentative {
            return;
        }
        if let Some(encoding) = crate::encoding::meta_declared_encoding(
            tag.attr("charset"),
            tag.attr("http-equiv"),
            tag.attr("content"),
        ) {
            self.encoding_tentative = false;
            self.declared_encoding = Some(encoding);
        }
    }

    /// Process one token (§13.2.6 "tree construction dispatcher").
    pub fn process_token(
        &mut self,
        doc: &mut Document,
        token: Token,
        ctl: &mut impl TokenizerControl,
    ) -> ProcessResult {
        match Tok::from_token(token) {
            Some(tok) => self.process(doc, tok, ctl),
            None => {
                if self.stopped {
                    return ProcessResult::Stopped;
                }
                self.ignore_lf = false;
                self.error("unsupported-token");
                ProcessResult::Continue
            }
        }
    }

    fn process(
        &mut self,
        doc: &mut Document,
        token: Tok,
        ctl: &mut dyn TokenizerControl,
    ) -> ProcessResult {
        if self.stopped {
            return ProcessResult::Stopped;
        }
        self.position = ctl.position();
        self.earn_clone_budget(&token);
        let token = match token {
            // An empty run is not a character token at all; it must not
            // consume the pending "ignore a leading LF".
            Tok::Characters(text) if text.is_empty() => return ProcessResult::Continue,
            Tok::Characters(text) => {
                let text = if std::mem::take(&mut self.ignore_lf) {
                    text.strip_prefix('\n').unwrap_or(&text)
                } else {
                    &text
                };
                self.process_characters(doc, text);
                return ProcessResult::Continue;
            }
            other => {
                self.ignore_lf = false;
                other
            }
        };
        self.ack_pending = matches!(&token, Tok::StartTag(t) if t.self_closing);
        let is_eof = matches!(token, Tok::Eof);
        let mut token = token;
        let mut as_html = false;
        let mut result = ProcessResult::Continue;
        let mut finished = false;
        for _ in 0..MAX_REPROCESS {
            let step = if as_html || self.dispatch_to_html(doc, &token) {
                self.step_html(doc, ctl, token)
            } else {
                self.step_foreign(doc, ctl, token)
            };
            match step {
                Step::Done => {
                    finished = true;
                    break;
                }
                Step::Script(node) => {
                    // The script may change attributes behind the parser's
                    // back.
                    self.merge_index.clear();
                    result = ProcessResult::Script(node);
                    finished = true;
                    break;
                }
                Step::Reprocess(t) => {
                    token = t;
                    as_html = false;
                }
                Step::ReprocessAsHtml(t) => {
                    token = t;
                    as_html = true;
                }
            }
        }
        if !finished {
            self.error("tree-builder-reprocess-limit");
        }
        if is_eof && !self.stopped {
            // Every insertion mode ends at "stop parsing" for end-of-file;
            // guarantee termination even if that chain was cut short.
            self.stop_parsing(doc);
        }
        if std::mem::take(&mut self.ack_pending) {
            self.error("non-void-html-element-start-tag-with-trailing-solidus");
        }
        if self.stopped && result == ProcessResult::Continue {
            result = ProcessResult::Stopped;
        }
        result
    }

    /// The dispatcher's choice between "HTML content" (true) and "foreign
    /// content" (false) for a non-character token (§13.2.6).
    fn dispatch_to_html(&self, doc: &Document, token: &Tok) -> bool {
        let Some(acn) = self.adjusted_current_node() else {
            return true;
        };
        let Some(e) = doc.element(acn) else {
            return true;
        };
        if e.name.ns == Namespace::Html {
            return true;
        }
        if matches!(token, Tok::Eof) {
            return true;
        }
        if tags::is_mathml_text_integration_point(&e.name)
            && let Tok::StartTag(t) = token
            && !matches!(t.name.as_str(), "mglyph" | "malignmark")
        {
            return true;
        }
        if e.name.ns == Namespace::MathMl
            && e.name.local == atoms::ANNOTATION_XML
            && matches!(token, Tok::StartTag(t) if t.name == atoms::SVG)
        {
            return true;
        }
        matches!(token, Tok::StartTag(_)) && self.is_html_integration_point(doc, acn)
    }

    /// The dispatcher's choice for a character token (§13.2.6).
    fn chars_to_html(&self, doc: &Document) -> bool {
        let Some(acn) = self.adjusted_current_node() else {
            return true;
        };
        let Some(e) = doc.element(acn) else {
            return true;
        };
        e.name.ns == Namespace::Html
            || tags::is_mathml_text_integration_point(&e.name)
            || self.is_html_integration_point(doc, acn)
    }

    /// The mode of the document being parsed into: the document's, or in
    /// the fragment case the context element's node document's (HTML
    /// §13.4 fragment parsing algorithm, step 2).
    pub(crate) fn quirks_mode(&self, doc: &Document) -> QuirksMode {
        match self.context {
            Some(context) => doc.quirks_mode_of(context),
            None => doc.quirks_mode(),
        }
    }

    /// An HTML integration point (§13.2.6). For the fragment context element
    /// the "start tag token" is the fake one built from its attributes.
    fn is_html_integration_point(&self, doc: &Document, node: NodeId) -> bool {
        let Some(e) = doc.element(node) else {
            return false;
        };
        match e.name.ns {
            Namespace::Svg => matches!(e.name.local.as_str(), "foreignObject" | "desc" | "title"),
            Namespace::MathMl if e.name.local == atoms::ANNOTATION_XML => {
                if Some(node) == self.context {
                    e.get_attr(&atoms::ENCODING).is_some_and(|v| {
                        v.eq_ignore_ascii_case("text/html")
                            || v.eq_ignore_ascii_case("application/xhtml+xml")
                    })
                } else {
                    e.mathml_html_integration_point
                }
            }
            _ => false,
        }
    }

    /// Process a token using the rules for the current insertion mode.
    fn step_html(&mut self, doc: &mut Document, ctl: &mut dyn TokenizerControl, t: Tok) -> Step {
        self.step_in_mode(self.mode, doc, ctl, t)
    }

    /// Process a token using the rules for insertion mode `mode` ("using the
    /// rules for the m insertion mode", §13.2.4.1).
    fn step_in_mode(
        &mut self,
        mode: InsertionMode,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        use InsertionMode as M;
        if let Tok::Characters(text) = &t {
            // Character tokens normally take the `process_characters` path;
            // route stray ones there too.
            self.process_characters_in_mode(mode, doc, text);
            return Step::Done;
        }
        match mode {
            M::Initial => self.initial(doc, t),
            M::BeforeHtml => self.before_html(doc, t),
            M::BeforeHead => self.before_head(doc, ctl, t),
            M::InHead => self.in_head(doc, ctl, t),
            M::InHeadNoscript => self.in_head_noscript(doc, ctl, t),
            M::AfterHead => self.after_head(doc, ctl, t),
            M::InBody => self.in_body(doc, ctl, t),
            M::Text => self.text_mode(doc, t),
            M::InTable => self.in_table(doc, ctl, t),
            M::InTableText => self.in_table_text(doc, t),
            M::InCaption => self.in_caption(doc, ctl, t),
            M::InColumnGroup => self.in_column_group(doc, ctl, t),
            M::InTableBody => self.in_table_body(doc, ctl, t),
            M::InRow => self.in_row(doc, ctl, t),
            M::InCell => self.in_cell(doc, ctl, t),
            M::InTemplate => self.in_template(doc, ctl, t),
            M::AfterBody => self.after_body(doc, ctl, t),
            M::InFrameset => self.in_frameset(doc, ctl, t),
            M::AfterFrameset => self.after_frameset(doc, ctl, t),
            M::AfterAfterBody => self.after_after_body(doc, ctl, t),
            M::AfterAfterFrameset => self.after_after_frameset(doc, ctl, t),
        }
    }

    /// Record a parse error at the current token's position.
    fn error(&mut self, code: &'static str) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(ParseError {
                code,
                line: self.position.0,
                column: self.position.1,
            });
        }
    }

    /// Credit the clone budget for `token` (see
    /// [`TreeBuilder::spend_clone_budget`]).
    fn earn_clone_budget(&mut self, token: &Tok) {
        let payload = match token {
            Tok::StartTag(tag) => tag_payload(tag),
            Tok::Characters(text) => text.len() as u64,
            _ => 0,
        };
        self.clone_budget = self
            .clone_budget
            .saturating_add(CLONE_BUDGET_PER_TOKEN)
            .saturating_add(payload);
    }

    /// Pay `cost` from the clone budget, if it suffices.
    ///
    /// Three algorithms copy nodes on the parser's own initiative, so their
    /// output is not bounded by the input: "reconstruct the active
    /// formatting elements" (§13.2.4.3) re-creates up to
    /// [`MAX_ACTIVE_FORMATTING_ELEMENTS`] elements, attributes included,
    /// for every character token (`<p><b x=…><p>x<p>x…` copies a megabyte
    /// attribute per four input bytes); the adoption agency algorithm
    /// (§13.2.6.4.7) copies up to 32 per end tag; and every enabled
    /// `selectedcontent` gets a deep clone of the selected option's content
    /// (§4.10.17), which is quadratic. Each copy costs [`CLONE_NODE_COST`]
    /// plus its string bytes from a budget that starts at
    /// [`CLONE_BUDGET_INITIAL`] and grows by [`CLONE_BUDGET_PER_TOKEN`] plus
    /// the token's payload for every token, so the copies stay linear in the
    /// input. Real documents never come close; when a hostile one exhausts
    /// it, reconstruction stops early (formatting is lost, content is not),
    /// adoption agency copies lose their attributes, and further
    /// `selectedcontent` elements stay empty.
    pub(super) fn spend_clone_budget(&mut self, cost: u64) -> bool {
        match self.clone_budget.checked_sub(cost) {
            Some(rest) => {
                self.clone_budget = rest;
                true
            }
            None => false,
        }
    }

    /// Acknowledge the current token's self-closing flag (§13.2.5.40 /
    /// §13.2.6).
    fn acknowledge_self_closing(&mut self) {
        self.ack_pending = false;
    }

    /// Switch the tokenizer for an element whose content is text
    /// (§13.2.6.2) and record its tag name as the last start tag.
    fn switch_tokenizer(ctl: &mut dyn TokenizerControl, state: State, name: &Atom) {
        ctl.set_state(state);
        ctl.set_last_start_tag(Some(name.clone()));
    }
}

/// Bytes of a start tag's attribute names and values.
fn tag_payload(tag: &Tag) -> u64 {
    tag.attrs
        .iter()
        .map(|a| (a.name.len() + a.value.len()) as u64)
        .fold(0, u64::saturating_add)
}

/// The clone budget cost of copying the element created for `tag`.
fn tag_clone_cost(tag: &Tag) -> u64 {
    CLONE_NODE_COST.saturating_add(tag_payload(tag))
}

/// A start tag token with no attributes, for the implied elements the rules
/// create ("insert an HTML element for a "head" start tag token with no
/// attributes").
fn synthetic_tag(name: Atom) -> Tag {
    Tag {
        name,
        self_closing: false,
        attrs: Vec::new(),
    }
}
