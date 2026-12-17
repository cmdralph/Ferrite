//! The browser's side of a tab in its own process: start the renderer,
//! talk to it, check everything it says, watch it, and end it.
//!
//! [`spawn_tab_process`] returns a [`ProcessTab`] at once. A renderer
//! process has, on the browser's side:
//!
//! - **a writer thread**, which starts the process (so the UI thread never
//!   pays for that: a process that cannot start is a `Crashed` event), then
//!   takes the messages the UI queued from the outbox and writes them;
//! - **a reader thread**, which decodes what the renderer says, runs it
//!   through [`Policy`] and the frame decoder, and forwards it to the UI or
//!   answers it (`reader.rs`);
//! - the one **watchdog thread** of the browser (`watchdog.rs`), which pings,
//!   measures memory and runs the grace periods.
//!
//! Whatever the renderer does, it is one more input of the browser: nothing
//! it sends can make the browser panic, allocate without bound or run
//! unboundedly long (`protocol.rs`, `outbox.rs`, the token bucket of the
//! reader). What it may *ask for* is `policy.rs`'s business.
//!
//! # How a renderer ends
//!
//! Exactly one of these, once ([`Host::end`]):
//!
//! - **on purpose**: [`ProcessTab::kill`], dropping the tab, a `Shutdown`
//!   command. The UI hears nothing more from the tab, not even a `Crashed`.
//!   Dropping the tab (or `Shutdown`) is a *grace period* for the page, not a
//!   kill: the renderer keeps its pipes, finishes what it was doing, and its
//!   `localStorage` writes, cookies and `keepalive` fetches still count until
//!   it exits (the watchdog ends it after `shutdown_grace`). Only
//!   [`ProcessTab::kill`] discards everything at once;
//! - **by a cause**: the process died or closed its pipe, said something it
//!   may not say, did not read, used too much memory, or could not start.
//!   The UI gets one `Crashed` with a plain reason; if the renderer's own
//!   engine already sent `Crashed` (it recovered from a panic), that is the
//!   one.
//!
//! Either way the reader thread ends the connection ([`Host::finish`]), or, if
//! the process has ended but its pipe stays open, the watchdog does (see
//! "What can hold a pipe open" below): the
//! fetches the renderer had out are cancelled (but a few `keepalive` ones, for
//! a short while), its storage registration goes, and the process is
//! collected by the watchdog, so that none is left a zombie. Threads end with
//! the connection.
//!
//! Nothing here blocks the UI thread: [`ProcessTab::send`], [`kill`] and
//! `drop` queue, signal and return.
//!
//! # What can hold a pipe open
//!
//! A pipe closes when every process that holds an end has closed it, and the
//! reader waits for that to see that the renderer is gone. A child that
//! inherits another tab's pipe end would keep it open (and could read what the
//! browser writes to that tab). Rust's standard library creates a pipe and
//! only then marks it close-on-exec, on macOS (`pipe` and `fcntl`) and on
//! other systems that lack `pipe2`; a spawn on another thread between the two
//! steps inherits the end. So:
//!
//! - every spawn of the browser process takes one lock
//!   ([`spawn_command`]: the renderers here, the memory tools in
//!   `memory.rs`), so that no two run at once;
//! - sockets: tokio and mio create a socket in the same two steps on macOS
//!   (`socket`, then `fcntl(FD_CLOEXEC)`), so a renderer that started in
//!   that window held the connection of another tab. Measured: with 12
//!   renderers started at a time while 4 threads made connections as fast as
//!   they could, 9 of 360 renderers held a socket. The network layer now
//!   creates its sockets under the same lock, as a reader of it (`ferrite_net`'s
//!   `creating_socket` and `starting_process`; the spawn is the writer), and
//!   the count is 0 (`processes.rs`,
//!   `renderers_started_during_connections_inherit_no_pipe_or_socket`).
//!   Descriptors that other code of the browser process creates (the window
//!   system, the graphics driver) are out of reach of the lock; a renderer
//!   that should close every descriptor above 2 at its start needs a system
//!   call (`closefrom`) that this crate does not make (no `unsafe`), so that
//!   is left to the backstop below;
//! - whatever still holds a pipe open, the watchdog notices that a watched
//!   child has ended (`try_wait`) and closes the connection itself
//!   ([`Watched::abandon`]); the reader, which cannot be woken from its read,
//!   ends when the last holder closes the pipe, and does nothing else once
//!   the connection is closed.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use ferrite_gfx::{CompatLog, Size, TextMeasurer};
use ferrite_net::{Canceller, Fetcher, NetService};

use super::outbox::{Kind, Outbox, Push, Slot, Taken};
use super::policy::Policy;
use super::protocol::{self, Init, ToRenderer, queued_cost};
use super::watchdog::{Rules, Watchdog, Watched};
use crate::EventSink;
use crate::messages::{EngineCommand, EngineEvent, InputEvent, TabId};
use crate::web_storage::{Delivery, NoticeEvent, WebStorage};

mod reader;
#[cfg(test)]
mod tests;

/// Most keepalive fetches of a renderer that go on after it ended.
const MAX_OUTLIVING_KEEPALIVE: usize = 32;
/// Most request body bytes of a keepalive fetch (Fetch §4.6 step 8.10).
const MAX_KEEPALIVE_BODY: usize = 64 << 10;

