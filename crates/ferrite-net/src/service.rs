//! The network service: configuration, the shared runtime, and the public
//! fetch entry points.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use tokio::runtime::{Handle, Runtime};

use crate::cache::HttpCache;
use crate::clock::{Clock, SystemClock};
use crate::cookies::CookieJar;
use crate::cors::PreflightCache;
use crate::error::NetError;
use crate::fetch;
use crate::handle::{CancelOnDrop, Canceller, Collector, FetchEvent, FetchEventSink, FetchHandle};
use crate::hooks::{Hooks, NetObserver, RequestInterceptor, SchemeHandler};
use crate::pool::{Pool, PoolConfig};
use crate::psl::PublicSuffixList;
use crate::request::Request;
use crate::response::{RequestId, Response};
use crate::tls::client_config;

/// Network configuration.
#[derive(Clone)]
pub struct NetConfig {
    /// The `User-Agent` header.
    pub user_agent: String,
    /// The `Accept-Language` header (omitted when empty).
    pub accept_language: String,
    /// HTTPS-Only mode: `http:` URLs (and redirect targets) are upgraded
    /// to `https:`; loopback hosts are exempt.
    pub https_only: bool,
    /// Hosts exempt from HTTPS-Only mode (exact, case-insensitive).
    pub https_only_exempt_hosts: Vec<String>,
    /// Block cookies for requests whose site differs from the top-level
    /// site.
    pub block_third_party_cookies: bool,
    /// Deadline for DNS + TCP + TLS of a new connection.
    pub connect_timeout: Duration,
    /// Deadline from handing a request to a connection until its response
    /// head (any 1xx responses included) has arrived. Time spent queued for
    /// a per-host connection slot is not counted (the per-request
    /// [`crate::Request::timeout`] bounds it), and setting up a new
    /// connection is bounded by `connect_timeout`.
    pub request_timeout: Duration,
    /// Maximum gap between response body chunks. A server that keeps
    /// trickling data is bounded only by [`crate::Request::timeout`] and
    /// `max_body_size`.
    pub body_idle_timeout: Duration,
    /// Redirect limit (Fetch uses 20).
    pub max_redirects: u32,
    /// Maximum decoded body size.
    pub max_body_size: u64,
    /// HTTP cache capacity in bytes (0 disables the cache).
    pub cache_capacity: usize,
    /// Largest single response body the cache stores.
    pub cache_max_entry_size: usize,
    /// Concurrent HTTP/1.1 requests per origin (browsers use 6).
    pub max_connections_per_host: usize,
    /// Idle HTTP/1.1 connections kept per origin.
    pub max_idle_connections_per_host: usize,
    /// How long idle connections are kept.
    pub pool_idle_timeout: Duration,
    /// Worker threads of the network runtime.
    pub worker_threads: usize,
    /// Extra trusted root certificates (DER), e.g. for enterprise roots.
    pub additional_root_certificates: Vec<Vec<u8>>,
    /// Wall clock for cookie expiry and cache freshness.
    pub clock: Arc<dyn Clock>,
}

fn default_user_agent() -> String {
    let platform = if cfg!(target_os = "macos") {
        "Macintosh; Intel Mac OS X 10_15_7"
    } else if cfg!(target_os = "windows") {
        "Windows NT 10.0; Win64; x64"
    } else {
        "X11; Linux x86_64"
    };
    format!(
        "Mozilla/5.0 ({platform}) AppleWebKit/537.36 (KHTML, like Gecko) Ferrite/{} Safari/537.36",
        env!("CARGO_PKG_VERSION")
    )
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            user_agent: default_user_agent(),
            accept_language: "en-US,en;q=0.9".to_string(),
            https_only: false,
            https_only_exempt_hosts: Vec::new(),
            block_third_party_cookies: true,
            connect_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(60),
            body_idle_timeout: Duration::from_secs(60),
            max_redirects: 20,
            max_body_size: 1 << 30,
            cache_capacity: 64 << 20,
            cache_max_entry_size: 8 << 20,
            max_connections_per_host: 6,
            max_idle_connections_per_host: 6,
            pool_idle_timeout: Duration::from_secs(90),
            worker_threads: 2,
            additional_root_certificates: Vec::new(),
            clock: Arc::new(SystemClock),
        }
    }
}

