//! Per-realm state shared by the owning realm and every native's view of
//! it.
//!
//! [`Shared`] is installed as the [`Context`]'s job executor *and* its host
//! hooks, so it is reachable from any `&Context`
//! ([`Context::downcast_job_executor`]) and receives Boa's job and
//! promise-rejection callbacks directly. Every `RefCell` here is borrowed
//! only for the duration of a push, pop or lookup — never across a call
//! into JavaScript or into host code — so re-entrant natives cannot hit a
//! borrow conflict.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem;
use std::rc::{Rc, Weak};

use boa_engine::builtins::object::OrdinaryObject;
use boa_engine::builtins::promise::{OperationType, Promise, PromiseState};
use boa_engine::context::HostHooks;
use boa_engine::error::RuntimeLimitError;
use boa_engine::job::{GenericJob, Job, JobExecutor, NativeAsyncJob, PromiseJob};
use boa_engine::object::builtins::JsPromise;
use boa_engine::realm::Realm as BoaRealmRecord;
use boa_engine::{Context, JsNativeError, JsObject, JsResult, JsString, JsValue, js_string};

use crate::api::{HostData, HostMicrotask};

use super::guard::{self, Guard, GuardedWork};
use super::legacy::LegacySetup;
use super::nesting;

/// How many recently converted limit errors are remembered (see
/// [`Shared::limit_kind`]).
const LIMIT_ERROR_MEMORY: usize = 16;

/// How many recent thrown-value positions are remembered (see
/// [`Shared::position_of`]).
const POSITION_MEMORY: usize = 32;

/// The largest ArrayBuffer a script may allocate (HostHooks
/// `max_buffer_size`): 512 MiB. Boa's default (1.5 GiB) lets one hostile
/// `new ArrayBuffer(n)` request enough memory to abort the browser on
/// allocation failure.
const MAX_BUFFER_SIZE: u64 = 512 << 20;

/// A queued microtask: a Boa job (ECMA-262 §9.5) or one queued by the host.
pub(crate) enum Pending {
    /// NewPromiseReactionJob / NewPromiseResolveThenableJob.
    Promise(PromiseJob),
    /// A realm-bound job Boa enqueues for other built-ins.
    Generic(GenericJob),
    /// An async job (dynamic import, FinalizationRegistry cleanup); polled
    /// once when its turn comes (see [`super::jobs`]).
    Async(NativeAsyncJob),
    /// `queueMicrotask(callback)`.
    Callback(JsObject),
    /// Host code.
    Host(HostMicrotask),
}

/// A WebIDL interface: its interface object and interface prototype object.
#[derive(Clone)]
pub(crate) struct InterfaceEntry {
    pub(crate) interface: JsObject,
    pub(crate) prototype: JsObject,
}

/// Where a thrown value was thrown, for values that cannot carry it
/// themselves (primitives, and the RangeErrors standing in for Boa's
/// uncatchable limit errors).
#[derive(Clone, Debug, Default)]
pub(crate) struct Position {
    pub(crate) filename: String,
    pub(crate) line: u32,
    pub(crate) column: u32,
    pub(crate) stack: Option<String>,
}

/// Built-ins captured before any script ran, so that host operations are
/// immune to scripts replacing `JSON.parse`, `Array.isArray` and friends.
#[derive(Clone)]
pub(crate) struct Originals {
    pub(crate) json_parse: JsObject,
    pub(crate) json_stringify: JsObject,
    pub(crate) is_array: JsObject,
    /// `Reflect.deleteProperty`.
    pub(crate) delete_property: JsObject,
    /// `Reflect.get`, `Reflect.set` and `Reflect.defineProperty`: the
    /// [[Get]], [[Set]] and [[DefineOwnProperty]] of any object with an
    /// explicit receiver (the legacy platform objects' traps).
    pub(crate) reflect_get: JsObject,
    pub(crate) reflect_set: JsObject,
    pub(crate) reflect_define_property: JsObject,
    /// The `Error.prototype.stack` getter (Boa's stack traces).
    pub(crate) error_stack: Option<JsObject>,
    /// The `RegExp.prototype.unicodeSets` getter: JsRegExp has no reader
    /// for the `v` flag, and `flags` would run page-replaceable getters.
    pub(crate) regexp_unicode_sets: Option<JsObject>,
    /// The `ArrayBuffer.prototype.resizable` and `maxByteLength` getters:
    /// Boa has no reader for a buffer's maximum length.
    pub(crate) array_buffer_resizable: Option<JsObject>,
    pub(crate) array_buffer_max_byte_length: Option<JsObject>,
    /// `Error.prototype.toString` and `Object.prototype.toString`: error
    /// reports recognize objects that still use them, and the latter
    /// computes built-in tags (see [`super::errors`] and [`super::props`]).
    pub(crate) error_to_string: JsObject,
    pub(crate) object_to_string: JsObject,
}

