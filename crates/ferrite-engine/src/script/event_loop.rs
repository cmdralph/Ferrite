//! The event loop's queues (HTML §8.1.7): tasks, timers and animation frame callbacks.
//!
//! [`EventLoop`] is pure bookkeeping: it never runs script and never reads
//! the clock. The engine owns one per document (a window event loop with
//! one global), pulls work out of it — [`EventLoop::next_task`],
//! [`EventLoop::take_due_timer`], [`EventLoop::begin_animation_frame`] —
//! runs it in the JS realm (which performs the microtask checkpoints), and
//! passes every time in as an [`Instant`], so all of it is testable with
//! synthetic times.
//!
//! - **Tasks** (HTML §8.1.7.1 "task queues"): one FIFO. The spec lets the
//!   user agent pick any task queue at each turn; this loop always runs the
//!   oldest queued task overall, i.e. per-source FIFO order merged by
//!   enqueue time. [`TaskSource`] only selects the overflow policy (see
//!   [`EventLoop::queue_task`]).
//! - **Timers** (HTML §8.6 "timer initialization steps"): the map of active
//!   timers keyed by id, ordered by due time and then by an insertion
//!   sequence number (the spec's "wait until any invocations of this
//!   algorithm that had the same global and orderingIdentifier, that
//!   started before this one, and whose timeout is equal to or less than
//!   this one's, have completed"). Each timer is one "run steps after a
//!   timeout" invocation; when it is due the engine runs it as a task on
//!   the timer task source.
//! - **Animation frame callbacks** (HTML §8.10 "animation frames"): the
//!   document's map of animation frame callbacks, run by "update the
//!   rendering" (HTML §8.1.7.3, step "run the animation frame callbacks")
//!   in two steps so that callbacks cancelled or registered during the run
//!   behave as specified.
//! - **Time** (High Resolution Time, "time origin" and "coarsen time"):
//!   [`EventLoop::now_ms`] gives the `DOMHighResTimeStamp` of an instant.
//!
//! Every collection is bounded (scripts are hostile: they pass any number
//! as a timeout and can create millions of timers); see
//! [`MAX_QUEUED_TASKS`], [`MAX_TIMERS`] and [`MAX_ANIMATION_FRAME_CALLBACKS`].
//! Times are kept as [`Duration`]s since the time origin, so no timeout can
//! overflow an [`Instant`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

// Queueing tasks ([`EventLoop::queue_task`], [`TaskSource`]) is the API of
// the areas that create tasks (event firing, networking, history); the
// scheduler only runs them. Until one of those queues a task, these items
// are used by the tests alone, hence the narrow `dead_code` allowances.

/// Most queued tasks; beyond it [`EventLoop::queue_task`] refuses new tasks
/// (except user interaction tasks, which have [`USER_INTERACTION_RESERVE`]
/// extra slots).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const MAX_QUEUED_TASKS: usize = 100_000;
/// Extra queue slots only user interaction tasks may use, so a page that
/// floods the queue cannot make the browser drop the user's input.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const USER_INTERACTION_RESERVE: usize = 10_000;
/// Most live timers (scheduled, or intervals whose callback is running);
/// beyond it [`EventLoop::add_timer`] returns 0.
pub(crate) const MAX_TIMERS: usize = 100_000;
/// Most registered animation frame callbacks; beyond it
/// [`EventLoop::request_animation_frame`] returns 0.
pub(crate) const MAX_ANIMATION_FRAME_CALLBACKS: usize = 100_000;
/// Timers whose nesting level is greater than this are clamped to
/// [`NESTED_TIMER_MINIMUM`] (HTML §8.6 "timer initialization steps").
pub(crate) const TIMER_NESTING_THRESHOLD: u32 = 5;
/// The minimum timeout of deeply nested timers (HTML §8.6).
pub(crate) const NESTED_TIMER_MINIMUM: Duration = Duration::from_millis(4);
/// The largest timer id. Ids are returned to script as a WebIDL `long`, so
/// they stay positive `i32`s.
const MAX_TIMER_ID: u32 = 0x7fff_ffff;
/// `DOMHighResTimeStamp` resolution in microseconds (High Resolution Time,
/// "coarsen time": 100 µs for documents that are not cross-origin
/// isolated). No jitter is added.
const TIME_RESOLUTION_MICROS: u128 = 100;

/// The task source a task is queued on (HTML §8.1.7.4 "generic task
/// sources", plus the timer and posted message sources).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TaskSource {
    DomManipulation,
    UserInteraction,
    Networking,
    Timer,
    HistoryTraversal,
    PostedMessage,
    Other,
}

