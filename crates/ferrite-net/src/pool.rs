//! Connection establishment and pooling.
//!
//! A connection is DNS resolution, a TCP connection raced across the
//! resolved addresses with Happy Eyeballs v2 (RFC 8305 §4–5: interleaved
//! address families, 250 ms connection attempt delay), an optional TLS
//! handshake offering ALPN `h2` and `http/1.1`, and a hyper client
//! connection of the negotiated protocol.
//!
//! The pool is keyed by (scheme, host, port) and partitioned by the
//! top-level site the request is made for, as in Chromium's network state
//! partitioning and Firefox's network partitioning: otherwise a tracker
//! embedded on two sites could link the visits through a shared connection
//! or a resumed TLS session. Each partition therefore also has its own TLS
//! session cache. HTTP/2 connections are
//! shared by all requests to the key (multiplexing); HTTP/1.1 connections
//! serve one request at a time and return to an idle list once their
//! response body has been fully read. Like browsers, the pool allows at
//! most [`PoolConfig::max_per_host`] concurrent HTTP/1.1 requests per key,
//! and while the protocol of an HTTPS origin is unknown, connection attempts
//! are serialized so that a page load does not open dozens of connections
//! to a server that will turn out to speak HTTP/2.
//!
//! This is built directly on `hyper::client::conn` rather than
//! `hyper_util::client::legacy::Client`, whose connector trait requires
//! `tower_service::Service` (not a workspace dependency); owning the pool
//! also gives exact per-request connection timing for devtools.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::{Host, Url};

use crate::error::{NetError, TimeoutPhase};
use crate::response::SecurityInfo;
use crate::tls::{ALPN_H2, security_info};
use crate::util::lock;

/// The request body type used on every connection.
pub(crate) type Body = Full<Bytes>;

/// RFC 8305 §5 "Connection Attempt Delay".
const ATTEMPT_DELAY: Duration = Duration::from_millis(250);
/// At most this many resolved addresses are tried.
const MAX_ADDRESSES: usize = 16;
/// How long an idle HTTP/1.1 connection may take to report readiness.
const IDLE_READY_TIMEOUT: Duration = Duration::from_millis(250);
/// How long resolved addresses are reused.
const DNS_CACHE_TTL: Duration = Duration::from_secs(60);
/// Bound on cached host names.
const DNS_CACHE_ENTRIES: usize = 1024;
/// How long a connection failure is reused for requests that were waiting
/// on the same connection attempt.
const FAILURE_MEMORY: Duration = Duration::from_secs(5);
/// Largest HTTP/1.1 response head (status line plus fields) and chunked
/// trailer section accepted; Chromium's limit is the same 256 KiB.
const MAX_HEAD_BYTES: usize = 256 * 1024;
/// TLS session caches kept for distinct partitions before they are all
/// dropped (losing only resumption, never correctness).
const MAX_TLS_PARTITIONS: usize = 256;
/// Sessions remembered per partition.
const TLS_SESSIONS_PER_PARTITION: usize = 64;
/// Most header fields in one HTTP/1.1 response head (hyper's default is
/// 100, which real sites with many `Set-Cookie` fields exceed). Bounded well
/// below `http::HeaderMap`'s capacity limit.
const MAX_HEADER_FIELDS: usize = 256;

/// Pool tuning.
#[derive(Clone, Debug)]
pub(crate) struct PoolConfig {
    pub connect_timeout: Duration,
    pub max_per_host: usize,
    pub idle_timeout: Duration,
    pub max_idle_per_host: usize,
}

/// The pool key: one origin's transport within one partition.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PoolKey {
    pub https: bool,
    /// Domain or IP literal (IPv6 without brackets).
    pub host: String,
    pub port: u16,
    /// The serialized top-level site the connection is used for (empty for
    /// requests made without one, such as browser-internal fetches).
    pub partition: String,
}

