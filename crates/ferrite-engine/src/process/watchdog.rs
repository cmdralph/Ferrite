//! One thread for every renderer process of the browser: it pings them,
//! measures their memory, ends the ones that must go, runs the grace
//! periods of the ones that are closing and reaps the ones that ended.
//!
//! - **Pings.** A visible tab is pinged every `ping_interval`; a hidden one
//!   only while a command waits for it ([`Watched::wants_ping`]). The answer
//!   comes through the engine's own message channel, so it proves that the
//!   event loop turns. One ping is out at a time. No answer for
//!   `unresponsive_after`: [`Watched::set_unresponsive`] (the UI offers to
//!   wait or to close the page); an answer after that undoes it.
//! - **Memory.** One question for all renderers ([`MemorySampler`]: what a
//!   process uses, swapped and compressed memory included where the system
//!   says so, see `memory.rs`), every
//!   `memory_interval`, or every second while a ping is unanswered (a page
//!   that fills memory stops answering). Above `memory_bytes` the renderer
//!   is ended: a brake, not a wall, as a page can overshoot between two
//!   samples.
//! - **Input that nobody takes.** A renderer whose pipe takes less than
//!   [`MIN_WRITE_RATE`] bytes per second (measured over `write_stall`, while
//!   something waits to be written) is ended: it is bytes over time, so a
//!   renderer that reads one small message now and then does not count as
//!   reading.
//! - **Processes that ended.** A child that has ended is noticed by asking the
//!   process (`try_wait`), not only by its pipe closing: a pipe that another
//!   process holds open never reports it. The connection is closed
//!   [`DRAIN`] after the process was seen to have ended (the reader gets that
//!   long to read what is already in the pipe).
//! - **Jobs and reaping.** [`Watchdog::later`] runs something after a pause
//!   (the grace period of a tab that is closing, the time keepalive fetches
//!   may outlive their renderer); [`Watchdog::reap`] polls until a child has
//!   been collected, so that nothing is left a zombie, and never on the UI
//!   thread.
//!
//! **Time is awake time.** A laptop that sleeps for an hour must not find
//! every renderer unresponsive when it wakes. The watchdog keeps its own
//! clock ([`AwakeClock`]), which advances by what it measured between two
//! rounds but by no more than [`MAX_STEP`], so a pause of any kind (sleep, a
//! stopped process, a debugger) counts as one short step. Every decision is
//! a function of that clock, which is what makes [`Core::step`] testable
//! with times made up.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::memory::{MemorySampler, SystemSampler};

/// The most the awake clock advances in one round, however long the round
/// took on the wall clock.
pub(crate) const MAX_STEP: Duration = Duration::from_secs(1);
/// The longest the thread sleeps between two rounds.
const MAX_TICK: Duration = Duration::from_millis(250);
/// How often a child that has ended is checked for being collected.
const REAP_TICK: Duration = Duration::from_millis(20);
/// How long a reader gets to read what a process that ended left in its pipe,
/// before the watchdog closes the connection.
pub(crate) const DRAIN: Duration = Duration::from_millis(250);
/// The least a renderer must take of what waits for it, in bytes per second,
/// to count as reading: an honest one takes megabytes.
pub(crate) const MIN_WRITE_RATE: u64 = 16 << 10;
/// Why a renderer that used too much memory is ended.
pub(crate) const MEMORY_REASON: &str = "This page used too much memory.";
/// Why a renderer that does not read is ended.
pub(crate) const STALL_REASON: &str = "The page stopped reading what the browser sent it.";

/// The time the watchdog was awake. See the module docs.
#[derive(Debug)]
pub(crate) struct AwakeClock {
    last: Instant,
    awake: Duration,
}

impl AwakeClock {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            last: now,
            awake: Duration::ZERO,
        }
    }

    /// The awake time at `now`, which is the wall clock's reading.
    pub(crate) fn advance(&mut self, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.last);
        self.last = self.last.max(now);
        self.awake += elapsed.min(MAX_STEP);
        self.awake
    }
}

