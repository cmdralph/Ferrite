//! The renderer's side of the process boundary: the engine of one tab,
//! with the network, `localStorage`, cookies and the compat log behind a
//! pipe to the browser.
//!
//! Three kinds of thread:
//!
//! - **The main thread** reads the browser's messages and hands each to
//!   whoever waits for it: commands and pings to the tab, the events of a
//!   fetch to its sink, the answer of a call to the thread that made it. It
//!   never waits for anything but input, so the answer to a call always
//!   arrives. When the browser's stream ends or breaks it ends the whole
//!   process at once ([`std::process::exit`]), whatever the tab is doing: a
//!   browser that died leaves no renderer behind, and a tab in an endless
//!   script cannot hold one.
//! - **The tab thread** runs the engine's event loop ([`tab::run`]) with a
//!   [`PipeFetcher`], a storage backend and a compat log that ask the
//!   browser.
//! - **The writer thread** owns the output: it takes the messages the tab
//!   queued, in order, encodes them (frames with the
//!   [`FrameEncoder`]) and writes them. At most one frame waits, a newer one
//!   takes its place at the end; everything the tab sent before a frame
//!   arrives before it, and the commit of a document before anything the
//!   document asks for. What the compat log recorded goes out before a
//!   `LoadFinished`, a frame and a pong.
//!
//! Nothing here writes to standard output but the writer thread: it belongs
//! to the pipe.

use std::collections::HashMap;
use std::io::{self, BufWriter, Read, Write};
use std::sync::mpsc::{Sender, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ferrite_gfx::compat::CompatEntry;
use ferrite_gfx::{CompatLog, TextMeasurer};
use ferrite_net::{Canceller, ClientInfo, FetchEvent, FetchEventSink, Fetcher, NetError, Request};
use ferrite_script::ScriptEngine;
use url::Url;

use super::frames::FrameEncoder;
use super::outbox::{Kind, Outbox, Push, Taken};
use super::protocol::{
    self, CallOp, CallReply, FetchRequest, FromRenderer, Init, ToRenderer, WireEvent,
};
use crate::loader::Msg;
use crate::messages::{EngineCommand, EngineEvent, Frame, TabId};
use crate::web_storage::{
    NoticeEvent, NoticeGate, NoticeReceiver, StorageBackend, StorageNotice, StorageOp,
    StorageReply, WebStorage,
};
use crate::{EngineConfig, EventSink, TAB_STACK_SIZE, tab};

/// The most body a fetch takes when the sink does not say.
const DEFAULT_MAX_BYTES: u64 = 256 << 20;
/// How long the process waits for what is queued to be written before it
/// ends after the tab is done.
const FLUSH_GRACE: Duration = Duration::from_secs(2);

/// What a renderer queues for the browser: messages, and one frame.
type Out = Outbox<FromRenderer, Frame>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a renderer ends when the browser's stream does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// End the process (what a renderer is).
    ExitProcess,
    /// Return from [`serve`] (tests that run a renderer in a thread).
    Return,
}

/// The renderer's side of the process boundary: read `input` (the browser's
/// stdin for this process), write `output` (its stdout), run one tab, and
/// never return while the browser lives. When the browser's stream ends or
/// breaks the process ends at once, with [`std::process::exit`].
///
/// - `text` is the text system the engine shapes with; the frames' fonts are
///   announced from it. It must be the same one the engine uses.
/// - `script` is called once, if the browser wants scripting for the tab, to
///   make the JavaScript engine.
/// - `output` must not be buffered by line or otherwise written to by
///   anything else (a `println!` would corrupt the stream, which the
///   browser takes for a crash); logs go to standard error. [`stdio`] gives
///   the process's own handles, unbuffered.
///
/// An error is returned only when the stream does not start properly (no
/// handshake, no `Init`).
pub fn run_renderer(
    text: Arc<dyn TextMeasurer>,
    script: impl FnOnce() -> Arc<dyn ScriptEngine>,
    input: impl Read,
    output: impl Write + Send + 'static,
) -> io::Result<()> {
    serve(text, script, input, output, End::ExitProcess)
}