impl PoolKey {
    pub(crate) fn from_url(url: &Url) -> Result<Self, NetError> {
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            other => return Err(NetError::UnsupportedScheme(other.to_string())),
        };
        let host = match url.host() {
            Some(Host::Domain(d)) if !d.is_empty() => d.to_string(),
            Some(Host::Ipv4(ip)) => ip.to_string(),
            Some(Host::Ipv6(ip)) => ip.to_string(),
            _ => return Err(NetError::InvalidUrl(format!("{url} has no host"))),
        };
        let port = url
            .port_or_known_default()
            .ok_or_else(|| NetError::InvalidUrl(format!("{url} has no port")))?;
        Ok(Self {
            https,
            host,
            port,
            partition: String::new(),
        })
    }

    /// The key in the given partition.
    pub(crate) fn with_partition(mut self, partition: String) -> Self {
        self.partition = partition;
        self
    }
}

/// When each phase of establishing a connection happened.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConnectTiming {
    pub dns: Option<(Instant, Instant)>,
    pub connect: (Instant, Instant),
    pub tls: Option<(Instant, Instant)>,
}

/// Facts about an established connection.
#[derive(Debug)]
pub(crate) struct ConnInfo {
    pub id: u64,
    pub remote_addr: SocketAddr,
    pub h2: bool,
    pub security: Option<SecurityInfo>,
    pub timing: ConnectTiming,
}

enum Sender {
    H1(http1::SendRequest<Body>),
    H2(http2::SendRequest<Body>),
}

struct IdleConn {
    sender: http1::SendRequest<Body>,
    info: Arc<ConnInfo>,
    since: Instant,
}

struct SharedH2 {
    sender: http2::SendRequest<Body>,
    info: Arc<ConnInfo>,
    last_used: Instant,
}

/// Learned protocol of an origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol {
    Http1,
    H2,
}

struct HostState {
    limiter: Arc<Semaphore>,
    connect_lock: Arc<tokio::sync::Mutex<()>>,
    protocol: Option<Protocol>,
    h2: Option<SharedH2>,
    idle: Vec<IdleConn>,
    last_failure: Option<(Instant, NetError)>,
}

impl HostState {
    fn new(max_per_host: usize) -> Self {
        Self {
            limiter: Arc::new(Semaphore::new(max_per_host.max(1))),
            connect_lock: Arc::new(tokio::sync::Mutex::new(())),
            protocol: None,
            h2: None,
            idle: Vec::new(),
            last_failure: None,
        }
    }

    /// A live shared HTTP/2 connection, if any (dropping a closed one).
    fn live_h2(&mut self) -> Option<(http2::SendRequest<Body>, Arc<ConnInfo>)> {
        if self.h2.as_ref().is_some_and(|h| h.sender.is_closed()) {
            self.h2 = None;
        }
        let shared = self.h2.as_mut()?;
        shared.last_used = Instant::now();
        Some((shared.sender.clone(), shared.info.clone()))
    }
}

/// A connection checked out for one request.
struct Checkout {
    sender: Sender,
    info: Arc<ConnInfo>,
    reused: bool,
    permit: Option<OwnedSemaphorePermit>,
}

