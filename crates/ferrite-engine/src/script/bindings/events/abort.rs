//! `AbortController` (DOM §3.1) and `AbortSignal` (DOM §3.2).
//!
//! A signal's state is an [`SignalState`] shared by its JavaScript object
//! (an [`super::ObjectTarget`]) and whatever needs to abort it or watch
//! it. Dependent signals (`AbortSignal.any()`) are linked to their source
//! signals weakly, as DOM's "dependent signals" weak set is; a dependent
//! signal with abort algorithms is kept alive by its sources (DOM §3.2
//! "Garbage collection"), so `addEventListener(…, {signal:
//! AbortSignal.any([…])})` keeps working after the page drops the
//! dependent signal.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::mem;
use std::rc::{Rc, Weak};

use ferrite_dom::events::{EventTarget, Listener};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, MethodDef, Object, Realm, Throw,
    Value,
};

use super::super::dom_exception::dom_exception;
use super::super::webidl::{require_args, sequence, this_data};
use super::super::{Callback, host, window};
use super::target::{new_object_target, object_target_state};
use super::{EventInit, Flags, fire, forget_if_unused, handlers};

/// The most signals `AbortSignal.any()` takes.
const MAX_ANY_SIGNALS: usize = 1 << 16;

/// The largest `[EnforceRange] unsigned long long` (2^53 − 1).
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Abort steps another API adds to a signal, run with the abort reason.
pub(crate) type AbortSteps = Box<dyn FnOnce(&mut dyn Realm, &Value)>;

/// One of a signal's abort algorithms (DOM §3.2 "abort algorithms").
pub(crate) enum AbortAlgorithm {
    /// Remove an event listener added with this signal (DOM §2.7 "add an
    /// event listener" step 6).
    RemoveListener {
        target: EventTarget,
        listener: Rc<Listener<Object>>,
    },
    /// Another API's steps, run with the abort reason.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "fetch and XMLHttpRequest abort through this from Milestone 4 pass 3 on"
        )
    )]
    Steps(AbortSteps),
}

impl AbortAlgorithm {
    /// False once running the algorithm would do nothing (its listener was
    /// removed some other way), so it can be dropped early.
    fn is_live(&self) -> bool {
        match self {
            AbortAlgorithm::RemoveListener { listener, .. } => !listener.removed(),
            AbortAlgorithm::Steps(_) => true,
        }
    }
}

/// Drop the entries of `list` that are no longer `live`, amortised: only
/// once the list has doubled since the last pruning left `mark` entries,
/// so adding n entries costs O(n) liveness checks in all.
fn prune<T>(list: &mut Vec<T>, mark: &Cell<usize>, live: impl FnMut(&T) -> bool) {
    if list.len() >= mark.get().saturating_mul(2) {
        list.retain(live);
        mark.set(list.len());
    }
}

/// An `AbortSignal`'s state (DOM §3.2).
#[derive(Default)]
pub(crate) struct SignalState {
    /// The signal's [`EventTarget::Object`] id.
    id: Cell<u64>,
    /// The abort reason; `Some` once the signal is aborted.
    reason: RefCell<Option<Value>>,
    algorithms: RefCell<Vec<AbortAlgorithm>>,
    /// Created by `AbortSignal.any()`.
    dependent: Cell<bool>,
    /// A dependent signal's source signals (never dependent themselves).
    sources: RefCell<Vec<Weak<SignalState>>>,
    /// The dependent signals that follow this one.
    dependents: RefCell<Vec<Weak<SignalState>>>,
    /// Dependent signals kept alive because they have abort algorithms.
    retained: RefCell<Vec<Rc<SignalState>>>,
    /// The signals in `retained` (each kept valid by its `Rc` there).
    retained_set: RefCell<HashSet<*const SignalState>>,
    /// Lengths of `algorithms`, `dependents` and `retained` after they
    /// were last pruned ([`prune`]).
    algorithms_mark: Cell<usize>,
    dependents_mark: Cell<usize>,
    retained_mark: Cell<usize>,
}

