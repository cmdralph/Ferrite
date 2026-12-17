//! What the browser does with what a renderer says: decode it, hold it to
//! the flood limit, check it, and forward it or answer it.
//!
//! Every message is hostile input. One that cannot be decoded, or that no
//! honest renderer sends ([`Violation`]), ends the renderer; one that asks
//! for what it may not have is refused (a fetch fails as blocked, a
//! `localStorage` call finds an empty area).
//!
//! While the browser is closing the renderer on purpose (a grace period, see
//! `host.rs`), what the page still has to say that counts is served:
//! storage and cookie calls, `keepalive` fetches. Frames and other fetches
//! are dropped. After a kill, or when the renderer was found out, everything
//! is read and discarded.

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_net::{FetchEvent, Fetcher, NetError};
use url::Url;

use super::{Host, MAX_KEEPALIVE_BODY, lock};
use crate::messages::EngineEvent;
use crate::process::frames::{FrameDecoder, FrameLimits};
use crate::process::outbox::Kind;
use crate::process::protocol::{
    self, CallOp, CallReply, FetchRequest, FromRenderer, MAX_COOKIE_BYTES, ToRenderer, WireEvent,
};
use crate::web_storage::{StorageNotice, StorageOp, StorageReply};

/// Something no honest renderer does.
#[derive(Debug)]
struct Violation(String);

impl Violation {
    fn new(what: impl Into<String>) -> Self {
        Self(what.into())
    }
}

/// How fast a renderer may talk: tokens refill at a rate up to a burst; a
/// message takes some; when there are none the reader waits, and the pipe
/// pushes back on the renderer. Costs are in thousandths of a token.
pub(crate) struct Bucket {
    /// Thousandths of a token; negative: owed.
    tokens: f64,
    burst: f64,
    per_second: f64,
    at: Instant,
}

impl Bucket {
    pub(crate) fn new(per_second: u32, burst: u32, now: Instant) -> Self {
        let burst = f64::from(burst.max(1)) * 1000.0;
        Self {
            tokens: burst,
            burst,
            per_second: f64::from(per_second.max(1)) * 1000.0,
            at: now,
        }
    }

    /// Take `cost` thousandths of a token at `now`; how long the caller has
    /// to wait before it may go on.
    pub(crate) fn take(&mut self, cost: u32, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = self.at.max(now);
        self.tokens = (self.tokens + elapsed * self.per_second).min(self.burst);
        self.tokens -= f64::from(cost);
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-self.tokens / self.per_second)
        }
    }
}

/// Read what the renderer says until its stream ends. Returns why it ended,
/// if it was an error (the caller closes the connection either way).
pub(super) fn read_loop(host: &Arc<Host>, mut input: impl Read) -> Option<String> {
    let mut reader = Reader {
        host: host.clone(),
        decoder: FrameDecoder::new(host.frame_text(), FrameLimits::default()),
        bucket: Bucket::new(
            host.limits.events_per_second,
            host.limits.event_burst,
            Instant::now(),
        ),
        bytes: Bucket::new(
            u32::try_from(host.limits.bytes_per_second / protocol::BYTES_PER_TOKEN)
                .unwrap_or(u32::MAX),
            u32::try_from(host.limits.byte_burst / protocol::BYTES_PER_TOKEN).unwrap_or(u32::MAX),
            Instant::now(),
        ),
        document: None,
        last_call: 0,
    };
    if let Err(e) = ferrite_ipc::expect_handshake(&mut input) {
        // A process that ended before it said anything is explained by how
        // it ended; one that said something else is not a renderer.
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            return None;
        }
        let reason = "The page's process did not start properly.".to_string();
        tracing::debug!("renderer handshake: {e}");
        host.fail(reason.clone());
        return Some(reason);
    }
    let mut buffer = Vec::new();
    loop {
        match ferrite_ipc::read_message(&mut input, &mut buffer) {
            Ok(true) => {}
            Ok(false) => return None,
            // A process that dies in the middle of a message.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return None,
            Err(e) => {
                if !host.ended() {
                    tracing::debug!("renderer stream broken: {e}");
                    host.fail(
                        "The page's process sent data that the browser could not understand.",
                    );
                }
                return None;
            }
        }
        if host.is_over() {
            // The connection was closed while this thread waited for the
            // pipe (the watchdog saw the process end): nothing it says counts.
            return None;
        }
        if host.discarding() {
            // Killed, or found out: read on (the renderer must not block on
            // a full pipe) and let go.
            continue;
        }
        let message = match ferrite_ipc::from_bytes::<FromRenderer>(&buffer) {
            Ok(message) => message,
            Err(e) => {
                tracing::debug!("renderer sent a message that does not decode: {e}");
                host.fail("The page sent data that the browser could not understand.");
                continue;
            }
        };
        let buffer_len = buffer.len();
        if buffer.capacity() > 16 << 20 {
            buffer = Vec::new();
        }
        reader.throttle(&message, buffer_len);
        if let Err(Violation(what)) = reader.handle(message) {
            tracing::warn!("renderer of tab {} ended: {what}", host.id.0);
            host.fail(format!("The page did something it must not do ({what})."));
        }
    }
}

