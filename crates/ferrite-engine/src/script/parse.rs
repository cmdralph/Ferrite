//! The streaming HTML parser driver for documents with scripting enabled
//! (HTML §13.2 "parsing HTML documents" with script execution).
//!
//! The response body arrives whole (the network layer delivers complete
//! bodies); it is sniffed and decoded exactly as without scripting
//! (`crate::documents::html_document`: HTML §13.2.3.2 sniffing, and one
//! restart from the bytes when a `<meta>` declares another encoding while
//! the confidence is tentative). Parsing runs until the first script end
//! tag before the page exists, so the common `<meta charset>` restart
//! costs nothing; the page is then committed with the partially parsed
//! document and parsing resumes, pausing for parser-blocking scripts
//! (HTML §13.2.6.4.8, the "text" insertion mode's `</script>` steps). A
//! declaration found after a script ran restarts by committing the
//! document again from its bytes, as step 6 of "change the encoding"
//! (§13.2.3.4) navigates again.
//!
//! Input is fed to the tokenizer in pieces that end just after each script
//! end tag candidate, so when a script runs everything after its end tag
//! is still in this driver's input stream: the insertion point (HTML
//! §13.2 "insertion point") is the front of the unfed input, and
//! `document.write` (HTML §8.4.3) inserts there. Nested writes keep a stack
//! of insertion points, each measured as the number of input bytes after
//! it (feeding from the front and inserting before it leave that count
//! unchanged).
//!
//! The document readiness and the phases of HTML §13.2.7 "the end" are
//! tracked by [`LoadPhase`]. With scripting enabled the events of "the
//! end" (`readystatechange`, `DOMContentLoaded`, `load`, `pageshow`) are
//! fired by `super::loading` as the phases advance; without scripting no
//! realm exists and nothing is fired.

use std::time::{Duration, Instant};

use encoding_rs::Encoding;
use ferrite_dom::{Document, NodeId};
use ferrite_html::encoding::{Confidence, EncodingChange, change_the_encoding, sniff};
use ferrite_html::{ParseOptions, Parser, ParserStatus};
use ferrite_script::Realm;

use super::ScriptHost;
use super::loading::{ParserKind, execute_script_element, prepare};
use crate::page::Page;

/// Bound on input added by `document.write` and not yet parsed, with what
/// the parser holds of a comment, a tag… that has not ended.
const MAX_WRITTEN_BYTES: usize = 64 << 20;

/// Consumed `document.write` input is dropped from the buffer once it is
/// this large.
const COMPACT_WRITTEN_BYTES: usize = 64 << 10;

/// HTML §3.1 "current document readiness" (`document.readyState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DocumentReadyState {
    Loading,
    Interactive,
    Complete,
}

impl DocumentReadyState {
    /// The `document.readyState` string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Interactive => "interactive",
            Self::Complete => "complete",
        }
    }
}

/// Where a document is in its load (HTML §13.2.7 "the end").
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LoadPhase {
    /// The parser is running (readiness "loading").
    Parsing,
    /// Parsing stopped: deferred scripts run (readiness "interactive").
    Deferred,
    /// DOMContentLoaded happened: async and in-order scripts finish.
    AsyncScripts,
    /// Waiting for the subresources that delay the load event.
    Load,
    /// The load event point passed, or loading was aborted (readiness
    /// "complete").
    Complete,
}

/// Why [`ParserState::step`] stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// A parser-inserted script's end tag was processed.
    Script(NodeId),
    /// The input up to the insertion point has been parsed.
    Consumed,
    /// Parsing finished.
    Done,
    /// A `<meta>` declared another encoding while the confidence was
    /// tentative.
    Encoding(&'static Encoding),
}

/// The HTML parser of a document being parsed, with its input stream.
pub(crate) struct ParserState {
    parser: Parser,
    /// The decoded response body, and how much of it was fed.
    input: String,
    fed: usize,
    /// The end of the input was signalled to the tokenizer.
    ended: bool,
    /// `document.write` input; `written[written_pos..]` is not fed yet and
    /// precedes `input[fed..]` in the input stream.
    written: String,
    written_pos: usize,
    /// Insertion points, innermost last, as input stream bytes after each.
    insertion_points: Vec<usize>,
    /// HTML "script nesting level".
    nesting: u32,
    /// A script end tag processed before the page existed.
    pending_end_tag: Option<NodeId>,
    encoding: &'static Encoding,
    tentative: bool,
    /// The response body while the encoding is tentative.
    bytes: Option<Vec<u8>>,
    /// A late encoding declaration asks for the document to be committed
    /// again in this encoding.
    restart: Option<&'static Encoding>,
    done: bool,
    /// Parse time before the page existed.
    elapsed: Duration,
}

