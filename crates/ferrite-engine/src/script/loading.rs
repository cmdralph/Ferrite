//! Script elements: HTML §4.12.1.1 "prepare the script element", fetching
//! and executing classic scripts, the document's script execution queues,
//! and the engine side of `document.write` (HTML §8.4.3).
//!
//! The page ([`ScriptState`]) records each script element's state and the
//! queues; the runner functions here take the realm and the
//! [`ScriptHost`] and run scripts with no page borrow held.
//!
//! Approximations (documented where they apply):
//! - module scripts and import maps are not supported: they are reported
//!   to `ferrite://compat` and do not run. `nomodule` classic scripts run,
//!   as in a user agent without module support;
//! - `integrity` metadata cannot be verified: reported, and the script
//!   runs;
//! - script elements of documents built before the page exists (XML) are
//!   prepared in tree order once the page is committed, as if the XML
//!   parser had stopped at each one;
//! - scripts inserted by `appendChild` and friends are prepared
//!   synchronously, from the post-connection steps ([`post_insert`]), up to
//!   [`MAX_SYNC_SCRIPT_NESTING`] nested script executions; deeper ones,
//!   and script elements that became ready by other DOM changes the
//!   bindings do not announce (a `src` set on a connected script, text
//!   added through the engine), are prepared when the running script
//!   returns (the change reaches the engine through the mutation journal).
//!
//! The lifecycle events of HTML §13.2.7 "the end" (`readystatechange`,
//! `DOMContentLoaded`, `load`, `pageshow`) and the `load`/`error` events of
//! script elements are fired here too, so only documents with a realm
//! (scripting enabled) fire them.

use std::collections::{HashMap, HashSet, VecDeque};

use encoding_rs::Encoding;
use ferrite_dom::events::EventTarget;
use ferrite_dom::{DocumentKind, NodeData, NodeId, atoms};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_net::{NetError, Response};
use ferrite_script::{Realm, ScriptOrigin};

use super::ScriptHost;
use super::bindings::Task;
use super::bindings::events::{self, EventInit, Flags};
use super::bindings::interaction::{self, fire_event};
use super::event_loop::TaskSource;
use super::parse::{DocumentReadyState, LoadPhase};
use crate::page::{Page, child_text_content};

/// Nested script executions (a script inserting a script that inserts a
/// script, `document.write` included) below which an inserted script runs
/// before the insertion returns. Each level costs native stack in the
/// JavaScript engine; deeper insertions are prepared once the running
/// scripts return.
pub(crate) const MAX_SYNC_SCRIPT_NESTING: u32 = 32;

/// Which parser created (and now prepares) a parser-inserted script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParserKind {
    Html,
    Xml,
}

/// `document.write` failed (the binding throws).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentWriteError {
    /// HTML §8.4.3 step 1: the document is an XML document
    /// ("InvalidStateError" DOMException).
    InvalidState,
}

/// A classic script ready to run (HTML §8.1 "classic script").
#[derive(Clone, Debug)]
struct ClassicScript {
    source: String,
    origin: ScriptOrigin,
}

/// What "execute the script element" found ([`Page::begin_execution`]).
enum Execution {
    /// Nothing to run (no result yet, or moved to another document).
    Nothing,
    /// The fetch failed: fire `error` at the element.
    Failed,
    Run {
        script: ClassicScript,
        external: bool,
        previous: Option<NodeId>,
    },
}

/// What [`Page::prepare_script`] leaves to its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prepared {
    /// Nothing (yet): the script did not start, or it waits in a queue.
    Nothing,
    /// "Immediately execute the script element".
    Execute,
    /// Queue a task to fire `error` at the element (step 31).
    QueueError,
}

/// HTML "the script's result".
#[derive(Clone, Debug, Default)]
enum ScriptResult {
    #[default]
    Uninitialized,
    /// Null: fetching or decoding failed.
    Failed,
    Ready(ClassicScript),
}

/// The state HTML §4.12.1 gives a script element.
#[derive(Debug)]
struct ScriptElement {
    already_started: bool,
    /// Has a parser document (the HTML or XML parser created it).
    parser_inserted: bool,
    force_async: bool,
    from_external_file: bool,
    ready_to_be_parser_executed: bool,
    result: ScriptResult,
}

impl ScriptElement {
    /// A script element created by script or `createElement` (force async
    /// initially true).
    fn dynamic() -> Self {
        Self {
            already_started: false,
            parser_inserted: false,
            force_async: true,
            from_external_file: false,
            ready_to_be_parser_executed: false,
            result: ScriptResult::Uninitialized,
        }
    }

    /// A script element the parser inserted (it sets force async to false).
    fn parser() -> Self {
        Self {
            parser_inserted: true,
            force_async: false,
            ..Self::dynamic()
        }
    }

    fn has_result(&self) -> bool {
        !matches!(self.result, ScriptResult::Uninitialized)
    }
}