/// The host data of a platform object or native function, in a slot the
/// realm can empty when it is torn down.
///
/// Host data is opaque to Boa's tracing collector, so `Gc` handles inside it
/// (an `Object` held by a DOM node, say) act as roots: a cycle running
/// through host data — wrapper → host data → handle → wrapper — is never
/// collected while the realm lives. That leak is bounded by the realm's
/// lifetime (realms are per document): [`Shared::teardown`] empties every
/// slot, dropping the handles and letting the collector reclaim the
/// objects.
pub(crate) type HostSlot = Rc<RefCell<Option<HostData>>>;

/// Weak references to every live [`HostSlot`], pruned as it grows.
#[derive(Default)]
struct SlotRegistry {
    slots: Vec<Weak<RefCell<Option<HostData>>>>,
    prune_at: usize,
}

/// Promises remembered as handled after being reported unhandled between
/// two [`Shared::take_handled`] calls; later ones are dropped (their
/// `rejectionhandled` event is not fired).
const MAX_HANDLED_REJECTIONS: usize = 1024;

/// The realm's state.
#[derive(Default)]
pub(crate) struct Shared {
    /// The one FIFO microtask queue: promise jobs and host microtasks
    /// interleave in the order they were queued (HTML §8.1.4.4).
    queue: RefCell<VecDeque<Pending>>,
    /// Rejected promises without handlers (HTML §8.1.4.7 "about-to-be-
    /// notified rejected promises list"), in rejection order; an entry
    /// whose promise is no longer in `unhandled` got a handler since.
    rejections: RefCell<Vec<(JsObject, JsValue)>>,
    /// The promises of `rejections` that still have no handler.
    unhandled: RefCell<HashSet<JsObject>>,
    /// Promises that got their first handler after [`Shared::take_rejections`]
    /// handed them out (at most [`MAX_HANDLED_REJECTIONS`]).
    handled: RefCell<Vec<JsObject>>,
    interfaces: RefCell<HashMap<String, InterfaceEntry>>,
    embedder: RefCell<Option<HostData>>,
    originals: RefCell<Option<Originals>>,
    positions: RefCell<VecDeque<(JsValue, Position)>>,
    limit_errors: RefCell<VecDeque<(JsObject, RuntimeLimitError)>>,
    slots: RefCell<SlotRegistry>,
    /// The bounds on the nesting of source text ([`nesting`]).
    source_bounds: Cell<nesting::Bounds>,
    /// Nesting depth of native calls (see [`super::interfaces`]).
    native_depth: Cell<usize>,
    /// The handler and link symbol of legacy platform objects (see
    /// [`super::legacy`]), created on first use.
    legacy: RefCell<Option<LegacySetup>>,
    /// The guard frame host entries run in (see [`super::guard`]).
    guard: RefCell<Option<Guard>>,
    /// Work handed to guard frames and not yet run, innermost last.
    guarded: RefCell<Vec<GuardedWork>>,
}

/// The [`Shared`] state of the realm `context` belongs to.
///
/// Every context this backend creates has a [`Shared`] job executor; the
/// fallback (an empty, detached state) only exists so that this lookup can
/// never panic.
pub(crate) fn shared(context: &Context) -> Rc<Shared> {
    context
        .downcast_job_executor::<Shared>()
        .unwrap_or_else(|| {
            tracing::debug!("Boa context without Ferrite realm state");
            Rc::new(Shared::default())
        })
}

impl Shared {
    // ----- set-up and tear-down -----

    /// Capture the pristine built-ins of a fresh context and create its
    /// guard frame.
    pub(crate) fn capture_originals(&self, context: &mut Context) {
        let originals = capture(context);
        if originals.is_none() {
            tracing::debug!("could not capture Boa built-ins");
        }
        *self.originals.borrow_mut() = originals;
        let guard = guard::create(context);
        if guard.is_none() {
            tracing::debug!("could not create the host guard frame");
        }
        *self.guard.borrow_mut() = guard;
    }

    pub(crate) fn originals(&self) -> Option<Originals> {
        self.originals.borrow().clone()
    }

    pub(crate) fn guard(&self) -> Option<Guard> {
        self.guard.borrow().clone()
    }

    /// Hand `work` to the guard frame about to be entered.
    pub(crate) fn push_guarded(&self, work: GuardedWork) {
        self.guarded.borrow_mut().push(work);
    }

