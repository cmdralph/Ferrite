//! The channel-based fetch interface for non-async callers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::error::NetError;
use crate::response::{FetchSummary, RequestId, Response, ResponseHead};

/// One step of a streamed fetch. Every fetch delivers at most one `Head`,
/// any number of `Data` chunks, then exactly one `Done`.
///
/// Serialized as it is (`Data` chunks as byte strings), for the pipe to a
/// renderer process; decoding re-validates the head.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum FetchEvent {
    /// The final response's status and headers.
    Head(Box<ResponseHead>),
    /// A chunk of the decoded body.
    Data(#[serde(with = "crate::wire::bytes_string")] Bytes),
    /// The fetch finished. On error, no further events follow (a `Head`
    /// may have preceded the error).
    Done(Result<Box<FetchSummary>, NetError>),
}

/// Where a fetch's events go. Implemented for `std::sync::mpsc::Sender`
/// and boxed closures; the engine can implement it to forward events into
/// its own event-loop channel.
pub trait FetchEventSink: Send + 'static {
    /// Delivers an event. Returning `false` means the receiver is gone, and
    /// the fetch is cancelled.
    fn deliver(&mut self, event: FetchEvent) -> bool;

    /// Whether the fetch is one that keeps running after the document that
    /// started it is gone (Fetch §5.6 `keepalive`). A fetch that is carried
    /// to another process needs to know; the default is no.
    fn keepalive(&self) -> bool {
        false
    }

    /// The most body bytes this sink takes; a fetch carried to another
    /// process stops there. The default is no limit of its own.
    fn body_limit(&self) -> Option<u64> {
        None
    }

    /// Whether the sink has room for body data now. While it has not, the
    /// fetch's task waits (and holds up no thread) before it delivers more:
    /// the sink wakes the task through `cx` when there is room again, or when
    /// it is gone. `deliver` itself must not wait. The default is room
    /// always: a sink that never waits.
    fn poll_room(&mut self, _cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        std::task::Poll::Ready(())
    }
}

/// Descriptors are created in two steps on macOS (and wherever the system
/// lacks an atomic close-on-exec): the socket or pipe first, its
/// close-on-exec flag a moment later. A child started in between inherits it:
/// the socket of another tab's connection, or the pipe of another renderer.
/// So a process is started only while no socket is being created
/// ([`starting_process`], exclusive) and a socket is created only while no
/// process is being started ([`creating_socket`], shared with the other
/// socket creations).
static DESCRIPTOR_CREATION: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Run `create`, which makes a socket, while no child process is being started
/// (see [`starting_process`]). `create` must only create the socket: it must
/// not wait.
pub fn creating_socket<R>(create: impl FnOnce() -> R) -> R {
    let _shared = DESCRIPTOR_CREATION
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    create()
}

/// Run `start`, which starts a child process (and creates the pipes it
/// needs), while no socket of this crate is being created and no other
/// process is being started: the child inherits no descriptor that is not
/// yet marked close-on-exec. `start` must only spawn: it must not wait.
pub fn starting_process<R>(start: impl FnOnce() -> R) -> R {
    let _exclusive = DESCRIPTOR_CREATION
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    start()
}

impl FetchEventSink for Sender<FetchEvent> {
    fn deliver(&mut self, event: FetchEvent) -> bool {
        self.send(event).is_ok()
    }
}

impl FetchEventSink for Box<dyn FetchEventSink> {
    fn deliver(&mut self, event: FetchEvent) -> bool {
        (**self).deliver(event)
    }

    fn keepalive(&self) -> bool {
        (**self).keepalive()
    }

    fn body_limit(&self) -> Option<u64> {
        (**self).body_limit()
    }

    fn poll_room(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        (**self).poll_room(cx)
    }
}

impl FetchEventSink for Box<dyn FnMut(FetchEvent) -> bool + Send> {
    fn deliver(&mut self, event: FetchEvent) -> bool {
        self(event)
    }
}

#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    notify: Notify,
    /// Run once, by the first `cancel`.
    hook: Option<Box<dyn Fn() + Send + Sync>>,
}

impl std::fmt::Debug for CancelState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelState")
            .field("cancelled", &self.cancelled)
            .field("hook", &self.hook.is_some())
            .finish()
    }
}

/// Cancels a running fetch. Cloneable and usable from any thread.
#[derive(Clone, Debug, Default)]
pub struct Canceller {
    state: Arc<CancelState>,
}