impl SignalState {
    fn is_aborted(&self) -> bool {
        self.reason.borrow().is_some()
    }

    fn has_live_algorithms(&self) -> bool {
        self.algorithms.borrow().iter().any(AbortAlgorithm::is_live)
    }

    /// Keep dependent signal `dependent` alive while this source is.
    fn retain_dependent(&self, dependent: &Rc<SignalState>) {
        if self.retained_set.borrow().contains(&Rc::as_ptr(dependent)) {
            return;
        }
        let mut retained = self.retained.borrow_mut();
        let mut set = self.retained_set.borrow_mut();
        let before = retained.len();
        prune(&mut retained, &self.retained_mark, |d| {
            d.has_live_algorithms()
        });
        if retained.len() != before {
            set.clear();
            set.extend(retained.iter().map(Rc::as_ptr));
        }
        set.insert(Rc::as_ptr(dependent));
        retained.push(Rc::clone(dependent));
    }

    /// Release the retained dependent signals (the signal aborted).
    fn release_retained(&self) {
        let retained = mem::take(&mut *self.retained.borrow_mut());
        self.retained_set.borrow_mut().clear();
        self.retained_mark.set(0);
        drop(retained);
    }

    fn add_dependent(&self, dependent: &Rc<SignalState>) {
        let mut dependents = self.dependents.borrow_mut();
        prune(&mut dependents, &self.dependents_mark, |d| {
            d.strong_count() > 0
        });
        dependents.push(Rc::downgrade(dependent));
    }
}

/// A handle on an `AbortSignal`.
#[derive(Clone)]
pub(crate) struct SignalRef(Rc<SignalState>);

impl SignalRef {
    /// DOM §3.2 "aborted".
    pub(crate) fn aborted(&self) -> bool {
        self.0.is_aborted()
    }

    /// The abort reason (`undefined` while not aborted).
    pub(crate) fn reason(&self) -> Value {
        self.0.reason.borrow().clone().unwrap_or(Value::Undefined)
    }

    /// DOM §3.2 "add" an abort algorithm: nothing if already aborted.
    pub(crate) fn add_algorithm(&self, algorithm: AbortAlgorithm) {
        if self.aborted() {
            return;
        }
        {
            let mut algorithms = self.0.algorithms.borrow_mut();
            prune(
                &mut algorithms,
                &self.0.algorithms_mark,
                AbortAlgorithm::is_live,
            );
            algorithms.push(algorithm);
        }
        if self.0.dependent.get() {
            let sources: Vec<_> = self
                .0
                .sources
                .borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .collect();
            for source in sources {
                source.retain_dependent(&self.0);
            }
        }
    }
}

/// The signal `value` is, if it is an `AbortSignal`.
pub(crate) fn signal_of(realm: &dyn Realm, value: &Value) -> Option<SignalRef> {
    object_target_state::<SignalState>(realm, value).map(|(_, state)| SignalRef(state))
}

/// A new `AbortSignal` object.
fn new_signal(realm: &mut dyn Realm) -> Result<(Object, SignalRef), Throw> {
    let state = Rc::new(SignalState::default());
    let shared: Rc<dyn std::any::Any> = state.clone();
    let (object, id) = new_object_target(realm, "AbortSignal", None, Some(shared))?;
    state.id.set(id);
    Ok((object, SignalRef(state)))
}

/// A new "AbortError" `DOMException`, the default abort reason.
fn abort_error(realm: &mut dyn Realm) -> Value {
    dom_exception(realm, "AbortError", "signal is aborted without reason").0
}