    /// The innermost work handed to a guard frame and not yet run.
    pub(crate) fn pop_guarded(&self) -> Option<GuardedWork> {
        self.guarded.borrow_mut().pop()
    }

    /// Drop everything the realm holds: queued microtasks, interfaces,
    /// embedder data, remembered errors, and the contents of every host
    /// slot. The values are moved out of their cells before they are
    /// dropped, so destructors never observe a borrowed cell.
    pub(crate) fn teardown(&self) {
        let queue = mem::take(&mut *self.queue.borrow_mut());
        let rejections = mem::take(&mut *self.rejections.borrow_mut());
        let unhandled = mem::take(&mut *self.unhandled.borrow_mut());
        let handled = mem::take(&mut *self.handled.borrow_mut());
        let interfaces = mem::take(&mut *self.interfaces.borrow_mut());
        let embedder = self.embedder.borrow_mut().take();
        let originals = self.originals.borrow_mut().take();
        let positions = mem::take(&mut *self.positions.borrow_mut());
        let limit_errors = mem::take(&mut *self.limit_errors.borrow_mut());
        let slots = mem::take(&mut self.slots.borrow_mut().slots);
        let legacy = self.legacy.borrow_mut().take();
        let guard = self.guard.borrow_mut().take();
        let guarded = mem::take(&mut *self.guarded.borrow_mut());
        drop((
            queue,
            rejections,
            unhandled,
            handled,
            interfaces,
            embedder,
            originals,
            positions,
            limit_errors,
            legacy,
            guard,
            guarded,
        ));
        for slot in slots {
            if let Some(slot) = slot.upgrade() {
                let data = slot.borrow_mut().take();
                drop(data);
            }
        }
    }

    // ----- source text -----

    /// The bounds [`nesting::check`] takes for this realm.
    pub(crate) fn source_bounds(&self) -> nesting::Bounds {
        self.source_bounds.get()
    }

    pub(crate) fn set_source_bounds(&self, bounds: nesting::Bounds) {
        self.source_bounds.set(bounds);
    }

    // ----- microtasks -----

    pub(crate) fn enqueue(&self, job: Pending) {
        self.queue.borrow_mut().push_back(job);
    }

    pub(crate) fn dequeue(&self) -> Option<Pending> {
        self.queue.borrow_mut().pop_front()
    }

    /// The rejected promises still without a handler, in rejection order.
    pub(crate) fn take_rejections(&self) -> Vec<(JsObject, JsValue)> {
        let rejections = mem::take(&mut *self.rejections.borrow_mut());
        let mut unhandled = self.unhandled.borrow_mut();
        rejections
            .into_iter()
            .filter(|(promise, _)| unhandled.remove(promise))
            .collect()
    }

    /// The promises that got a handler after [`Shared::take_rejections`]
    /// returned them.
    pub(crate) fn take_handled(&self) -> Vec<JsObject> {
        mem::take(&mut *self.handled.borrow_mut())
    }

    // ----- interfaces -----

    pub(crate) fn interface(&self, name: &str) -> Option<InterfaceEntry> {
        self.interfaces.borrow().get(name).cloned()
    }

    pub(crate) fn has_interface(&self, name: &str) -> bool {
        self.interfaces.borrow().contains_key(name)
    }

    pub(crate) fn add_interface(&self, name: &str, entry: InterfaceEntry) {
        self.interfaces.borrow_mut().insert(name.to_string(), entry);
    }

    // ----- host data -----

    pub(crate) fn set_embedder(&self, data: HostData) {
        let old = self.embedder.borrow_mut().replace(data);
        drop(old);
    }

    pub(crate) fn embedder(&self) -> Option<HostData> {
        self.embedder.borrow().clone()
    }

    /// A new [`HostSlot`] holding `data`, registered for teardown.
    pub(crate) fn new_slot(&self, data: HostData) -> HostSlot {
        let slot = Rc::new(RefCell::new(Some(data)));
        let mut registry = self.slots.borrow_mut();
        if registry.slots.len() >= registry.prune_at {
            registry.slots.retain(|weak| weak.strong_count() > 0);
            registry.prune_at = (registry.slots.len() * 2).max(64);
        }
        registry.slots.push(Rc::downgrade(&slot));
        slot
    }

    // ----- legacy platform objects -----

    pub(crate) fn legacy_setup(&self) -> Option<LegacySetup> {
        self.legacy.borrow().clone()
    }

    pub(crate) fn set_legacy_setup(&self, setup: LegacySetup) {
        let old = self.legacy.borrow_mut().replace(setup);
        drop(old);
    }

    // ----- native call depth -----