/// What the watchdog needs to know of a renderer, and may do to it.
pub(crate) trait Watched: Send + Sync {
    /// The operating system's id of the process, once it runs.
    fn pid(&self) -> Option<u32>;
    /// The renderer has ended: forget it.
    fn is_over(&self) -> bool;
    /// Whether to ping: the tab is visible, or a command waits for it.
    fn wants_ping(&self) -> bool;
    /// Queue ping `n` (the first is 1, then 2, ...); false if it is over.
    fn ping(&self, n: u64) -> bool;
    /// The number of the last ping answered.
    fn answered(&self) -> u64;
    /// The tab stopped answering, or answers again.
    fn set_unresponsive(&self, unresponsive: bool);
    /// How many bytes the pipe has taken so far, and whether the writer has
    /// anything to write or is in the middle of a write.
    fn write_progress(&self) -> (u64, bool);
    /// End the renderer; `reason` is what the UI shows.
    fn kill(&self, reason: &str);
    /// Whether the process has ended (asked of the system, not of the pipe,
    /// which another process may hold open).
    fn process_ended(&self) -> bool;
    /// The process ended and its connection did not close: close it.
    fn abandon(&self);
}

/// What a renderer is held to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rules {
    pub ping_interval: Duration,
    pub unresponsive_after: Duration,
    pub memory_bytes: u64,
    pub memory_interval: Duration,
    pub write_stall: Duration,
}

struct Entry {
    target: Arc<dyn Watched>,
    rules: Rules,
    /// Number of the last ping sent.
    sent: u64,
    /// The ping that is out: its number and when it was sent.
    outstanding: Option<(u64, Duration)>,
    /// Earliest time of the next ping.
    next_ping: Duration,
    unresponsive: bool,
    /// Bytes written at `write_since`.
    write_epoch: u64,
    write_since: Duration,
    killed: bool,
    /// When the process was first seen to have ended.
    ended_at: Option<Duration>,
}

struct Job {
    due: Duration,
    run: Box<dyn FnOnce() + Send>,
}

enum Command {
    Add(Arc<dyn Watched>, Rules),
    Later(Duration, Box<dyn FnOnce() + Send>),
    Reap(Box<dyn FnMut() -> bool + Send>),
}

/// The watchdog's state; [`Core::step`] is one round.
pub(crate) struct Core {
    sampler: Arc<dyn MemorySampler>,
    clock: AwakeClock,
    entries: Vec<Entry>,
    jobs: Vec<Job>,
    reapers: Vec<Box<dyn FnMut() -> bool + Send>>,
    next_sample: Duration,
    sampler_failed: bool,
}

impl Core {
    pub(crate) fn new(sampler: Arc<dyn MemorySampler>, now: Instant) -> Self {
        Self {
            sampler,
            clock: AwakeClock::new(now),
            entries: Vec::new(),
            jobs: Vec::new(),
            reapers: Vec::new(),
            next_sample: Duration::ZERO,
            sampler_failed: false,
        }
    }

    fn command(&mut self, command: Command, now: Instant) {
        let awake = self.clock.advance(now);
        match command {
            Command::Add(target, rules) => self.entries.push(Entry {
                target,
                rules,
                sent: 0,
                outstanding: None,
                next_ping: awake + rules.ping_interval,
                unresponsive: false,
                write_epoch: 0,
                write_since: awake,
                killed: false,
                ended_at: None,
            }),
            Command::Later(after, run) => self.jobs.push(Job {
                due: awake + after,
                run,
            }),
            Command::Reap(poll) => self.reapers.push(poll),
        }
    }