impl fmt::Debug for NetConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetConfig")
            .field("user_agent", &self.user_agent)
            .field("accept_language", &self.accept_language)
            .field("https_only", &self.https_only)
            .field("https_only_exempt_hosts", &self.https_only_exempt_hosts)
            .field("block_third_party_cookies", &self.block_third_party_cookies)
            .field("connect_timeout", &self.connect_timeout)
            .field("request_timeout", &self.request_timeout)
            .field("body_idle_timeout", &self.body_idle_timeout)
            .field("max_redirects", &self.max_redirects)
            .field("max_body_size", &self.max_body_size)
            .field("cache_capacity", &self.cache_capacity)
            .field("cache_max_entry_size", &self.cache_max_entry_size)
            .field("max_connections_per_host", &self.max_connections_per_host)
            .field(
                "max_idle_connections_per_host",
                &self.max_idle_connections_per_host,
            )
            .field("pool_idle_timeout", &self.pool_idle_timeout)
            .field("worker_threads", &self.worker_threads)
            .field(
                "additional_root_certificates",
                &self.additional_root_certificates.len(),
            )
            .field("clock", &self.clock)
            .finish()
    }
}

/// State shared by every fetch task.
pub(crate) struct Inner {
    pub config: NetConfig,
    pub pool: Arc<Pool>,
    pub cookies: Arc<CookieJar>,
    pub cache: Arc<HttpCache>,
    pub preflight: PreflightCache,
    pub hooks: Hooks,
    next_id: AtomicU64,
}

impl Inner {
    fn next_id(&self) -> RequestId {
        RequestId(self.next_id.fetch_add(1, Ordering::Relaxed))
    }
}

/// The network service. Owns a multi-threaded tokio runtime (threads named
/// `ferrite-net`), the connection pool, the cookie jar and the HTTP cache.
/// Cheap to share via `Arc`; every method is thread-safe and none needs an
/// async context.
pub struct NetService {
    runtime: Option<Runtime>,
    handle: Handle,
    inner: Arc<Inner>,
}

impl fmt::Debug for NetService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetService")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

/// Sends the collected result through a oneshot (used by
/// [`NetService::fetch_async`]).
struct OneshotSink {
    collector: Collector,
    sender: Option<tokio::sync::oneshot::Sender<Result<Response, NetError>>>,
}

impl FetchEventSink for OneshotSink {
    fn deliver(&mut self, event: FetchEvent) -> bool {
        let Some(sender) = &self.sender else {
            return false;
        };
        if sender.is_closed() {
            return false;
        }
        if let Some(result) = self.collector.accept(event)
            && let Some(sender) = self.sender.take()
        {
            let _ = sender.send(result);
        }
        true
    }
}

