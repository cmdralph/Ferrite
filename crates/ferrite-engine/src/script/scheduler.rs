//! Running the event loop (HTML §8.1.7.3 "event loop processing model")
//! for a document's [`super::ScriptRuntime`]: the tasks, timers and
//! animation frame callbacks queued in its [`super::event_loop::EventLoop`],
//! and the idle callbacks of `requestIdleCallback`, driven by the engine's
//! message loop and by GPUI frame callbacks.
//!
//! The engine calls three entry points, never while it holds a page
//! borrow:
//! - [`ScriptRuntime::run_turn`] from every pass of its message loop: one
//!   bounded turn of queued tasks, due timers and idle callbacks
//!   ([`MAX_RUNS_PER_TURN`], [`TURN_BUDGET`]), so a page with a 0 ms
//!   interval or a task that queues tasks cannot starve input handling or
//!   navigation: the engine handles its messages between turns.
//! - [`ScriptRuntime::next_wakeup`] for its sleep deadline: now when tasks
//!   are queued, else the earliest timer, idle callback timeout or idle
//!   period start.
//! - [`ScriptRuntime::run_animation_frame_callbacks`] from "update the
//!   rendering" when the UI answers an animation frame request (or when a
//!   headless page renders).
//!
//! Every callback runs as HTML §8.1.4.4 "run a classic script" / WebIDL
//! "invoke a callback function" describe: exceptions are reported, the DOM
//! changes are applied and a microtask checkpoint follows when the
//! JavaScript execution context stack is empty.
//!
//! Time comes from the document's [`Clock`]: the real monotonic clock in
//! tabs, or a virtual clock that only moves when a headless page advances
//! it (deterministic timer tests).

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ferrite_css::Device;
use ferrite_gfx::Point;
use ferrite_script::{Realm, ScriptOrigin, Value};

use super::bindings::window::{self, NavigatorInfo, View};
use super::bindings::{self, Callback, Task};
use super::event_loop::DueTimer;
use super::{ScriptHost, ScriptRuntime};

/// Most tasks, timers and idle callback timeouts run in one
/// [`ScriptRuntime::run_turn`].
pub(crate) const MAX_RUNS_PER_TURN: u32 = 64;
/// A turn stops starting new work once it has run this long (wall clock),
/// so the engine gets back to its messages (input, navigation) at least
/// about every frame even when every callback is slow.
pub(crate) const TURN_BUDGET: Duration = Duration::from_millis(8);
/// Longest idle period (W3C Cooperative Scheduling of Background Tasks,
/// "start an idle period": the deadline is at most 50 ms away, so the page
/// stays responsive to input arriving meanwhile).
pub(crate) const MAX_IDLE_PERIOD: Duration = Duration::from_millis(50);
/// While the document is hidden, idle periods start at most this often.
pub(crate) const HIDDEN_IDLE_SPACING: Duration = Duration::from_secs(1);

/// The clock a document's scripts and event loop see.
///
/// Real by default. A virtual clock ([`Clock::virtual_at`]) stands still
/// until [`Clock::advance_to`] moves it; clones share the same time, so the
/// engine and the bindings agree on "now".
#[derive(Clone, Debug, Default)]
pub(crate) struct Clock {
    virtual_now: Option<Rc<Cell<Instant>>>,
}

impl Clock {
    /// A virtual clock reading `start` until advanced.
    pub(crate) fn virtual_at(start: Instant) -> Self {
        Self {
            virtual_now: Some(Rc::new(Cell::new(start))),
        }
    }

    pub(crate) fn is_virtual(&self) -> bool {
        self.virtual_now.is_some()
    }

    /// The current time.
    pub(crate) fn now(&self) -> Instant {
        match &self.virtual_now {
            Some(now) => now.get(),
            None => Instant::now(),
        }
    }

    /// Move a virtual clock forward to `t` (never backwards). No effect on
    /// the real clock.
    pub(crate) fn advance_to(&self, t: Instant) {
        if let Some(now) = &self.virtual_now
            && t > now.get()
        {
            now.set(t);
        }
    }
}