/// The end of the next piece of `s` to feed: just past the `>` ending the
/// first script end tag candidate (`</script` followed by whitespace, `/`
/// or `>`, ASCII case-insensitively), or all of `s`. Extra cuts are
/// harmless: tokenization does not depend on chunk boundaries.
fn piece_end(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0;
    while let Some(off) = s.get(i..).and_then(|rest| rest.find("</")) {
        let at = i + off;
        let name = bytes.get(at + 2..).unwrap_or(&[]);
        if name.len() >= 6 && name[..6].eq_ignore_ascii_case(b"script") {
            match name.get(6) {
                Some(b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>') => {
                    let after = at + 8;
                    return match s.get(after..).and_then(|rest| rest.find('>')) {
                        Some(gt) => after + gt + 1,
                        None => s.len(),
                    };
                }
                None => return s.len(),
                Some(_) => {}
            }
        }
        i = at + 2;
    }
    s.len()
}

/// The largest char boundary of `s` at or below `i`.
fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

impl ParserState {
    fn new(input: String, encoding: &'static Encoding, tentative: bool) -> Self {
        let mut parser = Parser::new(ParseOptions { scripting: true });
        parser.set_encoding_confidence_tentative(tentative);
        Self {
            parser,
            input,
            fed: 0,
            ended: false,
            written: String::new(),
            written_pos: 0,
            insertion_points: Vec::new(),
            nesting: 0,
            pending_end_tag: None,
            encoding,
            tentative,
            bytes: None,
            restart: None,
            done: false,
            elapsed: Duration::ZERO,
        }
    }

    /// HTML "script nesting level".
    pub(crate) fn nesting(&self) -> u32 {
        self.nesting
    }

    /// Whether the insertion point is defined (a parser-executed script or
    /// a `document.write` is running).
    pub(crate) fn has_insertion_point(&self) -> bool {
        !self.insertion_points.is_empty()
    }

    /// Parsing finished (the document may still be loading).
    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    /// Parse time spent before the page existed.
    pub(crate) fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// Bytes of the input stream not fed to the tokenizer.
    fn remaining(&self) -> usize {
        (self.written.len() - self.written_pos) + (self.input.len() - self.fed)
    }

    /// "Let the insertion point be just before the next input character."
    fn push_insertion_point(&mut self) {
        let after = self.remaining();
        self.insertion_points.push(after);
    }

    /// Restore the previous insertion point.
    fn pop_insertion_point(&mut self) {
        self.insertion_points.pop();
    }

    /// Where the innermost insertion point is, from the front of the
    /// unfed input.
    fn insertion_offset(&self) -> Option<usize> {
        let after = *self.insertion_points.last()?;
        Some(self.remaining().saturating_sub(after))
    }

    /// HTML §8.4.3 step 5: insert `text` into the input stream just before
    /// the insertion point. False when the bound on pending written input
    /// is reached.
    pub(crate) fn insert(&mut self, text: &str) -> bool {
        self.insert_up_to(text, MAX_WRITTEN_BYTES)
    }

    fn insert_up_to(&mut self, text: &str, max_bytes: usize) -> bool {
        let Some(offset) = self.insertion_offset() else {
            return false;
        };
        let pending = self.written.len() - self.written_pos;
        let held = pending.saturating_add(self.parser.unfinished_bytes());
        if held.saturating_add(text.len()) > max_bytes {
            return false;
        }
        // Everything before an insertion point is written input.
        let at = floor_boundary(&self.written, self.written_pos + offset.min(pending));
        self.written.insert_str(at, text);
        true
    }