impl NetService {
    /// Starts the service.
    pub fn new(config: NetConfig) -> Result<Arc<Self>, NetError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(config.worker_threads.max(1))
            .thread_name("ferrite-net")
            .enable_all()
            .build()
            .map_err(|e| NetError::Io(format!("cannot start the network runtime: {e}")))?;
        let handle = runtime.handle().clone();
        let tls = client_config(&config.additional_root_certificates)?;
        let pool = Arc::new(Pool::new(
            tls,
            PoolConfig {
                connect_timeout: config.connect_timeout,
                max_per_host: config.max_connections_per_host.max(1),
                idle_timeout: config.pool_idle_timeout,
                max_idle_per_host: config.max_idle_connections_per_host,
            },
        ));
        handle.spawn(Pool::reap_idle(Arc::downgrade(&pool)));
        // Parse the Public Suffix List off the critical path of the first
        // fetch.
        drop(handle.spawn_blocking(|| PublicSuffixList::global().len()));
        let cookies = Arc::new(CookieJar::new(
            config.clock.clone(),
            config.block_third_party_cookies,
        ));
        let cache = Arc::new(HttpCache::new(
            config.clock.clone(),
            config.cache_capacity,
            config.cache_max_entry_size,
        ));
        let inner = Arc::new(Inner {
            config,
            pool,
            cookies,
            cache,
            preflight: PreflightCache::default(),
            hooks: Hooks::default(),
            next_id: AtomicU64::new(1),
        });
        Ok(Arc::new(Self {
            runtime: Some(runtime),
            handle,
            inner,
        }))
    }

    /// The configuration the service was started with.
    pub fn config(&self) -> &NetConfig {
        &self.inner.config
    }

    /// The cookie jar (also used for `document.cookie` and settings UI).
    pub fn cookies(&self) -> &Arc<CookieJar> {
        &self.inner.cookies
    }

    /// The HTTP cache.
    pub fn cache(&self) -> &Arc<HttpCache> {
        &self.inner.cache
    }

    /// Installs (or removes) the request interceptor.
    pub fn set_interceptor(&self, interceptor: Option<Arc<dyn RequestInterceptor>>) {
        self.inner.hooks.set_interceptor(interceptor);
    }

    /// Adds a network observer.
    pub fn add_observer(&self, observer: Arc<dyn NetObserver>) {
        self.inner.hooks.add_observer(observer);
    }

    /// Removes a previously added observer.
    pub fn remove_observer(&self, observer: &Arc<dyn NetObserver>) {
        self.inner.hooks.remove_observer(observer);
    }

    /// Registers the handler for an app scheme such as `ferrite`. Built-in
    /// schemes (`http`, `https`, `data`, `file`, `about`, ...) cannot be
    /// overridden.
    pub fn register_scheme_handler(
        &self,
        scheme: &str,
        handler: Arc<dyn SchemeHandler>,
    ) -> Result<(), NetError> {
        self.inner.hooks.register_scheme(scheme, handler)
    }

    /// Starts a fetch whose events go to `sink`. Returns the request id and
    /// a canceller.
    pub fn fetch_with_sink(
        &self,
        request: Request,
        sink: impl FetchEventSink,
    ) -> (RequestId, Canceller) {
        let id = self.inner.next_id();
        let canceller = Canceller::default();
        let task_canceller = canceller.clone();
        let inner = self.inner.clone();
        self.handle.spawn(async move {
            let mut sink = sink;
            fetch::run(inner, request, id, &mut sink, task_canceller).await;
        });
        (id, canceller)
    }

    /// Starts a fetch whose events arrive on a `std::sync::mpsc` channel.
    pub fn fetch(&self, request: Request) -> FetchHandle {
        let (sender, receiver) = mpsc::channel();
        let (id, canceller) = self.fetch_with_sink(request, sender);
        FetchHandle::new(id, receiver, canceller)
    }

    /// Starts a fetch whose events are passed to `callback` on a network
    /// thread; returning `false` cancels the fetch.
    pub fn fetch_with_callback(
        &self,
        request: Request,
        callback: impl FnMut(FetchEvent) -> bool + Send + 'static,
    ) -> (RequestId, Canceller) {
        let boxed: Box<dyn FnMut(FetchEvent) -> bool + Send> = Box::new(callback);
        self.fetch_with_sink(request, boxed)
    }

    /// Fetches and collects the whole response. Usable from any async
    /// executor (the work runs on the service's runtime). Dropping the
    /// future cancels the fetch.
    pub async fn fetch_async(&self, request: Request) -> Result<Response, NetError> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sink = OneshotSink {
            collector: Collector::default(),
            sender: Some(sender),
        };
        let (_, canceller) = self.fetch_with_sink(request, sink);
        // An abandoned future cancels its fetch.
        let mut guard = CancelOnDrop(Some(canceller));
        let result = receiver.await.unwrap_or(Err(NetError::ServiceUnavailable));
        guard.disarm();
        result
    }

    /// Fetches and blocks until the whole response is collected. For CLI
    /// tools and tests; must not be called from an async context.
    pub fn fetch_blocking(&self, request: Request) -> Result<Response, NetError> {
        self.fetch(request).wait()
    }
}

impl Drop for NetService {
    fn drop(&mut self) {
        // Never block: this may run on any thread, even inside another
        // runtime. Outstanding fetches end and their receivers disconnect.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}