/// A timer whose time has come, taken out of the loop by
/// [`EventLoop::take_due_timer`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DueTimer<C> {
    /// The id script got from `setTimeout` / `setInterval`.
    pub id: u32,
    /// What the bindings stored (the callback and its arguments).
    pub payload: C,
    /// An interval: after running it, hand the payload back with
    /// [`EventLoop::rearm`].
    pub repeat: bool,
    /// The task's timer nesting level (the timer's nesting level + 1): the
    /// "currently running task's timer nesting level" while the callback
    /// runs, i.e. what timers the callback creates pass to
    /// [`EventLoop::add_timer`].
    pub nesting_level: u32,
}

enum TimerState<C> {
    /// Waiting in the due-time order.
    Scheduled { due: Duration, seq: u64, payload: C },
    /// An interval whose callback is running (its payload is with the
    /// caller until [`EventLoop::rearm`]).
    Running,
}

struct Timer<C> {
    /// The requested timeout (negative values already made 0), before the
    /// nesting clamp, which is applied each time the timer is armed.
    timeout: Duration,
    repeat: bool,
    /// The nesting level the timer was (last) initialized with.
    nesting_level: u32,
    state: TimerState<C>,
}

/// The queues of one event loop. `C` is the timer and animation frame
/// callback payload, `T` the task type; both are opaque here. See the
/// module docs.
pub(crate) struct EventLoop<C, T> {
    time_origin: Instant,
    tasks: VecDeque<T>,
    timers: HashMap<u32, Timer<C>>,
    /// Scheduled timers by (due time since the origin, insertion sequence).
    timer_order: BTreeMap<(Duration, u64), u32>,
    next_timer_id: u32,
    next_timer_seq: u64,
    throttled: bool,
    /// Animation frame callbacks in registration order: sequence → (id,
    /// payload).
    frame_callbacks: BTreeMap<u64, (u32, C)>,
    /// Animation frame callback id → its sequence number.
    frame_callback_seqs: HashMap<u32, u64>,
    next_frame_id: u32,
    next_frame_seq: u64,
    /// Callbacks registered at or after this sequence number are not part
    /// of the current [`EventLoop::begin_animation_frame`] snapshot.
    frame_snapshot_end: u64,
}

impl<C, T> EventLoop<C, T> {
    /// An empty event loop whose time origin (High Resolution Time "time
    /// origin": for a window, the start of the navigation that created the
    /// document) is `time_origin`.
    pub(crate) fn new(time_origin: Instant) -> Self {
        Self {
            time_origin,
            tasks: VecDeque::new(),
            timers: HashMap::new(),
            timer_order: BTreeMap::new(),
            next_timer_id: 1,
            next_timer_seq: 0,
            throttled: false,
            frame_callbacks: BTreeMap::new(),
            frame_callback_seqs: HashMap::new(),
            next_frame_id: 1,
            next_frame_seq: 0,
            frame_snapshot_end: 0,
        }
    }

    // ------------------------------------------------------------------
    // Time
    // ------------------------------------------------------------------

    pub(crate) fn time_origin(&self) -> Instant {
        self.time_origin
    }

    /// Move the time origin to `time_origin` (the engine does this once,
    /// when it attaches its clock to a new document, before any script
    /// ran). Scheduled timers keep their offsets from the origin.
    pub(crate) fn set_time_origin(&mut self, time_origin: Instant) {
        self.time_origin = time_origin;
    }

    /// The `DOMHighResTimeStamp` of `at`: milliseconds since the time
    /// origin, coarsened down to [`TIME_RESOLUTION_MICROS`] (High Resolution
    /// Time "coarsen time"). Instants before the origin give 0. Always
    /// finite and non-negative.
    pub(crate) fn now_ms(&self, at: Instant) -> f64 {
        let micros = self.since_origin(at).as_micros();
        let units = micros / TIME_RESOLUTION_MICROS;
        units as f64 / (1000 / TIME_RESOLUTION_MICROS) as f64
    }

    fn since_origin(&self, at: Instant) -> Duration {
        at.saturating_duration_since(self.time_origin)
    }

    // ------------------------------------------------------------------
    // Tasks
    // ------------------------------------------------------------------