    /// Feed the next piece, not past `limit` bytes from the front. False
    /// when there is nothing (more) to feed.
    fn feed_piece(&mut self, limit: Option<usize>) -> bool {
        let limit = limit.unwrap_or(usize::MAX);
        let pending = self.written.len() - self.written_pos;
        if pending > 0 {
            let max = floor_boundary(&self.written, self.written_pos + limit.min(pending));
            if max <= self.written_pos {
                return false;
            }
            let start = self.written_pos;
            let cut = piece_end(&self.written[start..max]);
            self.parser.feed(&self.written[start..start + cut]);
            self.written_pos += cut;
            if self.written_pos == self.written.len() {
                self.written.clear();
                self.written_pos = 0;
            } else if self.written_pos >= COMPACT_WRITTEN_BYTES
                && self.written_pos * 2 >= self.written.len()
            {
                self.written.drain(..self.written_pos);
                self.written_pos = 0;
            }
            return true;
        }
        let max = floor_boundary(&self.input, self.fed.saturating_add(limit));
        if max <= self.fed {
            return false;
        }
        let start = self.fed;
        let cut = piece_end(&self.input[start..max]);
        self.parser.feed(&self.input[start..start + cut]);
        self.fed += cut;
        true
    }

    /// Run the parser until a script end tag, the end of parsing, an
    /// encoding change, or (`bounded`) the insertion point.
    fn step(&mut self, doc: &mut Document, bounded: bool) -> Status {
        loop {
            match self.parser.run(doc) {
                ParserStatus::PendingScript(node) => return Status::Script(node),
                ParserStatus::Done => {
                    self.done = true;
                    self.bytes = None;
                    return Status::Done;
                }
                ParserStatus::EncodingDeclared(declared) => {
                    self.tentative = false;
                    match change_the_encoding(self.encoding, declared) {
                        EncodingChange::Keep => self.bytes = None,
                        EncodingChange::Switch(new) => return Status::Encoding(new),
                    }
                }
                ParserStatus::NeedsInput => {
                    let limit = if bounded {
                        match self.insertion_offset() {
                            Some(l) => Some(l),
                            None => return Status::Consumed,
                        }
                    } else {
                        None
                    };
                    if self.feed_piece(limit) {
                        continue;
                    }
                    if bounded {
                        return Status::Consumed;
                    }
                    if self.ended {
                        // The tokenizer stopped short of end-of-file:
                        // finish the tree anyway.
                        self.parser.finish(doc);
                        self.done = true;
                        self.bytes = None;
                        return Status::Done;
                    }
                    self.parser.end();
                    self.ended = true;
                }
            }
        }
    }
}

/// Parse `bytes` (an HTML response body with `charset` from its
/// `Content-Type`; `certain`: the encoding is already known) up to the
/// first script end tag, sniffing and restarting like
/// `crate::documents::html_document`. Returns the document, the parser
/// state to continue with, and the encoding.
pub(crate) fn start_html_bytes(
    bytes: Vec<u8>,
    charset: Option<&str>,
    certain: Option<&'static Encoding>,
) -> (Document, ParserState, &'static Encoding) {
    let start = Instant::now();
    let (mut encoding, confidence) = match certain {
        Some(e) => (e, Confidence::Certain),
        None => sniff(&bytes, charset),
    };
    let mut tentative = confidence == Confidence::Tentative;
    let mut restarted = false;
    loop {
        let (text, used, _) = encoding.decode(&bytes);
        let mut state = ParserState::new(text.into_owned(), used, tentative);
        let mut doc = Document::new();
        match state.step(&mut doc, false) {
            Status::Encoding(new) if !restarted => {
                // HTML §13.2.3.4 step 6: re-parse from the bytes in the new
                // encoding, with confidence certain (at most once).
                encoding = new;
                tentative = false;
                restarted = true;
                continue;
            }
            Status::Script(node) => state.pending_end_tag = Some(node),
            // With confidence certain no declaration is reported.
            Status::Encoding(_) | Status::Done | Status::Consumed => {}
        }
        if state.tentative {
            state.bytes = Some(bytes);
        }
        state.elapsed = start.elapsed();
        return (doc, state, used);
    }
}

/// Parse decoded HTML `text` (no encoding to sniff) up to the first script
/// end tag.
pub(crate) fn start_html_text(text: &str) -> (Document, ParserState) {
    let start = Instant::now();
    let mut state = ParserState::new(text.to_string(), encoding_rs::UTF_8, false);
    let mut doc = Document::new();
    if let Status::Script(node) = state.step(&mut doc, false) {
        state.pending_end_tag = Some(node);
    }
    state.elapsed = start.elapsed();
    (doc, state)
}

