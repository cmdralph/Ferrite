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

/// Rounds of promise rejection notification per microtask checkpoint
/// (listeners that reject new promises are notified in the next round).
const MAX_REJECTION_ROUNDS: u32 = 64;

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
    /// Promise rejections and handled rejections whose events are being
    /// fired (nested checkpoints leave theirs to the outer loop).
    notifying: Cell<bool>,
    /// Rejected promises nobody handled, waiting for `unhandledrejection`.
    unhandled: RefCell<VecDeque<(Object, Value)>>,
    /// HTML "outstanding rejected promises weak set": promises reported
    /// unhandled, for `rejectionhandled` (bounded, oldest forgotten).
    outstanding: RefCell<VecDeque<(Object, Value)>>,
    /// Outstanding rejected promises that got a handler, waiting for
    /// `rejectionhandled`.
    handled: RefCell<VecDeque<(Object, Value)>>,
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
            unhandled: RefCell::new(VecDeque::new()),
            outstanding: RefCell::new(VecDeque::new()),
            handled: RefCell::new(VecDeque::new()),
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
        let mut overflow = Vec::new();
        {
            let mut unhandled = self.unhandled.borrow_mut();
            for (promise, reason) in realm.take_unhandled_rejections() {
                if unhandled.len() < MAX_PENDING_REJECTIONS {
                    unhandled.push_back((promise, reason));
                } else {
                    overflow.push(reason);
                }
            }
        }
        for reason in overflow {
            self.log_rejection(realm, reason);
        }
        for promise in realm.take_handled_rejections() {
            self.rejection_handled(&promise);
        }
        if let Some(mut page) = self.page.try_borrow_mut() {
            page.apply_mutations();
        }
        self.in_checkpoint.set(false);
        self.notify_rejected_promises(realm);
        loading::prepare_dynamic(realm, self);
    }

    /// HTML "notify about rejected promises": fire a cancelable
    /// `unhandledrejection` at the Window for each rejected promise nobody
    /// handled, logging "Uncaught (in promise) …" unless it was canceled,
    /// and `rejectionhandled` for reported ones that got a handler since.
    /// The spec queues a task for this; Ferrite fires the events right
    /// after the checkpoint, outside it, so the listeners' own microtasks
    /// run after each of them.
    fn notify_rejected_promises(&self, realm: &mut dyn Realm) {
        if self.notifying.replace(true) {
            return;
        }
        for _ in 0..MAX_REJECTION_ROUNDS {
            let unhandled = std::mem::take(&mut *self.unhandled.borrow_mut());
            let handled = std::mem::take(&mut *self.handled.borrow_mut());
            if unhandled.is_empty() && handled.is_empty() {
                break;
            }
            for (promise, reason) in unhandled {
                let init = EventInit::PromiseRejectionEvent {
                    promise: promise.clone(),
                    reason: reason.clone(),
                };
                let flags = Flags {
                    cancelable: true,
                    ..Flags::default()
                };
                let target = EventTarget::Window;
                let not_canceled =
                    bindings::events::fire(realm, target, "unhandledrejection", flags, init)
                        .unwrap_or(true);
                if not_canceled {
                    self.log_rejection(realm, reason.clone());
                }
                let mut outstanding = self.outstanding.borrow_mut();
                if outstanding.len() >= MAX_OUTSTANDING_REJECTIONS {
                    outstanding.pop_front();
                }
                outstanding.push_back((promise, reason));
            }
            for (promise, reason) in handled {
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
        self.notifying.set(false);
    }

    /// Log an unhandled rejection as "Uncaught (in promise) …".
    fn log_rejection(&self, realm: &mut dyn Realm, reason: Value) {
        let report = realm.error_report(&Throw(reason));
        self.report(ErrorReport {
            message: format!("(in promise) {}", report.message),
            ..report
        });
    }

    /// HTML HostPromiseRejectionTracker's "handle" operation for a promise
    /// the realm reported as unhandled at an earlier checkpoint
    /// ([`Realm::take_handled_rejections`]): if it is still in the
    /// outstanding rejected promises set, a `rejectionhandled` event is
    /// fired for it after the microtask checkpoint.
    fn rejection_handled(&self, promise: &Object) {
        let mut outstanding = self.outstanding.borrow_mut();
        let Some(index) = outstanding.iter().position(|(p, _)| p == promise) else {
            return;
        };
        let Some(entry) = outstanding.remove(index) else {
            return;
        };
        let mut handled = self.handled.borrow_mut();
        if handled.len() < MAX_PENDING_REJECTIONS {
            handled.push_back(entry);
        }
    }

    /// HTML §8.1.4.7 "report an exception": fire a cancelable `ErrorEvent`
    /// named `error` at the Window and, unless a listener canceled it, log
    /// the exception to the console. Muted errors (cross-origin classic
    /// scripts, HTML §8.1.4.1) are reported as "Script error." with no
    /// position and a null `error`. An exception reported while the
    /// `error` event is being fired (one thrown by an `error` listener) is
    /// only logged.
    pub(crate) fn report_exception(&self, realm: &mut dyn Realm, thrown: &Throw, muted: bool) {
        let (report, message, error) = if muted {
            let report = ErrorReport {
                message: "Script error.".to_string(),
                ..ErrorReport::default()
            };
            let message = report.message.clone();
            (report, message, Value::Null)
        } else {
            let report = realm.error_report(thrown);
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
        let mut realm = engine.new_realm(&RealmOptions::default());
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
