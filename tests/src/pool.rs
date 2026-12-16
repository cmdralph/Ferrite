//! Running many tests robustly.
//!
//! - [`run_pool`]: worker **processes** (the `wpt` binary in worker mode,
//!   `wpt worker`). Tests are dispatched one at a time from a shared queue,
//!   so a slow test never holds up a batch. A test that exceeds the
//!   timeout gets TIMEOUT and its worker is killed and restarted; a worker
//!   that dies (abort, stack overflow, signal, OOM kill) gets CRASH for the
//!   test it was running and is restarted. Panics inside a test are caught
//!   in the worker ([`crate::runner::Runner::run`]) and also reported as
//!   CRASH, without a restart. Workers are recycled after
//!   [`PoolOptions::restart_after`] tests to bound leaks.
//! - [`run_in_process`]: the same on threads, for `cargo test`. A timed-out
//!   test's thread is abandoned (threads cannot be killed) and a fresh
//!   runner thread continues with the remaining tests.
//!
//! Protocol: the parent writes one JSON [`Job`] per line to the worker's
//! stdin; the worker answers with lines `@@WPT <json WorkerMsg>` on stdout
//! (other output is ignored). Closing stdin ends the worker.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::manifest::TestEntry;
use crate::paths::Locations;
use crate::render::{EngineRenderer, Renderer};
use crate::runner::{Runner, Status, TestResult, panic_message};

/// Prefix of protocol lines on a worker's stdout.
pub const PROTOCOL_PREFIX: &str = "@@WPT ";
/// Longest stderr excerpt kept for CRASH messages.
const STDERR_TAIL_LINES: usize = 12;
/// How long a worker may take to start (network service + canary).
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
/// WPT's multiplier for `<meta name=timeout content=long>` (60 s for 10 s).
pub const LONG_TIMEOUT_FACTOR: u32 = 6;
/// Consecutive worker start failures before the run is abandoned.
const MAX_START_FAILURES: usize = 4;

/// One test for a worker.
#[derive(Debug, Serialize, Deserialize)]
pub struct Job {
    pub seq: u64,
    pub entry: TestEntry,
    pub write_images: bool,
}

/// A worker's messages.
#[derive(Debug, Serialize, Deserialize)]
pub enum WorkerMsg {
    Ready { engine_paints: bool },
    Done { seq: u64, result: TestResult },
}

/// Options of [`run_pool`].
#[derive(Clone, Debug)]
pub struct PoolOptions {
    pub jobs: usize,
    pub timeout: Duration,
    /// Stop writing failure images after this many failures.
    pub max_images: usize,
    /// The `wpt` executable (normally `std::env::current_exe()`).
    pub exe: PathBuf,
    /// Recycle a worker after this many tests.
    pub restart_after: usize,
    /// Echo worker stderr.
    pub verbose: bool,
    /// Extra environment for the workers (e.g. [`FAULTS_ENV`] in tests).
    pub env: Vec<(String, String)>,
}

impl PoolOptions {
    /// Default parallelism: available cores minus one.
    pub fn default_jobs() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(1)
            .max(1)
    }
}

impl PoolOptions {
    /// The timeout of one test: a long-timeout test gets
    /// [`LONG_TIMEOUT_FACTOR`] times the normal one.
    pub fn timeout_for(&self, entry: &TestEntry) -> Duration {
        timeout_for(self.timeout, entry)
    }
}

fn timeout_for(timeout: Duration, entry: &TestEntry) -> Duration {
    if entry.long_timeout {
        timeout.saturating_mul(LONG_TIMEOUT_FACTOR)
    } else {
        timeout
    }
}

/// What a run produced.
#[derive(Debug, Default)]
pub struct RunOutcome {
    /// One result per entry, in entry order.
    pub results: Vec<TestResult>,
    /// The canary verdict reported by the workers (`None`: no worker ran).
    pub engine_paints: Option<bool>,
    pub worker_restarts: usize,
    pub wall: Duration,
}