/// HTML §8.1.4.4 "run a classic script"'s steps for a callback (WebIDL
/// §3.12 "invoke a callback function", then HTML "clean up after running
/// a callback"): call `f`, report an exception it throws, apply the DOM
/// changes, prepare inserted scripts and perform a microtask checkpoint
/// when the JavaScript execution context stack is empty. Returns the
/// callback's result (`None` when it threw).
pub(crate) fn invoke_callback(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    f: &Value,
    this: &Value,
    args: &[Value],
) -> Option<Value> {
    host.depth.set(host.depth.get().saturating_add(1));
    let start = Instant::now();
    let result = realm.call(f, this, args);
    let elapsed = start.elapsed();
    host.depth.set(host.depth.get().saturating_sub(1));
    if let Some(mut page) = host.page.try_borrow_mut() {
        page.timings.script += elapsed;
    }
    let value = match result {
        Ok(value) => Some(value),
        Err(thrown) => {
            host.report_exception(realm, &thrown, false);
            None
        }
    };
    host.after_script(realm);
    value
}

impl ScriptRuntime {
    /// Connect a newly committed document's runtime to the engine: its
    /// clock (the document's time origin is the clock's now), what
    /// `navigator` reports, and whether the tab is hidden. Called once,
    /// before the document runs any script.
    pub(crate) fn attach(&mut self, clock: Clock, navigator: NavigatorInfo, hidden: bool) {
        let origin = {
            let mut event_loop = self.host.bindings.event_loop.borrow_mut();
            event_loop.set_time_origin(clock.now());
            event_loop.time_origin()
        };
        window::attach(&self.host.bindings.window, clock, navigator, origin);
        self.set_hidden(hidden);
    }

    /// Switch the document to `clock` (a headless page turning on virtual
    /// time). The time origin stays where it is.
    pub(crate) fn set_clock(&self, clock: Clock) {
        *self.host.bindings.window.clock.borrow_mut() = clock;
    }

    fn now(&self) -> Instant {
        self.host.bindings.window.clock.borrow().now()
    }

    /// The tab was hidden or shown: hidden documents' timers are throttled
    /// ([`super::event_loop::EventLoop::set_throttled`]) and their idle
    /// periods spaced out. (Animation frames stop too: the engine does not
    /// request them while hidden.)
    pub(crate) fn set_hidden(&self, hidden: bool) {
        self.host
            .bindings
            .event_loop
            .borrow_mut()
            .set_throttled(hidden);
    }

    /// The viewport the window reports (`innerWidth`, `devicePixelRatio`,
    /// `scrollX`, `screen.width`, …): the layout viewport of `device`
    /// and the root scroll position `scroll`.
    pub(crate) fn set_view(&self, device: &Device, scroll: Point) {
        self.host.bindings.window.view.set(View {
            width: f64::from(device.viewport.width),
            height: f64::from(device.viewport.height),
            device_pixel_ratio: f64::from(device.device_pixel_ratio),
            scroll_x: f64::from(scroll.x),
            scroll_y: f64::from(scroll.y),
        });
    }

    /// When the event loop next has something to run, on the document's
    /// clock: now if tasks are queued, else the earliest timer, idle
    /// callback timeout or idle period start; `None` when nothing waits
    /// for time to pass. Animation frame callbacks are not included (the
    /// UI paces those).
    pub(crate) fn next_wakeup(&self) -> Option<Instant> {
        let now = self.now();
        let bindings = &self.host.bindings;
        let (has_tasks, timer) = {
            let event_loop = bindings.event_loop.borrow();
            (event_loop.has_tasks(), event_loop.next_timer_deadline())
        };
        if has_tasks {
            return Some(now);
        }
        let idle = bindings.window.idle.borrow();
        let candidates = [timer, idle.next_timeout(), idle.next_period_start(now)];
        candidates.into_iter().flatten().min()
    }

    /// Whether [`ScriptRuntime::run_turn`] would run something right now.
    pub(crate) fn has_runnable_work(&self) -> bool {
        // The clock is read after the wakeup, which is "now" for queued
        // tasks: read before, it would be earlier and deny them.
        self.next_wakeup().is_some_and(|t| t <= self.now())
    }