    pub(crate) fn native_depth(&self) -> usize {
        self.native_depth.get()
    }

    pub(crate) fn set_native_depth(&self, depth: usize) {
        self.native_depth.set(depth);
    }

    // ----- thrown values -----

    /// Remember that `error` stands for an uncatchable Boa limit error, so
    /// that a native rethrowing it keeps it uncatchable.
    pub(crate) fn remember_limit_error(&self, error: JsObject, kind: RuntimeLimitError) {
        let mut errors = self.limit_errors.borrow_mut();
        if errors.len() >= LIMIT_ERROR_MEMORY {
            errors.pop_front();
        }
        errors.push_back((error, kind));
    }

    /// The limit error `error` stands for, if it is one.
    pub(crate) fn limit_kind(&self, error: &JsObject) -> Option<RuntimeLimitError> {
        self.limit_errors
            .borrow()
            .iter()
            .rev()
            .find(|(e, _)| JsObject::equals(e, error))
            .map(|(_, kind)| *kind)
    }

    /// Remember where `value` was thrown.
    pub(crate) fn remember_position(&self, value: JsValue, position: Position) {
        let mut positions = self.positions.borrow_mut();
        if positions.len() >= POSITION_MEMORY {
            positions.pop_front();
        }
        positions.push_back((value, position));
    }

    /// Where `value` was most recently thrown, if remembered (ECMA-262
    /// §7.2.15 IsStrictlyEqual identifies it).
    pub(crate) fn position_of(&self, value: &JsValue) -> Option<Position> {
        self.positions
            .borrow()
            .iter()
            .rev()
            .find(|(v, _)| v.strict_equals(value))
            .map(|(_, p)| p.clone())
    }
}

/// Look up the built-ins [`Originals`] holds.
fn capture(context: &mut Context) -> Option<Originals> {
    let method = |object: &JsObject, name: JsString, context: &mut Context| {
        object.get(name, context).ok().and_then(|v| v.as_callable())
    };
    let json = context.intrinsics().objects().json();
    let reflect = context.intrinsics().objects().reflect();
    let array = context.intrinsics().constructors().array().constructor();
    let error_proto = context.intrinsics().constructors().error().prototype();
    let stack_descriptor = OrdinaryObject::get_own_property_descriptor(
        &JsValue::undefined(),
        &[error_proto.clone().into(), js_string!("stack").into()],
        context,
    )
    .ok()
    .and_then(|d| d.as_object());
    let error_stack = stack_descriptor.and_then(|d| method(&d, js_string!("get"), context));
    let regexp_proto = context.intrinsics().constructors().regexp().prototype();
    let regexp_unicode_sets = OrdinaryObject::get_own_property_descriptor(
        &JsValue::undefined(),
        &[regexp_proto.into(), js_string!("unicodeSets").into()],
        context,
    )
    .ok()
    .and_then(|d| d.as_object())
    .and_then(|d| method(&d, js_string!("get"), context));
    let buffer_proto = context
        .intrinsics()
        .constructors()
        .array_buffer()
        .prototype();
    let buffer_getter = |name: JsString, context: &mut Context| {
        OrdinaryObject::get_own_property_descriptor(
            &JsValue::undefined(),
            &[buffer_proto.clone().into(), name.into()],
            context,
        )
        .ok()
        .and_then(|d| d.as_object())
        .and_then(|d| method(&d, js_string!("get"), context))
    };
    let array_buffer_resizable = buffer_getter(js_string!("resizable"), context);
    let array_buffer_max_byte_length = buffer_getter(js_string!("maxByteLength"), context);
    let object_proto = context.intrinsics().constructors().object().prototype();
    Some(Originals {
        json_parse: method(&json, js_string!("parse"), context)?,
        json_stringify: method(&json, js_string!("stringify"), context)?,
        is_array: method(&array, js_string!("isArray"), context)?,
        delete_property: method(&reflect, js_string!("deleteProperty"), context)?,
        reflect_get: method(&reflect, js_string!("get"), context)?,
        reflect_set: method(&reflect, js_string!("set"), context)?,
        reflect_define_property: method(&reflect, js_string!("defineProperty"), context)?,
        error_stack,
        regexp_unicode_sets,
        array_buffer_resizable,
        array_buffer_max_byte_length,
        error_to_string: method(&error_proto, js_string!("toString"), context)?,
        object_to_string: method(&object_proto, js_string!("toString"), context)?,
    })
}

