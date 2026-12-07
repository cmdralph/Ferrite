//! Timers (HTML §8.6), `queueMicrotask` (HTML §8.7), animation frames
//! (HTML §8.10) and idle callbacks (W3C Cooperative Scheduling of
//! Background Tasks): the methods script calls to schedule work. The
//! scheduled work runs from [`crate::script::scheduler`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ferrite_script::{
    AttributeDef, CallArgs, InterfaceDef, MethodDef, Microtask, Object, Realm, Throw, Value,
};

use super::super::webidl::{
    callback_function, dictionary_member, dom_string, long, require_args, this_data, unsigned_long,
};
use super::super::{Callback, host};
use super::{now, this_window};

/// Most registered idle callbacks; beyond it `requestIdleCallback`
/// returns 0 (as the event loop does for timers and animation frames:
/// 0 is never a handle and cancelling it does nothing).
pub(crate) const MAX_IDLE_CALLBACKS: usize = 100_000;

// ----------------------------------------------------------------------
// Timers (HTML §8.6)
// ----------------------------------------------------------------------

/// The shared steps of `setTimeout` and `setInterval`: convert the
/// arguments (`TimerHandler handler, optional long timeout = 0, any...
/// arguments`) and run the timer initialization steps.
fn set_timer(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    repeat: bool,
    operation: &str,
) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, operation)?;
    // `TimerHandler` is `(Function or TrustedScript or DOMString)`: a
    // callable is the function; anything else converts to a string, the
    // source text of a classic script compiled when the timer fires.
    let handler = args.arg(0);
    let handler = if realm.is_callable(handler) {
        handler.clone()
    } else {
        Value::String(dom_string(realm, handler)?)
    };
    let timeout = match args.args.get(1) {
        Some(v) => long(realm, v)?,
        None => 0,
    };
    // The extra arguments are only passed to a function handler.
    let extra = if matches!(handler, Value::String(_)) {
        Vec::new()
    } else {
        args.args.get(2..).unwrap_or_default().to_vec()
    };
    let host = host(realm)?;
    let now = now(&host);
    let nesting = host.bindings.window.timer_nesting.get();
    let id = host.bindings.event_loop.borrow_mut().add_timer(
        Callback {
            handler,
            args: extra,
        },
        timeout,
        repeat,
        nesting,
        now,
    );
    Ok(Value::Number(f64::from(id)))
}

pub(super) fn set_timeout(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_timer(realm, args, false, "setTimeout")
}

pub(super) fn set_interval(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_timer(realm, args, true, "setInterval")
}

/// `clearTimeout(optional long id = 0)` and `clearInterval` (the same
/// steps: remove `id` from the map of active timers; ids that are not
/// positive were never handed out).
pub(super) fn clear_timer(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    let id = match args.args.first() {
        Some(v) => long(realm, v)?,
        None => 0,
    };
    if let Ok(id) = u32::try_from(id)
        && id > 0
    {
        host(realm)?
            .bindings
            .event_loop
            .borrow_mut()
            .clear_timer(id);
    }
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Microtasks (HTML §8.7)
// ----------------------------------------------------------------------

/// `queueMicrotask(VoidFunction callback)`: queue a microtask that invokes
/// the callback, reporting an exception it throws.
pub(super) fn queue_microtask(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "queueMicrotask")?;
    let callback = callback_function(realm, args.arg(0))?;
    realm.queue_microtask(Microtask::Callback(callback));
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Animation frames (HTML §8.10)
// ----------------------------------------------------------------------

/// `requestAnimationFrame(FrameRequestCallback callback)`: the handle of
/// the callback in the document's map of animation frame callbacks.
pub(super) fn request_animation_frame(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "requestAnimationFrame")?;
    let callback = callback_function(realm, args.arg(0))?;
    let host = host(realm)?;
    let handle = host
        .bindings
        .event_loop
        .borrow_mut()
        .request_animation_frame(Callback {
            handler: Value::Object(callback),
            args: Vec::new(),
        });
    Ok(Value::Number(f64::from(handle)))
}