    /// One bounded turn of the event loop: queued tasks and due timers
    /// alternately (each followed by a microtask checkpoint), timed-out
    /// idle callbacks, then — if nothing else is runnable — an idle period.
    /// Stops after [`MAX_RUNS_PER_TURN`] runs or [`TURN_BUDGET`]. Returns
    /// whether runnable work is left.
    pub(crate) fn run_turn(&mut self) -> bool {
        let started = Instant::now();
        let mut runs = 0;
        loop {
            if runs >= MAX_RUNS_PER_TURN || started.elapsed() >= TURN_BUDGET {
                return self.has_runnable_work();
            }
            let mut progressed = false;
            let task = self.host.bindings.event_loop.borrow_mut().next_task();
            if let Some(task) = task {
                self.run_task(task);
                runs += 1;
                progressed = true;
            }
            let now = self.now();
            let due = self
                .host
                .bindings
                .event_loop
                .borrow_mut()
                .take_due_timer(now);
            if let Some(due) = due {
                self.run_timer(due);
                runs += 1;
                progressed = true;
            }
            let now = self.now();
            let timed_out = self
                .host
                .bindings
                .window
                .idle
                .borrow_mut()
                .take_timed_out(now);
            if let Some(callback) = timed_out {
                self.run_idle_callback(
                    &Value::Object(callback),
                    Instant::now(),
                    Duration::ZERO,
                    true,
                );
                runs += 1;
                progressed = true;
            }
            if !progressed {
                break;
            }
        }
        if started.elapsed() < TURN_BUDGET {
            self.run_idle_period();
        }
        self.has_runnable_work()
    }

    /// HTML §8.1.7.3 steps 1–4 for one task, then step 5's microtask
    /// checkpoint.
    fn run_task(&mut self, task: Task) {
        task(&mut *self.realm, &self.host);
        self.host.microtask_checkpoint(&mut *self.realm);
    }

    /// HTML §8.6 "timer initialization steps", the task queued when the
    /// timeout elapsed: run the handler (a function is invoked with the
    /// stored arguments and the global as `this`; a string is run as a
    /// classic script), with the task's timer nesting level in effect;
    /// then an interval is armed again — even when its handler threw —
    /// unless it was cleared meanwhile.
    fn run_timer(&mut self, due: DueTimer<Callback>) {
        let window = &self.host.bindings.window;
        let previous = window.timer_nesting.replace(due.nesting_level);
        let Callback { handler, args } = &due.payload;
        if self.realm.is_callable(handler) {
            let this = Value::Object(self.realm.global());
            invoke_callback(&mut *self.realm, &self.host, handler, &this, args);
        } else if let Value::String(source) = handler {
            let name = self
                .host
                .page
                .try_borrow()
                .map(|page| page.url.to_string())
                .unwrap_or_default();
            let origin = ScriptOrigin::new(name);
            self.host
                .run_classic_script(&mut *self.realm, source, &origin);
        }
        self.host.bindings.window.timer_nesting.set(previous);
        if due.repeat {
            let now = self.now();
            self.host
                .bindings
                .event_loop
                .borrow_mut()
                .rearm(due.id, due.payload, now);
        }
    }

    /// Cooperative Scheduling of Background Tasks "start an idle period":
    /// if the loop is idle and an idle period may start, run the idle
    /// callbacks registered so far (later ones wait for the next period) in
    /// order, while time remains before the period's deadline — at most
    /// [`MAX_IDLE_PERIOD`] away and never past the next timer.
    fn run_idle_period(&mut self) {
        let now = self.now();
        let bindings = &self.host.bindings;
        let (next_timer, hidden) = {
            let event_loop = bindings.event_loop.borrow();
            if event_loop.has_tasks() {
                return;
            }
            (event_loop.next_timer_deadline(), event_loop.is_throttled())
        };
        if next_timer.is_some_and(|t| t <= now) {
            return;
        }
        let snapshot = {
            let mut idle = bindings.window.idle.borrow_mut();
            if idle.next_period_start(now).is_none_or(|t| t > now) {
                return;
            }
            let mut deadline = now + MAX_IDLE_PERIOD;
            if let Some(t) = next_timer {
                deadline = deadline.min(t);
            }
            let budget = deadline.saturating_duration_since(now);
            // While hidden, idle periods start at most once per
            // `HIDDEN_IDLE_SPACING`.
            let spacing = if hidden {
                budget.max(HIDDEN_IDLE_SPACING)
            } else {
                budget
            };
            idle.begin_period(now, budget, spacing)
        };
        let Some((handles, budget)) = snapshot else {
            return;
        };
        // The deadline counts wall-clock time spent in the callbacks, so
        // `timeRemaining()` falls even while a virtual clock stands still.
        let started = Instant::now();
        for handle in handles {
            if started.elapsed() >= budget {
                break;
            }
            let callback = self.host.bindings.window.idle.borrow_mut().take(handle);
            if let Some(callback) = callback {
                self.run_idle_callback(&Value::Object(callback), started, budget, false);
            }
        }
    }