/// Keeps an HTTP/1.1 connection (and its per-host slot) reserved while a
/// response body is read. [`Lease::release`] returns the connection to the
/// pool; dropping the lease closes it.
pub(crate) struct Lease {
    pool: Weak<Pool>,
    key: PoolKey,
    sender: Option<http1::SendRequest<Body>>,
    info: Arc<ConnInfo>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Lease {
    /// Returns a reusable HTTP/1.1 connection to the idle list.
    pub(crate) fn release(mut self) {
        if let (Some(sender), Some(pool)) = (self.sender.take(), self.pool.upgrade())
            && !sender.is_closed()
        {
            pool.put_idle(&self.key, sender, self.info.clone());
        }
    }
}

/// A sent request's response with its connection lease.
pub(crate) struct Sent {
    pub response: http::Response<Incoming>,
    pub lease: Lease,
    pub info: Arc<ConnInfo>,
    pub sent_at: Instant,
}

/// The connection pool.
pub(crate) struct Pool {
    tls: Arc<ClientConfig>,
    /// Per-partition copies of `tls` with their own session caches.
    tls_partitions: Mutex<HashMap<String, Arc<ClientConfig>>>,
    config: PoolConfig,
    hosts: Mutex<HashMap<PoolKey, HostState>>,
    dns_cache: Mutex<DnsCache>,
    next_id: AtomicU64,
}

/// Resolved addresses by (host, port), with the time of resolution.
type DnsCache = HashMap<(String, u16), (Instant, Vec<SocketAddr>)>;

/// A readable description of an error and its sources.
pub(crate) fn describe_error(error: &(dyn StdError + 'static)) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    let mut depth = 0;
    while let Some(inner) = source {
        let text = inner.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = inner.source();
        depth += 1;
        if depth > 8 {
            break;
        }
    }
    message
}

/// Maps a hyper request error to a [`NetError`].
pub(crate) fn map_hyper_error(error: &hyper::Error) -> NetError {
    let description = describe_error(error);
    if error.is_timeout() {
        NetError::Timeout {
            phase: TimeoutPhase::ResponseHead,
        }
    } else if error.is_parse() || error.is_parse_status() {
        NetError::Protocol(format!("invalid HTTP response: {description}"))
    } else if error.is_incomplete_message() {
        NetError::Protocol(format!(
            "connection closed before the message completed: {description}"
        ))
    } else {
        NetError::Protocol(description)
    }
}

/// Orders addresses per RFC 8305 §4: alternate families, starting with the
/// family of the first address the resolver returned.
fn interleave(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let first_is_v6 = addresses.first().is_some_and(SocketAddr::is_ipv6);
    let (mut primary, mut secondary): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|a| a.is_ipv6() == first_is_v6);
    primary.truncate(MAX_ADDRESSES);
    secondary.truncate(MAX_ADDRESSES);
    let mut out = Vec::with_capacity(primary.len() + secondary.len());
    let mut p = primary.into_iter();
    let mut s = secondary.into_iter();
    loop {
        match (p.next(), s.next()) {
            (None, None) => break,
            (a, b) => {
                out.extend(a);
                out.extend(b);
            }
        }
    }
    out.truncate(MAX_ADDRESSES);
    out
}

async fn connect_one(address: SocketAddr) -> io::Result<(TcpStream, SocketAddr)> {
    // The socket is created while no child process starts (see
    // `crate::creating_socket`: a renderer must not inherit it).
    let socket = crate::creating_socket(|| match address {
        SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4(),
        SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6(),
    })?;
    socket.connect(address).await.map(|s| (s, address))
}

/// Happy Eyeballs (RFC 8305 §5): start an attempt, start the next one when
/// an attempt fails or after the attempt delay, first success wins.
async fn happy_eyeballs(addresses: Vec<SocketAddr>) -> io::Result<(TcpStream, SocketAddr)> {
    let mut remaining = interleave(addresses).into_iter();
    let mut attempts = FuturesUnordered::new();
    let mut last_error: Option<io::Error> = None;
    loop {
        if attempts.is_empty() {
            match remaining.next() {
                Some(address) => attempts.push(connect_one(address)),
                None => {
                    return Err(last_error.unwrap_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "no addresses")
                    }));
                }
            }
        }
        let more = remaining.len() > 0;
        tokio::select! {
            result = attempts.next() => match result {
                Some(Ok(connected)) => return Ok(connected),
                Some(Err(error)) => {
                    last_error = Some(error);
                    if let Some(address) = remaining.next() {
                        attempts.push(connect_one(address));
                    }
                }
                None => {}
            },
            () = tokio::time::sleep(ATTEMPT_DELAY), if more => {
                if let Some(address) = remaining.next() {
                    attempts.push(connect_one(address));
                }
            }
        }
    }
}