    /// One round, at the wall clock's `now`.
    pub(crate) fn step(&mut self, now: Instant) {
        let awake = self.clock.advance(now);
        self.entries.retain(|e| !e.target.is_over());
        for entry in &mut self.entries {
            Self::watch(entry, awake);
        }
        // A page that stopped answering is looked at every second, not
        // at the pace that was set before it stopped.
        if self.entries.iter().any(|e| e.outstanding.is_some()) {
            self.next_sample = self.next_sample.min(awake + Duration::from_secs(1));
        }
        self.sample(awake);
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.jobs)
            .into_iter()
            .partition(|job| job.due <= awake);
        self.jobs = later;
        for job in due {
            (job.run)();
        }
        self.reapers.retain_mut(|poll| !poll());
    }

    fn watch(entry: &mut Entry, awake: Duration) {
        let target = &entry.target;
        // Before anything else: a process that ended is not pinged or
        // measured, and its connection is closed even when its pipe is not.
        match entry.ended_at {
            Some(at) => {
                if awake.saturating_sub(at) >= DRAIN {
                    target.abandon();
                }
                return;
            }
            None if target.process_ended() => {
                entry.ended_at = Some(awake);
                return;
            }
            None => {}
        }
        if entry.killed {
            return;
        }
        if let Some((n, _)) = entry.outstanding
            && target.answered() >= n
        {
            entry.outstanding = None;
            if entry.unresponsive {
                entry.unresponsive = false;
                target.set_unresponsive(false);
            }
        }
        if entry.outstanding.is_none() && awake >= entry.next_ping && target.wants_ping() {
            entry.sent += 1;
            if target.ping(entry.sent) {
                entry.outstanding = Some((entry.sent, awake));
                entry.next_ping = awake + entry.rules.ping_interval;
            }
        }
        if let Some((_, sent_at)) = entry.outstanding
            && !entry.unresponsive
            && awake.saturating_sub(sent_at) >= entry.rules.unresponsive_after
        {
            entry.unresponsive = true;
            target.set_unresponsive(true);
        }
        let (bytes, busy) = target.write_progress();
        if !busy {
            entry.write_epoch = bytes;
            entry.write_since = awake;
        } else if awake.saturating_sub(entry.write_since) >= entry.rules.write_stall {
            // Over a whole `write_stall`, something waited all the time:
            // did the pipe take enough?
            let needed = (MIN_WRITE_RATE as f64 * entry.rules.write_stall.as_secs_f64()) as u64;
            if bytes.saturating_sub(entry.write_epoch) < needed {
                entry.killed = true;
                target.kill(STALL_REASON);
            } else {
                entry.write_epoch = bytes;
                entry.write_since = awake;
            }
        }
    }

    fn sample(&mut self, awake: Duration) {
        if awake < self.next_sample || self.entries.is_empty() {
            return;
        }
        let busy = self.entries.iter().any(|e| e.outstanding.is_some());
        let interval = self
            .entries
            .iter()
            .map(|e| e.rules.memory_interval)
            .min()
            .unwrap_or(Duration::from_secs(5));
        let interval = if busy {
            interval.min(Duration::from_secs(1))
        } else {
            interval
        };
        self.next_sample = awake + interval;
        let pids: Vec<u32> = self
            .entries
            .iter()
            .filter(|e| !e.killed)
            .filter_map(|e| e.target.pid())
            .collect();
        if pids.is_empty() {
            return;
        }
        let sizes = match self.sampler.resident(&pids) {
            Ok(sizes) => sizes,
            Err(error) => {
                if !std::mem::replace(&mut self.sampler_failed, true) {
                    tracing::warn!("cannot measure the memory of page processes: {error}");
                }
                return;
            }
        };
        for entry in &mut self.entries {
            let used = entry.target.pid().and_then(|pid| sizes.get(&pid));
            if !entry.killed && used.is_some_and(|used| *used > entry.rules.memory_bytes) {
                entry.killed = true;
                entry.target.kill(MEMORY_REASON);
            }
        }
    }

    /// How long until something may need doing.
    pub(crate) fn next_wake(&self) -> Duration {
        let awake = self.clock.awake;
        let until = |at: Duration| at.saturating_sub(awake);
        let mut wake = if self.entries.is_empty() && self.jobs.is_empty() {
            // Nothing to watch: a command wakes the thread.
            Duration::from_secs(3600)
        } else {
            MAX_TICK
        };
        if !self.reapers.is_empty() {
            wake = wake.min(REAP_TICK);
        }
        for job in &self.jobs {
            wake = wake.min(until(job.due));
        }
        for entry in &self.entries {
            if let Some(at) = entry.ended_at {
                wake = wake.min(until(at + DRAIN));
                continue;
            }
            match entry.outstanding {
                Some((_, sent)) if !entry.unresponsive => {
                    wake = wake.min(until(sent + entry.rules.unresponsive_after));
                }
                Some(_) => {}
                // A tab that is not pinged (hidden, nothing waits for it)
                // has a ping "due" for as long as it stays hidden: waking
                // for that would be a busy loop. It is looked at on every
                // tick, so a ping goes out soon after it is wanted.
                None if entry.killed || !entry.target.wants_ping() => {}
                None => wake = wake.min(until(entry.next_ping)),
            }
        }
        if !self.entries.is_empty() {
            wake = wake.min(until(self.next_sample));
        }
        wake.max(Duration::from_millis(1))
    }
}