/// `cancelAnimationFrame(unsigned long handle)`.
pub(super) fn cancel_animation_frame(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "cancelAnimationFrame")?;
    let handle = unsigned_long(realm, args.arg(0))?;
    host(realm)?
        .bindings
        .event_loop
        .borrow_mut()
        .cancel_animation_frame(handle);
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Idle callbacks (Cooperative Scheduling of Background Tasks)
// ----------------------------------------------------------------------

/// A window's list of idle request callbacks and the pacing of its idle
/// periods.
///
/// Callbacks run in registration order. An idle period runs only the
/// callbacks registered before it started ("the list of runnable idle
/// callbacks"); callbacks registered during it wait for the next one,
/// which starts no earlier than the previous period's deadline — so a
/// callback that keeps re-registering itself runs at most once per idle
/// period (up to 50 ms) instead of spinning the engine.
#[derive(Debug)]
pub(crate) struct IdleCallbacks {
    /// Registration sequence → (handle, callback, timeout due time).
    pending: BTreeMap<u64, (u32, Object, Option<Instant>)>,
    /// Handle → registration sequence.
    handles: HashMap<u32, u64>,
    /// Timeouts by (due time, registration sequence).
    timeouts: BTreeSet<(Instant, u64)>,
    next_handle: u32,
    next_seq: u64,
    /// Callbacks registered at or after this sequence number wait for the
    /// next idle period.
    period_end_seq: u64,
    /// The earliest time the next idle period may start.
    next_period: Option<Instant>,
}

impl Default for IdleCallbacks {
    fn default() -> Self {
        Self {
            pending: BTreeMap::new(),
            handles: HashMap::new(),
            timeouts: BTreeSet::new(),
            next_handle: 1,
            next_seq: 0,
            period_end_seq: 0,
            next_period: None,
        }
    }
}

impl IdleCallbacks {
    /// Register `callback` (with a timeout due at `timeout`): its handle,
    /// or 0 when [`MAX_IDLE_CALLBACKS`] are registered.
    pub(crate) fn request(&mut self, callback: Object, timeout: Option<Instant>) -> u32 {
        if self.pending.len() >= MAX_IDLE_CALLBACKS {
            return 0;
        }
        let Some(handle) = self.allocate_handle() else {
            return 0;
        };
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.pending.insert(seq, (handle, callback, timeout));
        self.handles.insert(handle, seq);
        if let Some(t) = timeout {
            self.timeouts.insert((t, seq));
        }
        handle
    }

    /// Handles start at 1 and increase, wrapping to 1 after `u32::MAX`
    /// and skipping handles in use (at most [`MAX_IDLE_CALLBACKS`] are).
    fn allocate_handle(&mut self) -> Option<u32> {
        for _ in 0..=MAX_IDLE_CALLBACKS {
            let handle = self.next_handle;
            self.next_handle = handle.checked_add(1).unwrap_or(1);
            if !self.handles.contains_key(&handle) {
                return Some(handle);
            }
        }
        None
    }

    /// `cancelIdleCallback`: forget `handle` (unknown handles are
    /// ignored).
    pub(crate) fn cancel(&mut self, handle: u32) {
        if let Some(seq) = self.handles.remove(&handle)
            && let Some((_, _, timeout)) = self.pending.remove(&seq)
            && let Some(t) = timeout
        {
            self.timeouts.remove(&(t, seq));
        }
    }

    fn remove_seq(&mut self, seq: u64) -> Option<Object> {
        let (handle, callback, timeout) = self.pending.remove(&seq)?;
        self.handles.remove(&handle);
        if let Some(t) = timeout {
            self.timeouts.remove(&(t, seq));
        }
        Some(callback)
    }

    /// The earliest callback whose timeout has elapsed at `now`, removed
    /// ("invoke idle callback timeout algorithm").
    pub(crate) fn take_timed_out(&mut self, now: Instant) -> Option<Object> {
        let &(due, seq) = self.timeouts.first()?;
        if due > now {
            return None;
        }
        self.timeouts.pop_first();
        self.remove_seq(seq)
    }

    pub(crate) fn next_timeout(&self) -> Option<Instant> {
        self.timeouts.first().map(|&(due, _)| due)
    }