    /// "Invoke idle callbacks" for one callback with a new `IdleDeadline`.
    fn run_idle_callback(
        &mut self,
        callback: &Value,
        started: Instant,
        budget: Duration,
        did_timeout: bool,
    ) {
        let deadline =
            match window::new_idle_deadline(&mut *self.realm, started, budget, did_timeout) {
                Ok(deadline) => Value::Object(deadline),
                Err(thrown) => {
                    self.host.report_exception(&mut *self.realm, &thrown, false);
                    return;
                }
            };
        invoke_callback(
            &mut *self.realm,
            &self.host,
            callback,
            &Value::Undefined,
            &[deadline],
        );
    }

    /// Whether animation frame callbacks are waiting.
    pub(crate) fn has_animation_frame_callbacks(&self) -> bool {
        self.host
            .bindings
            .event_loop
            .borrow()
            .has_animation_frame_callbacks()
    }

    /// HTML §8.10 "run the animation frame callbacks" (a step of HTML
    /// §8.1.7.3 "update the rendering"): every callback registered before
    /// this call, in registration order, with the current time; callbacks
    /// cancelled by an earlier one are skipped and callbacks registered
    /// meanwhile wait for the next frame.
    pub(crate) fn run_animation_frame_callbacks(&mut self) {
        let now = self.now();
        let (handles, timestamp) = {
            let mut event_loop = self.host.bindings.event_loop.borrow_mut();
            (event_loop.begin_animation_frame(), event_loop.now_ms(now))
        };
        for handle in handles {
            let callback = self
                .host
                .bindings
                .event_loop
                .borrow_mut()
                .take_animation_frame_callback(handle);
            if let Some(callback) = callback {
                invoke_callback(
                    &mut *self.realm,
                    &self.host,
                    &callback.handler,
                    &Value::Undefined,
                    &[Value::Number(timestamp)],
                );
            }
        }
    }

    /// CSSOM View §4.2 "evaluate media queries and report changes" (a
    /// step of HTML §8.1.7.3 "update the rendering", before the animation
    /// frame callbacks): `change` events for the `MediaQueryList`s whose
    /// result differs now that the device changed. Nothing runs when it
    /// did not.
    pub(crate) fn evaluate_media_queries(&mut self) {
        if let Err(thrown) = bindings::cssom::evaluate_media_queries(&mut *self.realm, &self.host) {
            self.host.report_exception(&mut *self.realm, &thrown, false);
        }
    }

    /// What the event loop holds.
    pub(crate) fn pending(&self) -> Pending {
        let event_loop = self.host.bindings.event_loop.borrow();
        Pending {
            tasks: event_loop.task_count(),
            timers: event_loop.timer_count(),
            animation_frame_callbacks: event_loop.animation_frame_callback_count(),
        }
    }
}

/// The work an event loop holds ([`ScriptRuntime::pending`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pending {
    /// Queued tasks.
    pub tasks: usize,
    /// Live timers (scheduled, or intervals whose callback runs).
    pub timers: usize,
    /// Registered animation frame callbacks.
    pub animation_frame_callbacks: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_clocks_stand_still_until_advanced_and_never_go_back() {
        let t0 = Instant::now();
        let clock = Clock::virtual_at(t0);
        let shared = clock.clone();
        assert!(clock.is_virtual());
        assert_eq!(clock.now(), t0);
        clock.advance_to(t0 + Duration::from_millis(5));
        assert_eq!(shared.now(), t0 + Duration::from_millis(5));
        clock.advance_to(t0);
        assert_eq!(shared.now(), t0 + Duration::from_millis(5));
        let real = Clock::default();
        assert!(!real.is_virtual());
        let before = Instant::now();
        real.advance_to(before + Duration::from_secs(3600));
        assert!(real.now() < before + Duration::from_secs(3600));
    }
}