/// This process's standard input and output as raw, unbuffered streams, for
/// [`run_renderer`]. Standard output is line-buffered by the standard
/// library, which does not suit a binary stream; these are duplicates of the
/// handles.
pub fn stdio() -> io::Result<(impl Read + Send + 'static, impl Write + Send + 'static)> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        let stdin = std::fs::File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let stdout = std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?);
        Ok((stdin, stdout))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        let stdin = std::fs::File::from(io::stdin().as_handle().try_clone_to_owned()?);
        let stdout = std::fs::File::from(io::stdout().as_handle().try_clone_to_owned()?);
        Ok((stdin, stdout))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err::<(io::Empty, io::Sink), _>(io::Error::new(
            io::ErrorKind::Unsupported,
            "no raw standard streams on this platform",
        ))
    }
}

/// [`run_renderer`], ending as `end` says.
pub(crate) fn serve(
    text: Arc<dyn TextMeasurer>,
    script: impl FnOnce() -> Arc<dyn ScriptEngine>,
    mut input: impl Read,
    mut output: impl Write + Send + 'static,
    end: End,
) -> io::Result<()> {
    // Both sides start with a handshake: a stray byte (a library printing to
    // standard output) is an error and never a length.
    ferrite_ipc::write_handshake(&mut output)?;
    output.flush()?;
    ferrite_ipc::expect_handshake(&mut input)?;
    let mut buffer = Vec::new();
    if !ferrite_ipc::read_message(&mut input, &mut buffer)? {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let init = match ferrite_ipc::from_bytes::<ToRenderer>(&buffer) {
        Ok(ToRenderer::Init(init)) => init,
        Ok(_) => return Err(invalid("the first message is not Init")),
        Err(e) => return Err(invalid(&e.to_string())),
    };
    let Init {
        tab: id,
        search_url,
        client,
        viewport,
        device_pixel_ratio,
        scripting,
        initial,
    } = init;

    let outbox: Arc<Out> = Arc::new(Outbox::new(usize::MAX, usize::MAX));
    let calls = Arc::new(Calls::new(outbox.clone()));
    let compat = CompatLog::new();
    {
        let calls = calls.clone();
        compat.set_source(Arc::new(move || match calls.call(CallOp::CompatSnapshot) {
            Some(CallReply::Compat { entries, dropped }) => (entries, dropped),
            _ => (Vec::<CompatEntry>::new(), 0),
        }));
    }
    let storage_backend = Arc::new(RemoteStorage::new(calls.clone(), outbox.clone()));
    let fetcher = Arc::new(PipeFetcher::new(client, outbox.clone(), calls.clone()));
    let config = EngineConfig {
        net: fetcher.clone(),
        text: text.clone(),
        search_url,
        viewport,
        device_pixel_ratio,
        compat: compat.clone(),
        script: scripting.then(script),
        storage: WebStorage::with_backend(storage_backend.clone()),
    };

    // The writer thread.
    let written = Arc::new(Finished::default());
    {
        let outbox = outbox.clone();
        let compat = compat.clone();
        let written = written.clone();
        std::thread::Builder::new()
            .name("ferrite-renderer-writer".into())
            .spawn(move || {
                let result = write_loop(
                    &outbox,
                    BufWriter::with_capacity(64 << 10, output),
                    text,
                    &compat,
                );
                // Whatever the reason, nothing more will be written.
                outbox.close();
                written.set();
                if result.is_err() && end == End::ExitProcess {
                    // The browser is gone or does not read: nothing to live for.
                    std::process::exit(0);
                }
            })?;
    }

    // The tab thread.
    let (tab_tx, tab_rx) = std::sync::mpsc::channel::<Msg>();
    let shutdown_seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let sink: Arc<dyn EventSink> = Arc::new(RendererSink {
            outbox: outbox.clone(),
        });
        let tx = tab_tx.clone();
        let outbox = outbox.clone();
        let written = written.clone();
        let shutdown_seen = shutdown_seen.clone();
        std::thread::Builder::new()
            .name(format!("ferrite-tab-{}", id.0))
            .stack_size(TAB_STACK_SIZE)
            .spawn(move || {
                tab::run(id, config, initial, sink, tab_rx, tx);
                // The tab is done (shutdown, or it could not recover and
                // said so): let what it said be written, then end.
                outbox.finish();
                if end == End::ExitProcess {
                    written.wait(FLUSH_GRACE);
                    let clean = shutdown_seen.load(std::sync::atomic::Ordering::SeqCst);
                    std::process::exit(if clean { 0 } else { 1 });
                }
            })?;
    }

    // The main thread.
    let mut dispatch = Dispatch {
        tab_tx: tab_tx.clone(),
        fetcher,
        calls: calls.clone(),
        storage: storage_backend,
        shutdown_seen,
    };
    let ended = loop {
        match ferrite_ipc::read_message(&mut input, &mut buffer) {
            Ok(true) => {}
            Ok(false) => break Ok(()),
            Err(e) => break Err(e),
        }
        match ferrite_ipc::from_bytes::<ToRenderer>(&buffer) {
            Ok(message) => {
                if let Err(reason) = dispatch.handle(message) {
                    break Err(invalid(reason));
                }
            }
            Err(e) => break Err(invalid(&e.to_string())),
        }
    };
    if end == End::ExitProcess {
        match &ended {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                eprintln!("the page process ends: {e}");
                std::process::exit(2);
            }
        }
    }
    // A renderer that returns (a test): end the tab, and whoever waits.
    let _ = tab_tx.send(Msg::Command(EngineCommand::Shutdown));
    outbox.close();
    calls.abandon();
    dispatch.fetcher.abandon();
    ended
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