/// The worker side: read jobs from stdin, run them, answer on stdout.
pub fn worker_main() -> Result<(), String> {
    let locations = Locations::from_env()?;
    let renderer = match std::panic::catch_unwind(|| EngineRenderer::new(locations.clone())) {
        Ok(r) => r?,
        Err(p) => return Err(format!("renderer setup panicked: {}", panic_message(&p))),
    };
    let ready = WorkerMsg::Ready {
        engine_paints: renderer.engine_paints(),
    };
    let mut runner = Runner::new(renderer, locations);
    send(&ready)?;
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin: {e}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let job: Job = serde_json::from_str(&line).map_err(|e| format!("bad job: {e}"))?;
        inject_fault(&job.entry.id);
        let result = runner.run(&job.entry, job.write_images);
        send(&WorkerMsg::Done {
            seq: job.seq,
            result,
        })?;
    }
    Ok(())
}

/// Fault injection for testing the pool itself: a `;`-separated list of
/// `hang=<test id>` (never answer), `abort=<test id>` (abort the process)
/// and `exit=<test id>` (exit with status 7), read from the worker's
/// environment.
pub const FAULTS_ENV: &str = "FERRITE_WPT_FAULTS";

fn inject_fault(id: &str) {
    let Ok(spec) = std::env::var(FAULTS_ENV) else {
        return;
    };
    for fault in spec.split(';') {
        match fault.split_once('=') {
            Some(("hang", t)) if t == id => loop {
                std::thread::sleep(Duration::from_secs(3600));
            },
            Some(("abort", t)) if t == id => std::process::abort(),
            Some(("exit", t)) if t == id => std::process::exit(7),
            _ => {}
        }
    }
}

fn send(msg: &WorkerMsg) -> Result<(), String> {
    let json = serde_json::to_string(msg).map_err(|e| e.to_string())?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{PROTOCOL_PREFIX}{json}").map_err(|e| format!("stdout: {e}"))?;
    out.flush().map_err(|e| format!("stdout: {e}"))
}

enum Event {
    Msg(usize, u64, Box<WorkerMsg>),
    Eof(usize, u64),
}

struct Slot {
    child: Child,
    stdin: Option<ChildStdin>,
    generation: u64,
    ready: bool,
    spawned: Instant,
    /// (entry index, seq, started)
    current: Option<(usize, u64, Instant)>,
    ran: usize,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

fn truncate(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
    s
}

fn spawn_worker(
    opts: &PoolOptions,
    locations: &Locations,
    index: usize,
    generation: u64,
    tx: &mpsc::Sender<Event>,
) -> Result<Slot, String> {
    let mut child = Command::new(&opts.exe)
        .arg("worker")
        .env("FERRITE_TESTS_DIR", &locations.tests_dir)
        .envs(opts.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start worker {}: {e}", opts.exe.display()))?;
    let stdout = child.stdout.take().ok_or("worker has no stdout")?;
    let stderr = child.stderr.take().ok_or("worker has no stderr")?;
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let push_tail = {
        let tail = tail.clone();
        move |line: String| {
            let mut t = tail.lock().unwrap_or_else(PoisonError::into_inner);
            if t.len() >= STDERR_TAIL_LINES {
                t.pop_front();
            }
            t.push_back(truncate(line, 500));
        }
    };
    {
        let tx = tx.clone();
        let push_tail = push_tail.clone();
        std::thread::Builder::new()
            .name(format!("wpt-worker-{index}-out"))
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Some(json) = line.strip_prefix(PROTOCOL_PREFIX) {
                        match serde_json::from_str::<WorkerMsg>(json) {
                            Ok(msg) => {
                                if tx
                                    .send(Event::Msg(index, generation, Box::new(msg)))
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            Err(e) => push_tail(format!("bad protocol line: {e}")),
                        }
                    } else {
                        push_tail(line);
                    }
                }
                let _ = tx.send(Event::Eof(index, generation));
            })
            .map_err(|e| format!("cannot start reader thread: {e}"))?;
    }
    let verbose = opts.verbose;
    std::thread::Builder::new()
        .name(format!("wpt-worker-{index}-err"))
        .spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if verbose {
                    eprintln!("[worker {index}] {line}");
                }
                push_tail(line);
            }
        })
        .map_err(|e| format!("cannot start reader thread: {e}"))?;
    let stdin = child.stdin.take();
    Ok(Slot {
        child,
        stdin,
        generation,
        ready: false,
        spawned: Instant::now(),
        current: None,
        ran: 0,
        stderr: tail,
    })
}