impl Pool {
    pub(crate) fn new(tls: Arc<ClientConfig>, config: PoolConfig) -> Self {
        Self {
            tls,
            tls_partitions: Mutex::new(HashMap::new()),
            config,
            hosts: Mutex::new(HashMap::new()),
            dns_cache: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    /// The TLS configuration for a partition: the shared settings with a
    /// session cache of the partition's own, so that resumption never links
    /// two top-level sites.
    fn tls_config(&self, partition: &str) -> Arc<ClientConfig> {
        if partition.is_empty() {
            return self.tls.clone();
        }
        let mut partitions = lock(&self.tls_partitions);
        if let Some(config) = partitions.get(partition) {
            return config.clone();
        }
        if partitions.len() >= MAX_TLS_PARTITIONS {
            partitions.clear();
        }
        let mut config = (*self.tls).clone();
        config.resumption =
            rustls::client::Resumption::in_memory_sessions(TLS_SESSIONS_PER_PARTITION);
        let config = Arc::new(config);
        partitions.insert(partition.to_string(), config.clone());
        config
    }

    /// Periodically drops idle connections that expired or closed. Ends
    /// when the pool is dropped.
    pub(crate) async fn reap_idle(pool: Weak<Pool>) {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            let Some(pool) = pool.upgrade() else {
                return;
            };
            pool.prune();
        }
    }

    fn prune(&self) {
        let timeout = self.config.idle_timeout;
        let max = self.config.max_per_host.max(1);
        let mut hosts = lock(&self.hosts);
        hosts.retain(|_, host| {
            host.idle
                .retain(|c| !c.sender.is_closed() && c.since.elapsed() < timeout);
            if host
                .h2
                .as_ref()
                .is_some_and(|h| h.sender.is_closed() || h.last_used.elapsed() > timeout)
            {
                host.h2 = None;
            }
            if host
                .last_failure
                .as_ref()
                .is_some_and(|(at, _)| at.elapsed() > FAILURE_MEMORY)
            {
                host.last_failure = None;
            }
            let busy =
                host.limiter.available_permits() < max || host.connect_lock.try_lock().is_err();
            busy || !host.idle.is_empty() || host.h2.is_some()
        });
    }

    fn put_idle(&self, key: &PoolKey, sender: http1::SendRequest<Body>, info: Arc<ConnInfo>) {
        let mut hosts = lock(&self.hosts);
        let host = hosts
            .entry(key.clone())
            .or_insert_with(|| HostState::new(self.config.max_per_host));
        if host.idle.len() < self.config.max_idle_per_host {
            host.idle.push(IdleConn {
                sender,
                info,
                since: Instant::now(),
            });
        }
    }

    fn host_handles(
        &self,
        key: &PoolKey,
    ) -> (
        Arc<Semaphore>,
        Arc<tokio::sync::Mutex<()>>,
        Option<Protocol>,
    ) {
        let mut hosts = lock(&self.hosts);
        let host = hosts
            .entry(key.clone())
            .or_insert_with(|| HostState::new(self.config.max_per_host));
        (
            host.limiter.clone(),
            host.connect_lock.clone(),
            host.protocol,
        )
    }

    fn shared_h2(&self, key: &PoolKey) -> Option<Checkout> {
        let mut hosts = lock(&self.hosts);
        let (sender, info) = hosts.get_mut(key)?.live_h2()?;
        Some(Checkout {
            sender: Sender::H2(sender),
            info,
            reused: true,
            permit: None,
        })
    }

    /// Records the outcome of a new connection and turns it into a checkout.
    fn adopt(
        &self,
        key: &PoolKey,
        sender: Sender,
        info: Arc<ConnInfo>,
        permit: OwnedSemaphorePermit,
    ) -> Checkout {
        let mut hosts = lock(&self.hosts);
        let host = hosts
            .entry(key.clone())
            .or_insert_with(|| HostState::new(self.config.max_per_host));
        host.last_failure = None;
        match sender {
            Sender::H2(sender) => {
                host.protocol = Some(Protocol::H2);
                host.h2 = Some(SharedH2 {
                    sender: sender.clone(),
                    info: info.clone(),
                    last_used: Instant::now(),
                });
                // Multiplexed requests do not hold an HTTP/1.1 slot.
                drop(permit);
                Checkout {
                    sender: Sender::H2(sender),
                    info,
                    reused: false,
                    permit: None,
                }
            }
            Sender::H1(sender) => {
                if key.https {
                    host.protocol = Some(Protocol::Http1);
                }
                Checkout {
                    sender: Sender::H1(sender),
                    info,
                    reused: false,
                    permit: Some(permit),
                }
            }
        }
    }

    async fn checkout(&self, key: &PoolKey) -> Result<Checkout, NetError> {
        if let Some(shared) = self.shared_h2(key) {
            return Ok(shared);
        }
        let (limiter, connect_lock, protocol) = self.host_handles(key);
        if key.https && protocol != Some(Protocol::Http1) {
            // The protocol is unknown or HTTP/2: serialize establishment so
            // concurrent requests can share the resulting connection.
            let waiting_since = Instant::now();
            let _guard = connect_lock.lock().await;
            if let Some(shared) = self.shared_h2(key) {
                return Ok(shared);
            }
            let (known, failure) = {
                let hosts = lock(&self.hosts);
                let host = hosts.get(key);
                (
                    host.and_then(|h| h.protocol),
                    host.and_then(|h| h.last_failure.clone()),
                )
            };
            if let Some((at, error)) = failure
                && at >= waiting_since
            {
                // The attempt we waited for just failed; share its error.
                return Err(error);
            }
            if known != Some(Protocol::Http1) {
                let permit = limiter
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| NetError::ServiceUnavailable)?;
                return match self.connect(key).await {
                    Ok((sender, info)) => Ok(self.adopt(key, sender, info, permit)),
                    Err(error) => {
                        if let Some(host) = lock(&self.hosts).get_mut(key) {
                            host.last_failure = Some((Instant::now(), error.clone()));
                        }
                        Err(error)
                    }
                };
            }
            // Learned HTTP/1.1 while waiting: fall through without the lock.
        }

        // HTTP/1.1: take a per-host slot, then an idle connection or a new
        // one.
        let permit = limiter
            .acquire_owned()
            .await
            .map_err(|_| NetError::ServiceUnavailable)?;
        loop {
            let idle = lock(&self.hosts).get_mut(key).and_then(|h| h.idle.pop());
            let Some(mut idle) = idle else {
                break;
            };
            if idle.sender.is_closed() || idle.since.elapsed() >= self.config.idle_timeout {
                continue;
            }
            if let Ok(Ok(())) = tokio::time::timeout(IDLE_READY_TIMEOUT, idle.sender.ready()).await
            {
                return Ok(Checkout {
                    sender: Sender::H1(idle.sender),
                    info: idle.info,
                    reused: true,
                    permit: Some(permit),
                });
            }
        }
        let (sender, info) = self.connect(key).await?;
        Ok(self.adopt(key, sender, info, permit))
    }