    /// When an idle period may start next (`None`: no callbacks wait).
    pub(crate) fn next_period_start(&self, now: Instant) -> Option<Instant> {
        if self.pending.is_empty() {
            return None;
        }
        Some(self.next_period.map_or(now, |t| t.max(now)))
    }

    /// Start an idle period at `now` lasting `budget`; the next one may
    /// start `spacing` later. Returns the handles of the callbacks
    /// registered so far, in order, and the budget; `None` when none wait.
    pub(crate) fn begin_period(
        &mut self,
        now: Instant,
        budget: Duration,
        spacing: Duration,
    ) -> Option<(Vec<u32>, Duration)> {
        if self.pending.is_empty() {
            return None;
        }
        self.next_period = now.checked_add(spacing);
        self.period_end_seq = self.next_seq;
        let handles = self.pending.values().map(|(handle, ..)| *handle).collect();
        Some((handles, budget))
    }

    /// The callback for `handle` if it belongs to the current idle period,
    /// removed.
    pub(crate) fn take(&mut self, handle: u32) -> Option<Object> {
        let seq = *self.handles.get(&handle)?;
        if seq >= self.period_end_seq {
            return None;
        }
        self.remove_seq(seq)
    }
}

/// `requestIdleCallback(IdleRequestCallback callback, optional
/// IdleRequestOptions options = {})`.
pub(super) fn request_idle_callback(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "requestIdleCallback")?;
    let callback = callback_function(realm, args.arg(0))?;
    let timeout = dictionary_member(realm, args.arg(1), "timeout")?;
    let timeout = if timeout.is_undefined() {
        0
    } else {
        unsigned_long(realm, &timeout)?
    };
    let host = host(realm)?;
    let due = (timeout > 0)
        .then(|| now(&host).checked_add(Duration::from_millis(u64::from(timeout))))
        .flatten();
    let handle = host
        .bindings
        .window
        .idle
        .borrow_mut()
        .request(callback, due);
    Ok(Value::Number(f64::from(handle)))
}

/// `cancelIdleCallback(unsigned long handle)`.
pub(super) fn cancel_idle_callback(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "cancelIdleCallback")?;
    let handle = unsigned_long(realm, args.arg(0))?;
    host(realm)?
        .bindings
        .window
        .idle
        .borrow_mut()
        .cancel(handle);
    Ok(Value::Undefined)
}

/// The state of an `IdleDeadline`: the deadline is `budget` after
/// `started` (wall clock).
#[derive(Debug)]
pub(crate) struct IdleDeadlineData {
    started: Instant,
    budget: Duration,
    did_timeout: bool,
}

/// `IdleDeadline`.
pub(crate) const IDLE_DEADLINE: InterfaceDef = InterfaceDef {
    name: "IdleDeadline",
    parent: None,
    constructor: None,
    constructor_length: 0,
    methods: &[MethodDef {
        name: "timeRemaining",
        length: 0,
        f: time_remaining,
    }],
    attributes: &[AttributeDef {
        name: "didTimeout",
        get: did_timeout,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// A new `IdleDeadline` for a callback run at `started` with `budget`
/// left (zero for a timed-out callback).
pub(crate) fn new_idle_deadline(
    realm: &mut dyn Realm,
    started: Instant,
    budget: Duration,
    did_timeout: bool,
) -> Result<Object, Throw> {
    let data = Rc::new(IdleDeadlineData {
        started,
        budget,
        did_timeout,
    });
    realm.new_platform_object("IdleDeadline", data)
}

/// `timeRemaining()`: the time left until the deadline as a coarsened
/// `DOMHighResTimeStamp` (100 µs resolution), never negative.
fn time_remaining(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<IdleDeadlineData>(realm, args)?;
    let left = data.budget.saturating_sub(data.started.elapsed());
    let units = left.as_micros() / 100;
    Ok(Value::Number(units as f64 / 10.0))
}

fn did_timeout(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<IdleDeadlineData>(realm, args)?;
    Ok(Value::Bool(data.did_timeout))
}