/// DOM §3.2 "signal abort": set the reason (an "AbortError"
/// `DOMException` when `reason` is `None` or undefined), mark the
/// dependent signals aborted with it, then run the abort steps of the
/// signal and of those dependents (abort algorithms, then an `abort`
/// event).
pub(crate) fn signal_abort(
    realm: &mut dyn Realm,
    signal: &SignalRef,
    reason: Option<Value>,
) -> Result<(), Throw> {
    let state = &signal.0;
    // Step 1.
    if state.is_aborted() {
        return Ok(());
    }
    // Step 2.
    let reason = match reason {
        Some(reason) if !reason.is_undefined() => reason,
        _ => abort_error(realm),
    };
    *state.reason.borrow_mut() = Some(reason.clone());
    // Steps 3–4.
    let dependents = mem::take(&mut *state.dependents.borrow_mut());
    let mut to_abort = Vec::new();
    for dependent in dependents.iter().filter_map(Weak::upgrade) {
        if !dependent.is_aborted() {
            *dependent.reason.borrow_mut() = Some(reason.clone());
            to_abort.push(dependent);
        }
    }
    state.release_retained();
    // Steps 5–6.
    let mut result = run_abort_steps(realm, state, &reason);
    for dependent in to_abort {
        let outcome = run_abort_steps(realm, &dependent, &reason);
        if result.is_ok() {
            result = outcome;
        }
    }
    result
}

/// DOM §3.2 "run the abort steps": run and empty the abort algorithms,
/// then fire `abort` at the signal.
fn run_abort_steps(
    realm: &mut dyn Realm,
    state: &SignalState,
    reason: &Value,
) -> Result<(), Throw> {
    let algorithms = mem::take(&mut *state.algorithms.borrow_mut());
    state.release_retained();
    let host = host(realm)?;
    for algorithm in algorithms {
        match algorithm {
            AbortAlgorithm::RemoveListener { target, listener } => {
                host.bindings
                    .listeners
                    .borrow_mut()
                    .remove_listener(target, &listener);
                forget_if_unused(&host, target);
            }
            AbortAlgorithm::Steps(steps) => steps(realm, reason),
        }
    }
    fire(
        realm,
        EventTarget::Object(state.id.get()),
        "abort",
        Flags::default(),
        EventInit::Plain,
    )?;
    Ok(())
}

// ----- AbortController -----

/// The host data of an `AbortController`.
struct Controller {
    signal: SignalRef,
    /// The signal's object (`[SameObject] signal`).
    object: Object,
}

/// `new AbortController()` (DOM §3.1), honouring NewTarget.
fn construct_controller(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let proto = super::event::prototype_from(realm, args, "AbortController")?;
    let (object, signal) = new_signal(realm)?;
    let data: HostData = Rc::new(Controller { signal, object });
    let controller = match proto {
        Some(proto) => realm.new_platform_object_with_proto(&proto, data),
        None => realm.new_platform_object("AbortController", data)?,
    };
    Ok(Value::Object(controller))
}

fn controller_signal(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let controller = this_data::<Controller>(realm, args)?;
    Ok(Value::Object(controller.object.clone()))
}

/// `abort(reason)` (DOM §3.1): signal abort with `reason` if it is given.
fn controller_abort(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let controller = this_data::<Controller>(realm, args)?;
    signal_abort(realm, &controller.signal, Some(args.arg(0).clone()))?;
    Ok(Value::Undefined)
}