struct Reader {
    host: Arc<Host>,
    decoder: FrameDecoder,
    bucket: Bucket,
    /// The weight of what the renderer says (see [`BYTES_PER_SECOND`]).
    bytes: Bucket,
    /// The committed document's URL, to name it in the compat log.
    document: Option<Arc<str>>,
    /// The number of the last call; the next must be higher.
    last_call: u64,
}

impl Reader {
    /// Wait as long as the flood limit asks (in slices, so that the end of
    /// the renderer is noticed).
    fn throttle(&mut self, message: &FromRenderer, len: usize) {
        let cost = protocol::token_cost(message);
        let byte_cost = protocol::byte_cost(message, len);
        if cost == 0 && byte_cost == 0 {
            return;
        }
        let now = Instant::now();
        let mut wait = self
            .bucket
            .take(cost, now)
            .max(self.bytes.take(byte_cost, now));
        while !wait.is_zero() && !self.host.discarding() && !self.host.is_gone() {
            let slice = wait.min(Duration::from_millis(50));
            std::thread::sleep(slice);
            wait -= slice;
        }
    }

    fn handle(&mut self, message: FromRenderer) -> Result<(), Violation> {
        match message {
            FromRenderer::Event(event) => self.event(event),
            // A renderer that is closing is not drawn any more.
            FromRenderer::Frame(_) if self.host.ended() => Ok(()),
            FromRenderer::Frame(message) => {
                let host = self.host.clone();
                let decoder = &mut self.decoder;
                let decoded = host
                    .compat
                    .scope(self.document.clone(), || decoder.decode(message));
                match decoded {
                    Ok(Some(frame)) => {
                        tracing::trace!(
                            dropped_runs = self.decoder.dropped_runs(),
                            "frame from a renderer"
                        );
                        host.events.send(EngineEvent::Frame(frame));
                    }
                    Ok(None) => {}
                    Err(e) => return Err(Violation::new(e.to_string())),
                }
                Ok(())
            }
            FromRenderer::Fetch(request) => self.fetch(*request),
            FromRenderer::CancelFetch { id } => {
                // A cancel can cross the end of the fetch: unknown ids are
                // not an offence.
                if let Some(canceller) = self.host.fetch_done(id) {
                    canceller.cancel();
                }
                Ok(())
            }
            FromRenderer::Commit { url } => self.commit(&url),
            FromRenderer::Call { call, op } => self.call(call, op),
            FromRenderer::StorageOrigin(mut origin) => {
                if let Some(wanted) = &origin {
                    let policy = lock(&self.host.policy);
                    if policy.claims(wanted) {
                        origin = None;
                    } else if !policy.storage(wanted) {
                        return Err(Violation::new(
                            "a storage origin that is not the document's",
                        ));
                    }
                }
                self.host.storage.set_origin(self.host.id, origin);
                Ok(())
            }
            FromRenderer::Compat(changes) => {
                self.host.compat.merge(changes);
                Ok(())
            }
            FromRenderer::Pong(n) => {
                let host = &self.host;
                let answered = host.answered.load(std::sync::atomic::Ordering::SeqCst);
                let pinged = host.pinged.load(std::sync::atomic::Ordering::SeqCst);
                if n <= answered || n > pinged {
                    return Err(Violation::new("an answer to a ping that nobody sent"));
                }
                host.answered.store(n, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        }
    }

    fn event(&mut self, event: WireEvent) -> Result<(), Violation> {
        let mut event = event.into_event();
        let forward = lock(&self.host.policy)
            .event(&mut event)
            .map_err(|e| Violation::new(e.to_string()))?;
        if forward {
            self.host.events.send(event);
        }
        Ok(())
    }

    fn commit(&mut self, url: &str) -> Result<(), Violation> {
        if url.len() > crate::process::policy::MAX_URL_LEN {
            return Err(Violation::new("a URL that is too long"));
        }
        let parsed = Url::parse(url).map_err(|_| Violation::new("a document that is not a URL"))?;
        let committed = lock(&self.host.policy)
            .commit(&parsed)
            .map_err(|e| Violation::new(e.to_string()))?;
        // The document that was there is gone, and its `localStorage`
        // registration with it, until the new one says which origin it has
        // (and the policy agrees).
        self.host.storage.set_origin(self.host.id, None);
        // The UI is told by the browser: the document the browser acts for
        // is the one in the address bar, whatever the renderer reports.
        self.host.events.send(committed);
        let mut label = parsed.as_str();
        if label.len() > ferrite_gfx::compat::MAX_DOCUMENT_LEN {
            let mut end = ferrite_gfx::compat::MAX_DOCUMENT_LEN;
            while !label.is_char_boundary(end) {
                end -= 1;
            }
            label = &label[..end];
        }
        self.document = Some(Arc::from(label));
        Ok(())
    }

    fn fetch(&mut self, request: FetchRequest) -> Result<(), Violation> {
        let FetchRequest {
            id,
            mut request,
            max_bytes,
            keepalive,
        } = request;
        let host = self.host.clone();
        if lock(&host.fetches).contains(id) {
            return Err(Violation::new("the id of a request that is still out"));
        }
        let verdict = lock(&host.policy).authorize(id, &mut request);
        if let Err(error) = verdict {
            host.push(
                super::Out::Message(ToRenderer::Fetch {
                    id,
                    event: FetchEvent::Done(Err(error)),
                }),
                Kind::Plain,
            );
            return Ok(());
        }
        // Only a small beacon outlives its document, and not for long.
        let keepalive = keepalive
            && request
                .body
                .as_ref()
                .is_none_or(|body| body.len() <= MAX_KEEPALIVE_BODY);
        // (A keepalive fetch has no timeout of its own while its page is
        // open: it ends at the network's own limit, as in the thread engine.
        // When the renderer ends, `release_fetches` bounds what outlives it.)
        if host.ended() && !keepalive {
            // The page is closing: only what outlives it is made.
            lock(&host.policy).finished(id);
            return Ok(());
        }
        // The body waits in the network layer, in the browser's memory: it
        // counts against the renderer's budget until the fetch is over.
        let body = request.body.as_ref().map_or(0, |body| body.len());
        let admitted =
            lock(&host.fetches).admit(id, keepalive, body, host.limits.request_body_bytes);
        if !admitted {
            lock(&host.policy).finished(id);
            host.push(
                super::Out::Message(ToRenderer::Fetch {
                    id,
                    event: FetchEvent::Done(Err(NetError::Blocked {
                        reason: "too many request bodies are waiting".into(),
                    })),
                }),
                Kind::Plain,
            );
            return Ok(());
        }
        let sink = HostSink {
            host: host.clone(),
            id,
            max_bytes: max_bytes.min(MAX_FETCH_BYTES),
            received: 0,
        };
        let canceller = Fetcher::fetch(&*host.net, request, Box::new(sink));
        let stale = lock(&host.fetches).set_canceller(id, canceller);
        if let Some(canceller) = stale {
            canceller.cancel();
        }
        Ok(())
    }

    fn call(&mut self, call: u64, op: CallOp) -> Result<(), Violation> {
        if call <= self.last_call {
            return Err(Violation::new("a call whose number was used"));
        }
        self.last_call = call;
        let host = self.host.clone();
        let reply = match op {
            CallOp::Storage { origin, op } => {
                // An origin that is not the document's has an empty area.
                let (allowed, url) = {
                    let policy = lock(&host.policy);
                    (
                        policy.storage(&origin),
                        policy.storage_url().map(ToString::to_string),
                    )
                };
                CallReply::Storage(match url.filter(|_| allowed) {
                    Some(url) => self.storage(&origin, op, url),
                    None => protocol::empty_storage_reply(&op),
                })
            }
            CallOp::Cookies { url } => {
                let url = lock(&host.policy).cookie_url(&url);
                CallReply::Cookies(
                    url.map(|url| host.net.document_cookies(&url))
                        .unwrap_or_default(),
                )
            }
            CallOp::SetCookie { url, cookie } => {
                let url = lock(&host.policy).cookie_url(&url);
                if let Some(url) = url
                    && cookie.len() <= MAX_COOKIE_BYTES
                {
                    host.net.set_document_cookie(&url, &cookie);
                }
                CallReply::Done
            }
            CallOp::CompatSnapshot => {
                if lock(&host.policy).compat_page() {
                    CallReply::Compat {
                        entries: host.compat.entries(),
                        dropped: host.compat.dropped(),
                    }
                } else {
                    CallReply::Compat {
                        entries: Vec::new(),
                        dropped: 0,
                    }
                }
            }
        };
        host.push(
            super::Out::Message(ToRenderer::Reply { call, reply }),
            Kind::Plain,
        );
        Ok(())
    }

    /// Run a call on the committed document's `localStorage`. A change that
    /// it makes is told to the other tabs from what the browser executed
    /// (HTML §12.2.4 "broadcast"): the renderer says nothing of its own, so
    /// it cannot invent a change or one that is too large for the area,
    /// and a write costs the renderer one call.
    fn storage(&self, origin: &str, op: StorageOp, url: String) -> StorageReply {
        let writes = matches!(
            op,
            StorageOp::Set(..) | StorageOp::Remove(_) | StorageOp::Clear
        );
        let reply = self.host.storage.call(origin, op);
        if writes && let StorageReply::Changed(Ok(Some(change))) = &reply {
            self.host.storage.broadcast(
                self.host.id,
                StorageNotice {
                    origin: origin.to_string(),
                    key: change.key.clone(),
                    old_value: change.old.clone(),
                    new_value: change.new.clone(),
                    url,
                },
            );
        }
        reply
    }
}

/// The most body bytes of one fetch, whatever the renderer asks for.
/// The most body bytes in one message to the renderer.
const BODY_PIECE: usize = 64 << 10;

const MAX_FETCH_BYTES: u64 = 256 << 20;

/// Where the network's events for one fetch of a renderer go: through the
/// policy to the renderer's outbox. Runs on a network thread, so it never
/// waits: body data that finds no room is held back by the network layer
/// ([`poll_room`](ferrite_net::FetchEventSink::poll_room): the fetch's task
/// waits, no thread does) until the writer has made room as the renderer
/// reads.
struct HostSink {
    host: Arc<Host>,
    id: u64,
    max_bytes: u64,
    received: u64,
}

impl HostSink {
    fn fetch_state(&self) -> Option<bool> {
        lock(&self.host.fetches).orphan(self.id)
    }
}

impl ferrite_net::FetchEventSink for HostSink {
    fn poll_room(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        self.host.outbox.poll_room(self.id, cx)
    }

    fn deliver(&mut self, event: FetchEvent) -> bool {
        let host = self.host.clone();
        let Some(orphan) = self.fetch_state() else {
            // Cancelled, or the renderer ended.
            return false;
        };
        if orphan {
            // A keepalive fetch whose renderer is gone: the request is made,
            // nobody wants the response.
            host.fetch_done(self.id);
            return false;
        }
        match event {
            FetchEvent::Head(mut head) => {
                lock(&host.policy).response(self.id, &mut head);
                host.push(
                    super::Out::Message(ToRenderer::Fetch {
                        id: self.id,
                        event: FetchEvent::Head(head),
                    }),
                    Kind::Plain,
                )
            }
            FetchEvent::Data(bytes) => {
                self.received = self.received.saturating_add(bytes.len() as u64);
                if self.received > self.max_bytes {
                    host.fetch_done(self.id);
                    host.push(
                        super::Out::Message(ToRenderer::Fetch {
                            id: self.id,
                            event: FetchEvent::Done(Err(NetError::BodyTooLarge {
                                limit: self.max_bytes,
                            })),
                        }),
                        Kind::Plain,
                    );
                    return false;
                }
                // Pieces of a size the outbox has room for, whatever the
                // network layer's chunks are: one chunk larger than the
                // limit would end an honest download.
                let piece = (host.limits.outbox_bytes / 8).clamp(1, BODY_PIECE);
                let mut rest = bytes;
                while !rest.is_empty() {
                    let part = rest.split_to(piece.min(rest.len()));
                    if !host.push_body(ToRenderer::Fetch {
                        id: self.id,
                        event: FetchEvent::Data(part),
                    }) {
                        return false;
                    }
                }
                true
            }
            FetchEvent::Done(result) => {
                host.fetch_done(self.id);
                host.push(
                    super::Out::Message(ToRenderer::Fetch {
                        id: self.id,
                        event: FetchEvent::Done(result),
                    }),
                    Kind::Plain,
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bucket_lets_a_burst_through_and_then_the_rate() {
        let start = Instant::now();
        let mut bucket = Bucket::new(100, 10, start);
        for _ in 0..10 {
            assert_eq!(bucket.take(1000, start), Duration::ZERO);
        }
        // The eleventh message waits for a hundredth of a second, the
        // twelfth for two.
        let first = bucket.take(1000, start);
        let second = bucket.take(1000, start);
        assert!((first.as_secs_f64() - 0.01).abs() < 1e-9, "{first:?}");
        assert!((second.as_secs_f64() - 0.02).abs() < 1e-9, "{second:?}");
        // After waiting the debt is paid.
        let later = start + Duration::from_millis(20);
        assert_eq!(bucket.take(0, later), Duration::ZERO);
        // A long quiet time refills no more than the burst.
        let much_later = start + Duration::from_secs(1000);
        for _ in 0..10 {
            assert_eq!(bucket.take(1000, much_later), Duration::ZERO);
        }
        assert!(bucket.take(1000, much_later) > Duration::ZERO);
    }

    #[test]
    fn cheap_messages_take_a_fraction() {
        let start = Instant::now();
        let mut bucket = Bucket::new(1000, 1, start);
        for _ in 0..10 {
            assert_eq!(bucket.take(100, start), Duration::ZERO);
        }
        assert!(bucket.take(100, start) > Duration::ZERO);
    }

    #[test]
    fn time_does_not_run_backwards_in_the_bucket() {
        let start = Instant::now();
        let mut bucket = Bucket::new(10, 1, start + Duration::from_secs(5));
        assert_eq!(bucket.take(1000, start), Duration::ZERO);
        assert!(bucket.take(1000, start) > Duration::ZERO);
    }
}