/// A flag that can be waited for.
#[derive(Default)]
struct Finished {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Finished {
    fn set(&self) {
        *lock(&self.done) = true;
        self.changed.notify_all();
    }

    fn wait(&self, at_most: Duration) {
        let done = lock(&self.done);
        let _ = self
            .changed
            .wait_timeout_while(done, at_most, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// What the main thread does with the browser's messages.
struct Dispatch {
    tab_tx: Sender<Msg>,
    fetcher: Arc<PipeFetcher>,
    calls: Arc<Calls>,
    storage: Arc<RemoteStorage>,
    shutdown_seen: Arc<std::sync::atomic::AtomicBool>,
}

impl Dispatch {
    fn handle(&mut self, message: ToRenderer) -> Result<(), &'static str> {
        match message {
            ToRenderer::Init(_) => return Err("a second Init"),
            ToRenderer::Command(command) => {
                if command == EngineCommand::Shutdown {
                    self.shutdown_seen
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let _ = self.tab_tx.send(Msg::Command(command));
            }
            ToRenderer::Fetch { id, event } => self.fetcher.deliver(id, event),
            ToRenderer::Reply { call, reply } => self.calls.complete(call, reply),
            ToRenderer::StorageNotice(notice) => {
                if let Some(event) = self.storage.gate.admit(notice) {
                    self.storage.deliver(event);
                }
            }
            ToRenderer::StorageOverflow => self.storage.deliver(NoticeEvent::Overflow),
            ToRenderer::Ping(n) => {
                let _ = self.tab_tx.send(Msg::Ping(n));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// What the tab says
// ---------------------------------------------------------------------------

/// The engine's event sink in a renderer: everything goes into the queue,
/// frames into their one slot.
struct RendererSink {
    outbox: Arc<Out>,
}

impl EventSink for RendererSink {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        match WireEvent::from_event(event) {
            Ok(event) => {
                self.outbox.push(FromRenderer::Event(event), 0, Kind::Plain);
            }
            Err(EngineEvent::Frame(frame)) => {
                self.outbox.push_frame(frame, Frame::supersede);
            }
            // The events only the browser sends.
            Err(_) => {}
        }
    }

    fn pong(&self, _tab: TabId, n: u64) {
        self.outbox.push(FromRenderer::Pong(n), 0, Kind::Plain);
    }

    fn committing(&self, _tab: TabId, url: &Url) {
        self.outbox.push(
            FromRenderer::Commit {
                url: url.to_string(),
            },
            0,
            Kind::Plain,
        );
    }
}

/// Take the queue's messages in order and write them.
fn write_loop(
    outbox: &Out,
    mut output: BufWriter<impl Write>,
    text: Arc<dyn TextMeasurer>,
    compat: &CompatLog,
) -> io::Result<()> {
    let mut encoder = FrameEncoder::new(text);
    let mut buffer = Vec::new();
    let mut frame_messages = Vec::new();
    {
        while let Some(taken) = outbox.next() {
            match taken {
                Taken::Message(message) => {
                    if matches!(
                        message,
                        FromRenderer::Event(WireEvent::LoadFinished) | FromRenderer::Pong(_)
                    ) {
                        write_compat(&mut output, &mut buffer, compat)?;
                    }
                    protocol::write(&mut output, &mut buffer, &message)?;
                }
                Taken::Frame(frame) => {
                    write_compat(&mut output, &mut buffer, compat)?;
                    compat.scope(None, || encoder.encode(&frame, &mut frame_messages));
                    drop(frame);
                    for message in frame_messages.drain(..) {
                        match protocol::write(
                            &mut output,
                            &mut buffer,
                            &FromRenderer::Frame(message),
                        ) {
                            // Longer than a message may be (a text of half a
                            // gigabyte): nothing of it was written. The tab
                            // keeps what it showed before.
                            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                                compat.scope(None, || {
                                    ferrite_gfx::compat::report(
                                        ferrite_gfx::CompatArea::Paint,
                                        "page too large to show (frame left out)",
                                        "the drawing of the page is longer than one message may be",
                                    );
                                });
                            }
                            other => other?,
                        }
                    }
                    write_compat(&mut output, &mut buffer, compat)?;
                }
            }
            if outbox.is_idle() {
                output.flush()?;
            }
        }
        output.flush()
    }
}

/// What the compat log recorded since it was last asked.
fn write_compat(
    output: &mut impl Write,
    buffer: &mut Vec<u8>,
    compat: &CompatLog,
) -> io::Result<()> {
    let changes = compat.take_changes();
    if changes.is_empty() {
        return Ok(());
    }
    protocol::write(output, buffer, &FromRenderer::Compat(changes))
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

/// Synchronous questions to the browser. A call waits for its answer, which
/// the main thread delivers.
struct Calls {
    outbox: Arc<Out>,
    /// The number of the next call; held while a call is queued, so that
    /// the browser sees the numbers grow.
    next: Mutex<u64>,
    waiting: Mutex<HashMap<u64, SyncSender<CallReply>>>,
}

impl Calls {
    fn new(outbox: Arc<Out>) -> Self {
        Self {
            outbox,
            next: Mutex::new(1),
            waiting: Mutex::new(HashMap::new()),
        }
    }

    /// Ask and wait. `None`: the browser is gone.
    fn call(&self, op: CallOp) -> Option<CallReply> {
        let (tx, rx) = sync_channel(1);
        {
            let mut next = lock(&self.next);
            let call = *next;
            *next += 1;
            lock(&self.waiting).insert(call, tx);
            if self
                .outbox
                .push(FromRenderer::Call { call, op }, 0, Kind::Plain)
                == Push::Closed
            {
                lock(&self.waiting).remove(&call);
                return None;
            }
        }
        rx.recv().ok()
    }

    /// Ask without waiting for the answer, which is thrown away (the
    /// browser's answers come in the order of the questions).
    fn post(&self, op: CallOp) {
        let mut next = lock(&self.next);
        let call = *next;
        *next += 1;
        self.outbox
            .push(FromRenderer::Call { call, op }, 0, Kind::Plain);
    }

    fn complete(&self, call: u64, reply: CallReply) {
        if let Some(tx) = lock(&self.waiting).remove(&call) {
            let _ = tx.try_send(reply);
        }
    }

    /// The browser is gone: whoever waits gets `None`.
    fn abandon(&self) {
        lock(&self.waiting).clear();
    }
}

// ---------------------------------------------------------------------------
// The network
// ---------------------------------------------------------------------------

/// The engine's [`Fetcher`] in a renderer: requests go to the browser,
/// which checks them, makes them and sends the events back.
pub(crate) struct PipeFetcher {
    client: ClientInfo,
    outbox: Arc<Out>,
    calls: Arc<Calls>,
    next_id: Mutex<u64>,
    /// The sinks of the fetches that are out. Events are delivered with this
    /// held: a sink must not cancel its own fetch from `deliver`.
    sinks: Arc<Mutex<HashMap<u64, Box<dyn FetchEventSink>>>>,
}

impl PipeFetcher {
    fn new(client: ClientInfo, outbox: Arc<Out>, calls: Arc<Calls>) -> Self {
        Self {
            client,
            outbox,
            calls,
            next_id: Mutex::new(1),
            sinks: Arc::default(),
        }
    }

    /// An event of fetch `id` arrived.
    fn deliver(&self, id: u64, event: FetchEvent) {
        let mut sinks = lock(&self.sinks);
        let done = matches!(event, FetchEvent::Done(_));
        let keep = match sinks.get_mut(&id) {
            Some(sink) => sink.deliver(event) && !done,
            // Cancelled meanwhile.
            None => return,
        };
        if !keep {
            sinks.remove(&id);
            drop(sinks);
            if !done {
                self.outbox
                    .push(FromRenderer::CancelFetch { id }, 0, Kind::Plain);
            }
        }
    }

    /// The browser is gone: every fetch that is out fails.
    fn abandon(&self) {
        let sinks: Vec<_> = lock(&self.sinks).drain().collect();
        for (_, mut sink) in sinks {
            sink.deliver(FetchEvent::Done(Err(NetError::ServiceUnavailable)));
        }
    }
}

impl Fetcher for PipeFetcher {
    fn fetch(&self, request: Request, mut sink: Box<dyn FetchEventSink>) -> Canceller {
        let id = {
            let mut next = lock(&self.next_id);
            let id = *next;
            *next += 1;
            id
        };
        let keepalive = sink.keepalive();
        let max_bytes = sink.body_limit().unwrap_or(DEFAULT_MAX_BYTES);
        // In the table before the browser can answer.
        let message = FromRenderer::Fetch(Box::new(FetchRequest {
            id,
            request,
            max_bytes,
            keepalive,
        }));
        let mut sinks = lock(&self.sinks);
        if self.outbox.push(message, 0, Kind::Plain) == Push::Closed {
            drop(sinks);
            sink.deliver(FetchEvent::Done(Err(NetError::ServiceUnavailable)));
            return Canceller::default();
        }
        sinks.insert(id, sink);
        drop(sinks);
        let sinks = Arc::clone(&self.sinks);
        let outbox = Arc::clone(&self.outbox);
        Canceller::with_hook(move || {
            // As a network service does: the fetch ends as cancelled.
            let sink = lock(&sinks).remove(&id);
            if let Some(mut sink) = sink {
                outbox.push(FromRenderer::CancelFetch { id }, 0, Kind::Plain);
                sink.deliver(FetchEvent::Done(Err(NetError::Cancelled)));
            }
        })
    }

    fn client(&self) -> ClientInfo {
        self.client.clone()
    }

    fn document_cookies(&self, url: &Url) -> String {
        let url = url.to_string();
        match self.calls.call(CallOp::Cookies { url }) {
            Some(CallReply::Cookies(cookies)) => cookies,
            _ => String::new(),
        }
    }

    fn set_document_cookie(&self, url: &Url, cookie: &str) {
        self.calls.post(CallOp::SetCookie {
            url: url.to_string(),
            cookie: cookie.to_string(),
        });
    }
}

// ---------------------------------------------------------------------------
// localStorage
// ---------------------------------------------------------------------------

/// `localStorage` of a tab in a renderer: the areas are the browser's, and
/// so are the other tabs. The notices of the other tabs come over the pipe
/// and go through a [`NoticeGate`], which bounds what waits for this tab.
struct RemoteStorage {
    calls: Arc<Calls>,
    outbox: Arc<Out>,
    gate: NoticeGate,
    receiver: Mutex<Option<NoticeReceiver>>,
}

impl RemoteStorage {
    fn new(calls: Arc<Calls>, outbox: Arc<Out>) -> Self {
        Self {
            calls,
            outbox,
            gate: NoticeGate::new(),
            receiver: Mutex::new(None),
        }
    }

    fn deliver(&self, event: NoticeEvent) {
        let mut receiver = lock(&self.receiver);
        if let Some(send) = receiver.as_ref()
            && !send(event)
        {
            *receiver = None;
        }
    }
}

impl StorageBackend for RemoteStorage {
    fn call(&self, origin: &str, op: StorageOp) -> StorageReply {
        let empty = protocol::empty_storage_reply(&op);
        match self.calls.call(CallOp::Storage {
            origin: origin.to_string(),
            op,
        }) {
            Some(CallReply::Storage(reply)) => reply,
            _ => empty,
        }
    }

    fn set_origin(&self, _tab: TabId, origin: Option<String>) {
        self.gate.new_document();
        self.outbox
            .push(FromRenderer::StorageOrigin(origin), 0, Kind::Plain);
    }

    /// Nothing is sent: the browser makes the notice for the other tabs from
    /// the `Set`, `Remove` or `Clear` call it executed (a renderer cannot
    /// invent one, and a write is one call).
    fn broadcast(&self, _from: TabId, _notice: StorageNotice) {}

    fn register(&self, _tab: TabId, receiver: NoticeReceiver) {
        *lock(&self.receiver) = Some(receiver);
    }

    fn unregister(&self, _tab: TabId) {
        *lock(&self.receiver) = None;
    }
}