    /// Resolves `host` with the system resolver, caching results for
    /// [`DNS_CACHE_TTL`] (the system resolver reports no TTLs; Chromium uses
    /// the same fixed lifetime for them).
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, NetError> {
        let cache_key = (host.to_string(), port);
        if let Some((at, addresses)) = lock(&self.dns_cache).get(&cache_key)
            && at.elapsed() < DNS_CACHE_TTL
        {
            return Ok(addresses.clone());
        }
        let resolved = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| NetError::Dns {
                host: host.to_string(),
                message: e.to_string(),
            })?;
        let addresses: Vec<SocketAddr> = resolved.collect();
        if addresses.is_empty() {
            return Err(NetError::Dns {
                host: host.to_string(),
                message: "no addresses found".into(),
            });
        }
        let mut cache = lock(&self.dns_cache);
        if cache.len() >= DNS_CACHE_ENTRIES {
            cache.retain(|_, (at, _)| at.elapsed() < DNS_CACHE_TTL);
            if cache.len() >= DNS_CACHE_ENTRIES {
                cache.clear();
            }
        }
        cache.insert(cache_key, (Instant::now(), addresses.clone()));
        Ok(addresses)
    }

    /// Establishes a new connection within the connect timeout.
    async fn connect(&self, key: &PoolKey) -> Result<(Sender, Arc<ConnInfo>), NetError> {
        match tokio::time::timeout(self.config.connect_timeout, self.connect_inner(key)).await {
            Ok(result) => result,
            Err(_) => Err(NetError::Timeout {
                phase: TimeoutPhase::Connect,
            }),
        }
    }

    async fn connect_inner(&self, key: &PoolKey) -> Result<(Sender, Arc<ConnInfo>), NetError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (addresses, dns) = match key.host.parse::<IpAddr>() {
            Ok(ip) => (vec![SocketAddr::new(ip, key.port)], None),
            Err(_) => {
                let start = Instant::now();
                let addresses = self.resolve(&key.host, key.port).await?;
                (addresses, Some((start, Instant::now())))
            }
        };
        let connect_start = Instant::now();
        let (tcp, remote_addr) = match happy_eyeballs(addresses).await {
            Ok(connected) => connected,
            Err(e) => {
                // The cached addresses may be stale; resolve afresh next time.
                lock(&self.dns_cache).remove(&(key.host.clone(), key.port));
                return Err(NetError::Connect {
                    host: key.host.clone(),
                    message: e.to_string(),
                });
            }
        };
        let connect = (connect_start, Instant::now());
        // Latency matters more than throughput for request/response.
        let _ = tcp.set_nodelay(true);

        if !key.https {
            let info = Arc::new(ConnInfo {
                id,
                remote_addr,
                h2: false,
                security: None,
                timing: ConnectTiming {
                    dns,
                    connect,
                    tls: None,
                },
            });
            let sender = handshake_h1(TokioIo::new(tcp), id).await?;
            return Ok((Sender::H1(sender), info));
        }

        let tls_start = Instant::now();
        let server_name = ServerName::try_from(key.host.clone()).map_err(|e| NetError::Tls {
            host: key.host.clone(),
            message: format!("invalid server name: {e}"),
        })?;
        let connector = tokio_rustls::TlsConnector::from(self.tls_config(&key.partition));
        let stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| NetError::Tls {
                host: key.host.clone(),
                message: describe_error(&e),
            })?;
        let tls = (tls_start, Instant::now());
        let (_, connection) = stream.get_ref();
        let h2 = connection.alpn_protocol() == Some(ALPN_H2);
        let info = Arc::new(ConnInfo {
            id,
            remote_addr,
            h2,
            security: Some(security_info(connection)),
            timing: ConnectTiming {
                dns,
                connect,
                tls: Some(tls),
            },
        });
        let io = TokioIo::new(stream);
        let sender = if h2 {
            Sender::H2(handshake_h2(io, id).await?)
        } else {
            Sender::H1(handshake_h1(io, id).await?)
        };
        Ok((sender, info))
    }

    /// Sends `request` (built for the connection's protocol by `build`),
    /// retrying once on a fresh connection when a reused one turns out to
    /// have been closed by the server before it read the request.
    ///
    /// Waiting for a per-host slot is unbounded (the caller's deadline and
    /// cancellation bound it), establishing a connection is bounded by the
    /// connect timeout, and the exchange (sending the request and receiving
    /// the response head, including any 1xx responses) by `head_timeout`.
    pub(crate) async fn send(
        self: &Arc<Self>,
        key: &PoolKey,
        build: &(dyn Fn(bool) -> Result<http::Request<Body>, NetError> + Send + Sync),
        on_connected: &mut (dyn FnMut(&ConnInfo, bool) + Send),
        head_timeout: Duration,
    ) -> Result<Sent, NetError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut checkout = self.checkout(key).await?;
            on_connected(&checkout.info, checkout.reused);
            let request = build(checkout.info.h2)?;
            // RFC 9110 §9.2.2: only idempotent requests are retried after
            // the connection broke mid-exchange (the server may have acted
            // on the request).
            let idempotent = matches!(
                *request.method(),
                http::Method::GET
                    | http::Method::HEAD
                    | http::Method::OPTIONS
                    | http::Method::TRACE
                    | http::Method::PUT
                    | http::Method::DELETE
            );
            let sent_at = Instant::now();
            let exchange = async {
                match &mut checkout.sender {
                    Sender::H1(sender) => match sender.ready().await {
                        Ok(()) => sender.send_request(request).await,
                        Err(e) => Err(e),
                    },
                    Sender::H2(sender) => match sender.ready().await {
                        Ok(()) => sender.send_request(request).await,
                        Err(e) => Err(e),
                    },
                }
            };
            let Ok(result) = tokio::time::timeout(head_timeout, exchange).await else {
                // Dropping the checkout closes an HTTP/1.1 connection whose
                // response never came (an HTTP/2 stream is reset).
                return Err(NetError::Timeout {
                    phase: TimeoutPhase::ResponseHead,
                });
            };
            match result {
                Ok(response) => {
                    let Checkout {
                        sender,
                        info,
                        permit,
                        ..
                    } = checkout;
                    let sender = match sender {
                        Sender::H1(s) => Some(s),
                        Sender::H2(_) => None,
                    };
                    return Ok(Sent {
                        response,
                        lease: Lease {
                            pool: Arc::downgrade(self),
                            key: key.clone(),
                            sender,
                            info: info.clone(),
                            _permit: permit,
                        },
                        info,
                        sent_at,
                    });
                }
                Err(error) => {
                    // `is_canceled`: the request was never written.
                    let stale_connection =
                        error.is_canceled() || (idempotent && error.is_incomplete_message());
                    if checkout.reused && stale_connection && attempt < 2 {
                        tracing::debug!("retrying on a new connection after: {error}");
                        if let Sender::H2(_) = checkout.sender
                            && let Some(host) = lock(&self.hosts).get_mut(key)
                        {
                            host.h2 = None;
                        }
                        continue;
                    }
                    return Err(map_hyper_error(&error));
                }
            }
        }
    }
}