impl Page {
    /// Run the parser over the next stretch of input, then apply what it
    /// inserted (style sheets, images, script elements: parser-inserted).
    fn parser_step(&mut self, bounded: bool) -> Option<Status> {
        let start = Instant::now();
        let parser = self.parser.as_mut()?;
        let status = parser.step(&mut self.doc, bounded);
        self.timings.parse += start.elapsed();
        self.apply_parser_mutations();
        Some(status)
    }

    /// HTML §13.2.6.5 "stop parsing" and §13.2.7 "the end" steps 1–2:
    /// readiness becomes "interactive"; the deferred scripts are next.
    /// Without scripting there are none, and the document goes straight
    /// on to waiting for its subresources.
    pub(crate) fn parsing_finished(&mut self) {
        if self.phase != LoadPhase::Parsing {
            return;
        }
        self.parser = None;
        self.phase = LoadPhase::Deferred;
        self.request_favicon();
        if !self.scripts.enabled() {
            self.mark_dom_content_loaded();
            self.phase = LoadPhase::Load;
        }
    }

    /// HTML §13.2.7 "the end" step 4: the DOMContentLoaded point. With
    /// scripting enabled, `super::loading` fires the event right after.
    pub(crate) fn mark_dom_content_loaded(&mut self) {
        self.timings.dom_content_loaded = self.since_created();
        self.phase = LoadPhase::AsyncScripts;
    }

    /// HTML §13.2.7 "the end" step 7: readiness becomes "complete" at the
    /// load event point. With scripting enabled, `super::loading` reaches
    /// this point itself and fires `readystatechange`, `load` and
    /// `pageshow` right after; the engine's later call is then a no-op.
    pub(crate) fn mark_load_complete(&mut self) {
        if self.phase == LoadPhase::Complete {
            return;
        }
        self.phase = LoadPhase::Complete;
        self.timings.load = self.since_created();
    }

    /// HTML §13.2.7 "abort a parser" (stop document loading): the input is
    /// discarded, queued scripts never run, readiness becomes "complete".
    pub(crate) fn abort_parser(&mut self) {
        self.parser = None;
        self.scripts.abort();
        self.phase = LoadPhase::Complete;
    }

    /// `document.readyState`.
    pub(crate) fn ready_state(&self) -> DocumentReadyState {
        match self.phase {
            LoadPhase::Parsing => DocumentReadyState::Loading,
            LoadPhase::Deferred | LoadPhase::AsyncScripts | LoadPhase::Load => {
                DocumentReadyState::Interactive
            }
            LoadPhase::Complete => DocumentReadyState::Complete,
        }
    }

    /// A late `<meta>` encoding declaration: the response body and the
    /// encoding to commit the document again with (the parser stops).
    pub(crate) fn take_restart(&mut self) -> Option<(Vec<u8>, &'static Encoding)> {
        let parser = self.parser.as_mut()?;
        let encoding = parser.restart.take()?;
        let bytes = parser.bytes.take()?;
        self.abort_parser();
        Some((bytes, encoding))
    }
}

/// Run `f` on the parser, if the document still has one.
fn with_parser<R>(host: &ScriptHost, f: impl FnOnce(&mut ParserState) -> R) -> Option<R> {
    let mut page = host.page().try_borrow_mut()?;
    page.parser.as_mut().map(f)
}

/// The tree builder's `</script>` steps (HTML §13.2.6.4.8) after it
/// processed a parser-inserted script's end tag: prepare the script at a
/// new insertion point with the nesting level raised. Returns true when a
/// parsing-blocking script is now pending inside a nested invocation (a
/// `document.write`): that invocation is aborted ("set the parser pause
/// flag to true, and abort the processing of any nested invocations of
/// the tokenizer").
fn script_end_tag(realm: &mut dyn Realm, host: &ScriptHost, node: NodeId) -> bool {
    // Step 1: "If the JavaScript execution context stack is empty, perform
    // a microtask checkpoint." A `document.write` from a running script
    // has a non-empty stack and leaves the microtasks alone.
    if host.depth.get() == 0 {
        host.microtask_checkpoint(realm);
    } else {
        // The insertions so far (DOM §4.3.2) queue the mutation observer
        // microtask now, ahead of what the nested script queues. This only
        // queues it; no script runs.
        super::bindings::mutation_observer::flush(realm, host);
    }
    with_parser(host, |p| {
        p.push_insertion_point();
        p.nesting += 1;
    });
    prepare(realm, host, node, Some(ParserKind::Html));
    let Some(mut page) = host.page().try_borrow_mut() else {
        return true;
    };
    let blocking = page.has_blocking_script();
    let Some(p) = page.parser.as_mut() else {
        return true;
    };
    p.nesting = p.nesting.saturating_sub(1);
    p.pop_insertion_point();
    blocking && p.nesting > 0
}