/// How to start a renderer process: the program and its arguments. The
/// process must call [`run_renderer`](super::renderer::run_renderer) with its
/// standard streams.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RendererCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl RendererCommand {
    /// Run `program` with no arguments.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    /// Add an argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// This executable again, with `args` (a browser that is its own
    /// renderer).
    pub fn current_exe(args: impl IntoIterator<Item = impl Into<OsString>>) -> io::Result<Self> {
        Ok(Self {
            program: std::env::current_exe()?,
            args: args.into_iter().map(Into::into).collect(),
        })
    }
}

/// How long the browser waits for what, and how much it puts up with. The
/// default is what the browser uses; tests use small numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessLimits {
    /// A visible tab is pinged this often (a hidden one only while a
    /// command waits for it). Default 2 s.
    pub ping_interval: Duration,
    /// No answer to a ping for this long: the tab is unresponsive
    /// ([`EngineEvent::Unresponsive`]). Default 10 s. The time is the
    /// browser's awake time: a computer that sleeps does not count.
    pub unresponsive_after: Duration,
    /// After `Shutdown` (a dropped tab), the process has this long to exit
    /// before it is killed. Default 2 s.
    pub shutdown_grace: Duration,
    /// A process above this much resident memory is killed ("This page used
    /// too much memory."). It is measured, not enforced: a page can overshoot
    /// between two samples. Default 4 GiB.
    pub memory_bytes: u64,
    /// How often memory is measured, or every second while a ping is
    /// unanswered. Default 5 s.
    pub memory_interval: Duration,
    /// More than this many bytes waiting for a renderer that does not read
    /// ends it. Default 256 MiB. (Waiting mouse moves, resizes and pings are
    /// replaced, not added.)
    pub outbox_bytes: usize,
    /// A renderer whose pipe takes less than 16 KiB a second, averaged over
    /// this long while something waits for it, is ended (bytes over time: one
    /// small message now and then is not reading). Default 60 s.
    pub write_stall: Duration,
    /// Events a renderer may send per second (more are not dropped but
    /// waited for: the reader sleeps, and the pipe pushes back). Default
    /// 2,000.
    pub events_per_second: u32,
    /// How many events it may send at once after it was quiet. Default
    /// 4,000.
    pub event_burst: u32,
    /// What the messages of a renderer (frames apart) may weigh together,
    /// per second: the limit on events counts messages, and a megabyte of
    /// title costs as much as an empty one. More is waited for like events.
    /// Default 128 MiB.
    pub bytes_per_second: usize,
    /// How many bytes it may send at once after it was quiet: more than the
    /// largest request body (256 MiB) and a few `localStorage` values.
    /// Default 512 MiB.
    pub byte_burst: usize,
    /// `keepalive` fetches (Fetch §5.6) of a renderer that ends go on for at
    /// most this long. Default 30 s.
    pub keepalive_grace: Duration,
    /// Request body bytes that one renderer may have in flight at once (the
    /// bodies wait in the network layer, in the browser's memory, not the
    /// renderer's). A fetch over the budget fails as blocked; one request is
    /// always admitted, up to the policy's size limit. Default 256 MiB.
    pub request_body_bytes: usize,
}

impl Default for ProcessLimits {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(2),
            unresponsive_after: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(2),
            memory_bytes: 4 << 30,
            memory_interval: Duration::from_secs(5),
            outbox_bytes: 256 << 20,
            write_stall: Duration::from_secs(60),
            events_per_second: 2000,
            event_burst: 4000,
            bytes_per_second: 128 << 20,
            byte_burst: 512 << 20,
            keepalive_grace: Duration::from_secs(30),
            request_body_bytes: 256 << 20,
        }
    }
}

/// What the browser gives every tab process.
#[derive(Clone)]
pub struct ProcessConfig {
    /// The renderer program.
    pub command: RendererCommand,
    /// The network: every request of a renderer is checked, then made here.
    pub net: Arc<NetService>,
    /// The browser's text system: frames come in the renderer's font ids and
    /// are drawn with this one's.
    pub text: Arc<dyn TextMeasurer>,
    /// The engine's search URL template (what the user types means the same
    /// in both processes).
    pub search_url: String,
    /// The browser's compat log: what renderers report is merged into it.
    pub compat: CompatLog,
    /// `localStorage` (and the `storage` events between tabs).
    pub storage: Arc<WebStorage>,
    /// Whether tabs run scripts.
    pub scripting: bool,
    pub limits: ProcessLimits,
}

/// A tab whose engine runs in its own process. Dropping it ends the
/// process: `Shutdown` first, a kill after
/// [`shutdown_grace`](ProcessLimits::shutdown_grace); never blocks.
pub struct ProcessTab {
    host: Arc<Host>,
}

impl ProcessTab {
    /// The tab's id.
    pub fn id(&self) -> TabId {
        self.host.id
    }

