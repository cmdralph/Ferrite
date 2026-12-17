//! Scripting: the per-document script runtime, script loading and the event loop.

pub(crate) mod bindings;
pub(crate) mod event_loop;

pub(crate) mod loading;
pub(crate) mod parse;
pub(crate) mod scheduler;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Instant;

use ferrite_dom::events::EventTarget;
use ferrite_dom::{Document, NodeId};
use ferrite_script::{
    ErrorReport, Object, Realm, RealmOptions, ScriptEngine, ScriptOrigin, Throw, Value,
};

pub use loading::DocumentWriteError;
pub use parse::DocumentReadyState;

use crate::page::PageRef;
use bindings::events::{EventInit, Flags};
use event_loop::EventLoop;

/// Console entries kept per page; older ones are dropped.
pub const MAX_CONSOLE_ENTRIES: usize = 1000;

/// Scripts executed by one [`ScriptRuntime::process`] call before the
/// engine yields to its message loop (a script that keeps inserting
/// scripts must not starve navigation and input).
const MAX_SCRIPTS_PER_TURN: u32 = 4096;

/// Rejected promises remembered for `rejectionhandled` (HTML "outstanding
/// rejected promises weak set"); older ones are forgotten.
const MAX_OUTSTANDING_REJECTIONS: usize = 1024;

/// Rejections waiting for their `unhandledrejection` or
/// `rejectionhandled` event; more are logged without an event.
const MAX_PENDING_REJECTIONS: usize = 4096;

/// Promise rejection events fired per notification (listeners that keep
/// rejecting new promises leave the rest to the next checkpoint).
const MAX_REJECTION_EVENTS: usize = 2 * MAX_PENDING_REJECTIONS;

/// Rounds of microtasks per checkpoint whose exceptions were reported
/// (error listeners may queue more microtasks).
const MAX_MICROTASK_ROUNDS: u32 = 64;

/// The severity of a console entry (Console Standard §2 "logger" levels).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConsoleLevel {
    Log,
    Info,
    Warn,
    Error,
    Debug,
}

/// One console message or reported exception.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub level: ConsoleLevel,
    pub message: String,
    /// Script URL (or document URL for inline scripts); empty if unknown.
    pub source: String,
    /// 1-based; 0 when unknown.
    pub line: u32,
    /// 1-based; 0 when unknown.
    pub column: u32,
}

/// A page's console buffer: the last [`MAX_CONSOLE_ENTRIES`] entries.
#[derive(Debug, Default)]
pub(crate) struct Console {
    entries: VecDeque<ConsoleEntry>,
}

