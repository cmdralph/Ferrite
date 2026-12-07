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
//! - a script element inserted by a script is prepared when that script
//!   returns (the DOM change reaches the engine through the mutation
//!   journal), not synchronously during the insertion;
//! - script elements of documents built before the page exists (XML) are
//!   prepared in tree order once the page is committed, as if the XML
//!   parser had stopped at each one.

use std::collections::{HashMap, VecDeque};

use encoding_rs::Encoding;
use ferrite_dom::{DocumentKind, NodeId, atoms};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_net::{NetError, Response};
use ferrite_script::{Realm, ScriptOrigin};

use super::ScriptHost;
use super::parse::LoadPhase;
use crate::page::{Page, child_text_content};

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
    /// script returns.
    dynamic: VecDeque<NodeId>,
    /// Script elements of a document built before the page (XML), to be
    /// prepared in tree order.
    prebuilt: VecDeque<NodeId>,
    /// `document.currentScript`.
    current: Option<NodeId>,
    /// HTML "ignore-destructive-writes counter".
    ignore_destructive_writes: u32,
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
        if !el.already_started && !el.parser_inserted && !self.scripts.dynamic.contains(&node) {
            self.scripts.dynamic.push_back(node);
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
        if !el.already_started && !el.parser_inserted && !self.scripts.dynamic.contains(&node) {
            self.scripts.dynamic.push_back(node);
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
            && !self.scripts.dynamic.contains(&node)
        {
            self.scripts.dynamic.push_back(node);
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
    /// parser's script nesting level. Returns true when the script must be
    /// executed now ("immediately execute the script element").
    fn prepare_script(&mut self, node: NodeId, by: Option<ParserKind>, nesting: u32) -> bool {
        if !self.scripts.enabled {
            return false;
        }
        let Some(el) = self.doc.element(node) else {
            return false;
        };
        if !self.doc.is_html_element(node, &atoms::SCRIPT) {
            return false;
        }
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
            return false;
        }
        // Steps 4–6: clear the parser document (restored in step 15).
        let parser_document = state.parser_inserted;
        state.parser_inserted = false;
        if parser_document && !has_async {
            state.force_async = true;
        }
        // Steps 8–9.
        if (src.is_none() && source.is_empty()) || !connected {
            return false;
        }
        // Steps 10–14.
        let Some(ty) = ty else {
            return false;
        };
        // Steps 15–16.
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
                return false;
            }
            ScriptType::ImportMap => {
                report(CompatArea::Script, "import maps are not supported yet", "");
                return false;
            }
        }
        // Step 22: legacy `event`/`for` attributes.
        if let (Some(event), Some(for_attr)) = (&event, &for_attr) {
            let ws = |c: char| c.is_ascii_whitespace();
            if !for_attr.trim_matches(ws).eq_ignore_ascii_case("window") {
                return false;
            }
            let event = event.trim_matches(ws);
            if !event.eq_ignore_ascii_case("onload") && !event.eq_ignore_ascii_case("onload()") {
                return false;
            }
        }
        // Step 23: the `charset` attribute's encoding, else the document's.
        let encoding = charset
            .and_then(|c| Encoding::for_label(c.trim().as_bytes()))
            .unwrap_or(self.encoding());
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
                return false;
            }
            return true;
        };
        // Step 31: an external classic script.
        let url = if src.is_empty() {
            None
        } else {
            self.resolve(&src)
        };
        let Some(url) = url else {
            // "Fire an event named error at el" (no events yet): the script
            // never runs and blocks nothing.
            self.load_failed(&src, "invalid script URL".to_string());
            return false;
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
        false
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

    /// HTML §4.12.1.1 "execute the script element" steps 1–6.2: take the
    /// script and make it the current script. `None` when there is nothing
    /// to run (a failed fetch: the error event is not fired yet).
    fn begin_execution(&mut self, node: NodeId) -> Option<(ClassicScript, bool, Option<NodeId>)> {
        let state = self.scripts.elements.get_mut(&node)?;
        let script = match std::mem::replace(&mut state.result, ScriptResult::Failed) {
            ScriptResult::Ready(s) => s,
            ScriptResult::Failed | ScriptResult::Uninitialized => return None,
        };
        let external = state.from_external_file;
        if external {
            self.scripts.ignore_destructive_writes += 1;
        }
        let previous = self.scripts.current.replace(node);
        Some((script, external, previous))
    }

    /// Steps 6.4 and 7 of "execute the script element".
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

/// Prepare `node` ("prepare the script element") and execute it if it
/// must run immediately.
pub(crate) fn prepare(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    node: NodeId,
    by: Option<ParserKind>,
) {
    let run = {
        let Some(mut page) = host.page().try_borrow_mut() else {
            return;
        };
        let nesting = page.parser.as_ref().map_or(0, |p| p.nesting());
        page.prepare_script(node, by, nesting)
    };
    if run {
        execute_script_element(realm, host, node);
    }
}

/// HTML §4.12.1.1 "execute the script element".
pub(crate) fn execute_script_element(realm: &mut dyn Realm, host: &ScriptHost, node: NodeId) {
    let begun = match host.page().try_borrow_mut() {
        Some(mut page) => page.begin_execution(node),
        None => None,
    };
    let Some((script, external, previous)) = begun else {
        return;
    };
    host.run_classic_script(realm, &script.source, &script.origin);
    if let Some(mut page) = host.page().try_borrow_mut() {
        page.end_execution(external, previous);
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
            .and_then(|mut p| p.scripts.dynamic.pop_front());
        let Some(node) = next else {
            break;
        };
        progressed = true;
        prepare(realm, host, node, None);
    }
    host.preparing.set(false);
    progressed
}

/// Post-connection steps for nodes script inserted
/// ([`super::bindings::post_insert`]): turn the pending mutations into
/// script-element notifications now, then prepare the script elements that
/// became connected.
pub(crate) fn post_insert(realm: &mut dyn Realm, host: &ScriptHost, nodes: &[NodeId]) {
    if nodes.is_empty() {
        return;
    }
    if let Some(mut page) = host.page().try_borrow_mut() {
        page.apply_mutations();
    }
    prepare_dynamic(realm, host);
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

/// HTML §13.2.7 "the end" from step 3 on: run the deferred scripts in
/// order (each once its source is ready and no style sheet blocks
/// scripts), then DOMContentLoaded, then wait for the async and in-order
/// scripts, then the load phase.
fn the_end(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    let mut progressed = false;
    loop {
        if host.budget_spent() {
            return progressed;
        }
        let run = {
            let Some(mut page) = host.page().try_borrow_mut() else {
                return progressed;
            };
            let phase = page.phase;
            match phase {
                LoadPhase::Deferred => match page.scripts.deferred.front().copied() {
                    Some(n) => {
                        if !page.script_ready_for_parser(n) || page.has_script_blocking_sheets() {
                            return progressed;
                        }
                        page.scripts.deferred.pop_front();
                        Some(n)
                    }
                    None => {
                        page.mark_dom_content_loaded();
                        None
                    }
                },
                LoadPhase::AsyncScripts => {
                    if !page.scripts.asap.is_empty() || !page.scripts.in_order.is_empty() {
                        return progressed;
                    }
                    page.phase = LoadPhase::Load;
                    None
                }
                LoadPhase::Parsing | LoadPhase::Load | LoadPhase::Complete => return progressed,
            }
        };
        progressed = true;
        if let Some(n) = run {
            execute_script_element(realm, host, n);
        }
    }
}

/// Run whatever script work can progress (see
/// [`super::ScriptRuntime::process`]).
pub(crate) fn process(realm: &mut dyn Realm, host: &ScriptHost) {
    loop {
        if host.budget_spent() {
            return;
        }
        let mut progressed = prepare_dynamic(realm, host);
        progressed |= prepare_prebuilt(realm, host);
        progressed |= super::parse::run_parser(realm, host);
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
    Ok(())
}