    /// Send a command; never blocks. Returns false if the tab is gone as far
    /// as the UI knows (it was ended on purpose, or its `Crashed` was
    /// delivered). While a renderer is being ended for a cause and the UI has
    /// not heard why yet, the command is discarded and this returns true: the
    /// `Crashed` with the real reason is on its way.
    pub fn send(&self, command: EngineCommand) -> bool {
        self.host.send(command)
    }

    /// End the process at once, hung or not. The UI hears nothing more from
    /// the tab. Never blocks (it signals the process; the watchdog collects
    /// it).
    pub fn kill(&self) {
        self.host.kill_on_purpose();
    }

    /// Whether the connection has ended (the renderer exited, crashed or was
    /// ended, and its resources are released).
    pub fn is_finished(&self) -> bool {
        self.host.over.load(Ordering::SeqCst)
    }

    /// The operating system's id of the renderer process, once it runs.
    pub fn pid(&self) -> Option<u32> {
        match self.host.pid.load(Ordering::SeqCst) {
            0 => None,
            pid => Some(pid),
        }
    }
}

impl ProcessTab {
    pub(crate) fn from_host(host: Arc<Host>) -> Self {
        Self { host }
    }
}

impl Drop for ProcessTab {
    fn drop(&mut self) {
        self.host.shutdown();
    }
}

/// Start a renderer process for tab `id` and return its [`ProcessTab`] at
/// once: the process is started on a thread of its own, and one that cannot
/// start arrives as [`EngineEvent::Crashed`]. Commands sent before it runs
/// wait for it.
///
/// - `viewport` and `device_pixel_ratio` are the page's, as for
///   [`EngineCommand::Resize`]; `initial` is address-bar input the tab starts
///   with.
/// - `events` receives the tab's events, on the connection's threads, and
///   must not call back into the tab synchronously (a channel push, as the
///   UI's sink does). Nothing reaches it after [`ProcessTab::kill`] returns
///   or the tab is dropped.
///
/// An error only when a thread cannot be started.
pub fn spawn_tab_process(
    id: TabId,
    config: &ProcessConfig,
    viewport: Size,
    device_pixel_ratio: f32,
    initial: Option<String>,
    events: Arc<dyn EventSink>,
) -> io::Result<ProcessTab> {
    let host = Host::new(
        id,
        config,
        viewport,
        device_pixel_ratio,
        initial,
        events,
        Watchdog::shared(),
    );
    registry().add_host(&host);
    let starter = Arc::clone(&host);
    let command = config.command.clone();
    std::thread::Builder::new()
        .name(format!("ferrite-host-{}", id.0))
        .spawn(move || {
            let _alive = ThreadGuard::new();
            starter.start_process(&command);
        })
        .inspect_err(|_| host.finish_unstarted("Could not start a thread for the page."))?;
    Ok(ProcessTab { host })
}

// ---------------------------------------------------------------------------
// Counters the tests look at
// ---------------------------------------------------------------------------

/// Threads of renderer connections that are running.
static LIVE_THREADS: AtomicUsize = AtomicUsize::new(0);
/// Renderer processes started and not yet collected.
static UNREAPED: AtomicUsize = AtomicUsize::new(0);

/// Counts a connection thread while it lives.
pub(crate) struct ThreadGuard;