/// A document's script elements and execution queues (HTML §4.12.1.1).
#[derive(Debug, Default)]
pub(crate) struct ScriptState {
    /// Scripting is enabled for the document (HTML §8.1 "scripting is
    /// enabled"). Without it script elements are only reported.
    enabled: bool,
    elements: HashMap<NodeId, ScriptElement>,
    /// HTML "pending parsing-blocking script".
    blocking: Option<NodeId>,
    /// HTML "list of scripts that will execute when the document has
    /// finished parsing".
    deferred: VecDeque<NodeId>,
    /// HTML "list of scripts that will execute in order as soon as
    /// possible".
    in_order: VecDeque<NodeId>,
    /// HTML "set of scripts that will execute as soon as possible", in
    /// insertion order.
    asap: Vec<NodeId>,
    /// Script elements that were not inserted by the parser and must be
    /// prepared (connected, children inserted, `src` set) once the running
    /// script returns, or by [`post_insert`].
    dynamic: VecDeque<NodeId>,
    /// The members of `dynamic` (and of a batch [`post_insert`] took out of
    /// it and has not prepared yet).
    queued: HashSet<NodeId>,
    /// Script elements of a document built before the page (XML), to be
    /// prepared in tree order.
    prebuilt: VecDeque<NodeId>,
    /// `document.currentScript`.
    current: Option<NodeId>,
    /// HTML "ignore-destructive-writes counter".
    ignore_destructive_writes: u32,
    /// The readiness the last `readystatechange` announced (`None`:
    /// "loading", which is never announced).
    announced: Option<DocumentReadyState>,
}

impl ScriptState {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Scripting is enabled for the document.
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    /// No parser-inserted scripts were found in a prebuilt document.
    pub(crate) fn prebuilt_is_empty(&self) -> bool {
        self.prebuilt.is_empty()
    }

    /// Queue `node` for preparation (once).
    fn queue_dynamic(&mut self, node: NodeId) {
        if self.queued.insert(node) {
            self.dynamic.push_back(node);
        }
    }

    /// The next queued script element.
    fn pop_dynamic(&mut self) -> Option<NodeId> {
        let node = self.dynamic.pop_front()?;
        self.queued.remove(&node);
        Some(node)
    }

    /// Forget every queued script (the document's loading was aborted).
    pub(crate) fn abort(&mut self) {
        self.blocking = None;
        self.deferred.clear();
        self.in_order.clear();
        self.asap.clear();
        self.prebuilt.clear();
    }
}