impl Console {
    pub(crate) fn push(&mut self, entry: ConsoleEntry) {
        if self.entries.len() >= MAX_CONSOLE_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    pub(crate) fn entries(&self) -> Vec<ConsoleEntry> {
        self.entries.iter().cloned().collect()
    }

    /// Console Standard `clear()`: forget every entry.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// A promise rejection event waiting to be fired. HTML queues both on the
/// DOM manipulation task source — `rejectionhandled` when the handler is
/// attached (HostPromiseRejectionTracker "handle"), `unhandledrejection`
/// at the end of the microtask checkpoint ("notify about rejected
/// promises") — so they fire in one queue, in that order.
enum Notice {
    /// `unhandledrejection` for a promise rejected without a handler.
    Unhandled(Object, Value),
    /// `rejectionhandled` for an outstanding promise that got a handler.
    Handled(Object, Value),
}

/// [`Realm::error_report`] for the host's own reports. A `DOMException`'s
/// `name` and `message` are accessor attributes (WebIDL §3.14.1), which the
/// backend's script-free report does not call; they come from its host
/// data instead.
pub(crate) fn error_report(realm: &mut dyn Realm, thrown: &Throw) -> ErrorReport {
    let mut report = realm.error_report(thrown);
    let data = bindings::webidl::data_of::<bindings::dom_exception::DomExceptionData>;
    if let Some(e) = data(realm, &thrown.0) {
        report.message = if e.message.is_empty() {
            e.name.clone()
        } else {
            format!("{}: {}", e.name, e.message)
        };
    }
    report
}

/// The host side of a document's realm, stored as the realm's embedder
/// data ([`Realm::set_embedder_data`]): natives reach the page through it
/// ([`ScriptHost::from_realm`]).
///
/// Every method borrows the page only for its own duration and never
/// across a call into JavaScript (the [`PageRef`] invariant); a method
/// called while the page is borrowed (which the invariant rules out) does
/// nothing and reports failure instead of panicking.
pub struct ScriptHost {
    page: PageRef,
    /// Script evaluations in progress: 0 means the JavaScript execution
    /// context stack is empty (HTML §8.1.4.4 "clean up after running
    /// script" performs a microtask checkpoint then).
    depth: Cell<u32>,
    /// HTML §8.1.4.4 "performing a microtask checkpoint".
    in_checkpoint: Cell<bool>,
    /// Dynamically inserted scripts are being prepared (the loop is not
    /// re-entered by the scripts it runs).
    preparing: Cell<bool>,
    /// Scripts run in the current [`ScriptRuntime::process`] turn.
    executed: Cell<u32>,
    /// HTML §8.1.4.7 the global's "in error reporting mode": an exception
    /// reported while the `error` event is being fired is only logged.
    error_reporting: Cell<bool>,
    /// Promise rejection notices are being fired (nested checkpoints
    /// leave theirs to the outer loop).
    notifying: Cell<bool>,
    /// `unhandledrejection` and `rejectionhandled` events waiting to be
    /// fired, in the order their tasks were queued (at most
    /// [`MAX_PENDING_REJECTIONS`]).
    notices: RefCell<VecDeque<Notice>>,
    /// The promise whose `unhandledrejection` event is being fired, and
    /// whether it got a handler meanwhile (it then does not join
    /// `outstanding`).
    notified: RefCell<Option<(Object, bool)>>,
    /// HTML "outstanding rejected promises weak set": promises reported
    /// unhandled, for `rejectionhandled` (bounded, oldest forgotten).
    outstanding: RefCell<VecDeque<(Object, Value)>>,
    /// The DOM and Web API bindings' state: wrappers, listeners, the
    /// event loop.
    pub(crate) bindings: bindings::State,
}

impl ScriptHost {
    fn new(page: PageRef) -> Self {
        Self {
            page,
            depth: Cell::new(0),
            in_checkpoint: Cell::new(false),
            preparing: Cell::new(false),
            executed: Cell::new(0),
            error_reporting: Cell::new(false),
            notifying: Cell::new(false),
            notices: RefCell::new(VecDeque::new()),
            notified: RefCell::new(None),
            outstanding: RefCell::new(VecDeque::new()),
            bindings: bindings::State::new(EventLoop::new(Instant::now())),
        }
    }

    /// The host of `realm` (its embedder data), if it is a document realm.
    pub fn from_realm(realm: &dyn Realm) -> Option<Rc<ScriptHost>> {
        realm.embedder_data()?.downcast::<ScriptHost>().ok()
    }

    pub(crate) fn page(&self) -> &PageRef {
        &self.page
    }

    /// Run `f` on the document (DOM changes go through the mutation
    /// journal and are applied when the running script returns). `None`
    /// if the page is borrowed.
    pub fn with_document<R>(&self, f: impl FnOnce(&mut Document) -> R) -> Option<R> {
        let mut page = self.page.try_borrow_mut()?;
        Some(f(&mut page.doc))
    }

    /// HTML §8.4.3 `document.write(text)` (the document write steps).
    /// Markup is inserted at the parser's insertion point and parsed;
    /// scripts it contains run before this returns.
    pub fn document_write(
        &self,
        realm: &mut dyn Realm,
        text: &str,
    ) -> Result<(), DocumentWriteError> {
        loading::document_write(realm, self, text)
    }

    /// Mark a script element "already started" so it never runs (scripts
    /// created by the HTML fragment parsing algorithm for `innerHTML` and
    /// `insertAdjacentHTML`, HTML §13.4). False if the page is borrowed.
    pub fn mark_script_already_started(&self, node: NodeId) -> bool {
        let Some(mut page) = self.page.try_borrow_mut() else {
            return false;
        };
        page.mark_script_already_started(node);
        true
    }

    /// The `async` IDL attribute setter's first step (HTML §4.12.1: set
    /// the element's force async to false). False if the page is borrowed.
    pub fn clear_force_async(&self, node: NodeId) -> bool {
        let Some(mut page) = self.page.try_borrow_mut() else {
            return false;
        };
        page.clear_force_async(node);
        true
    }

    /// A script element's "force async" (HTML §4.12.1, the `async`
    /// getter). False if the page is borrowed.
    pub fn script_force_async(&self, node: NodeId) -> bool {
        self.page
            .try_borrow()
            .is_some_and(|p| p.script_force_async(node))
    }

    /// HTML §3.1 `document.currentScript`.
    pub fn current_script(&self) -> Option<NodeId> {
        self.page.try_borrow()?.current_script()
    }

    /// HTML §3.1 `document.readyState`.
    pub fn ready_state(&self) -> DocumentReadyState {
        self.page
            .try_borrow()
            .map_or(DocumentReadyState::Loading, |p| p.ready_state())
    }

    /// Add a console message (Console Standard §2.3 "Printer"), attributed
    /// to the running script.
    pub fn console_message(&self, level: ConsoleLevel, message: impl Into<String>) {
        if let Some(mut page) = self.page.try_borrow_mut() {
            let source = page.url.to_string();
            page.console.push(ConsoleEntry {
                level,
                message: message.into(),
                source,
                line: 0,
                column: 0,
            });
        }
    }

    /// Console Standard §1.1 `clear()`: empty the page's console buffer.
    pub(crate) fn clear_console(&self) {
        if let Some(mut page) = self.page.try_borrow_mut() {
            page.console.clear();
        }
    }

    /// HTML §8.1.4.4 "run a classic script" with `source`: evaluate it,
    /// report an exception, then "clean up after running script" (apply
    /// the DOM changes it made, prepare the scripts it inserted, and
    /// perform a microtask checkpoint when the execution context stack is
    /// empty). Returns the completion value.
    pub(crate) fn run_classic_script(
        &self,
        realm: &mut dyn Realm,
        source: &str,
        origin: &ScriptOrigin,
    ) -> Option<Value> {
        self.executed.set(self.executed.get().saturating_add(1));
        self.depth.set(self.depth.get() + 1);
        let start = Instant::now();
        let result = realm.eval_script(source, origin);
        let elapsed = start.elapsed();
        self.depth.set(self.depth.get().saturating_sub(1));
        if let Some(mut page) = self.page.try_borrow_mut() {
            page.timings.script += elapsed;
            page.timings.scripts_run = page.timings.scripts_run.saturating_add(1);
        }
        let value = match result {
            Ok(v) => Some(v),
            Err(thrown) => {
                self.report_exception(realm, &thrown, origin.muted_errors);
                None
            }
        };
        self.after_script(realm);
        value
    }

    /// "Clean up after running script": apply the script's DOM changes,
    /// run the dynamic scripts it inserted, and at the outermost level
    /// perform a microtask checkpoint (whose callbacks may insert scripts
    /// too).
    fn after_script(&self, realm: &mut dyn Realm) {
        if let Some(mut page) = self.page.try_borrow_mut() {
            page.apply_mutations();
        }
        if self.depth.get() > 0 {
            return;
        }
        loading::prepare_dynamic(realm, self);
        if !self.in_checkpoint.get() {
            self.microtask_checkpoint(realm);
        }
    }

    /// Call a callback (an event listener, a timer or animation frame
    /// callback) the way WebIDL invokes callbacks: script runs inside `f`,
    /// then "clean up after running a callback" (HTML §8.1.4.4) applies
    /// its DOM changes, prepares the scripts it inserted, and performs a
    /// microtask checkpoint when the JavaScript execution context stack is
    /// empty. Exceptions are the caller's to report, after this returns.
    pub(crate) fn run_callback<R>(
        &self,
        realm: &mut dyn Realm,
        f: impl FnOnce(&mut dyn Realm) -> R,
    ) -> R {
        self.depth.set(self.depth.get() + 1);
        let result = f(realm);
        self.depth.set(self.depth.get().saturating_sub(1));
        self.after_script(realm);
        result
    }

    /// HTML §8.1.4.4 "perform a microtask checkpoint": run the realm's
    /// microtasks and report the exceptions that escaped them (again while
    /// the reports' `error` listeners queue more), then notify about the
    /// promise rejections nobody handled.
    pub(crate) fn microtask_checkpoint(&self, realm: &mut dyn Realm) {
        if self.in_checkpoint.replace(true) {
            return;
        }
        // Mutations the parser or the engine made since the last script
        // (DOM §4.3.1 "queue a mutation observer microtask").
        bindings::mutation_observer::flush(realm, self);
        for _ in 0..MAX_MICROTASK_ROUNDS {
            self.depth.set(self.depth.get() + 1);
            let errors = realm.run_microtasks();
            self.depth.set(self.depth.get().saturating_sub(1));
            if errors.is_empty() {
                break;
            }
            for thrown in &errors {
                self.report_exception(realm, thrown, false);
            }
        }
        // Handlers attached since the last checkpoint queued their
        // `rejectionhandled` tasks before this checkpoint ends, so before
        // the `unhandledrejection` notices it adds.
        self.take_handled_rejections(realm);
        let mut overflow = Vec::new();
        {
            let mut notices = self.notices.borrow_mut();
            for (promise, reason) in realm.take_unhandled_rejections() {
                if notices.len() < MAX_PENDING_REJECTIONS {
                    notices.push_back(Notice::Unhandled(promise, reason));
                } else {
                    overflow.push(reason);
                }
            }
        }
        for reason in overflow {
            self.log_rejection(realm, reason);
        }
        if let Some(mut page) = self.page.try_borrow_mut() {
            page.apply_mutations();
        }
        self.in_checkpoint.set(false);
        self.notify_rejected_promises(realm);
        loading::prepare_dynamic(realm, self);
    }

    /// HTML "notify about rejected promises" and the `rejectionhandled`
    /// tasks of HostPromiseRejectionTracker "handle", in queue order: a
    /// cancelable `unhandledrejection` at the Window for each rejected
    /// promise still without a handler ([[PromiseIsHandled]] is checked
    /// when its turn comes), logging "Uncaught (in promise) …" unless it
    /// was canceled and adding the promise to the outstanding rejected
    /// promises unless a listener handled it; `rejectionhandled` for
    /// outstanding promises that got a handler. The spec queues tasks for
    /// these; Ferrite fires the events right after the checkpoint, outside
    /// it, so the listeners' own microtasks run after each of them.
    fn notify_rejected_promises(&self, realm: &mut dyn Realm) {
        if self.notifying.replace(true) {
            return;
        }
        for _ in 0..MAX_REJECTION_EVENTS {
            // Handlers attached since the last event (by its listeners, or
            // by anything else that ran) take promises out of line first.
            self.take_handled_rejections(realm);
            let Some(notice) = self.notices.borrow_mut().pop_front() else {
                break;
            };
            match notice {
                Notice::Unhandled(promise, reason) => {
                    self.notify_unhandled(realm, promise, reason);
                }
                Notice::Handled(promise, reason) => {
                    let init = EventInit::PromiseRejectionEvent { promise, reason };
                    let target = EventTarget::Window;
                    if let Err(thrown) = bindings::events::fire(
                        realm,
                        target,
                        "rejectionhandled",
                        Flags::default(),
                        init,
                    ) {
                        self.report_exception(realm, &thrown, false);
                    }
                }
            }
        }
        self.notifying.set(false);
    }

    /// One `unhandledrejection` (HTML "notify about rejected promises"
    /// step 5.1).
    fn notify_unhandled(&self, realm: &mut dyn Realm, promise: Object, reason: Value) {
        *self.notified.borrow_mut() = Some((promise.clone(), false));
        let init = EventInit::PromiseRejectionEvent {
            promise: promise.clone(),
            reason: reason.clone(),
        };
        let flags = Flags {
            cancelable: true,
            ..Flags::default()
        };
        let target = EventTarget::Window;
        let not_canceled = bindings::events::fire(realm, target, "unhandledrejection", flags, init)
            .unwrap_or(true);
        // A handler the listeners attached is noticed here at the latest.
        self.take_handled_rejections(realm);
        let handled = self
            .notified
            .borrow_mut()
            .take()
            .is_some_and(|(_, handled)| handled);
        // Step 5.1.3: reported unless canceled, handled or not.
        if not_canceled {
            self.log_rejection(realm, reason.clone());
        }
        // Step 5.1.4.
        if handled {
            return;
        }
        let mut outstanding = self.outstanding.borrow_mut();
        if outstanding.len() >= MAX_OUTSTANDING_REJECTIONS {
            outstanding.pop_front();
        }
        outstanding.push_back((promise, reason));
    }

    /// Log an unhandled rejection as "Uncaught (in promise) …". Describing
    /// the reason counts as running script (HTML §8.1.4.4: no microtask
    /// checkpoint until it is done).
    fn log_rejection(&self, realm: &mut dyn Realm, reason: Value) {
        self.depth.set(self.depth.get() + 1);
        let report = error_report(realm, &Throw(reason));
        self.depth.set(self.depth.get().saturating_sub(1));
        self.report(ErrorReport {
            message: format!("(in promise) {}", report.message),
            ..report
        });
    }

    /// Apply the handlers attached to promises the realm already handed
    /// out as unhandled ([`Realm::take_handled_rejections`]).
    fn take_handled_rejections(&self, realm: &mut dyn Realm) {
        for promise in realm.take_handled_rejections() {
            self.rejection_handled(&promise);
        }
    }

    /// HTML HostPromiseRejectionTracker's "handle" operation for a promise
    /// the realm reported as unhandled at an earlier checkpoint. Its
    /// `unhandledrejection` still waiting: the promise is skipped then
    /// ([[PromiseIsHandled]] is true when its turn comes). Its event being
    /// fired: it does not join the outstanding rejected promises. Already
    /// outstanding: a `rejectionhandled` task is queued.
    fn rejection_handled(&self, promise: &Object) {
        if let Some((notified, handled)) = &mut *self.notified.borrow_mut()
            && notified == promise
        {
            *handled = true;
            return;
        }
        {
            let mut notices = self.notices.borrow_mut();
            let waiting = notices
                .iter()
                .position(|n| matches!(n, Notice::Unhandled(p, _) if p == promise));
            if let Some(index) = waiting {
                notices.remove(index);
                return;
            }
        }
        let entry = {
            let mut outstanding = self.outstanding.borrow_mut();
            let Some(index) = outstanding.iter().position(|(p, _)| p == promise) else {
                return;
            };
            outstanding.remove(index)
        };
        let mut notices = self.notices.borrow_mut();
        if let Some((promise, reason)) = entry
            && notices.len() < MAX_PENDING_REJECTIONS
        {
            notices.push_back(Notice::Handled(promise, reason));
        }
    }

    /// HTML §8.1.4.7 "report an exception": fire a cancelable `ErrorEvent`
    /// named `error` at the Window and, unless a listener canceled it, log
    /// the exception to the console. Muted errors (cross-origin classic
    /// scripts, HTML §8.1.4.1) are reported as "Script error." with no
    /// position and a null `error`. An exception reported while the
    /// `error` event is being fired (one thrown by an `error` listener) is
    /// only logged. Describing the exception counts as running script (HTML
    /// §8.1.4.4: no microtask checkpoint until it is done).
    pub(crate) fn report_exception(&self, realm: &mut dyn Realm, thrown: &Throw, muted: bool) {
        let (report, message, error) = if muted {
            let report = ErrorReport {
                message: "Script error.".to_string(),
                ..ErrorReport::default()
            };
            let message = report.message.clone();
            (report, message, Value::Null)
        } else {
            self.depth.set(self.depth.get() + 1);
            let report = error_report(realm, thrown);
            self.depth.set(self.depth.get().saturating_sub(1));
            let message = format!("Uncaught {}", report.message);
            (report, message, thrown.0.clone())
        };
        let mut not_handled = true;
        if !self.error_reporting.replace(true) {
            let init = EventInit::ErrorEvent {
                message,
                filename: report.filename.clone(),
                lineno: report.line,
                colno: report.column,
                error,
            };
            let flags = Flags {
                cancelable: true,
                ..Flags::default()
            };
            if let Ok(not_canceled) =
                bindings::events::fire(realm, EventTarget::Window, "error", flags, init)
            {
                not_handled = not_canceled;
            }
            self.error_reporting.set(false);
        }
        if not_handled {
            self.report(report);
        }
    }

    fn report(&self, report: ErrorReport) {
        tracing::warn!(
            message = %report.message,
            source = %report.filename,
            line = report.line,
            column = report.column,
            "uncaught script exception"
        );
        if let Some(mut page) = self.page.try_borrow_mut() {
            page.console.push(ConsoleEntry {
                level: ConsoleLevel::Error,
                message: format!("Uncaught {}", report.message),
                source: report.filename,
                line: report.line,
                column: report.column,
            });
        }
    }

    /// Whether this turn's script budget is spent.
    pub(crate) fn budget_spent(&self) -> bool {
        self.executed.get() >= MAX_SCRIPTS_PER_TURN
    }
}

/// One document's JavaScript: its realm (ECMA-262 §9.3) and the host data
/// natives reach the page through. Created when the document is committed
/// and dropped with it; never shared between documents.
pub(crate) struct ScriptRuntime {
    pub(crate) realm: Box<dyn Realm>,
    pub(crate) host: Rc<ScriptHost>,
}

impl ScriptRuntime {
    pub(crate) fn new(engine: &dyn ScriptEngine, page: PageRef) -> Self {
        let mut realm = engine.new_realm(&RealmOptions {
            limits: ferrite_script::Limits {
                native_stack: crate::TAB_STACK_SIZE / 2,
                ..ferrite_script::Limits::default()
            },
        });
        let host = Rc::new(ScriptHost::new(page));
        realm.set_embedder_data(host.clone());
        // A backend that cannot define the interfaces still runs scripts
        // (they see only the language); the failure is a backend bug.
        if let Err(thrown) = bindings::install(&mut *realm) {
            let report = realm.error_report(&thrown);
            tracing::error!(
                engine = engine.name(),
                message = %report.message,
                "installing the DOM bindings failed"
            );
        }
        Self { realm, host }
    }

    /// Run the script work that is ready: the HTML parser, the scripts it
    /// waits for, async, in-order and deferred scripts, and HTML §13.2.7
    /// "the end". Returns when nothing can progress until a fetch
    /// completes, or when this turn's script budget is spent
    /// ([`ScriptRuntime::has_more_work`]).
    pub(crate) fn process(&mut self) {
        self.host.executed.set(0);
        loading::process(&mut *self.realm, &self.host);
    }

    /// The last [`ScriptRuntime::process`] stopped with work left.
    pub(crate) fn has_more_work(&self) -> bool {
        self.host.budget_spent()
    }

    /// Run `source` as a classic script of the document, as a task would
    /// (no current script; the parser has no insertion point unless it is
    /// waiting for a script). For the headless API and tests.
    pub(crate) fn evaluate(&mut self, source: &str) -> Option<Value> {
        let name = self.host.page.borrow().url.to_string();
        let origin = ScriptOrigin::new(name);
        self.host
            .run_classic_script(&mut *self.realm, source, &origin)
    }
}