/// Run the pending parsing-blocking script (the "otherwise" branch of the
/// `</script>` steps, steps 9–13): at a new insertion point, nesting level
/// one.
fn run_blocking_script(realm: &mut dyn Realm, host: &ScriptHost, node: NodeId) {
    with_parser(host, |p| {
        p.push_insertion_point();
        p.nesting += 1;
    });
    execute_script_element(realm, host, node);
    with_parser(host, |p| {
        p.nesting = p.nesting.saturating_sub(1);
        p.pop_insertion_point();
    });
}

/// A late encoding declaration: stop and ask the engine to commit the
/// document again.
fn request_restart(host: &ScriptHost, encoding: &'static Encoding) {
    with_parser(host, |p| p.restart = Some(encoding));
}

fn finish_parsing(host: &ScriptHost) {
    if let Some(mut page) = host.page().try_borrow_mut() {
        page.parsing_finished();
    }
}

/// Run the parser from the top level (no script running) until it waits
/// for a parsing-blocking script, finishes, or this turn's script budget
/// is spent. Returns whether anything happened.
pub(crate) fn run_parser(realm: &mut dyn Realm, host: &ScriptHost) -> bool {
    enum Next {
        EndTag(NodeId),
        Blocking(NodeId),
        Step(Status),
        Wait,
    }
    let mut progressed = false;
    loop {
        if host.budget_spent() {
            return progressed;
        }
        let next = {
            let Some(mut page) = host.page().try_borrow_mut() else {
                return progressed;
            };
            let Some(parser) = page.parser.as_mut() else {
                return progressed;
            };
            if parser.nesting > 0 || parser.restart.is_some() || parser.done {
                return progressed;
            }
            if let Some(node) = parser.pending_end_tag.take() {
                Next::EndTag(node)
            } else if page.has_blocking_script() {
                match page.take_ready_blocking_script() {
                    Some(node) => Next::Blocking(node),
                    None => Next::Wait,
                }
            } else {
                match page.parser_step(false) {
                    Some(status) => Next::Step(status),
                    None => Next::Wait,
                }
            }
        };
        match next {
            Next::Wait => return progressed,
            Next::EndTag(node) | Next::Step(Status::Script(node)) => {
                script_end_tag(realm, host, node);
            }
            Next::Blocking(node) => run_blocking_script(realm, host, node),
            Next::Step(Status::Done) => {
                finish_parsing(host);
                return true;
            }
            Next::Step(Status::Consumed) => {}
            Next::Step(Status::Encoding(encoding)) => {
                request_restart(host, encoding);
                return true;
            }
        }
        progressed = true;
    }
}