    /// Queue a task on `source` (HTML §8.1.7.1 "queue a task"). Returns
    /// false, dropping the task, when the queue is full.
    ///
    /// Overflow policy: once [`MAX_QUEUED_TASKS`] tasks are waiting, new
    /// tasks are refused rather than old ones discarded — an already queued
    /// task may be something another part of the engine waits on (a fetch
    /// completion, a load event), whereas the queuer of a refused task
    /// learns it at once and can fail its operation. User interaction
    /// tasks may use [`USER_INTERACTION_RESERVE`] further slots, so input
    /// still reaches a page that flooded its own queue.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn queue_task(&mut self, source: TaskSource, task: T) -> bool {
        let limit = match source {
            TaskSource::UserInteraction => MAX_QUEUED_TASKS + USER_INTERACTION_RESERVE,
            _ => MAX_QUEUED_TASKS,
        };
        if self.tasks.len() >= limit {
            return false;
        }
        self.tasks.push_back(task);
        true
    }

    /// The next task to run (HTML §8.1.7.3 "event loop processing model",
    /// step 1–2): the oldest queued task across all task sources.
    pub(crate) fn next_task(&mut self) -> Option<T> {
        self.tasks.pop_front()
    }

    pub(crate) fn has_tasks(&self) -> bool {
        !self.tasks.is_empty()
    }

    pub(crate) fn task_count(&self) -> usize {
        self.tasks.len()
    }

    // ------------------------------------------------------------------
    // Timers
    // ------------------------------------------------------------------

    /// `setTimeout` / `setInterval` (HTML §8.6 "timer initialization
    /// steps"): schedule `payload` to run `timeout_ms` (a WebIDL `long`)
    /// after `now`. `nesting_level` is the currently running task's timer
    /// nesting level ([`DueTimer::nesting_level`] inside a timer callback,
    /// 0 otherwise). Returns the timer's id, or 0 when [`MAX_TIMERS`] timers
    /// are live (0 is never an id, and clearing it does nothing).
    ///
    /// A negative timeout counts as 0; if the nesting level is greater than
    /// [`TIMER_NESTING_THRESHOLD`] the timeout is at least
    /// [`NESTED_TIMER_MINIMUM`]. Ids start at 1 and increase; after
    /// `i32::MAX` they wrap to 1, skipping ids still in use.
    pub(crate) fn add_timer(
        &mut self,
        payload: C,
        timeout_ms: i32,
        repeat: bool,
        nesting_level: u32,
        now: Instant,
    ) -> u32 {
        if self.timers.len() >= MAX_TIMERS {
            return 0;
        }
        let Some(id) = self.allocate_timer_id() else {
            return 0;
        };
        let timeout = Duration::from_millis(u64::try_from(timeout_ms).unwrap_or(0));
        let mut timer = Timer {
            timeout,
            repeat,
            nesting_level,
            state: TimerState::Running,
        };
        self.arm(id, &mut timer, payload, now);
        self.timers.insert(id, timer);
        id
    }

    /// The next free timer id. At most [`MAX_TIMERS`] ids are in use, so
    /// one of `MAX_TIMERS + 1` consecutive ids is free.
    fn allocate_timer_id(&mut self) -> Option<u32> {
        for _ in 0..=MAX_TIMERS {
            let id = self.next_timer_id;
            self.next_timer_id = if id >= MAX_TIMER_ID { 1 } else { id + 1 };
            if !self.timers.contains_key(&id) {
                return Some(id);
            }
        }
        None
    }

    /// Put `timer` (not yet in the order) into the due-time order.
    fn arm(&mut self, id: u32, timer: &mut Timer<C>, payload: C, now: Instant) {
        let timeout = if timer.nesting_level > TIMER_NESTING_THRESHOLD {
            timer.timeout.max(NESTED_TIMER_MINIMUM)
        } else {
            timer.timeout
        };
        let due = self.since_origin(now).saturating_add(timeout);
        let seq = self.next_timer_seq;
        self.next_timer_seq = self.next_timer_seq.wrapping_add(1);
        self.timer_order.insert((due, seq), id);
        timer.state = TimerState::Scheduled { due, seq, payload };
    }

    /// `clearTimeout` / `clearInterval`: forget timer `id`. Clearing an
    /// interval while its callback runs stops it ([`EventLoop::rearm`] then
    /// returns false). Unknown ids (including 0) are ignored.
    pub(crate) fn clear_timer(&mut self, id: u32) {
        if let Some(timer) = self.timers.remove(&id)
            && let TimerState::Scheduled { due, seq, .. } = timer.state
        {
            self.timer_order.remove(&(due, seq));
        }
    }

    /// The earliest timer due at `now`, if any (ties in due time go to the
    /// timer armed first). One-shot timers are forgotten; an interval stays
    /// live (counting as running) until the caller hands its payload back
    /// with [`EventLoop::rearm`] — which it must do after running the
    /// callback even if the callback threw (HTML §8.6 re-runs the timer
    /// initialization steps regardless).
    pub(crate) fn take_due_timer(&mut self, now: Instant) -> Option<DueTimer<C>> {
        let now = self.since_origin(now);
        loop {
            let (&(due, _), _) = self.timer_order.first_key_value()?;
            if self.effective_due(due) > now {
                return None;
            }
            let (_, id) = self.timer_order.pop_first()?;
            // Invariant: every order entry belongs to a scheduled timer;
            // anything else is skipped rather than trusted.
            let Some(timer) = self.timers.get_mut(&id) else {
                continue;
            };
            let state = std::mem::replace(&mut timer.state, TimerState::Running);
            let TimerState::Scheduled { payload, .. } = state else {
                continue;
            };
            let due_timer = DueTimer {
                id,
                payload,
                repeat: timer.repeat,
                nesting_level: timer.nesting_level.saturating_add(1),
            };
            if !timer.repeat {
                self.timers.remove(&id);
            }
            return Some(due_timer);
        }
    }

    /// After an interval's callback ran: arm it again with its payload
    /// (HTML §8.6: the timer initialization steps with `previousId`, from
    /// within the timer's task, so the nesting level goes up by one and the
    /// next run is `now + timeout`, clamped once nested deeply). Returns
    /// false — dropping the payload — if the interval was cleared meanwhile
    /// (or `id` is not a running interval).
    pub(crate) fn rearm(&mut self, id: u32, payload: C, now: Instant) -> bool {
        let Some(mut timer) = self.timers.remove(&id) else {
            return false;
        };
        if !timer.repeat || !matches!(timer.state, TimerState::Running) {
            self.timers.insert(id, timer);
            return false;
        }
        timer.nesting_level = timer.nesting_level.saturating_add(1);
        self.arm(id, &mut timer, payload, now);
        self.timers.insert(id, timer);
        true
    }

    /// When the earliest timer becomes due (throttling included); `None`
    /// when no timer is scheduled or the due time is beyond what an
    /// [`Instant`] can represent. May be in the past.
    pub(crate) fn next_timer_deadline(&self) -> Option<Instant> {
        let (&(due, _), _) = self.timer_order.first_key_value()?;
        self.time_origin.checked_add(self.effective_due(due))
    }

    /// Hidden-tab timer throttling (Chrome's "basic" background timer
    /// throttling): while throttled, a timer due at `t` runs at the first
    /// whole second (counted from the time origin) at or after `t`, so a
    /// hidden page's timers wake the engine at most once per second and
    /// all timers due within the same second run together, still in
    /// due-time order. Applies to timers already scheduled; unthrottling
    /// restores their real due times. (Chrome's later "intensive"
    /// once-per-minute stage is not modelled.)
    pub(crate) fn set_throttled(&mut self, throttled: bool) {
        self.throttled = throttled;
    }

    pub(crate) fn is_throttled(&self) -> bool {
        self.throttled
    }

    /// `due` as the loop treats it (see [`EventLoop::set_throttled`]).
    fn effective_due(&self, due: Duration) -> Duration {
        if !self.throttled {
            return due;
        }
        let secs = if due.subsec_nanos() > 0 {
            due.as_secs().saturating_add(1)
        } else {
            due.as_secs()
        };
        Duration::from_secs(secs)
    }

    /// Live timers (scheduled, or running intervals).
    pub(crate) fn timer_count(&self) -> usize {
        self.timers.len()
    }

    #[cfg(test)]
    pub(crate) fn has_scheduled_timers(&self) -> bool {
        !self.timer_order.is_empty()
    }

    // ------------------------------------------------------------------
    // Animation frame callbacks
    // ------------------------------------------------------------------

    /// `requestAnimationFrame` (HTML §8.10): register `payload` for the
    /// next run of the animation frame callbacks. Returns its id (they
    /// start at 1 and increase; after `u32::MAX` they wrap to 1, skipping
    /// ids in use), or 0 when [`MAX_ANIMATION_FRAME_CALLBACKS`] callbacks
    /// are registered.
    pub(crate) fn request_animation_frame(&mut self, payload: C) -> u32 {
        if self.frame_callbacks.len() >= MAX_ANIMATION_FRAME_CALLBACKS {
            return 0;
        }
        let Some(id) = self.allocate_frame_id() else {
            return 0;
        };
        let seq = self.next_frame_seq;
        self.next_frame_seq = self.next_frame_seq.wrapping_add(1);
        self.frame_callbacks.insert(seq, (id, payload));
        self.frame_callback_seqs.insert(id, seq);
        id
    }

    fn allocate_frame_id(&mut self) -> Option<u32> {
        for _ in 0..=MAX_ANIMATION_FRAME_CALLBACKS {
            let id = self.next_frame_id;
            self.next_frame_id = id.checked_add(1).unwrap_or(1);
            if !self.frame_callback_seqs.contains_key(&id) {
                return Some(id);
            }
        }
        None
    }

    /// `cancelAnimationFrame` (HTML §8.10): forget callback `id`. Unknown
    /// ids are ignored.
    pub(crate) fn cancel_animation_frame(&mut self, id: u32) {
        if let Some(seq) = self.frame_callback_seqs.remove(&id) {
            self.frame_callbacks.remove(&seq);
        }
    }

    pub(crate) fn has_animation_frame_callbacks(&self) -> bool {
        !self.frame_callbacks.is_empty()
    }

    /// Start "run the animation frame callbacks" (HTML §8.10): the ids of
    /// the callbacks registered so far, in registration order ("let
    /// callbackHandles be the result of getting the keys of callbacks").
    /// Run each with [`EventLoop::take_animation_frame_callback`]; callbacks
    /// registered from now on wait for the next frame.
    pub(crate) fn begin_animation_frame(&mut self) -> Vec<u32> {
        self.frame_snapshot_end = self.next_frame_seq;
        self.frame_callbacks.values().map(|(id, _)| *id).collect()
    }

    /// The callback for snapshot id `id`, removed from the map ("if handle
    /// exists in callbacks: let callback be callbacks[handle]; remove
    /// callbacks[handle]"). `None` if an earlier callback in the same run
    /// cancelled it, or if `id` was registered after
    /// [`EventLoop::begin_animation_frame`].
    pub(crate) fn take_animation_frame_callback(&mut self, id: u32) -> Option<C> {
        let seq = *self.frame_callback_seqs.get(&id)?;
        if seq >= self.frame_snapshot_end {
            return None;
        }
        self.frame_callback_seqs.remove(&id);
        self.frame_callbacks
            .remove(&seq)
            .map(|(_, payload)| payload)
    }

    pub(crate) fn animation_frame_callback_count(&self) -> usize {
        self.frame_callbacks.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Loop = EventLoop<&'static str, u32>;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Run every timer due at `now` the way the engine will (intervals are
    /// rearmed at `now`); returns their payloads.
    fn run_due(l: &mut Loop, now: Instant) -> Vec<&'static str> {
        let mut ran = Vec::new();
        while let Some(t) = l.take_due_timer(now) {
            ran.push(t.payload);
            if t.repeat {
                l.rearm(t.id, t.payload, now);
            }
        }
        ran
    }

    #[test]
    fn tasks_run_oldest_first_across_sources() {
        let mut l = Loop::new(Instant::now());
        assert!(!l.has_tasks());
        assert!(l.queue_task(TaskSource::Networking, 1));
        assert!(l.queue_task(TaskSource::UserInteraction, 2));
        assert!(l.queue_task(TaskSource::DomManipulation, 3));
        assert!(l.queue_task(TaskSource::Networking, 4));
        assert!(l.queue_task(TaskSource::HistoryTraversal, 5));
        assert!(l.queue_task(TaskSource::Timer, 6));
        assert!(l.queue_task(TaskSource::PostedMessage, 7));
        assert!(l.queue_task(TaskSource::Other, 8));
        assert_eq!(l.task_count(), 8);
        let order: Vec<_> = std::iter::from_fn(|| l.next_task()).collect();
        assert_eq!(order, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(!l.has_tasks());
    }

    #[test]
    fn a_full_task_queue_refuses_new_tasks_but_keeps_room_for_input() {
        let mut l = Loop::new(Instant::now());
        for i in 0..MAX_QUEUED_TASKS {
            assert!(l.queue_task(TaskSource::PostedMessage, i as u32));
        }
        assert!(!l.queue_task(TaskSource::Networking, 0));
        assert!(!l.queue_task(TaskSource::Timer, 0));
        assert!(l.queue_task(TaskSource::UserInteraction, 7));
        assert_eq!(l.task_count(), MAX_QUEUED_TASKS + 1);
        for _ in 1..USER_INTERACTION_RESERVE {
            assert!(l.queue_task(TaskSource::UserInteraction, 7));
        }
        assert!(!l.queue_task(TaskSource::UserInteraction, 7));
        // The oldest tasks were kept.
        assert_eq!(l.next_task(), Some(0));
        assert!(
            !l.queue_task(TaskSource::Other, 1),
            "still above the normal limit"
        );
    }

    #[test]
    fn timer_ids_start_at_one_and_increase() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        assert_eq!(l.add_timer("a", 10, false, 0, t0), 1);
        assert_eq!(l.add_timer("b", 10, false, 0, t0), 2);
        l.clear_timer(2);
        assert_eq!(l.add_timer("c", 10, false, 0, t0), 3);
        assert_eq!(l.timer_count(), 2);
    }

    #[test]
    fn timer_ids_wrap_within_positive_i32_skipping_live_ids() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        assert_eq!(l.add_timer("live", 10, false, 0, t0), 1);
        l.next_timer_id = MAX_TIMER_ID;
        assert_eq!(l.add_timer("max", 10, false, 0, t0), MAX_TIMER_ID);
        assert!(i32::try_from(MAX_TIMER_ID).is_ok());
        // 1 is still live: the next id is 2.
        assert_eq!(l.add_timer("wrapped", 10, false, 0, t0), 2);
    }

    #[test]
    fn timers_fire_in_due_order_with_ties_in_insertion_order() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.add_timer("late", 30, false, 0, t0);
        l.add_timer("tie-1", 10, false, 0, t0);
        l.add_timer("early", 5, false, 0, t0);
        l.add_timer("tie-2", 10, false, 0, t0);
        // Same due time from a later start with a shorter timeout.
        l.add_timer("tie-3", 5, false, 0, t0 + ms(5));
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(5)));
        assert!(l.take_due_timer(t0 + ms(4)).is_none());
        assert_eq!(
            run_due(&mut l, t0 + ms(10)),
            ["early", "tie-1", "tie-2", "tie-3"]
        );
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(30)));
        assert_eq!(run_due(&mut l, t0 + ms(100)), ["late"]);
        assert_eq!(l.next_timer_deadline(), None);
        assert_eq!(l.timer_count(), 0);
    }

    #[test]
    fn negative_timeouts_count_as_zero() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.add_timer("neg", -1000, false, 0, t0);
        l.add_timer("min", i32::MIN, false, 0, t0);
        assert_eq!(l.next_timer_deadline(), Some(t0));
        assert_eq!(run_due(&mut l, t0), ["neg", "min"]);
    }

    #[test]
    fn deep_nesting_clamps_short_timeouts_to_four_ms() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.add_timer("level5", 0, false, 5, t0);
        assert_eq!(l.next_timer_deadline(), Some(t0));
        run_due(&mut l, t0);
        l.add_timer("level6", 0, false, 6, t0);
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(4)));
        run_due(&mut l, t0 + ms(4));
        l.add_timer("level6-long", 10, false, 6, t0);
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(10)));
        // A huge nesting level does not overflow.
        l.clear_timer(3);
        let id = l.add_timer("max", 0, false, u32::MAX, t0);
        let Some(due) = l.take_due_timer(t0 + ms(4)) else {
            panic!("timer not due");
        };
        assert_eq!((due.id, due.nesting_level), (id, u32::MAX));
    }

    #[test]
    fn due_timers_report_the_task_nesting_level() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.add_timer("outer", 0, false, 0, t0);
        let Some(outer) = l.take_due_timer(t0) else {
            panic!("not due");
        };
        assert_eq!(outer.nesting_level, 1);
        // A chain of setTimeout(0) from timer callbacks reaches the clamp
        // on the 6th level.
        let mut level = outer.nesting_level;
        let mut now = t0;
        let mut gaps = Vec::new();
        for _ in 0..7 {
            l.add_timer("chained", 0, false, level, now);
            let Some(deadline) = l.next_timer_deadline() else {
                panic!("no deadline");
            };
            gaps.push(deadline.saturating_duration_since(now));
            now = deadline;
            let Some(t) = l.take_due_timer(now) else {
                panic!("not due");
            };
            level = t.nesting_level;
        }
        assert_eq!(gaps, [ms(0), ms(0), ms(0), ms(0), ms(0), ms(4), ms(4)]);
    }

    #[test]
    fn intervals_rearm_with_increasing_nesting() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        let id = l.add_timer("tick", 0, true, 0, t0);
        let mut now = t0;
        let mut levels = Vec::new();
        let mut gaps = Vec::new();
        for _ in 0..8 {
            let Some(t) = l.take_due_timer(now) else {
                panic!("interval not due");
            };
            assert_eq!((t.id, t.repeat), (id, true));
            levels.push(t.nesting_level);
            assert!(l.rearm(t.id, t.payload, now));
            let Some(next) = l.next_timer_deadline() else {
                panic!("interval not rearmed");
            };
            gaps.push(next.saturating_duration_since(now));
            now = next;
        }
        assert_eq!(levels, [1, 2, 3, 4, 5, 6, 7, 8]);
        // Rearmed at levels 1..=8: clamped once the level exceeds 5.
        assert_eq!(
            gaps,
            [ms(0), ms(0), ms(0), ms(0), ms(0), ms(4), ms(4), ms(4)]
        );
        assert_eq!(l.timer_count(), 1);
    }

    #[test]
    fn interval_period_is_measured_from_the_rearm_time() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.add_timer("tick", 100, true, 0, t0);
        let Some(t) = l.take_due_timer(t0 + ms(130)) else {
            panic!("not due");
        };
        assert!(l.rearm(t.id, t.payload, t0 + ms(150)));
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(250)));
    }

    #[test]
    fn clearing_an_interval_during_its_callback_stops_it() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        let id = l.add_timer("tick", 10, true, 0, t0);
        let Some(t) = l.take_due_timer(t0 + ms(10)) else {
            panic!("not due");
        };
        assert_eq!(l.timer_count(), 1, "a running interval stays live");
        l.clear_timer(id);
        assert!(!l.rearm(t.id, t.payload, t0 + ms(10)));
        assert_eq!(l.timer_count(), 0);
        assert_eq!(l.next_timer_deadline(), None);
    }

    #[test]
    fn rearm_only_applies_to_running_intervals() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        let once = l.add_timer("once", 0, false, 0, t0);
        let Some(t) = l.take_due_timer(t0) else {
            panic!("not due");
        };
        assert!(!l.rearm(t.id, t.payload, t0));
        assert_eq!(l.timer_count(), 0);
        // A scheduled (not running) interval is left alone.
        let interval = l.add_timer("interval", 50, true, 0, t0);
        assert_ne!(interval, once);
        assert!(!l.rearm(interval, "intruder", t0));
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(50)));
        assert!(!l.rearm(0, "nothing", t0));
    }

    #[test]
    fn clearing_scheduled_and_unknown_timers() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        let a = l.add_timer("a", 10, false, 0, t0);
        l.add_timer("b", 20, false, 0, t0);
        l.clear_timer(a);
        l.clear_timer(a);
        l.clear_timer(0);
        l.clear_timer(u32::MAX);
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(20)));
        assert_eq!(run_due(&mut l, t0 + ms(30)), ["b"]);
    }

    #[test]
    fn clearing_a_one_shot_timer_from_its_own_callback_is_harmless() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        let id = l.add_timer("once", 0, false, 0, t0);
        let Some(t) = l.take_due_timer(t0) else {
            panic!("not due");
        };
        l.clear_timer(id);
        assert_eq!(t.payload, "once");
        assert_eq!(l.timer_count(), 0);
    }

    #[test]
    fn huge_timeouts_do_not_overflow() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.add_timer("max", i32::MAX, true, u32::MAX, t0);
        let expected = t0 + ms(i32::MAX as u64);
        assert_eq!(l.next_timer_deadline(), Some(expected));
        assert!(l.take_due_timer(expected - ms(1)).is_none());
        let Some(t) = l.take_due_timer(expected) else {
            panic!("not due");
        };
        assert!(l.rearm(t.id, t.payload, expected));
        assert_eq!(
            l.next_timer_deadline(),
            Some(expected + ms(i32::MAX as u64))
        );
        // Throttled alignment of a huge due time is fine too.
        l.set_throttled(true);
        assert!(l.next_timer_deadline().is_some());
        // Instants before the time origin count as the origin.
        let mut later = Loop::new(t0 + ms(1000));
        later.add_timer("early", 5, false, 0, t0);
        assert_eq!(later.next_timer_deadline(), Some(t0 + ms(1005)));
    }

    #[test]
    fn throttling_aligns_timers_to_whole_seconds() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.add_timer("a", 100, false, 0, t0);
        l.add_timer("b", 900, false, 0, t0);
        l.add_timer("c", 1000, false, 0, t0);
        l.add_timer("d", 1001, false, 0, t0);
        l.set_throttled(true);
        assert!(l.is_throttled());
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(1000)));
        assert!(l.take_due_timer(t0 + ms(999)).is_none());
        // Everything due within the first second runs together, in order.
        assert_eq!(run_due(&mut l, t0 + ms(1000)), ["a", "b", "c"]);
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(2000)));
        // Unthrottling restores the real due time.
        l.set_throttled(false);
        assert_eq!(l.next_timer_deadline(), Some(t0 + ms(1001)));
        assert_eq!(run_due(&mut l, t0 + ms(1001)), ["d"]);
    }

    #[test]
    fn throttled_intervals_run_at_most_once_per_second() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        l.set_throttled(true);
        l.add_timer("fast", 10, true, 0, t0);
        let mut runs = Vec::new();
        let mut now = t0;
        while now < t0 + ms(5000) {
            let Some(deadline) = l.next_timer_deadline() else {
                panic!("interval lost");
            };
            now = deadline;
            if !run_due(&mut l, now).is_empty() {
                runs.push(now.saturating_duration_since(t0));
            }
        }
        assert_eq!(
            runs,
            [ms(1000), ms(2000), ms(3000), ms(4000), ms(5000)],
            "one run per whole second"
        );
    }

    #[test]
    fn the_number_of_timers_is_bounded() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        for _ in 0..MAX_TIMERS {
            assert_ne!(l.add_timer("t", 1000, false, 0, t0), 0);
        }
        assert_eq!(l.add_timer("one too many", 0, false, 0, t0), 0);
        assert_eq!(l.timer_count(), MAX_TIMERS);
        l.clear_timer(1);
        assert_ne!(l.add_timer("room again", 0, false, 0, t0), 0);
        // Running intervals count as live.
        let mut l = Loop::new(t0);
        l.add_timer("interval", 0, true, 0, t0);
        let Some(t) = l.take_due_timer(t0) else {
            panic!("not due");
        };
        for _ in 1..MAX_TIMERS {
            assert_ne!(l.add_timer("t", 1000, false, 0, t0), 0);
        }
        assert_eq!(l.add_timer("full", 0, false, 0, t0), 0);
        assert!(l.rearm(t.id, t.payload, t0));
    }

    #[test]
    fn set_and_clear_in_a_loop_leaves_nothing_behind() {
        let t0 = Instant::now();
        let mut l = Loop::new(t0);
        for _ in 0..10_000 {
            let id = l.add_timer("x", i32::MAX, false, 0, t0);
            l.clear_timer(id);
        }
        assert_eq!(l.timer_count(), 0);
        assert!(l.timer_order.is_empty());
        assert!(!l.has_scheduled_timers());
    }

    #[test]
    fn animation_frame_ids_start_at_one_and_increase() {
        let mut l = Loop::new(Instant::now());
        assert!(!l.has_animation_frame_callbacks());
        assert_eq!(l.request_animation_frame("a"), 1);
        assert_eq!(l.request_animation_frame("b"), 2);
        l.cancel_animation_frame(2);
        assert_eq!(l.request_animation_frame("c"), 3);
        assert!(l.has_animation_frame_callbacks());
        assert_eq!(l.animation_frame_callback_count(), 2);
    }

    #[test]
    fn animation_frame_ids_wrap_skipping_live_ids() {
        let mut l = Loop::new(Instant::now());
        assert_eq!(l.request_animation_frame("live"), 1);
        l.next_frame_id = u32::MAX;
        assert_eq!(l.request_animation_frame("max"), u32::MAX);
        assert_eq!(l.request_animation_frame("wrapped"), 2);
        let ids = l.begin_animation_frame();
        assert_eq!(ids, [1, u32::MAX, 2], "registration order, not id order");
    }

    #[test]
    fn animation_frame_runs_take_a_snapshot() {
        let mut l = Loop::new(Instant::now());
        let a = l.request_animation_frame("a");
        let b = l.request_animation_frame("b");
        let c = l.request_animation_frame("c");
        let ids = l.begin_animation_frame();
        assert_eq!(ids, [a, b, c]);
        let mut ran = Vec::new();
        let mut later = Vec::new();
        for id in ids {
            let Some(callback) = l.take_animation_frame_callback(id) else {
                continue;
            };
            ran.push(callback);
            if callback == "a" {
                // `a` cancels `b` and registers a callback for next frame.
                l.cancel_animation_frame(b);
                let d = l.request_animation_frame("d");
                later.push(d);
                // Not runnable in this frame even if asked for.
                assert_eq!(l.take_animation_frame_callback(d), None);
            }
        }
        assert_eq!(ran, ["a", "c"]);
        assert_eq!(l.animation_frame_callback_count(), 1);
        // Next frame: only `d`.
        let ids = l.begin_animation_frame();
        assert_eq!(ids, later);
        let ran: Vec<_> = ids
            .into_iter()
            .filter_map(|id| l.take_animation_frame_callback(id))
            .collect();
        assert_eq!(ran, ["d"]);
        assert!(!l.has_animation_frame_callbacks());
    }

    #[test]
    fn animation_frame_callbacks_run_once_and_cancel_ignores_unknown_ids() {
        let mut l = Loop::new(Instant::now());
        let a = l.request_animation_frame("a");
        // Before a run starts nothing can be taken.
        assert_eq!(l.take_animation_frame_callback(a), None);
        l.cancel_animation_frame(0);
        l.cancel_animation_frame(999);
        let ids = l.begin_animation_frame();
        assert_eq!(l.take_animation_frame_callback(a), Some("a"));
        assert_eq!(l.take_animation_frame_callback(a), None);
        assert_eq!(ids, [a]);
        assert!(l.begin_animation_frame().is_empty());
    }

    #[test]
    fn the_number_of_animation_frame_callbacks_is_bounded() {
        let mut l = Loop::new(Instant::now());
        for _ in 0..MAX_ANIMATION_FRAME_CALLBACKS {
            assert_ne!(l.request_animation_frame("f"), 0);
        }
        assert_eq!(l.request_animation_frame("one too many"), 0);
        l.cancel_animation_frame(1);
        assert_ne!(l.request_animation_frame("room again"), 0);
    }

    #[test]
    fn timestamps_are_coarsened_milliseconds_since_the_origin() {
        let t0 = Instant::now();
        let l = Loop::new(t0);
        assert_eq!(l.time_origin(), t0);
        assert_eq!(l.now_ms(t0), 0.0);
        let micros = |n: u64| Duration::from_micros(n);
        assert!((l.now_ms(t0 + micros(1_234_567)) - 1234.5).abs() < 1e-9);
        assert!((l.now_ms(t0 + micros(99)) - 0.0).abs() < 1e-12);
        assert!((l.now_ms(t0 + micros(100)) - 0.1).abs() < 1e-12);
        assert!((l.now_ms(t0 + ms(16)) - 16.0).abs() < 1e-9);
        // Before the origin: 0, never negative or NaN.
        let later = Loop::new(t0 + ms(5));
        assert_eq!(later.now_ms(t0), 0.0);
        let far = l.now_ms(t0 + Duration::from_secs(10 * 365 * 24 * 3600));
        assert!(far.is_finite() && far > 0.0);
    }
}