async fn handshake_h1<T>(io: T, id: u64) -> Result<http1::SendRequest<Body>, NetError>
where
    T: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (sender, connection) = http1::Builder::new()
        // Leniency browsers apply to real-world servers.
        .allow_obsolete_multiline_headers_in_responses(true)
        .allow_spaces_after_header_name_in_responses(true)
        .ignore_invalid_headers_in_responses(true)
        .max_headers(MAX_HEADER_FIELDS)
        .max_header_size(MAX_HEAD_BYTES)
        .max_buf_size(1 << 20)
        .handshake(io)
        .await
        .map_err(|e| NetError::Protocol(describe_error(&e)))?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::debug!("HTTP/1.1 connection {id} ended: {error}");
        }
    });
    Ok(sender)
}

async fn handshake_h2<T>(io: T, id: u64) -> Result<http2::SendRequest<Body>, NetError>
where
    T: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (sender, connection) = http2::Builder::new(TokioExecutor::new())
        .timer(TokioTimer::new())
        .adaptive_window(true)
        .max_header_list_size(256 * 1024)
        .keep_alive_interval(Duration::from_secs(30))
        .keep_alive_timeout(Duration::from_secs(20))
        .handshake(io)
        .await
        .map_err(|e| NetError::Protocol(describe_error(&e)))?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::debug!("HTTP/2 connection {id} ended: {error}");
        }
    });
    Ok(sender)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_interleaving() {
        let v4 = |n: u8| SocketAddr::from(([10, 0, 0, n], 80));
        let v6 = |n: u16| SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, n], 80));
        assert_eq!(
            interleave(vec![v6(1), v6(2), v4(1), v4(2), v4(3)]),
            vec![v6(1), v4(1), v6(2), v4(2), v4(3)]
        );
        assert_eq!(interleave(vec![v4(1), v6(1)]), vec![v4(1), v6(1)]);
        assert!(interleave(Vec::new()).is_empty());
        let many: Vec<SocketAddr> = (0..100).map(|n| v4(n as u8)).collect();
        assert_eq!(interleave(many).len(), MAX_ADDRESSES);
    }

    #[test]
    fn pool_keys() {
        let key = PoolKey::from_url(&Url::parse("https://[::1]:8443/x").unwrap()).unwrap();
        assert_eq!(
            key,
            PoolKey {
                https: true,
                host: "::1".into(),
                port: 8443,
                partition: String::new(),
            }
        );
        let key = PoolKey::from_url(&Url::parse("http://Example.COM/").unwrap()).unwrap();
        assert_eq!(
            key,
            PoolKey {
                https: false,
                host: "example.com".into(),
                port: 80,
                partition: String::new(),
            }
        );
        assert!(PoolKey::from_url(&Url::parse("ftp://x/").unwrap()).is_err());
    }
}