impl Canceller {
    /// A canceller that also runs `hook`, once, when cancelled (a fetch
    /// that is carried over a pipe tells the other end).
    pub fn with_hook(hook: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            state: Arc::new(CancelState {
                hook: Some(Box::new(hook)),
                ..CancelState::default()
            }),
        }
    }

    /// Requests cancellation; the fetch ends with [`NetError::Cancelled`].
    /// Only the first call runs the hook of [`Canceller::with_hook`].
    pub fn cancel(&self) {
        let first = !self.state.cancelled.swap(true, Ordering::SeqCst);
        self.state.notify.notify_waiters();
        if first && let Some(hook) = &self.state.hook {
            hook();
        }
    }

    /// Whether cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once cancellation is requested.
    pub(crate) async fn cancelled(&self) {
        loop {
            // Register before checking the flag so a concurrent `cancel`
            // cannot be missed (`notify_waiters` wakes futures created
            // before it is called).
            let notified = self.state.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// Accumulates events into a [`Response`].
#[derive(Debug, Default)]
pub(crate) struct Collector {
    head: Option<ResponseHead>,
    body: BytesMut,
}

impl Collector {
    /// Feeds an event; returns the final result once `Done` arrives.
    pub(crate) fn accept(&mut self, event: FetchEvent) -> Option<Result<Response, NetError>> {
        match event {
            FetchEvent::Head(head) => {
                self.head = Some(*head);
                None
            }
            FetchEvent::Data(bytes) => {
                self.body.extend_from_slice(&bytes);
                None
            }
            FetchEvent::Done(Err(error)) => Some(Err(error)),
            FetchEvent::Done(Ok(summary)) => Some(match self.head.take() {
                Some(mut head) => {
                    head.timing = summary.timing;
                    Ok(Response {
                        head,
                        body: std::mem::take(&mut self.body).freeze(),
                    })
                }
                None => Err(NetError::Protocol(
                    "fetch finished without a response".into(),
                )),
            }),
        }
    }
}

/// Cancels a fetch when dropped, unless disarmed.
#[derive(Debug)]
pub(crate) struct CancelOnDrop(pub(crate) Option<Canceller>);

impl CancelOnDrop {
    /// Stops the guard from cancelling.
    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(canceller) = &self.0 {
            canceller.cancel();
        }
    }
}

/// A running fetch: a receiver of [`FetchEvent`]s plus cancellation.
/// Dropping the handle cancels the fetch immediately (use
/// [`FetchHandle::into_parts`] to keep it running without the handle).
#[derive(Debug)]
pub struct FetchHandle {
    id: RequestId,
    receiver: Receiver<FetchEvent>,
    canceller: Canceller,
    guard: CancelOnDrop,
}

impl FetchHandle {
    pub(crate) fn new(id: RequestId, receiver: Receiver<FetchEvent>, canceller: Canceller) -> Self {
        Self {
            id,
            receiver,
            guard: CancelOnDrop(Some(canceller.clone())),
            canceller,
        }
    }

    /// The fetch's id (matches observer events).
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// The event receiver.
    pub fn receiver(&self) -> &Receiver<FetchEvent> {
        &self.receiver
    }

    /// Requests cancellation.
    pub fn cancel(&self) {
        self.canceller.cancel();
    }

    /// A cloneable canceller for this fetch.
    pub fn canceller(&self) -> Canceller {
        self.canceller.clone()
    }

    /// Splits the handle into its receiver and canceller. The fetch is then
    /// cancelled only explicitly or when the receiver is dropped (noticed
    /// at the next event).
    pub fn into_parts(self) -> (Receiver<FetchEvent>, Canceller) {
        let Self {
            receiver,
            canceller,
            mut guard,
            ..
        } = self;
        guard.disarm();
        (receiver, canceller)
    }

    /// Blocks until the fetch finishes and returns the collected response.
    /// Must not be called from an async context.
    pub fn wait(self) -> Result<Response, NetError> {
        let mut collector = Collector::default();
        loop {
            match self.receiver.recv() {
                Ok(event) => {
                    if let Some(result) = collector.accept(event) {
                        return result;
                    }
                }
                Err(_) => return Err(NetError::ServiceUnavailable),
            }
        }
    }

    /// Like [`FetchHandle::wait`] with an overall deadline; cancels the
    /// fetch and returns a timeout error when it expires.
    pub fn wait_timeout(self, timeout: Duration) -> Result<Response, NetError> {
        let Some(deadline) = std::time::Instant::now().checked_add(timeout) else {
            return self.wait();
        };
        let mut collector = Collector::default();
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match self.receiver.recv_timeout(remaining) {
                Ok(event) => {
                    if let Some(result) = collector.accept(event) {
                        return result;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.canceller.cancel();
                    return Err(NetError::Timeout {
                        phase: crate::error::TimeoutPhase::Total,
                    });
                }
                Err(RecvTimeoutError::Disconnected) => return Err(NetError::ServiceUnavailable),
            }
        }
    }
}