impl ThreadGuard {
    pub(crate) fn new() -> Self {
        LIVE_THREADS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        LIVE_THREADS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn live_threads() -> usize {
    LIVE_THREADS.load(Ordering::SeqCst)
}

pub(crate) fn unreaped_children() -> usize {
    UNREAPED.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// The child
// ---------------------------------------------------------------------------

/// How a process ended.
#[derive(Clone, Debug)]
pub(crate) struct Exit {
    /// "exit status: 1", "signal: 9 (SIGKILL)", ...
    pub text: String,
}

/// The renderer process, or what stands for it in tests.
pub(crate) trait Child: Send + Sync {
    fn pid(&self) -> Option<u32>;
    /// Signal the process to end at once; returns at once.
    fn kill(&self);
    /// Collect the process if it has ended.
    fn try_wait(&self) -> Option<Exit>;
}

/// A real process. Only `kill` and `try_wait` are ever called on the child,
/// never a `wait`, so nothing blocks.
struct OsChild {
    child: Mutex<std::process::Child>,
    exit: Mutex<Option<Exit>>,
    pid: u32,
}

impl Child for OsChild {
    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn kill(&self) {
        let _ = lock(&self.child).kill();
    }

    fn try_wait(&self) -> Option<Exit> {
        let mut exit = lock(&self.exit);
        if exit.is_none() {
            let status = lock(&self.child).try_wait();
            let text = match status {
                Ok(None) => return None,
                Ok(Some(status)) => status.to_string(),
                Err(e) => format!("cannot be asked: {e}"),
            };
            UNREAPED.fetch_sub(1, Ordering::SeqCst);
            *exit = Some(Exit { text });
        }
        exit.clone()
    }
}

/// `command.spawn()`, while no other spawn of the browser runs and no socket
/// of the network layer is being created (one lock, in `ferrite_net`: see
/// "What can hold a pipe open" in the module docs). Pipes are created in
/// `spawn` and are close-on-exec only a moment later on some systems; under
/// the lock no child can start in between and inherit them.
pub(crate) fn spawn_command(command: &mut Command) -> io::Result<std::process::Child> {
    ferrite_net::starting_process(|| command.spawn())
}

/// The renderers of the browser, for [`end_renderers`].
#[derive(Default)]
struct Registry {
    hosts: Vec<Weak<Host>>,
    children: Vec<Weak<OsChild>>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: std::sync::OnceLock<Mutex<Registry>> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

trait RegistryExt {
    fn add_host(&self, host: &Arc<Host>);
    fn add_child(&self, child: &Arc<OsChild>);
}

impl RegistryExt for Mutex<Registry> {
    fn add_host(&self, host: &Arc<Host>) {
        let mut registry = lock(self);
        registry.hosts.retain(|h| h.strong_count() > 0);
        registry.hosts.push(Arc::downgrade(host));
    }

    fn add_child(&self, child: &Arc<OsChild>) {
        let mut registry = lock(self);
        registry.children.retain(|c| c.strong_count() > 0);
        registry.children.push(Arc::downgrade(child));
    }
}

fn start_os_child(
    command: &RendererCommand,
) -> io::Result<(
    Arc<OsChild>,
    std::process::ChildStdin,
    std::process::ChildStdout,
)> {
    let mut process = Command::new(&command.program);
    process
        .args(&command.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Logs of the renderer appear with the browser's.
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window for the renderer.
        process.creation_flags(0x0800_0000);
    }
    let mut child = spawn_command(&mut process)?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("the renderer's streams are missing"));
    };
    UNREAPED.fetch_add(1, Ordering::SeqCst);
    let pid = child.id();
    let child = Arc::new(OsChild {
        child: Mutex::new(child),
        exit: Mutex::new(None),
        pid,
    });
    registry().add_child(&child);
    Ok((child, stdin, stdout))
}

/// The browser is quitting: end every renderer that still runs. Each tab that
/// was not closed yet is told to shut down (a grace period, as for a closed
/// tab: its storage writes and `keepalive` requests still count); this waits
/// until the processes have exited and the `keepalive` requests they left
/// behind are over, for at most `grace` altogether (they die with the
/// browser), then kills what is left and collects it, so that none outlives
/// the browser. Returns when no renderer process is left (or none could be
/// ended in a moment more).
pub fn end_renderers(grace: Duration) {
    let (hosts, children): (Vec<Arc<Host>>, Vec<Arc<OsChild>>) = {
        let registry = lock(registry());
        (
            registry.hosts.iter().filter_map(Weak::upgrade).collect(),
            registry.children.iter().filter_map(Weak::upgrade).collect(),
        )
    };
    for host in &hosts {
        host.shutdown();
    }
    // Every child is asked (each is collected when it has ended).
    let all_gone = |children: &[Arc<OsChild>]| {
        let mut gone = true;
        for child in children {
            gone &= child.try_wait().is_some();
        }
        gone
    };
    let start = Instant::now();
    while !all_gone(&children) && start.elapsed() < grace {
        std::thread::sleep(Duration::from_millis(5));
    }
    // What the renderers left out (their keepalive fetches) is the browser's
    // to finish, and it ends with the browser.
    while start.elapsed() < grace && hosts.iter().any(|host| !lock(&host.fetches).map.is_empty()) {
        std::thread::sleep(Duration::from_millis(5));
    }
    if !all_gone(&children) {
        for child in &children {
            child.kill();
        }
        // A process that was killed is collected at once.
        let start = Instant::now();
        while !all_gone(&children) && start.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// Events to the UI
// ---------------------------------------------------------------------------

/// The way to the UI. It closes when the browser ends the tab on purpose,
/// and `Crashed` goes through once.
struct Events {
    tab: TabId,
    sink: Mutex<Option<Arc<dyn EventSink>>>,
    crashed: AtomicBool,
}

impl Events {
    /// What the renderer said.
    fn send(&self, event: EngineEvent) {
        if let EngineEvent::Crashed { .. } = event
            && self.crashed.swap(true, Ordering::SeqCst)
        {
            return;
        }
        if let Some(sink) = &*lock(&self.sink) {
            sink.send(self.tab, event);
        }
    }

    /// What only the browser says (`Unresponsive`, `Responsive`).
    fn browser_says(&self, event: EngineEvent) {
        if !self.crashed.load(Ordering::SeqCst) {
            self.send(event);
        }
    }

    fn crash(&self, reason: String) {
        self.send(EngineEvent::Crashed { reason });
    }

    /// Nothing more reaches the UI. Waits for a send in progress.
    fn silence(&self) {
        *lock(&self.sink) = None;
    }
}

// ---------------------------------------------------------------------------
// The connection
// ---------------------------------------------------------------------------

/// What waits in the outbox.
pub(crate) enum Out {
    Message(ToRenderer),
    /// A storage notice; its room in the tab's bound is held until it is
    /// written.
    Notice(Delivery),
}

/// How the renderer ended, or that it has not.
#[derive(Clone, Debug, PartialEq, Eq)]
enum End {
    Running,
    /// The browser is ending it (the tab was dropped, or `Shutdown`): the UI
    /// hears nothing, and the renderer has a grace period to finish what it
    /// was doing. Its storage and cookie calls and its `keepalive` fetches are
    /// still served.
    OnPurpose,
    /// The browser killed it: the UI hears nothing, and what it still sends is
    /// discarded.
    Killed,
    /// The first cause that ended it: the UI is told.
    Failed(String),
}

/// A fetch of the renderer that is out.
struct InFlight {
    /// Not known until the network has started the fetch.
    canceller: Option<Canceller>,
    keepalive: bool,
    /// The request body bytes it holds in the browser (counted in
    /// [`Fetches::body_bytes`] until it is over).
    body: usize,
    /// The renderer is gone and the fetch goes on without it.
    orphan: bool,
}

#[derive(Default)]
pub(crate) struct Fetches {
    map: std::collections::HashMap<u64, InFlight>,
    /// Orphans.
    outliving: usize,
    /// Request body bytes of the fetches that are out.
    pub(crate) body_bytes: usize,
}

impl Fetches {
    /// Whether the renderer is out (or the id of a fetch is in use).
    pub(crate) fn contains(&self, id: u64) -> bool {
        self.map.contains_key(&id)
    }

    /// Start a fetch of `body` request body bytes if the renderer is within
    /// `budget` (one is always admitted). False: it is over.
    pub(crate) fn admit(&mut self, id: u64, keepalive: bool, body: usize, budget: usize) -> bool {
        if self.body_bytes > 0 && self.body_bytes.saturating_add(body) > budget {
            return false;
        }
        self.body_bytes += body;
        self.map.insert(
            id,
            InFlight {
                canceller: None,
                keepalive,
                body,
                orphan: false,
            },
        );
        true
    }

    /// The fetch is over (or cancelled): its body no longer counts.
    fn remove(&mut self, id: u64) -> Option<InFlight> {
        let entry = self.map.remove(&id)?;
        self.body_bytes = self.body_bytes.saturating_sub(entry.body);
        if entry.orphan {
            self.outliving = self.outliving.saturating_sub(1);
        }
        Some(entry)
    }

    pub(crate) fn set_canceller(&mut self, id: u64, canceller: Canceller) -> Option<Canceller> {
        match self.map.get_mut(&id) {
            Some(entry) => {
                entry.canceller = Some(canceller);
                None
            }
            None => Some(canceller),
        }
    }

    /// Whether the fetch is out, and if so whether it is an orphan.
    pub(crate) fn orphan(&self, id: u64) -> Option<bool> {
        self.map.get(&id).map(|fetch| fetch.orphan)
    }
}

/// Everything about one renderer, on the browser's side. Shared by the
/// reader, the writer, the watchdog and the [`ProcessTab`].
pub(crate) struct Host {
    pub(crate) id: TabId,
    pub(crate) net: Arc<NetService>,
    pub(crate) compat: CompatLog,
    pub(crate) storage: Arc<WebStorage>,
    text: Arc<dyn TextMeasurer>,
    pub(crate) limits: ProcessLimits,
    events: Events,
    pub(crate) outbox: Outbox<Out>,
    pub(crate) policy: Mutex<Policy>,
    pub(crate) fetches: Mutex<Fetches>,
    child: Mutex<Option<Arc<dyn Child>>>,
    end: Mutex<End>,
    /// The connection is closed and its resources released.
    /// The process was seen to have ended (see [`Host::is_gone`]).
    gone: AtomicBool,
    over: AtomicBool,
    visible: AtomicBool,
    /// A command was sent to a hidden tab and no ping has gone after it.
    waiting: AtomicBool,
    /// Number of the last ping sent, and of the last answered.
    pub(crate) pinged: AtomicU64,
    pub(crate) answered: AtomicU64,
    /// Bytes the pipe has taken, and whether something is being written.
    written: AtomicU64,
    writing: AtomicBool,
    pid: AtomicU32,
    watchdog: Arc<Watchdog>,
    this: Weak<Host>,
}

impl Host {
    pub(crate) fn new(
        id: TabId,
        config: &ProcessConfig,
        viewport: Size,
        device_pixel_ratio: f32,
        initial: Option<String>,
        events: Arc<dyn EventSink>,
        watchdog: Arc<Watchdog>,
    ) -> Arc<Self> {
        let limits = config.limits.clone();
        let mut policy = Policy::new(&config.search_url);
        if let Some(input) = &initial {
            policy.command(&EngineCommand::Navigate {
                input: input.clone(),
            });
        }
        let host = Arc::new_cyclic(|this| Self {
            id,
            net: config.net.clone(),
            compat: config.compat.clone(),
            storage: config.storage.clone(),
            text: config.text.clone(),
            events: Events {
                tab: id,
                sink: Mutex::new(Some(events)),
                crashed: AtomicBool::new(false),
            },
            // Body data waits for room at half of the bound.
            outbox: Outbox::new(limits.outbox_bytes, limits.outbox_bytes / 2),
            limits,
            policy: Mutex::new(policy),
            fetches: Mutex::new(Fetches::default()),
            child: Mutex::new(None),
            end: Mutex::new(End::Running),
            over: AtomicBool::new(false),
            gone: AtomicBool::new(false),
            visible: AtomicBool::new(true),
            waiting: AtomicBool::new(false),
            pinged: AtomicU64::new(0),
            answered: AtomicU64::new(0),
            written: AtomicU64::new(0),
            writing: AtomicBool::new(false),
            pid: AtomicU32::new(0),
            watchdog,
            this: this.clone(),
        });
        // The tab's `storage` events from the other tabs come to the outbox.
        let weak = Arc::downgrade(&host);
        config.storage.register(
            id,
            Box::new(move |event| weak.upgrade().is_some_and(|host| host.notice(event))),
        );
        host.push(
            Out::Message(ToRenderer::Init(Init {
                tab: id,
                search_url: config.search_url.clone(),
                client: config.net.client(),
                viewport,
                device_pixel_ratio,
                scripting: config.scripting,
                initial,
            })),
            Kind::Plain,
        );
        host
    }

    fn arc(&self) -> Option<Arc<Host>> {
        self.this.upgrade()
    }

    fn rules(&self) -> Rules {
        Rules {
            ping_interval: self.limits.ping_interval,
            unresponsive_after: self.limits.unresponsive_after,
            memory_bytes: self.limits.memory_bytes,
            memory_interval: self.limits.memory_interval,
            write_stall: self.limits.write_stall,
        }
    }

    // ----- what the UI does -----

    fn send(&self, command: EngineCommand) -> bool {
        if self.over.load(Ordering::SeqCst) || *lock(&self.end) != End::Running {
            return self.refused();
        }
        match &command {
            EngineCommand::Shutdown => {
                self.shutdown();
                return true;
            }
            EngineCommand::SetVisible(visible) => self.visible.store(*visible, Ordering::SeqCst),
            _ => self.waiting.store(true, Ordering::SeqCst),
        }
        lock(&self.policy).command(&command);
        let kind = match &command {
            EngineCommand::Input(InputEvent::MouseMove { .. }) => Kind::Replacing(Slot::MouseMove),
            EngineCommand::Resize { .. } => Kind::Replacing(Slot::Resize),
            EngineCommand::ScrollTo(_) => Kind::Replacing(Slot::ScrollTo),
            _ => Kind::Plain,
        };
        if self.push(Out::Message(ToRenderer::Command(command)), kind) {
            return true;
        }
        // The writer closed the outbox (the process is gone, or stopped
        // reading) before the reader said why: the UI will be told, and
        // must not be refused first (it would show its own text).
        self.refused()
    }

    /// What `send` answers when the command cannot go: false when the tab is
    /// gone as far as the UI knows (it ended on purpose, or `Crashed` was
    /// delivered); true, the command discarded, while the renderer is ending
    /// for a cause that the UI has not heard yet (its `Crashed` is on the
    /// way, with the real reason).
    fn refused(&self) -> bool {
        if matches!(*lock(&self.end), End::OnPurpose | End::Killed) {
            return false;
        }
        !self.events.crashed.load(Ordering::SeqCst)
    }

    /// End the process at once, on purpose, and discard what it still says.
    fn kill_on_purpose(&self) {
        self.end_on_purpose(true);
        self.events.silence();
        self.kill_process();
        self.outbox.close();
        self.cancel_fetches();
    }

    /// Ask the process to end, on purpose: a grace period for the page
    /// (`shutdown_grace`), then a kill. Its stdin stays open meanwhile, so
    /// that it can finish what it was doing and still be answered.
    fn shutdown(&self) {
        let first = self.end_on_purpose(false);
        self.events.silence();
        if !first {
            return;
        }
        self.push(
            Out::Message(ToRenderer::Command(EngineCommand::Shutdown)),
            Kind::Plain,
        );
        self.cancel_fetches();
        if let Some(host) = self.arc() {
            self.watchdog
                .later(self.limits.shutdown_grace, move || host.kill_process());
        }
    }

    /// Record that the browser ended the renderer (`kill`: and discards what
    /// it says). False if the renderer had ended already (for a cause, or
    /// on purpose before).
    fn end_on_purpose(&self, kill: bool) -> bool {
        let mut end = lock(&self.end);
        let first = *end == End::Running;
        if first || (kill && *end == End::OnPurpose) {
            *end = if kill { End::Killed } else { End::OnPurpose };
        }
        first
    }

    // ----- what ends a renderer -----

    /// The renderer ended for `reason`, if nothing has ended it yet: end it.
    pub(crate) fn fail(&self, reason: impl Into<String>) {
        {
            let mut end = lock(&self.end);
            match *end {
                End::Running => *end = End::Failed(reason.into()),
                // Said something it must not while it was closing: the grace
                // is over, the UI is not told.
                End::OnPurpose => *end = End::Killed,
                End::Killed | End::Failed(_) => return,
            }
        }
        self.kill_process();
        self.outbox.close();
    }

    fn kill_process(&self) {
        if let Some(child) = lock(&self.child).clone() {
            child.kill();
        }
    }

    pub(crate) fn ended(&self) -> bool {
        *lock(&self.end) != End::Running
    }

    /// What the renderer says is discarded: it was killed or found out.
    /// (While it is closing on purpose it is still served.)
    pub(crate) fn discarding(&self) -> bool {
        matches!(*lock(&self.end), End::Killed | End::Failed(_))
    }

    /// The process was seen to have ended: what is left in its pipe is read
    /// without the flood limit, which would hold back nobody.
    pub(crate) fn is_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// The connection is closed.
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    /// The process failed to start, or could not be served: tell the UI.
    fn finish_unstarted(&self, reason: &str) {
        self.fail(reason);
        self.finish(None);
    }

    /// Close the connection: release everything the renderer held and tell
    /// the UI how it ended. The first caller does it, once: the reader at the
    /// end of the pipe, the watchdog when the process ended and the pipe did
    /// not (`Watched::abandon`), or whoever could not start the process.
    pub(crate) fn finish(&self, read_error: Option<String>) {
        // The reader and the watchdog may both come here: the first closes.
        if self.over.swap(true, Ordering::SeqCst) {
            return;
        }
        self.outbox.close();
        self.release_fetches();
        self.storage.unregister(self.id);
        let child = lock(&self.child).clone();
        let reason = {
            let end = lock(&self.end).clone();
            match end {
                End::OnPurpose | End::Killed => None,
                End::Failed(reason) => Some(reason),
                End::Running => Some(match (read_error, &child) {
                    (_, Some(child)) => self.reason_of_exit(child.as_ref()),
                    (Some(error), None) => error,
                    (None, None) => "The page's process could not be started.".into(),
                }),
            }
        };
        if let Some(reason) = reason {
            self.events.crash(reason);
        }
        if let Some(child) = child {
            // Whatever is left of the process, the watchdog collects it.
            child.kill();
            self.watchdog.reap(move || child.try_wait().is_some());
        }
    }

    /// The pipe closed and nobody said why: ask the process, which has most
    /// likely ended, and name the signal or the exit status.
    fn reason_of_exit(&self, child: &dyn Child) -> String {
        let start = Instant::now();
        loop {
            if let Some(exit) = child.try_wait() {
                return format!("The page's process ended unexpectedly ({}).", exit.text);
            }
            if start.elapsed() > Duration::from_secs(1) {
                return "The page's process closed its connection and was ended.".into();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    // ----- fetches -----

    /// A fetch is over: forget it. Returns its canceller.
    pub(crate) fn fetch_done(&self, id: u64) -> Option<Canceller> {
        lock(&self.policy).finished(id);
        self.outbox.forget_room(id);
        lock(&self.fetches).remove(id)?.canceller
    }

    /// The renderer is ending on purpose or was found out: its fetches are
    /// cancelled (keepalive ones are let go when it is over).
    fn cancel_fetches(&self) {
        let cancellers: Vec<Canceller> = lock(&self.fetches)
            .map
            .values()
            .filter(|f| !f.keepalive)
            .filter_map(|f| f.canceller.clone())
            .collect();
        for canceller in cancellers {
            canceller.cancel();
        }
    }

    /// The renderer is over: cancel what it had out, except a bounded number
    /// of keepalive fetches, which go on for a bounded time.
    fn release_fetches(&self) {
        let mut orphans = Vec::new();
        let mut cancel = Vec::new();
        {
            let mut fetches = lock(&self.fetches);
            let Fetches {
                map,
                outliving,
                body_bytes,
            } = &mut *fetches;
            map.retain(|_, fetch| {
                if fetch.keepalive && *outliving < MAX_OUTLIVING_KEEPALIVE {
                    fetch.orphan = true;
                    *outliving += 1;
                    orphans.extend(fetch.canceller.clone());
                    true
                } else {
                    *body_bytes = body_bytes.saturating_sub(fetch.body);
                    cancel.extend(fetch.canceller.take());
                    false
                }
            });
        }
        for canceller in cancel {
            canceller.cancel();
        }
        if !orphans.is_empty() {
            self.watchdog.later(self.limits.keepalive_grace, move || {
                for canceller in orphans {
                    canceller.cancel();
                }
            });
        }
    }

    // ----- queueing -----

    /// Queue a message; a renderer that lets too much wait is ended.
    pub(crate) fn push(&self, out: Out, kind: Kind) -> bool {
        let cost = match &out {
            Out::Message(message) => queued_cost(message),
            Out::Notice(delivery) => delivery.notice().size() + 128,
        };
        self.after_push(self.outbox.push(out, cost, kind))
    }

    /// Queue the body data of a fetch. It never waits: the network layer asks
    /// [`Outbox::poll_room`] first and holds the fetch back (as a task) while
    /// the pipe is behind.
    pub(crate) fn push_body(&self, message: ToRenderer) -> bool {
        let cost = queued_cost(&message);
        self.after_push(self.outbox.push_body(Out::Message(message), cost))
    }

    fn after_push(&self, pushed: Push) -> bool {
        match pushed {
            Push::Queued => true,
            Push::Full => {
                self.fail("The page stopped reading what the browser sent it.");
                false
            }
            Push::Closed => false,
        }
    }

    /// A `storage` event for this tab from another one. False: the tab is
    /// gone.
    fn notice(&self, event: NoticeEvent) -> bool {
        match event {
            NoticeEvent::Notice(delivery) => self.push(Out::Notice(delivery), Kind::Plain),
            NoticeEvent::Overflow => {
                self.push(Out::Message(ToRenderer::StorageOverflow), Kind::Plain)
            }
        }
    }

    // ----- threads -----

    /// The writer thread's body: start the process, then write.
    fn start_process(self: &Arc<Self>, command: &RendererCommand) {
        match start_os_child(command) {
            Ok((child, stdin, stdout)) => {
                if self.attach(child, Box::new(stdout)) {
                    self.write_loop(stdin);
                }
            }
            Err(e) => {
                tracing::warn!("cannot start {}: {e}", command.program.display());
                self.finish_unstarted(&format!("The page's process could not be started ({e})."));
            }
        }
    }

    /// The process exists: watch it, and start reading what it says.
    pub(crate) fn attach(
        self: &Arc<Self>,
        child: Arc<dyn Child>,
        input: Box<dyn Read + Send>,
    ) -> bool {
        self.pid.store(child.pid().unwrap_or(0), Ordering::SeqCst);
        *lock(&self.child) = Some(child.clone());
        // Ended before it began (killed or dropped while it started).
        if self.ended() {
            child.kill();
        }
        let host = self.clone();
        let started = std::thread::Builder::new()
            .name(format!("ferrite-host-reader-{}", self.id.0))
            .spawn(move || {
                let _alive = ThreadGuard::new();
                let error = reader::read_loop(&host, input);
                host.finish(error);
            });
        if started.is_err() {
            self.finish_unstarted("Could not start a thread for the page.");
            return false;
        }
        self.watchdog.watch(self.clone(), self.rules());
        true
    }

    /// Write what the outbox holds, in order, until it ends.
    pub(crate) fn write_loop(&self, output: impl Write) {
        // What the pipe takes is counted as it goes (the watchdog measures
        // bytes over time, so that a renderer that reads a message now and
        // then does not look alive).
        let mut out = io::BufWriter::with_capacity(
            64 << 10,
            Counting {
                inner: output,
                bytes: &self.written,
            },
        );
        let mut buffer = Vec::new();
        let result = (|| -> io::Result<()> {
            ferrite_ipc::write_handshake(&mut out)?;
            out.flush()?;
            while let Some(Taken::Message(item)) = self.outbox.next() {
                self.writing.store(true, Ordering::SeqCst);
                match &item {
                    Out::Message(message) => protocol::write(&mut out, &mut buffer, message)?,
                    Out::Notice(delivery) => protocol::write(
                        &mut out,
                        &mut buffer,
                        &ToRenderer::StorageNotice(Arc::clone(delivery.shared())),
                    )?,
                }
                if self.outbox.is_idle() {
                    out.flush()?;
                }
                // The notice gives its room back now.
                drop(item);
                self.writing.store(false, Ordering::SeqCst);
            }
            out.flush()
        })();
        self.writing.store(false, Ordering::SeqCst);
        if result.is_err() {
            // The process is gone, or stopped reading. If it is gone the
            // reader says how (its exit status); if it lives on, it is ended
            // in a moment.
            self.outbox.close();
            if let Some(host) = self.arc() {
                self.watchdog.later(self.limits.shutdown_grace, move || {
                    if !host.over.load(Ordering::SeqCst) {
                        host.fail("The page's process stopped reading what the browser sent it.");
                    }
                });
            }
        }
    }
}

/// A writer that counts the bytes its destination accepts.
struct Counting<'a, W> {
    inner: W,
    bytes: &'a AtomicU64,
}

impl<W: Write> Write for Counting<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes.fetch_add(n as u64, Ordering::SeqCst);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Watched for Host {
    fn pid(&self) -> Option<u32> {
        match self.pid.load(Ordering::SeqCst) {
            0 => None,
            pid => Some(pid),
        }
    }

    fn is_over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    fn wants_ping(&self) -> bool {
        !self.ended()
            && (self.visible.load(Ordering::SeqCst) || self.waiting.load(Ordering::SeqCst))
    }

    fn ping(&self, n: u64) -> bool {
        self.pinged.store(n, Ordering::SeqCst);
        // Everything sent so far is before this ping.
        self.waiting.store(false, Ordering::SeqCst);
        self.push(
            Out::Message(ToRenderer::Ping(n)),
            Kind::Replacing(Slot::Ping),
        )
    }

    fn answered(&self) -> u64 {
        self.answered.load(Ordering::SeqCst)
    }

    fn set_unresponsive(&self, unresponsive: bool) {
        self.events.browser_says(if unresponsive {
            EngineEvent::Unresponsive
        } else {
            EngineEvent::Responsive
        });
    }

    fn write_progress(&self) -> (u64, bool) {
        (
            self.written.load(Ordering::SeqCst),
            self.writing.load(Ordering::SeqCst) || !self.outbox.is_idle(),
        )
    }

    fn kill(&self, reason: &str) {
        self.fail(reason);
    }

    fn process_ended(&self) -> bool {
        let child = lock(&self.child).clone();
        let ended = child.is_some_and(|child| child.try_wait().is_some());
        if ended {
            self.gone.store(true, Ordering::SeqCst);
        }
        ended
    }

    fn abandon(&self) {
        self.finish(None);
    }
}

impl Host {
    pub(crate) fn frame_text(&self) -> Arc<dyn TextMeasurer> {
        self.text.clone()
    }
}