const ABORT_CONTROLLER: InterfaceDef = InterfaceDef {
    name: "AbortController",
    parent: None,
    constructor: Some(construct_controller),
    constructor_length: 0,
    methods: &[MethodDef {
        name: "abort",
        length: 0,
        f: controller_abort,
    }],
    attributes: &[AttributeDef {
        name: "signal",
        get: controller_signal,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- AbortSignal -----

fn this_signal(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<SignalRef, Throw> {
    signal_of(realm, args.this)
        .ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

fn signal_aborted(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Bool(this_signal(realm, args)?.aborted()))
}

fn signal_reason(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_signal(realm, args)?.reason())
}

/// `throwIfAborted()` (DOM §3.2): throw the abort reason if aborted.
fn throw_if_aborted(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let signal = this_signal(realm, args)?;
    if signal.aborted() {
        return Err(Throw(signal.reason()));
    }
    Ok(Value::Undefined)
}

fn get_onabort(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let signal = this_signal(realm, args)?;
    handlers::event_handler_value(realm, EventTarget::Object(signal.0.id.get()), "onabort")
}

fn set_onabort(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let signal = this_signal(realm, args)?;
    require_args(realm, args, 1, "onabort")?;
    let object = args.this.as_object().cloned();
    handlers::set_event_handler_value(
        realm,
        EventTarget::Object(signal.0.id.get()),
        object.as_ref(),
        "onabort",
        args.arg(0),
    )?;
    Ok(Value::Undefined)
}

/// `AbortSignal.abort(reason)` (DOM §3.2): a signal already aborted with
/// `reason` (an "AbortError" `DOMException` when not given).
fn static_abort(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let reason = match args.arg(0) {
        Value::Undefined => abort_error(realm),
        v => v.clone(),
    };
    let (object, signal) = new_signal(realm)?;
    *signal.0.reason.borrow_mut() = Some(reason);
    Ok(Value::Object(object))
}

/// `[EnforceRange] unsigned long long` (WebIDL "ConvertToInt" with
/// `[EnforceRange]`): TypeError for NaN, the infinities and values outside
/// 0..=2^53−1.
fn enforce_range_u64(realm: &mut dyn Realm, v: &Value) -> Result<u64, Throw> {
    let x = realm.to_number(v)?;
    let x = x.trunc();
    if !x.is_finite() || !(0.0..=MAX_SAFE_INTEGER).contains(&x) {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "Value is outside the 'unsigned long long' value range.",
        ));
    }
    // In 0..=2^53−1 and integral, so the cast is exact.
    Ok(x as u64)
}

/// The host data of the timer function `AbortSignal.timeout()` schedules:
/// the signal it aborts (held strongly until the timer runs, as the
/// "run steps after a timeout" closure would).
struct TimeoutSignal(SignalRef);

/// The timer of `AbortSignal.timeout()` ran: abort the signal with a
/// "TimeoutError" `DOMException`.
fn timeout_fired(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Some(signal) = args
        .data
        .and_then(|d| Rc::clone(d).downcast::<TimeoutSignal>().ok())
    else {
        return Ok(Value::Undefined);
    };
    let reason = dom_exception(realm, "TimeoutError", "signal timed out").0;
    signal_abort(realm, &signal.0, Some(reason))?;
    Ok(Value::Undefined)
}

/// `AbortSignal.timeout(milliseconds)` (DOM §3.2): a signal aborted with a
/// "TimeoutError" `DOMException` once `milliseconds` have passed. The
/// timer runs on the realm's event loop (`setTimeout`'s timers); delays
/// beyond the loop's `long` range (about 24.8 days) are clamped to it.
fn static_timeout(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "timeout")?;
    let milliseconds = enforce_range_u64(realm, args.arg(0))?;
    let (object, signal) = new_signal(realm)?;
    let data: HostData = Rc::new(TimeoutSignal(signal));
    let handler = realm.new_function("", 0, timeout_fired, Some(data));
    let host = host(realm)?;
    let timeout = i32::try_from(milliseconds).unwrap_or(i32::MAX);
    let now = window::now(&host);
    host.bindings.event_loop.borrow_mut().add_timer(
        Callback {
            handler: Value::Object(handler),
            args: Vec::new(),
        },
        timeout,
        false,
        0,
        now,
    );
    Ok(Value::Object(object))
}