fn describe_exit(child: &mut Child) -> String {
    match child.try_wait() {
        Ok(Some(status)) => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                if let Some(sig) = status.signal() {
                    return format!("killed by signal {sig}");
                }
            }
            format!("exited with {status}")
        }
        Ok(None) => {
            let _ = child.kill();
            match child.wait() {
                Ok(status) => format!("closed its output ({status})"),
                Err(e) => format!("closed its output ({e})"),
            }
        }
        Err(e) => format!("status unknown: {e}"),
    }
}

/// Run `entries` in worker processes. NOTRUN entries are resolved without
/// a worker. `progress` sees every result as it arrives.
pub fn run_pool(
    entries: &[TestEntry],
    locations: &Locations,
    opts: &PoolOptions,
    progress: &mut dyn FnMut(&TestResult),
) -> Result<RunOutcome, String> {
    let start = Instant::now();
    let mut results: Vec<Option<TestResult>> = vec![None; entries.len()];
    let mut queue: VecDeque<usize> = VecDeque::new();
    for (i, e) in entries.iter().enumerate() {
        if let Some(reason) = &e.notrun {
            let r = TestResult::for_entry(e, Status::NotRun, Some(reason.clone()));
            progress(&r);
            results[i] = Some(r);
        } else {
            queue.push_back(i);
        }
    }
    let mut outcome = RunOutcome::default();
    let (tx, rx) = mpsc::channel::<Event>();
    let jobs = opts.jobs.clamp(1, 256).min(queue.len().max(1));
    let mut generation: u64 = 0;
    let mut slots: Vec<Option<Slot>> = Vec::new();
    if !queue.is_empty() {
        for i in 0..jobs {
            generation += 1;
            slots.push(Some(spawn_worker(opts, locations, i, generation, &tx)?));
        }
    }
    let mut seq: u64 = 0;
    let mut images_written = 0usize;
    let mut start_failures = 0usize;

    loop {
        let busy = slots
            .iter()
            .flatten()
            .any(|s| s.current.is_some() || !s.ready);
        if queue.is_empty() && !busy {
            break;
        }
        if slots.iter().all(Option::is_none) {
            if queue.is_empty() {
                break;
            }
            generation += 1;
            slots.push(Some(spawn_worker(
                opts,
                locations,
                slots.len(),
                generation,
                &tx,
            )?));
        }
        // Wait for the next event or deadline.
        let now = Instant::now();
        let next_deadline = slots
            .iter()
            .flatten()
            .filter_map(|s| match s.current {
                Some((i, _, t)) => Some(t + opts.timeout_for(&entries[i])),
                None if !s.ready => Some(s.spawned + STARTUP_TIMEOUT),
                None => None,
            })
            .min();
        let wait = next_deadline
            .map_or(Duration::from_millis(500), |d| {
                d.saturating_duration_since(now)
            })
            .min(Duration::from_millis(500));
        let mut respawn: Vec<usize> = Vec::new();
        match rx.recv_timeout(wait) {
            Ok(Event::Msg(index, g, msg)) => {
                let Some(Some(slot)) = slots.get_mut(index) else {
                    continue;
                };
                if slot.generation != g {
                    continue;
                }
                match *msg {
                    WorkerMsg::Ready { engine_paints } => {
                        slot.ready = true;
                        start_failures = 0;
                        if outcome.engine_paints.is_some_and(|p| p != engine_paints) {
                            eprintln!("warning: workers disagree about the engine canary");
                        }
                        outcome.engine_paints =
                            Some(engine_paints || outcome.engine_paints.unwrap_or(false));
                    }
                    WorkerMsg::Done { seq: s, result } => {
                        if let Some((i, cur, _)) = slot.current
                            && cur == s
                        {
                            if result.images.is_some() {
                                images_written += 1;
                            }
                            progress(&result);
                            results[i] = Some(result);
                            slot.current = None;
                            slot.ran += 1;
                            if slot.ran >= opts.restart_after.max(1) && !queue.is_empty() {
                                slot.stdin = None;
                                respawn.push(index);
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof(index, g)) => {
                if let Some(Some(slot)) = slots.get_mut(index)
                    && slot.generation == g
                {
                    let how = describe_exit(&mut slot.child);
                    if let Some((i, _, _)) = slot.current.take() {
                        let tail: Vec<String> = slot
                            .stderr
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .iter()
                            .cloned()
                            .collect();
                        let r = TestResult::for_entry(
                            &entries[i],
                            Status::Crash,
                            Some(truncate(
                                format!("worker {how}: {}", tail.join(" | ")),
                                2000,
                            )),
                        );
                        progress(&r);
                        results[i] = Some(r);
                        outcome.worker_restarts += 1;
                        respawn.push(index);
                    } else if !slot.ready {
                        start_failures += 1;
                        let tail: Vec<String> = slot
                            .stderr
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .iter()
                            .cloned()
                            .collect();
                        if start_failures >= MAX_START_FAILURES {
                            return Err(format!(
                                "workers keep failing to start ({how}): {}",
                                tail.join(" | ")
                            ));
                        }
                        respawn.push(index);
                    } else if queue.is_empty() {
                        slots[index] = None;
                    } else {
                        respawn.push(index);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("worker channel closed".into()),
        }
        // Deadlines.
        let now = Instant::now();
        for (index, slot) in slots.iter_mut().enumerate() {
            let Some(slot) = slot else { continue };
            match slot.current {
                Some((i, _, t)) if now.duration_since(t) > opts.timeout_for(&entries[i]) => {
                    let _ = slot.child.kill();
                    let _ = slot.child.wait();
                    let mut r = TestResult::for_entry(
                        &entries[i],
                        Status::Timeout,
                        Some(format!(
                            "no result after {} s",
                            opts.timeout_for(&entries[i]).as_secs_f32()
                        )),
                    );
                    r.ms = u64::try_from(now.duration_since(t).as_millis()).unwrap_or(u64::MAX);
                    progress(&r);
                    results[i] = Some(r);
                    slot.current = None;
                    outcome.worker_restarts += 1;
                    respawn.push(index);
                }
                None if !slot.ready && now.duration_since(slot.spawned) > STARTUP_TIMEOUT => {
                    let _ = slot.child.kill();
                    let _ = slot.child.wait();
                    start_failures += 1;
                    if start_failures >= MAX_START_FAILURES {
                        return Err("workers do not start (startup timeout)".into());
                    }
                    respawn.push(index);
                }
                _ => {}
            }
        }
        respawn.sort_unstable();
        respawn.dedup();
        for index in respawn {
            if let Some(Some(old)) = slots.get_mut(index) {
                old.stdin = None;
                let _ = old.child.kill();
                let _ = old.child.wait();
            }
            slots[index] = None;
            if !queue.is_empty() {
                generation += 1;
                slots[index] = Some(spawn_worker(opts, locations, index, generation, &tx)?);
            }
        }
        // Dispatch to idle, ready workers.
        for slot in slots.iter_mut().flatten() {
            if !slot.ready || slot.current.is_some() {
                continue;
            }
            let Some(i) = queue.pop_front() else {
                // Nothing left: let the worker exit.
                slot.stdin = None;
                continue;
            };
            seq += 1;
            let job = Job {
                seq,
                entry: entries[i].clone(),
                write_images: images_written < opts.max_images,
            };
            let line = serde_json::to_string(&job).map_err(|e| e.to_string())?;
            let sent = slot
                .stdin
                .as_mut()
                .is_some_and(|w| writeln!(w, "{line}").and_then(|()| w.flush()).is_ok());
            if sent {
                slot.current = Some((i, seq, Instant::now()));
            } else {
                // The worker is gone; its EOF event restarts it.
                queue.push_front(i);
                slot.ready = false;
            }
        }
    }
    for slot in slots.iter_mut().flatten() {
        slot.stdin = None;
        let _ = slot.child.wait();
    }
    outcome.results = results
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            r.unwrap_or_else(|| {
                TestResult::for_entry(&entries[i], Status::Crash, Some("no result".into()))
            })
        })
        .collect();
    outcome.wall = start.elapsed();
    Ok(outcome)
}

/// Run `entries` on threads in this process, with a per-test timeout.
/// `make` builds a renderer on the runner thread.
pub fn run_in_process<R, F>(
    entries: &[TestEntry],
    locations: &Locations,
    timeout: Duration,
    make: F,
) -> Result<RunOutcome, String>
where
    R: Renderer + 'static,
    F: Fn(Locations) -> Result<R, String> + Send + Sync + 'static,
{
    let start = Instant::now();
    let make = Arc::new(make);
    let mut outcome = RunOutcome::default();
    let mut results: Vec<TestResult> = Vec::with_capacity(entries.len());
    let mut next = 0usize;
    while next < entries.len() {
        let (job_tx, job_rx) = mpsc::channel::<TestEntry>();
        let (res_tx, res_rx) = mpsc::channel::<Result<(bool, TestResult), String>>();
        let make = make.clone();
        let l = locations.clone();
        std::thread::Builder::new()
            .name("wpt-in-process".into())
            .stack_size(ferrite_engine::TAB_STACK_SIZE)
            .spawn(move || {
                let renderer = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    make(l.clone())
                })) {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => {
                        let _ = res_tx.send(Err(e));
                        return;
                    }
                    Err(p) => {
                        let _ = res_tx.send(Err(panic_message(&p)));
                        return;
                    }
                };
                let paints = renderer.engine_paints();
                let mut runner = Runner::new(renderer, l);
                while let Ok(entry) = job_rx.recv() {
                    let r = runner.run(&entry, false);
                    if res_tx.send(Ok((paints, r))).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| format!("cannot start runner thread: {e}"))?;
        let mut abandoned = false;
        while next < entries.len() {
            let entry = &entries[next];
            if job_tx.send(entry.clone()).is_err() {
                return Err("runner thread died".into());
            }
            let t = Instant::now();
            let timeout = timeout_for(timeout, entry);
            match res_rx.recv_timeout(timeout) {
                Ok(Ok((paints, r))) => {
                    outcome.engine_paints = Some(paints);
                    results.push(r);
                }
                Ok(Err(e)) => return Err(e),
                Err(RecvTimeoutError::Timeout) => {
                    let mut r = TestResult::for_entry(
                        entry,
                        Status::Timeout,
                        Some(format!("no result after {} s", timeout.as_secs_f32())),
                    );
                    r.ms = u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX);
                    results.push(r);
                    outcome.worker_restarts += 1;
                    abandoned = true;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    results.push(TestResult::for_entry(
                        entry,
                        Status::Crash,
                        Some("runner thread died".into()),
                    ));
                    outcome.worker_restarts += 1;
                    abandoned = true;
                }
            }
            next += 1;
            if abandoned {
                break;
            }
        }
    }
    outcome.results = results;
    outcome.wall = start.elapsed();
    Ok(outcome)
}