/// Handle on the watchdog thread.
pub(crate) struct Watchdog {
    commands: Mutex<Sender<Command>>,
}

impl Watchdog {
    /// A watchdog of its own (tests); it ends when the last handle goes.
    pub(crate) fn new(sampler: Arc<dyn MemorySampler>) -> Arc<Self> {
        let (tx, rx) = channel();
        let core = Core::new(sampler, Instant::now());
        // A browser that cannot start a thread has no use for a renderer.
        let started = std::thread::Builder::new()
            .name("ferrite-watchdog".into())
            .spawn(move || run(core, rx));
        if let Err(error) = started {
            tracing::error!("cannot start the watchdog thread: {error}");
        }
        Arc::new(Self {
            commands: Mutex::new(tx),
        })
    }

    /// The browser's watchdog, started the first time it is asked for.
    pub(crate) fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<Watchdog>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| Self::new(Arc::new(SystemSampler::default()))))
    }

    fn send(&self, command: Command) {
        let _ = self
            .commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(command);
    }

    /// Watch a renderer until it is over.
    pub(crate) fn watch(&self, target: Arc<dyn Watched>, rules: Rules) {
        self.send(Command::Add(target, rules));
    }

    /// Run `job` on the watchdog thread after `after`.
    pub(crate) fn later(&self, after: Duration, job: impl FnOnce() + Send + 'static) {
        self.send(Command::Later(after, Box::new(job)));
    }

    /// Call `poll` every few milliseconds until it says true (the child is
    /// collected).
    pub(crate) fn reap(&self, poll: impl FnMut() -> bool + Send + 'static) {
        self.send(Command::Reap(Box::new(poll)));
    }
}