/// A JavaScript MIME type essence match (MIME Sniffing §4.6).
fn is_javascript_mime(essence: &str) -> bool {
    matches!(
        essence,
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

/// The type of a script element (HTML §4.12.1.1 "prepare the script
/// element" steps 10–14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScriptType {
    Classic,
    Module,
    ImportMap,
}

/// Whether a script element with these `type` and `language` attribute
/// values is a classic, module or import map script, the types "prepare
/// the script element" goes on to start (steps 8–9).
pub(crate) fn is_startable_type(type_attr: Option<&str>, language: Option<&str>) -> bool {
    script_type(type_attr, language).is_some()
}

fn script_type(type_attr: Option<&str>, language: Option<&str>) -> Option<ScriptType> {
    let block_type = match (type_attr, language) {
        (Some(""), _) => "text/javascript".to_string(),
        (None, Some("")) => "text/javascript".to_string(),
        (None, None) => "text/javascript".to_string(),
        (Some(t), _) => t
            .trim_matches(|c: char| c.is_ascii_whitespace())
            .to_string(),
        (None, Some(l)) => format!("text/{l}"),
    };
    let lower = block_type.to_ascii_lowercase();
    if is_javascript_mime(&lower) {
        Some(ScriptType::Classic)
    } else if lower == "module" {
        Some(ScriptType::Module)
    } else if lower == "importmap" {
        Some(ScriptType::ImportMap)
    } else {
        None
    }
}

/// Whether a script response may run (Fetch "should response to
/// request be blocked due to its MIME type?" and "due to nosniff?").
fn script_mime_allowed(response: &Response) -> Result<(), String> {
    let essence = response.head.mime_type().map(|m| m.essence());
    if let Some(e) = &essence
        && (e.starts_with("audio/")
            || e.starts_with("image/")
            || e.starts_with("video/")
            || e == "text/csv")
    {
        return Err(format!("script blocked: MIME type {e}"));
    }
    let nosniff = response
        .head
        .header_str("x-content-type-options")
        .and_then(|v| v.split(',').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff"));
    if nosniff && !essence.as_deref().is_some_and(is_javascript_mime) {
        return Err(format!(
            "script blocked: nosniff with MIME type {}",
            essence.as_deref().unwrap_or("(none)")
        ));
    }
    Ok(())
}

impl Page {
    /// `document.currentScript`.
    pub(crate) fn current_script(&self) -> Option<NodeId> {
        self.scripts.current
    }

    /// A script element was found in an inserted subtree (`parser`: the
    /// parser inserted it). Parser-inserted scripts of the HTML parser are
    /// prepared at their end tag; other connected scripts are prepared when
    /// the running script returns.
    pub(crate) fn script_inserted(&mut self, node: NodeId, parser: bool) {
        if !self.scripts.enabled {
            // The parser created it all the same: force async false.
            if parser {
                self.scripts
                    .elements
                    .entry(node)
                    .or_insert_with(ScriptElement::parser);
            }
            let src = self
                .doc
                .element(node)
                .and_then(|e| e.get_attr(&atoms::SRC))
                .unwrap_or("inline");
            report(
                CompatArea::Script,
                "script not executed (scripting disabled)",
                src,
            );
            return;
        }
        if parser {
            self.scripts
                .elements
                .entry(node)
                .or_insert_with(ScriptElement::parser);
            if self.parser.is_none() {
                self.scripts.prebuilt.push_back(node);
            }
            return;
        }
        let el = self
            .scripts
            .elements
            .entry(node)
            .or_insert_with(ScriptElement::dynamic);
        if !el.already_started && !el.parser_inserted {
            self.scripts.queue_dynamic(node);
        }
    }

    /// Nodes were inserted into a connected script element (HTML §4.12.1.1:
    /// a script that is not parser-inserted is prepared then).
    pub(crate) fn script_children_changed(&mut self, node: NodeId, parser: bool) {
        if !self.scripts.enabled || parser {
            return;
        }
        let el = self
            .scripts
            .elements
            .entry(node)
            .or_insert_with(ScriptElement::dynamic);
        if !el.already_started && !el.parser_inserted {
            self.scripts.queue_dynamic(node);
        }
    }

    /// An attribute of a connected script element changed (`old`: its
    /// previous value). Setting `src` where there was none prepares a
    /// script that is not parser-inserted; adding `async` clears force
    /// async.
    pub(crate) fn script_attribute_changed(
        &mut self,
        node: NodeId,
        attr: &str,
        old: Option<&str>,
        parser: bool,
    ) {
        if !self.scripts.enabled || parser {
            return;
        }
        let now_present = self
            .doc
            .element(node)
            .is_some_and(|e| e.has_attr(&ferrite_dom::Atom::from(attr)));
        let el = self
            .scripts
            .elements
            .entry(node)
            .or_insert_with(ScriptElement::dynamic);
        if attr == "async" && now_present {
            el.force_async = false;
        }
        if attr == "src"
            && old.is_none()
            && now_present
            && !el.already_started
            && !el.parser_inserted
        {
            self.scripts.queue_dynamic(node);
        }
    }

    /// Mark a script element "already started" so it never runs (HTML
    /// fragment parsing, `innerHTML`, `insertAdjacentHTML`, cloned
    /// scripts that were already started).
    pub(crate) fn mark_script_already_started(&mut self, node: NodeId) {
        self.scripts
            .elements
            .entry(node)
            .or_insert_with(ScriptElement::dynamic)
            .already_started = true;
    }

    /// A script element's "already started" flag (HTML §4.12.1): set by
    /// preparation, by the fragment parsing algorithm and by cloning a
    /// started script; false for elements never seen.
    pub(crate) fn script_already_started(&self, node: NodeId) -> bool {
        self.scripts
            .elements
            .get(&node)
            .is_some_and(|s| s.already_started)
    }

    /// A script element the fragment parsing algorithm created (`innerHTML`,
    /// `insertAdjacentHTML`, …): already started, and force async false
    /// like every script element a parser creates (HTML §13.2.6.4.4).
    pub(crate) fn mark_fragment_script(&mut self, node: NodeId) {
        self.scripts
            .elements
            .entry(node)
            .or_insert_with(ScriptElement::parser)
            .already_started = true;
    }

    /// A script element's "force async" (HTML §4.12.1, read by the `async`
    /// getter): true for an element created by script until its `async` is
    /// set or the parser prepares it, as preparation leaves it after that.
    pub(crate) fn script_force_async(&self, node: NodeId) -> bool {
        self.scripts
            .elements
            .get(&node)
            .is_none_or(|e| e.force_async)
    }

    /// The `async` IDL attribute setter's first step: set force async to
    /// false (HTML §4.12.1).
    pub(crate) fn clear_force_async(&mut self, node: NodeId) {
        self.scripts
            .elements
            .entry(node)
            .or_insert_with(ScriptElement::dynamic)
            .force_async = false;
    }

    /// HTML §4.12.1.1 "prepare the script element" for `node`. `by`: the
    /// parser preparing a parser-inserted script; `nesting`: the HTML
    /// parser's script nesting level. Returns what the caller must do
    /// next (with the page released).
    fn prepare_script(&mut self, node: NodeId, by: Option<ParserKind>, nesting: u32) -> Prepared {
        if !self.scripts.enabled {
            return Prepared::Nothing;
        }
        if !self.doc.is_html_element(node, &atoms::SCRIPT) {
            return Prepared::Nothing;
        }
        // Step 1, early: nothing below matters for a started script.
        if self
            .scripts
            .elements
            .get(&node)
            .is_some_and(|s| s.already_started)
        {
            return Prepared::Nothing;
        }
        let Some(el) = self.doc.element(node) else {
            return Prepared::Nothing;
        };
        let src = el.get_attr(&atoms::SRC).map(str::to_string);
        let has_async = el.has_attr(&atoms::ASYNC);
        let has_defer = el.has_attr(&atoms::DEFER);
        let ty = script_type(
            el.get_attr(&atoms::TYPE),
            el.get_attr(&ferrite_dom::Atom::from("language")),
        );
        let event = el
            .get_attr(&ferrite_dom::Atom::from("event"))
            .map(str::to_string);
        let for_attr = el.get_attr(&atoms::FOR).map(str::to_string);
        let charset = el.get_attr(&atoms::CHARSET).map(str::to_string);
        let integrity = el.get_attr(&atoms::INTEGRITY).map(str::to_string);
        let connected = self.doc.is_connected(node);
        let source = child_text_content(&self.doc, node);
        let state = self
            .scripts
            .elements
            .entry(node)
            .or_insert_with(ScriptElement::dynamic);
        if by.is_some() {
            state.parser_inserted = true;
            state.force_async = false;
        }
        // Step 1.
        if state.already_started {
            return Prepared::Nothing;
        }
        // Steps 2–4: clear the parser document (restored in step 12).
        let parser_document = state.parser_inserted;
        state.parser_inserted = false;
        if parser_document && !has_async {
            state.force_async = true;
        }
        // Steps 6–7.
        if (src.is_none() && source.is_empty()) || !connected {
            return Prepared::Nothing;
        }
        // Steps 8–11.
        let Some(ty) = ty else {
            return Prepared::Nothing;
        };
        // Steps 12–13.
        if parser_document {
            state.parser_inserted = true;
            state.force_async = false;
        }
        state.already_started = true;
        let parser_inserted = state.parser_inserted;
        let force_async = state.force_async;
        match ty {
            ScriptType::Classic => {}
            ScriptType::Module => {
                report(
                    CompatArea::Script,
                    "module scripts are not supported yet",
                    src.as_deref().unwrap_or("inline"),
                );
                return Prepared::Nothing;
            }
            ScriptType::ImportMap => {
                report(CompatArea::Script, "import maps are not supported yet", "");
                return Prepared::Nothing;
            }
        }
        // Step 22: legacy `event`/`for` attributes.
        if let (Some(event), Some(for_attr)) = (&event, &for_attr) {
            let ws = |c: char| c.is_ascii_whitespace();
            if !for_attr.trim_matches(ws).eq_ignore_ascii_case("window") {
                return Prepared::Nothing;
            }
            let event = event.trim_matches(ws);
            if !event.eq_ignore_ascii_case("onload") && !event.eq_ignore_ascii_case("onload()") {
                return Prepared::Nothing;
            }
        }
        // Step 23: the `charset` attribute's encoding, else the document's.
        // A deliberate departure from the letter of HTML, which would make
        // an external script of a UTF-16 document UTF-16 too: browsers use
        // the byte-based equivalent of the document's encoding (UTF-16 gives
        // UTF-8, Encoding "get an output encoding"), because a script is
        // ASCII-compatible text; WPT `the-input-byte-stream-003` and `-004`
        // load `testharness.js` this way. Only a BOM, the `charset`
        // attribute or the response's `charset` make a script UTF-16.
        let encoding = charset
            .and_then(|c| Encoding::for_label(c.trim().as_bytes()))
            .unwrap_or(self.encoding().output_encoding());
        if integrity.as_deref().is_some_and(|i| !i.trim().is_empty()) {
            report(
                CompatArea::Script,
                "script integrity metadata (not verified; the script runs)",
                src.as_deref().unwrap_or("inline"),
            );
        }
        let Some(src) = src else {
            // Steps 32 and 34: an inline classic script.
            let origin = ScriptOrigin::new(self.url.as_str());
            let blocked = parser_inserted
                && (by == Some(ParserKind::Xml) || nesting <= 1)
                && self.has_script_blocking_sheets();
            if let Some(state) = self.scripts.elements.get_mut(&node) {
                state.result = ScriptResult::Ready(ClassicScript { source, origin });
                if blocked {
                    state.ready_to_be_parser_executed = true;
                }
            }
            if blocked {
                self.scripts.blocking = Some(node);
                return Prepared::Nothing;
            }
            return Prepared::Execute;
        };
        // Step 31: an external classic script.
        let url = if src.is_empty() {
            None
        } else {
            self.resolve(&src)
        };
        let Some(url) = url else {
            // Step 31.2–31.4: an empty or invalid `src` queues a task to
            // fire `error` at the element; the script never runs and blocks
            // nothing.
            self.load_failed(&src, "invalid script URL".to_string());
            return Prepared::QueueError;
        };
        if let Some(state) = self.scripts.elements.get_mut(&node) {
            state.from_external_file = true;
        }
        self.fetch_script(node, url, encoding);
        // Step 33.
        if has_async || force_async {
            self.scripts.asap.push(node);
        } else if !parser_inserted {
            self.scripts.in_order.push_back(node);
        } else if has_defer {
            self.scripts.deferred.push_back(node);
        } else {
            self.scripts.blocking = Some(node);
        }
        Prepared::Nothing
    }

    /// HTML §4.12.1.1 "prepare the script element" steps 1–13 for script
    /// elements in the subtrees `roots` that a script inserted into a
    /// document other than the page's (`createHTMLDocument()`, `new
    /// Document()`): they become "already started" there, and step 16
    /// (scripting is disabled for a document without a browsing context)
    /// stops them, so they never run, even if moved into the page's
    /// document later. Script elements whose children changed count too.
    ///
    /// O(1) per root outside such a document: a node in a document's tree
    /// has that document as its node document, and whether its root is a
    /// document at all is a bit the tree keeps (no walk to the root).
    fn mark_foreign_scripts(&mut self, roots: &[NodeId]) {
        let page_root = self.doc.root();
        let mut scripts: Vec<NodeId> = Vec::new();
        for &root in roots {
            if self.doc.get(root).is_none()
                || self.doc.node_document(root) == page_root
                || !self.doc.in_document_tree(root)
            {
                continue;
            }
            if let Some(parent) = self.doc.parent(root)
                && self.doc.is_html_element(parent, &atoms::SCRIPT)
            {
                scripts.push(parent);
            }
            scripts.extend(
                self.doc
                    .descendants(root)
                    .filter(|&n| self.doc.is_html_element(n, &atoms::SCRIPT)),
            );
        }
        for node in scripts {
            let Some(el) = self.doc.element(node) else {
                continue;
            };
            let has_src = el.has_attr(&atoms::SRC);
            let ty = script_type(
                el.get_attr(&atoms::TYPE),
                el.get_attr(&ferrite_dom::Atom::from("language")),
            );
            if ty.is_none() || (!has_src && child_text_content(&self.doc, node).is_empty()) {
                continue;
            }
            self.mark_script_already_started(node);
        }
    }

    /// The source of an external classic script arrived (or failed): HTML
    /// §8.1 "fetch a classic script" (the response's `charset`, else
    /// `encoding`, decodes it; a BOM wins) and "mark as ready".
    pub(crate) fn script_fetched(
        &mut self,
        node: NodeId,
        url: &str,
        encoding: &'static Encoding,
        result: Result<Box<Response>, NetError>,
    ) {
        let outcome = match result {
            Ok(response) if response.head.ok() => match script_mime_allowed(&response) {
                Ok(()) => {
                    let mime = response.head.mime_type();
                    let encoding = mime
                        .as_ref()
                        .and_then(|m| m.charset())
                        .and_then(|c| Encoding::for_label(c.trim().as_bytes()))
                        .unwrap_or(encoding);
                    let (text, _, _) = encoding.decode(&response.body);
                    let final_url = &response.head.url;
                    // HTML §8.1.4.1 "muted errors": the response is
                    // cross-origin (no CORS request is made, so a
                    // `crossorigin` attribute does not unmute it). `data:`
                    // responses are same-origin (Fetch "basic" tainting);
                    // `file:` scripts of `file:` documents count as
                    // same-origin.
                    let muted = !(final_url.scheme() == "data"
                        || (final_url.scheme() == "file" && self.url.scheme() == "file")
                        || final_url.origin() == self.url.origin());
                    Ok(ClassicScript {
                        source: text.into_owned(),
                        origin: ScriptOrigin {
                            name: url.to_string(),
                            start_line: 1,
                            muted_errors: muted,
                        },
                    })
                }
                Err(reason) => Err(reason),
            },
            Ok(response) => Err(crate::page::http_status_reason(&response)),
            Err(e) => Err(e.to_string()),
        };
        let result = match outcome {
            Ok(script) => ScriptResult::Ready(script),
            Err(reason) => {
                self.load_failed(url, reason);
                ScriptResult::Failed
            }
        };
        if let Some(state) = self.scripts.elements.get_mut(&node) {
            state.result = result;
            state.ready_to_be_parser_executed = true;
        }
    }

    /// HTML §4.12.1.1 "execute the script element" steps 1–6: take the
    /// script and make it the current script.
    fn begin_execution(&mut self, node: NodeId) -> Execution {
        // Steps 1–2: a script moved into another document since it was
        // prepared does not run.
        let top = self.doc.root_node(node);
        if top != self.doc.root() && matches!(self.doc.node(top).data, NodeData::Document) {
            if let Some(state) = self.scripts.elements.get_mut(&node) {
                state.result = ScriptResult::Failed;
            }
            return Execution::Nothing;
        }
        let Some(state) = self.scripts.elements.get_mut(&node) else {
            return Execution::Nothing;
        };
        let script = match std::mem::replace(&mut state.result, ScriptResult::Failed) {
            ScriptResult::Ready(s) => s,
            // Step 4: the result is null.
            ScriptResult::Failed => return Execution::Failed,
            ScriptResult::Uninitialized => return Execution::Nothing,
        };
        // Step 5.
        let external = state.from_external_file;
        if external {
            self.scripts.ignore_destructive_writes += 1;
        }
        let previous = self.scripts.current.replace(node);
        Execution::Run {
            script,
            external,
            previous,
        }
    }

    /// Steps 6 (restoring the current script) and 7 of "execute the script
    /// element".
    fn end_execution(&mut self, external: bool, previous: Option<NodeId>) {
        self.scripts.current = previous;
        if external {
            self.scripts.ignore_destructive_writes =
                self.scripts.ignore_destructive_writes.saturating_sub(1);
        }
    }

    /// Whether `node`'s result is set (async and in-order scripts).
    fn script_has_result(&self, node: NodeId) -> bool {
        self.scripts
            .elements
            .get(&node)
            .is_none_or(ScriptElement::has_result)
    }

    /// HTML "ready to be parser-executed" (parser-blocking and deferred
    /// scripts).
    pub(crate) fn script_ready_for_parser(&self, node: NodeId) -> bool {
        self.scripts
            .elements
            .get(&node)
            .is_none_or(|s| s.ready_to_be_parser_executed)
    }

    /// The pending parsing-blocking script, if it can run now (its source
    /// is ready and no style sheet blocks scripts); it is no longer
    /// pending.
    pub(crate) fn take_ready_blocking_script(&mut self) -> Option<NodeId> {
        let node = self.scripts.blocking?;
        if !self.script_ready_for_parser(node) || self.has_script_blocking_sheets() {
            return None;
        }
        self.scripts.blocking = None;
        Some(node)
    }

    /// Whether a parsing-blocking script is pending.
    pub(crate) fn has_blocking_script(&self) -> bool {
        self.scripts.blocking.is_some()
    }
}

/// Fire a simple event named `type_` at the script element `node`
/// (`load`, `error`: no bubbling, not cancelable).
fn fire_at_script(realm: &mut dyn Realm, host: &ScriptHost, node: NodeId, type_: &str) {
    fire_event(
        realm,
        host,
        EventTarget::Node(node),
        type_,
        Flags::default(),
        EventInit::Plain,
    );
}

/// Prepare `node` ("prepare the script element") and execute it if it
/// must run immediately.
pub(crate) fn prepare(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    node: NodeId,
    by: Option<ParserKind>,
) {
    let prepared = {
        let Some(mut page) = host.page().try_borrow_mut() else {
            return;
        };
        let nesting = page.parser.as_ref().map_or(0, |p| p.nesting());
        page.prepare_script(node, by, nesting)
    };
    match prepared {
        Prepared::Nothing => {}
        Prepared::Execute => execute_script_element(realm, host, node),
        Prepared::QueueError => {
            // "Queue an element task on the DOM manipulation task source
            // given el to fire an event named error at el."
            let task: Task =
                Box::new(move |realm, host| fire_at_script(realm, host, node, "error"));
            host.bindings
                .event_loop
                .borrow_mut()
                .queue_task(TaskSource::DomManipulation, task);
        }
    }
}

/// HTML §4.12.1.1 "execute the script element": run the script as the
/// current script, then fire `load` at an external script's element; a
/// script whose fetch failed fires `error` instead.
pub(crate) fn execute_script_element(realm: &mut dyn Realm, host: &ScriptHost, node: NodeId) {
    let execution = match host.page().try_borrow_mut() {
        Some(mut page) => page.begin_execution(node),
        None => Execution::Nothing,
    };
    match execution {
        Execution::Nothing => {}
        Execution::Failed => fire_at_script(realm, host, node, "error"),
        Execution::Run {
            script,
            external,
            previous,
        } => {
            host.run_classic_script(realm, &script.source, &script.origin);
            if let Some(mut page) = host.page().try_borrow_mut() {
                page.end_execution(external, previous);
            }
            // Step 8.
            if external {
                fire_at_script(realm, host, node, "load");
            }
        }
    }
}

/// Prepare the script elements that scripts inserted (or gave children or
/// a `src`), in order. Not re-entered by the scripts it runs.
pub(crate) fn prepare_dynamic(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    if host.preparing.replace(true) {
        return false;
    }
    let mut progressed = false;
    while !host.budget_spent() {
        let next = host
            .page()
            .try_borrow_mut()
            .and_then(|mut p| p.scripts.pop_dynamic());
        let Some(node) = next else {
            break;
        };
        progressed = true;
        prepare(realm, host, node, None);
    }
    host.preparing.set(false);
    progressed
}

/// The post-connection steps for nodes script inserted
/// ([`super::bindings::post_insert`]; DOM §4.2.3 "insert", and the script
/// element's post-connection steps in HTML §4.12.1.1): turn the pending
/// DOM changes into script element notifications, then prepare the script
/// elements that became ready, in tree order, before the inserting call
/// returns (an inline script inserted by `appendChild` has run when
/// `appendChild` returns; an external one has started fetching).
///
/// Script elements inserted into a document created by script never run.
/// Beyond [`MAX_SYNC_SCRIPT_NESTING`] nested script executions, or once
/// this turn's script budget is spent, the script elements wait in the
/// queue for the running scripts to return.
pub(crate) fn post_insert(realm: &mut dyn Realm, host: &ScriptHost, nodes: &[NodeId]) {
    if nodes.is_empty() {
        return;
    }
    let ready: Vec<NodeId> = {
        let Some(mut page) = host.page().try_borrow_mut() else {
            return;
        };
        if !page.scripts.enabled() {
            page.apply_mutations();
            return;
        }
        page.mark_foreign_scripts(nodes);
        let before = page.scripts.dynamic.len();
        page.apply_mutations();
        let at = before.min(page.scripts.dynamic.len());
        page.scripts.dynamic.split_off(at).into()
    };
    if ready.is_empty() {
        return;
    }
    if host.depth.get() >= MAX_SYNC_SCRIPT_NESTING {
        report(
            CompatArea::Script,
            "deeply nested script insertion (the inserted script runs once the running scripts return)",
            "",
        );
    }
    let mut ready = ready.into_iter();
    while host.depth.get() < MAX_SYNC_SCRIPT_NESTING && !host.budget_spent() {
        let Some(node) = ready.next() else {
            break;
        };
        if let Some(mut page) = host.page().try_borrow_mut() {
            page.scripts.queued.remove(&node);
        }
        prepare(realm, host, node, None);
    }
    // What could not run now goes back to the queue, still in order.
    let rest: Vec<NodeId> = ready.collect();
    if !rest.is_empty()
        && let Some(mut page) = host.page().try_borrow_mut()
    {
        page.scripts.dynamic.extend(rest);
    }
}

/// Prepare the script elements of a prebuilt (XML) document in tree
/// order, each waiting for the previous parsing-blocking one, then finish
/// "parsing".
fn prepare_prebuilt(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    let mut progressed = false;
    loop {
        if host.budget_spent() {
            return progressed;
        }
        enum Next {
            Execute(NodeId),
            Prepare(NodeId),
            Finish,
            Wait,
        }
        let next = {
            let Some(mut page) = host.page().try_borrow_mut() else {
                return progressed;
            };
            if page.phase != LoadPhase::Parsing || page.parser.is_some() {
                return progressed;
            }
            if page.has_blocking_script() {
                match page.take_ready_blocking_script() {
                    Some(n) => Next::Execute(n),
                    None => Next::Wait,
                }
            } else if let Some(n) = page.scripts.prebuilt.pop_front() {
                Next::Prepare(n)
            } else {
                Next::Finish
            }
        };
        match next {
            Next::Execute(n) => execute_script_element(realm, host, n),
            Next::Prepare(n) => prepare(realm, host, n, Some(ParserKind::Xml)),
            Next::Finish => {
                if let Some(mut page) = host.page().try_borrow_mut() {
                    page.parsing_finished();
                }
                return true;
            }
            Next::Wait => return progressed,
        }
        progressed = true;
    }
}

/// Run the async scripts whose source is ready, and the in-order scripts
/// at the head of their list (HTML §4.12.1.1 step 33).
fn run_async_and_in_order(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    let mut progressed = false;
    while !host.budget_spent() {
        let next = {
            let Some(mut page) = host.page().try_borrow_mut() else {
                break;
            };
            let ready = page
                .scripts
                .asap
                .iter()
                .position(|&n| page.script_has_result(n));
            if let Some(i) = ready {
                Some(page.scripts.asap.remove(i))
            } else if let Some(&front) = page.scripts.in_order.front()
                && page.script_has_result(front)
            {
                page.scripts.in_order.pop_front()
            } else {
                None
            }
        };
        let Some(node) = next else {
            break;
        };
        progressed = true;
        execute_script_element(realm, host, node);
    }
    progressed
}

/// HTML §3.1 "current document readiness": when the readiness changed
/// since it was last announced, fire `readystatechange` at the document
/// (no bubbling, not cancelable). Returns whether it fired.
fn announce_readiness(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    let document = {
        let Some(mut page) = host.page().try_borrow_mut() else {
            return false;
        };
        let now = page.ready_state();
        let announced = page
            .scripts
            .announced
            .unwrap_or(DocumentReadyState::Loading);
        if now == announced {
            return false;
        }
        page.scripts.announced = Some(now);
        page.doc.root()
    };
    fire_event(
        realm,
        host,
        EventTarget::Node(document),
        "readystatechange",
        Flags::default(),
        EventInit::Plain,
    );
    true
}

/// HTML §13.2.7 "the end" steps 6–7, once nothing delays the load event:
/// readiness "complete" (`readystatechange`), `load` at the window with
/// the document as its target, then `pageshow` (HTML "fire a page
/// transition event": a `PageTransitionEvent` with `persisted` false that
/// bubbles and is cancelable, also with the document as target).
fn fire_load(realm: &mut dyn Realm, host: &ScriptHost, document: NodeId) {
    let _loading = super::bindings::navigation::during_load_event(host);
    fire_event(
        realm,
        host,
        EventTarget::Node(document),
        "readystatechange",
        Flags::default(),
        EventInit::Plain,
    );
    fire_event(
        realm,
        host,
        EventTarget::Window,
        "load",
        Flags::default(),
        EventInit::Plain,
    );
    fire_event(
        realm,
        host,
        EventTarget::Window,
        "pageshow",
        Flags {
            bubbles: true,
            cancelable: true,
            composed: false,
        },
        EventInit::PageTransitionEvent { persisted: false },
    );
}

/// HTML §7.4.2.3 "checking if unloading is canceled" for a navigation
/// away from the document: fire `beforeunload` (a cancelable
/// `BeforeUnloadEvent`) at the window. Returns false when a listener
/// canceled it or set `returnValue`, which is when a browser would ask the
/// user to confirm; there is no such prompt here (the specification lets
/// the user agent skip it), so the caller logs that and navigates.
///
/// The document's unload counter is raised while the listeners run (steps
/// 5–7 of "checking if unloading is canceled"), so hyperlinks they
/// activate are not followed (HTML §7.4.2.2 "navigate").
pub(crate) fn before_unload(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    events::with_unload_counter(host, || {
        fire_event(
            realm,
            host,
            EventTarget::Window,
            "beforeunload",
            Flags {
                bubbles: false,
                cancelable: true,
                composed: false,
            },
            EventInit::BeforeUnloadEvent,
        )
    })
    .unwrap_or(true)
}

/// HTML §7.4.6.3 "unload a document" for a document being replaced:
/// `pagehide` (a page transition event with `persisted` false, fired only
/// if the document was shown: its load completed) and then `unload`, both
/// at the window with the document as their target, with the document's
/// unload counter raised (steps 4 and 11), so hyperlinks their listeners
/// activate are not followed.
pub(crate) fn unload(realm: &mut dyn Realm, host: &ScriptHost) {
    events::with_unload_counter(host, || {
        if host.ready_state() == DocumentReadyState::Complete {
            fire_event(
                realm,
                host,
                EventTarget::Window,
                "pagehide",
                Flags {
                    bubbles: true,
                    cancelable: true,
                    composed: false,
                },
                EventInit::PageTransitionEvent { persisted: false },
            );
        }
        fire_event(
            realm,
            host,
            EventTarget::Window,
            "unload",
            Flags::default(),
            EventInit::Plain,
        );
    });
}

/// HTML §13.2.7 "the end" from step 3 on: run the deferred scripts in
/// order (each once its source is ready and no style sheet blocks
/// scripts), then fire `DOMContentLoaded`, then wait for the async and
/// in-order scripts, then for the subresources that delay the load event,
/// then fire `load`. Readiness changes are announced as they happen.
fn the_end(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    enum Next {
        Run(NodeId),
        DomContentLoaded(NodeId),
        Load(NodeId),
        Continue,
    }
    let mut progressed = false;
    loop {
        if host.budget_spent() {
            return progressed;
        }
        // Steps 1–2 (readiness "interactive", set when parsing stopped) are
        // announced before the deferred scripts run.
        if announce_readiness(realm, host) {
            progressed = true;
            continue;
        }
        let next = {
            let Some(mut page) = host.page().try_borrow_mut() else {
                return progressed;
            };
            let phase = page.phase;
            match phase {
                // Step 3.
                LoadPhase::Deferred => match page.scripts.deferred.front().copied() {
                    Some(n) => {
                        if !page.script_ready_for_parser(n) || page.has_script_blocking_sheets() {
                            return progressed;
                        }
                        page.scripts.deferred.pop_front();
                        Next::Run(n)
                    }
                    None => {
                        // Step 4.
                        page.mark_dom_content_loaded();
                        Next::DomContentLoaded(page.doc.root())
                    }
                },
                // Step 5.
                LoadPhase::AsyncScripts => {
                    if !page.scripts.asap.is_empty() || !page.scripts.in_order.is_empty() {
                        return progressed;
                    }
                    page.phase = LoadPhase::Load;
                    Next::Continue
                }
                // Step 6: images that style sheets reference delay the load
                // event too, and only a restyle finds them.
                LoadPhase::Load => {
                    if page.is_loading() {
                        return progressed;
                    }
                    page.update_style();
                    if page.is_loading() {
                        return progressed;
                    }
                    // Step 7.
                    page.mark_load_complete();
                    page.scripts.announced = Some(DocumentReadyState::Complete);
                    Next::Load(page.doc.root())
                }
                LoadPhase::Parsing | LoadPhase::Complete => return progressed,
            }
        };
        progressed = true;
        match next {
            Next::Run(n) => execute_script_element(realm, host, n),
            Next::DomContentLoaded(document) => {
                fire_event(
                    realm,
                    host,
                    EventTarget::Node(document),
                    "DOMContentLoaded",
                    Flags {
                        bubbles: true,
                        cancelable: false,
                        composed: false,
                    },
                    EventInit::Plain,
                );
            }
            Next::Load(document) => fire_load(realm, host, document),
            Next::Continue => {}
        }
    }
}

/// Run whatever script work can progress (see
/// [`super::ScriptRuntime::process`]).
pub(crate) fn process(realm: &mut dyn Realm, host: &ScriptHost) {
    // Script changes since the last turn may have removed the focused
    // element.
    interaction::focus::fixup(host);
    loop {
        if host.budget_spent() {
            return;
        }
        let mut progressed = prepare_dynamic(realm, host);
        progressed |= prepare_prebuilt(realm, host);
        progressed |= super::parse::run_parser(realm, host);
        // "Interactive" is announced as soon as parsing stops, before any
        // async script that was waiting runs.
        progressed |= announce_readiness(realm, host);
        progressed |= run_async_and_in_order(realm, host);
        progressed |= the_end(realm, host);
        if !progressed {
            return;
        }
    }
}

/// HTML §8.4.3 "document write steps" for `text`.
pub(crate) fn document_write(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    text: &str,
) -> Result<(), DocumentWriteError> {
    {
        let Some(mut page) = host.page().try_borrow_mut() else {
            return Ok(());
        };
        // Step 1.
        if page.doc.kind == DocumentKind::Xml {
            return Err(DocumentWriteError::InvalidState);
        }
        // Steps 3–4: no insertion point (the parser finished or was
        // aborted, or no parser-inserted script is running).
        let has_insertion_point = page
            .parser
            .as_ref()
            .is_some_and(|p| p.has_insertion_point());
        if !has_insertion_point {
            if page.scripts.ignore_destructive_writes > 0 {
                report(
                    CompatArea::Script,
                    "document.write from an asynchronous or deferred script (ignored)",
                    "",
                );
            } else {
                report(
                    CompatArea::Script,
                    "document.write without an insertion point (document.open is not supported; ignored)",
                    "",
                );
            }
            return Ok(());
        }
        // The running script's own DOM changes are not parser-inserted.
        page.apply_mutations();
        // Step 5.
        let inserted = page.parser.as_mut().is_some_and(|p| p.insert(text));
        if !inserted {
            report(
                CompatArea::Script,
                "document.write input limit reached (rest ignored)",
                "",
            );
            return Ok(());
        }
        // Step 6: with a pending parsing-blocking script the input waits.
        if page.has_blocking_script() {
            return Ok(());
        }
    }
    super::parse::parse_to_insertion_point(realm, host);
    // The insertions queue the mutation observer microtask (DOM §4.3.2)
    // now, ahead of microtasks the writing script queues after this.
    super::bindings::mutation_observer::flush(realm, host);
    Ok(())
}