impl JobExecutor for Shared {
    /// HostEnqueuePromiseJob and friends (ECMA-262 §9.5.4). Timer jobs are
    /// the host's business (HTML timers go through the event loop), so Boa's
    /// own timeout/interval jobs are dropped.
    fn enqueue_job(self: Rc<Self>, job: Job, _context: &mut Context) {
        let pending = match job {
            Job::PromiseJob(job) => Pending::Promise(job),
            Job::GenericJob(job) => Pending::Generic(job),
            Job::AsyncJob(job) | Job::FinalizationRegistryCleanupJob(job) => Pending::Async(job),
            Job::TimeoutJob(_) | Job::IntervalJob(_) => {
                tracing::debug!("dropping a Boa timer job: timers belong to the host");
                return;
            }
            _ => {
                tracing::debug!("dropping an unsupported Boa job");
                return;
            }
        };
        self.enqueue(pending);
    }

    /// `Context::run_jobs`: drain the queue as a microtask checkpoint would,
    /// logging escaped exceptions. (The realm never calls this; the host
    /// performs checkpoints through `Realm::run_microtasks`.)
    fn run_jobs(self: Rc<Self>, context: &mut Context) -> JsResult<()> {
        for thrown in super::jobs::drain(context) {
            tracing::debug!(?thrown, "exception escaped a microtask");
        }
        Ok(())
    }
}

impl HostHooks for Shared {
    /// HostPromiseRejectionTracker (ECMA-262 §27.2.1.9, HTML §8.1.5.8):
    /// "reject" adds the promise to the list of unhandled rejections,
    /// "handle" removes it again.
    fn promise_rejection_tracker(
        &self,
        promise: &JsObject<Promise>,
        operation: OperationType,
        _context: &mut Context,
    ) {
        let promise = promise.clone().upcast();
        match operation {
            OperationType::Reject => {
                let reason = match JsPromise::from_object(promise.clone()).map(|p| p.state()) {
                    Ok(PromiseState::Rejected(reason)) => reason,
                    _ => JsValue::undefined(),
                };
                self.unhandled.borrow_mut().insert(promise.clone());
                self.rejections.borrow_mut().push((promise, reason));
            }
            OperationType::Handle => {
                let mut unhandled = self.unhandled.borrow_mut();
                if unhandled.remove(&promise) {
                    // Drop handled entries once they outnumber the rest
                    // (amortized O(1) per promise, and handled promises
                    // are not kept alive until the next checkpoint).
                    let mut rejections = self.rejections.borrow_mut();
                    if rejections.len() > 2 * unhandled.len() + 64 {
                        rejections.retain(|(p, _)| unhandled.contains(p));
                    }
                } else {
                    // Not pending any more: it was handed out as unhandled.
                    let mut handled = self.handled.borrow_mut();
                    if handled.len() < MAX_HANDLED_REJECTIONS {
                        handled.push(promise);
                    }
                }
            }
        }
    }

    /// HostEnsureCanCompileStrings (ECMA-262 §19.2.1.2): `eval` and the
    /// `Function` constructors parse source text at run time, so they get
    /// the same nesting bound as scripts ([`nesting`]).
    ///
    /// CreateDynamicFunction (§20.2.1.1.1) parses the parameters and the
    /// body as two texts, so they are scanned as two: in one text, a
    /// comment or template that the parameters leave open would hide the
    /// body. (Boa does not reject such parameters: it stops at a `)` without
    /// looking at what follows.) Each text is scanned as Boa parses it, after
    /// the tokens that put the scan where it stands in a function.
    fn ensure_can_compile_strings(
        &self,
        _realm: BoaRealmRecord,
        parameters: &[JsString],
        body: &JsString,
        _direct: bool,
        context: &mut Context,
    ) -> JsResult<()> {
        let bounds = shared(context).source_bounds();
        let check = |text: &[u16]| {
            nesting::check(text, bounds).map_err(|_| {
                boa_engine::JsError::from(
                    JsNativeError::syntax().with_message(nesting::too_deep_message()),
                )
            })
        };
        if parameters.is_empty() {
            // `eval`, or a body without parameters. Boa puts a line break
            // before the latter, which makes no difference: a `#!`, which
            // would then not start a comment, is a SyntaxError.
            return check(&body.to_vec());
        }
        let mut text = vec![u16::from(b'(')];
        for (i, parameter) in parameters.iter().enumerate() {
            if i > 0 {
                text.push(u16::from(b','));
            }
            text.extend(parameter.iter());
        }
        check(&text)?;
        text.clear();
        text.extend("(){\n".encode_utf16());
        text.extend(body.iter());
        text.push(u16::from(b'\n'));
        check(&text)
    }

    fn max_buffer_size(&self, _context: &mut Context) -> u64 {
        MAX_BUFFER_SIZE
    }
}