fn run(mut core: Core, commands: Receiver<Command>) {
    loop {
        match commands.recv_timeout(core.next_wake()) {
            Ok(command) => {
                core.command(command, Instant::now());
                while let Ok(command) = commands.try_recv() {
                    core.command(command, Instant::now());
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        core.step(Instant::now());
    }
    // The last handle is gone: finish what is left to collect.
    while !core.reapers.is_empty() {
        core.reapers.retain_mut(|poll| !poll());
        std::thread::sleep(REAP_TICK);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    use super::*;

    #[derive(Default)]
    struct Fake {
        pid: AtomicU32,
        over: AtomicBool,
        wants: AtomicBool,
        answered: AtomicU64,
        pings: Mutex<Vec<u64>>,
        unresponsive: Mutex<Vec<bool>>,
        epoch: AtomicU64,
        busy: AtomicBool,
        killed: Mutex<Vec<String>>,
        ended: AtomicBool,
        abandoned: AtomicU64,
    }

    impl Fake {
        fn visible(pid: u32) -> Arc<Self> {
            let fake = Arc::new(Self::default());
            fake.pid.store(pid, Ordering::SeqCst);
            fake.wants.store(true, Ordering::SeqCst);
            fake
        }

        fn pings(&self) -> Vec<u64> {
            self.pings.lock().unwrap().clone()
        }

        fn flags(&self) -> Vec<bool> {
            self.unresponsive.lock().unwrap().clone()
        }

        fn killed(&self) -> Vec<String> {
            self.killed.lock().unwrap().clone()
        }
    }

    impl Watched for Fake {
        fn pid(&self) -> Option<u32> {
            Some(self.pid.load(Ordering::SeqCst))
        }
        fn is_over(&self) -> bool {
            self.over.load(Ordering::SeqCst)
        }
        fn wants_ping(&self) -> bool {
            self.wants.load(Ordering::SeqCst)
        }
        fn ping(&self, n: u64) -> bool {
            self.pings.lock().unwrap().push(n);
            true
        }
        fn answered(&self) -> u64 {
            self.answered.load(Ordering::SeqCst)
        }
        fn set_unresponsive(&self, unresponsive: bool) {
            self.unresponsive.lock().unwrap().push(unresponsive);
        }
        fn write_progress(&self) -> (u64, bool) {
            (
                self.epoch.load(Ordering::SeqCst),
                self.busy.load(Ordering::SeqCst),
            )
        }
        fn kill(&self, reason: &str) {
            self.killed.lock().unwrap().push(reason.to_string());
        }
        fn process_ended(&self) -> bool {
            self.ended.load(Ordering::SeqCst)
        }
        fn abandon(&self) {
            self.abandoned.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct FakeSampler {
        sizes: Mutex<HashMap<u32, u64>>,
        calls: AtomicU64,
        fail: AtomicBool,
    }

    impl MemorySampler for FakeSampler {
        fn resident(&self, pids: &[u32]) -> io::Result<HashMap<u32, u64>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no ps"));
            }
            let sizes = self.sizes.lock().unwrap();
            Ok(pids
                .iter()
                .filter_map(|p| sizes.get(p).map(|s| (*p, *s)))
                .collect())
        }
    }

    const RULES: Rules = Rules {
        ping_interval: Duration::from_secs(2),
        unresponsive_after: Duration::from_secs(10),
        memory_bytes: 1000,
        memory_interval: Duration::from_secs(5),
        write_stall: Duration::from_secs(30),
    };

    struct Rig {
        core: Core,
        base: Instant,
        at: Duration,
        sampler: Arc<FakeSampler>,
    }

    impl Rig {
        fn new() -> Self {
            let sampler = Arc::new(FakeSampler::default());
            let base = Instant::now();
            Self {
                core: Core::new(sampler.clone(), base),
                base,
                at: Duration::ZERO,
                sampler,
            }
        }

        fn add(&mut self, fake: &Arc<Fake>) {
            let now = self.base + self.at;
            self.core
                .command(Command::Add(fake.clone() as Arc<dyn Watched>, RULES), now);
        }

        /// Time passes, a second at a time, as the thread's rounds do.
        fn run(&mut self, seconds: u64) {
            for _ in 0..seconds {
                self.at += Duration::from_secs(1);
                self.core.step(self.base + self.at);
            }
        }
    }

    #[test]
    fn a_visible_tab_is_pinged_every_interval_and_one_ping_is_out_at_a_time() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        rig.run(2);
        assert_eq!(fake.pings(), [1]);
        rig.run(10);
        assert_eq!(fake.pings(), [1], "no second ping while one is out");
        fake.answered.store(1, Ordering::SeqCst);
        rig.run(3);
        assert_eq!(fake.pings(), [1, 2]);
    }

    #[test]
    fn no_answer_for_ten_seconds_is_unresponsive_and_an_answer_undoes_it() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        rig.run(11);
        assert!(fake.flags().is_empty(), "ping at 2 s, 9 s since: not yet");
        rig.run(1);
        assert_eq!(fake.flags(), [true]);
        rig.run(20);
        assert_eq!(fake.flags(), [true], "said once");
        fake.answered.store(1, Ordering::SeqCst);
        rig.run(1);
        assert_eq!(fake.flags(), [true, false]);
        rig.run(5);
        assert_eq!(fake.flags(), [true, false], "and pinged again as before");
        assert_eq!(fake.pings(), [1, 2]);
    }

    #[test]
    fn a_hidden_tab_is_pinged_only_while_a_command_waits() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        fake.wants.store(false, Ordering::SeqCst);
        rig.add(&fake);
        rig.run(60);
        assert!(fake.pings().is_empty());
        fake.wants.store(true, Ordering::SeqCst);
        rig.run(1);
        assert_eq!(fake.pings(), [1]);
    }

    #[test]
    fn waking_from_sleep_is_not_a_hang_and_not_a_memory_check_either() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        rig.run(2);
        assert_eq!(fake.pings(), [1]);
        // The machine sleeps for an hour with the ping out.
        rig.at += Duration::from_secs(3600);
        rig.core.step(rig.base + rig.at);
        assert!(fake.flags().is_empty(), "an hour asleep is one short step");
        // It really does not answer afterwards: ten more seconds count.
        rig.run(8);
        assert!(fake.flags().is_empty());
        rig.run(2);
        assert_eq!(fake.flags(), [true]);
    }

    #[test]
    fn the_awake_clock_advances_by_at_most_a_step() {
        let base = Instant::now();
        let mut clock = AwakeClock::new(base);
        assert_eq!(
            clock.advance(base + Duration::from_millis(300)),
            Duration::from_millis(300)
        );
        assert_eq!(
            clock.advance(base + Duration::from_secs(100_000)),
            Duration::from_millis(300) + MAX_STEP
        );
        // The clock never runs backwards.
        assert_eq!(clock.advance(base), Duration::from_millis(300) + MAX_STEP);
    }

    #[test]
    fn memory_over_the_limit_ends_the_renderer_and_the_others_live() {
        let mut rig = Rig::new();
        let big = Fake::visible(10);
        let small = Fake::visible(11);
        // Nothing is pinged: the interval stays the quiet one.
        big.wants.store(false, Ordering::SeqCst);
        small.wants.store(false, Ordering::SeqCst);
        rig.add(&big);
        rig.add(&small);
        rig.sampler.sizes.lock().unwrap().insert(10, 1001);
        rig.sampler.sizes.lock().unwrap().insert(11, 999);
        rig.run(1);
        assert_eq!(big.killed(), [MEMORY_REASON]);
        assert!(small.killed().is_empty());
        rig.run(30);
        assert_eq!(big.killed().len(), 1, "once");
        assert_eq!(
            rig.sampler.calls.load(Ordering::SeqCst),
            1 + 30 / 5,
            "one question for both, every five seconds"
        );
    }

    #[test]
    fn memory_is_sampled_every_second_while_a_ping_is_unanswered() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        rig.run(1);
        let before = rig.sampler.calls.load(Ordering::SeqCst);
        // The ping goes out at 2 s and is not answered.
        rig.run(10);
        let during = rig.sampler.calls.load(Ordering::SeqCst) - before;
        assert!(during >= 8, "{during}");
    }

    #[test]
    fn a_missing_tool_is_logged_once_and_the_watchdog_goes_on() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        rig.sampler.fail.store(true, Ordering::SeqCst);
        rig.run(20);
        assert!(rig.core.sampler_failed);
        assert!(fake.killed().is_empty());
        assert!(rig.sampler.calls.load(Ordering::SeqCst) >= 3);
        // It keeps trying, and works again when the tool does.
        rig.sampler.fail.store(false, Ordering::SeqCst);
        rig.sampler.sizes.lock().unwrap().insert(1, 5000);
        rig.run(6);
        assert_eq!(fake.killed(), [MEMORY_REASON]);
    }

    #[test]
    fn a_renderer_that_does_not_read_is_ended_after_the_stall() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        fake.busy.store(true, Ordering::SeqCst);
        rig.run(29);
        assert!(fake.killed().is_empty());
        rig.run(2);
        assert_eq!(fake.killed(), [STALL_REASON]);
    }

    #[test]
    fn progress_in_the_writes_resets_the_stall() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        fake.busy.store(true, Ordering::SeqCst);
        for _ in 0..100 {
            // A renderer that reads a megabyte every few seconds is slow,
            // not stalled.
            fake.epoch.fetch_add(1 << 20, Ordering::SeqCst);
            rig.run(5);
        }
        assert!(fake.killed().is_empty());
        // Idle writers are never stalled.
        fake.busy.store(false, Ordering::SeqCst);
        rig.run(300);
        assert!(fake.killed().is_empty());
    }

    #[test]
    fn a_renderer_that_reads_a_message_now_and_then_is_still_stalled() {
        // The write stall is bytes over time: a small message taken every
        // few seconds must not keep a full pipe alive for ever.
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        fake.busy.store(true, Ordering::SeqCst);
        for _ in 0..8 {
            fake.epoch.fetch_add(200, Ordering::SeqCst);
            rig.run(5);
        }
        assert_eq!(fake.killed(), [STALL_REASON]);
    }

    #[test]
    fn a_process_that_ended_with_its_pipe_open_is_abandoned_after_the_drain() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        rig.run(3);
        fake.ended.store(true, Ordering::SeqCst);
        // Seen on the next round; the reader gets the drain to read what is
        // in the pipe before the connection is closed.
        rig.run(1);
        assert_eq!(fake.abandoned.load(Ordering::SeqCst), 0);
        let seen = rig.base + rig.at;
        rig.core.step(seen + DRAIN / 2);
        assert_eq!(fake.abandoned.load(Ordering::SeqCst), 0);
        rig.core.step(seen + DRAIN + Duration::from_millis(10));
        assert!(fake.abandoned.load(Ordering::SeqCst) >= 1);
        rig.at += Duration::from_secs(1);
        // It is not pinged any more.
        let pings = fake.pings().len();
        rig.run(20);
        assert_eq!(fake.pings().len(), pings);
    }

    #[test]
    fn a_process_that_ended_is_not_abandoned_when_its_connection_closed_first() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        fake.ended.store(true, Ordering::SeqCst);
        rig.run(1);
        fake.over.store(true, Ordering::SeqCst);
        rig.run(5);
        assert_eq!(fake.abandoned.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_renderer_that_is_over_is_forgotten() {
        let mut rig = Rig::new();
        let fake = Fake::visible(1);
        rig.add(&fake);
        fake.over.store(true, Ordering::SeqCst);
        rig.run(1);
        assert!(rig.core.entries.is_empty());
        rig.run(20);
        assert!(fake.pings().is_empty());
    }

    #[test]
    fn jobs_run_after_their_pause_and_reapers_until_they_are_done() {
        let mut rig = Rig::new();
        let ran = Arc::new(AtomicU64::new(0));
        let now = rig.base;
        let counter = ran.clone();
        rig.core.command(
            Command::Later(
                Duration::from_secs(2),
                Box::new(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                }),
            ),
            now,
        );
        let polls = Arc::new(AtomicU64::new(0));
        let counter = polls.clone();
        rig.core.command(
            Command::Reap(Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst) >= 2
            })),
            now,
        );
        rig.run(1);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
        rig.run(1);
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        rig.run(10);
        assert_eq!(ran.load(Ordering::SeqCst), 1, "once");
        assert_eq!(polls.load(Ordering::SeqCst), 3, "until it said true");
        assert!(rig.core.reapers.is_empty());
    }

    #[test]
    fn the_thread_sleeps_until_something_is_due() {
        let mut rig = Rig::new();
        assert!(rig.core.next_wake() >= Duration::from_secs(60), "idle");
        let fake = Fake::visible(1);
        rig.add(&fake);
        assert!(rig.core.next_wake() <= MAX_TICK);
        rig.core
            .command(Command::Reap(Box::new(|| false)), rig.base);
        assert!(rig.core.next_wake() <= REAP_TICK);
    }

    /// A hidden tab has a ping that is due and never sent: the thread must
    /// not wake at once, again and again, to find that out (measured on
    /// 2026-12-17: 0.5 to 0.8 % of a core in a window with three tabs).
    #[test]
    fn a_hidden_tab_does_not_make_the_thread_spin() {
        let mut rig = Rig::new();
        let hidden = Fake::visible(1);
        hidden.wants.store(false, Ordering::SeqCst);
        rig.add(&hidden);
        rig.run(5);
        assert!(hidden.pings().is_empty());
        let wake = rig.core.next_wake();
        assert!(wake >= Duration::from_millis(100), "woke after {wake:?}");
        // When something waits for the tab, the next round pings it.
        hidden.wants.store(true, Ordering::SeqCst);
        rig.run(1);
        assert_eq!(hidden.pings(), vec![1]);
    }

    #[test]
    fn the_thread_does_its_work_on_the_real_clock() {
        let sampler = Arc::new(FakeSampler::default());
        let watchdog = Watchdog::new(sampler);
        let fake = Fake::visible(1);
        let rules = Rules {
            ping_interval: Duration::from_millis(10),
            unresponsive_after: Duration::from_millis(100),
            memory_bytes: 1,
            memory_interval: Duration::from_secs(5),
            write_stall: Duration::from_secs(60),
        };
        watchdog.watch(fake.clone(), rules);
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        watchdog.later(Duration::from_millis(20), move || {
            flag.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        while (fake.flags().is_empty() || !ran.load(Ordering::SeqCst))
            && start.elapsed() < Duration::from_secs(20)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ran.load(Ordering::SeqCst));
        assert_eq!(fake.flags(), [true]);
        assert_eq!(fake.pings(), [1]);
    }
}