/// HTML §8.4.3 step 6: parse the written input up to the insertion point,
/// or until a parsing-blocking script aborts this nested invocation.
pub(crate) fn parse_to_insertion_point(realm: &mut dyn Realm, host: &ScriptHost) {
    loop {
        let status = {
            let Some(mut page) = host.page().try_borrow_mut() else {
                return;
            };
            match page.parser.as_ref() {
                Some(p) if p.has_insertion_point() && p.restart.is_none() && !p.done => {}
                _ => return,
            }
            page.parser_step(true)
        };
        match status {
            None | Some(Status::Consumed) => return,
            Some(Status::Script(node)) => {
                if script_end_tag(realm, host, node) {
                    return;
                }
            }
            Some(Status::Done) => {
                finish_parsing(host);
                return;
            }
            Some(Status::Encoding(encoding)) => {
                request_restart(host, encoding);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_end_after_script_end_tag_candidates() {
        let s = "<p>a</p><script>x</script ><p>b</SCRIPT>c</scripty></script";
        let first = piece_end(s);
        assert_eq!(&s[..first], "<p>a</p><script>x</script >");
        let rest = &s[first..];
        let second = piece_end(rest);
        assert_eq!(&rest[..second], "<p>b</SCRIPT>");
        let rest = &rest[second..];
        // `</scripty` is no candidate; a candidate cut at the end takes all.
        assert_eq!(piece_end(rest), rest.len());
        assert_eq!(piece_end("no scripts"), 10);
        assert_eq!(piece_end("</script"), 8);
        assert_eq!(piece_end("é</script/x>é"), "é</script/x>".len());
    }

    #[test]
    fn insertion_points_survive_feeding_and_nested_writes() {
        let mut state = ParserState::new("REST".to_string(), encoding_rs::UTF_8, false);
        state.push_insertion_point();
        assert!(state.insert("ab"));
        assert_eq!(state.insertion_offset(), Some(2));
        // A nested insertion point inside the written text.
        assert!(state.feed_piece(Some(1)));
        state.push_insertion_point();
        assert!(state.insert("X"));
        assert_eq!(&state.written[state.written_pos..], "Xb");
        state.pop_insertion_point();
        assert_eq!(state.insertion_offset(), Some(2));
        state.pop_insertion_point();
        assert_eq!(state.remaining(), 6);
    }

    /// What never ends is bounded like input that waits; text and finished
    /// tokens are not.
    #[test]
    fn unfinished_tokens_count_as_pending_input() {
        let write = |state: &mut ParserState, doc: &mut Document, text: &str| {
            state.push_insertion_point();
            let inserted = state.insert_up_to(text, 1000);
            assert_eq!(state.step(doc, true), Status::Consumed);
            state.pop_insertion_point();
            inserted
        };
        let piece = "x".repeat(100);
        for (start, piece, unbounded) in [
            ("<!--", piece.as_str(), false),
            ("<p title='", &piece, false),
            ("<p title=a title='", &piece, false),
            ("<p ", &format!("{piece}=''  "), true), // duplicates
            ("<", &piece, false),
            ("<p ", &piece, false),
            ("</p ", &piece, false),
            ("<!DOCTYPE ", &piece, false),
            ("<!DOCTYPE html PUBLIC '", &piece, false),
            ("<!DOCTYPE html SYSTEM '", &piece, false),
            ("<?a ", &piece, false),
            ("<?", &piece, false),
            ("<title></", &piece, false),
            ("<table>", &piece, false),
            ("<p>", &piece, true),
            ("<title>", &piece, true),
            ("<plaintext>", &piece, true),
            ("<style>", &piece, true),
            ("<svg><![CDATA[", &piece, true),
            ("<p title='", &format!("{piece}'>{piece}<p title='"), true),
            ("<!--", &format!("{piece}-->{piece}<!--"), true),
            ("<table>", &format!("{piece}<tr>"), true),
            // What a finished tag had does not count in front of the next one.
            (
                "<",
                &format!("p a{piece}='{piece}' {piece}='{piece}' {piece}='{piece}'><"),
                true,
            ),
            (
                "<",
                &format!("p{piece}{piece}{piece}{piece}{piece}{piece}><"),
                true,
            ),
            (
                "<title></",
                &format!("{piece}{piece}{piece}{piece} <"),
                true,
            ),
        ] {
            let mut state = ParserState::new(String::new(), encoding_rs::UTF_8, false);
            let mut doc = Document::new();
            assert!(write(&mut state, &mut doc, start));
            let written = (0..100)
                .take_while(|_| write(&mut state, &mut doc, piece))
                .count();
            if unbounded {
                assert_eq!(written, 100, "{start}{piece}");
            } else {
                // 5: the name of an end tag in RCDATA is held twice.
                assert!((5..=10).contains(&written), "{start}{piece}: {written}");
            }
        }
        // Different attributes of one tag count together.
        let mut state = ParserState::new(String::new(), encoding_rs::UTF_8, false);
        let mut doc = Document::new();
        assert!(write(&mut state, &mut doc, "<p"));
        let written = (0..100)
            .take_while(|i| write(&mut state, &mut doc, &format!(" a{i:03}='{piece}'")))
            .count();
        assert_eq!(written, 9);
    }

    /// No Text node grows beyond what a script can read as one string.
    #[test]
    fn text_nodes_fit_in_a_string() {
        assert_eq!(
            ferrite_dom::MAX_TEXT_BYTES,
            ferrite_script::MAX_STRING_LENGTH
        );
    }
}