/// `AbortSignal.any(signals)` (DOM §3.2 "create a dependent abort
/// signal"): aborted at once if one of `signals` is, else following the
/// non-dependent sources of all of them.
fn static_any(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "any")?;
    let values = sequence(realm, args.arg(0), MAX_ANY_SIGNALS)?;
    let mut signals = Vec::with_capacity(values.len());
    for value in &values {
        match signal_of(realm, value) {
            Some(signal) => signals.push(signal),
            None => {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "Failed to execute 'any': The provided value is not of type 'AbortSignal'.",
                ));
            }
        }
    }
    // Step 1.
    let (object, result) = new_signal(realm)?;
    // Step 2.
    if let Some(aborted) = signals.iter().find(|s| s.aborted()) {
        *result.0.reason.borrow_mut() = Some(aborted.reason());
        return Ok(Value::Object(object));
    }
    // Step 3.
    result.0.dependent.set(true);
    // Step 4: each input once (a dependent signal's sources are flattened
    // only the first time it appears), each source linked once, so the
    // cost is linear in the inputs and their distinct sources.
    let mut inputs: HashSet<*const SignalState> = HashSet::new();
    let mut linked: HashSet<*const SignalState> = HashSet::new();
    for signal in &signals {
        if !inputs.insert(Rc::as_ptr(&signal.0)) {
            continue;
        }
        let candidates: Vec<Rc<SignalState>> = if signal.0.dependent.get() {
            signal
                .0
                .sources
                .borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .collect()
        } else {
            vec![Rc::clone(&signal.0)]
        };
        for source in candidates {
            // The result keeps a `Weak` to every linked source (and
            // `signals` holds the inputs), so their allocations, and the
            // pointers in `linked` and `inputs`, stay unique meanwhile.
            if linked.insert(Rc::as_ptr(&source)) {
                result.0.sources.borrow_mut().push(Rc::downgrade(&source));
                source.add_dependent(&result.0);
            }
        }
    }
    Ok(Value::Object(object))
}

const ABORT_SIGNAL: InterfaceDef = InterfaceDef {
    name: "AbortSignal",
    parent: Some("EventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: &[MethodDef {
        name: "throwIfAborted",
        length: 0,
        f: throw_if_aborted,
    }],
    attributes: &[
        AttributeDef {
            name: "aborted",
            get: signal_aborted,
            set: None,
        },
        AttributeDef {
            name: "reason",
            get: signal_reason,
            set: None,
        },
        AttributeDef {
            name: "onabort",
            get: get_onabort,
            set: Some(set_onabort),
        },
    ],
    constants: &[],
    static_methods: &[
        MethodDef {
            name: "abort",
            length: 0,
            f: static_abort,
        },
        MethodDef {
            name: "timeout",
            length: 1,
            f: static_timeout,
        },
        MethodDef {
            name: "any",
            length: 1,
            f: static_any,
        },
    ],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&ABORT_SIGNAL)?;
    realm.define_interface(&ABORT_CONTROLLER)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Rc<SignalState> {
        Rc::new(SignalState::default())
    }

    #[test]
    fn dependents_are_weak_and_pruned() {
        let source = state();
        for _ in 0..10 {
            let dependent = state();
            source.add_dependent(&dependent);
        }
        let kept = state();
        source.add_dependent(&kept);
        assert_eq!(source.dependents.borrow().len(), 1);
        assert_eq!(
            source
                .dependents
                .borrow()
                .iter()
                .filter(|d| d.strong_count() > 0)
                .count(),
            1
        );
    }

    #[test]
    fn dependents_with_algorithms_are_retained_once() {
        let source = state();
        let dependent = SignalRef(state());
        dependent.0.dependent.set(true);
        dependent
            .0
            .sources
            .borrow_mut()
            .push(Rc::downgrade(&source));
        source.add_dependent(&dependent.0);
        dependent.add_algorithm(AbortAlgorithm::Steps(Box::new(|_, _| {})));
        dependent.add_algorithm(AbortAlgorithm::Steps(Box::new(|_, _| {})));
        assert_eq!(source.retained.borrow().len(), 1);
        let weak = Rc::downgrade(&dependent.0);
        drop(dependent);
        assert!(weak.upgrade().is_some(), "the source keeps it alive");
    }

    #[test]
    fn aborted_signals_take_no_algorithms() {
        let signal = SignalRef(state());
        *signal.0.reason.borrow_mut() = Some(Value::Null);
        signal.add_algorithm(AbortAlgorithm::Steps(Box::new(|_, _| {})));
        assert!(signal.0.algorithms.borrow().is_empty());
        assert!(signal.aborted());
        assert!(matches!(signal.reason(), Value::Null));
    }
}
