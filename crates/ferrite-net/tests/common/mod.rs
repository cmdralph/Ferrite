//! A scriptable raw-TCP HTTP/1.1 server (optionally over TLS, optionally
//! speaking HTTP/2 when ALPN selects `h2`) for offline integration tests.
//! It parses requests itself so tests can send arbitrary (also malformed)
//! responses and observe exactly what the client sent.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

/// A request as received by the server.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Which connection (1-based) carried it.
    pub connection: usize,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }
}

/// How the body is written.
#[derive(Clone, Debug)]
pub enum BodyKind {
    /// With a `Content-Length` (unless the handler set one).
    Fixed(Vec<u8>),
    /// `Transfer-Encoding: chunked`, with a pause between chunks.
    Chunked(Vec<Vec<u8>>, Duration),
    /// Raw bytes written verbatim instead of a formatted response, then the
    /// connection is closed.
    Raw(Vec<u8>),
    /// Raw bytes written verbatim; the connection stays open and serves the
    /// next request (for keep-alive desynchronization tests).
    RawKeepAlive(Vec<u8>),
    /// Like `RawKeepAlive`, then `later` is written after `pause` while the
    /// client may consider the connection idle.
    RawKeepAliveThen {
        first: Vec<u8>,
        pause: Duration,
        later: Vec<u8>,
    },
    /// Raw bytes written one byte at a time with `interval` between bytes,
    /// then the connection is closed (slowloris).
    Trickle { bytes: Vec<u8>, interval: Duration },
    /// `prefix`, then `filler` repeated until the client goes away.
    Endless { prefix: Vec<u8>, filler: Vec<u8> },
    /// Accept the request and never answer.
    Hang,
    /// Close the connection without answering.
    Close,
    /// Head with `Content-Length: total`, then `sent` bytes, then hang.
    Stall { total: usize, sent: Vec<u8> },
}

/// A scripted reply.
#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: BodyKind,
    pub delay: Duration,
    pub close: bool,
}

impl Reply {
    pub fn status(status: u16) -> Self {
        Self {
            status,
            reason: reason(status).to_string(),
            headers: Vec::new(),
            body: BodyKind::Fixed(Vec::new()),
            delay: Duration::ZERO,
            close: false,
        }
    }

    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self::status(200).body(body)
    }

    pub fn redirect(status: u16, location: &str) -> Self {
        Self::status(status).header("location", location)
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = BodyKind::Fixed(body.into());
        self
    }

    pub fn chunked(mut self, chunks: Vec<Vec<u8>>, pause: Duration) -> Self {
        self.body = BodyKind::Chunked(chunks, pause);
        self
    }

    pub fn raw(bytes: impl Into<Vec<u8>>) -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::Raw(bytes.into());
        reply.close = true;
        reply
    }

    pub fn raw_keep_alive_then(
        first: impl Into<Vec<u8>>,
        pause: Duration,
        later: impl Into<Vec<u8>>,
    ) -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::RawKeepAliveThen {
            first: first.into(),
            pause,
            later: later.into(),
        };
        reply
    }

    pub fn raw_keep_alive(bytes: impl Into<Vec<u8>>) -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::RawKeepAlive(bytes.into());
        reply
    }

    pub fn trickle(bytes: impl Into<Vec<u8>>, interval: Duration) -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::Trickle {
            bytes: bytes.into(),
            interval,
        };
        reply
    }

    pub fn endless(prefix: impl Into<Vec<u8>>, filler: impl Into<Vec<u8>>) -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::Endless {
            prefix: prefix.into(),
            filler: filler.into(),
        };
        reply
    }

    pub fn hang() -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::Hang;
        reply
    }

    pub fn close_without_response() -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::Close;
        reply
    }

    pub fn stall(total: usize, sent: impl Into<Vec<u8>>) -> Self {
        let mut reply = Self::status(200);
        reply.body = BodyKind::Stall {
            total,
            sent: sent.into(),
        };
        reply
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    pub fn close(mut self) -> Self {
        self.close = true;
        self.headers.push(("connection".into(), "close".into()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

pub type Handler = Arc<dyn Fn(&Recorded) -> Reply + Send + Sync>;

/// TLS settings for [`TestServer::start_tls`].
#[derive(Clone, Debug)]
pub struct TlsOptions {
    /// Which fixture certificate to present: `"localhost"` (SANs
    /// `localhost`, `127.0.0.1`, `::1`) or `"wrong"` (`wrong.example`).
    pub cert: &'static str,
    /// ALPN protocols the server accepts, in preference order.
    pub alpn: Vec<Vec<u8>>,
    /// Restrict the server to TLS 1.2.
    pub tls12_only: bool,
    /// Address to bind (`127.0.0.1:0` or `[::1]:0`).
    pub bind: &'static str,
}

impl Default for TlsOptions {
    fn default() -> Self {
        Self {
            cert: "localhost",
            alpn: vec![b"h2".to_vec(), b"http/1.1".to_vec()],
            tls12_only: false,
            bind: "127.0.0.1:0",
        }
    }
}

/// The DER bytes of a TLS fixture file in `tests/data/tls`.
pub fn tls_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/tls")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()))
}

fn server_tls_config(options: &TlsOptions) -> Arc<rustls::ServerConfig> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let cert = CertificateDer::from(tls_fixture(&format!("{}.cert.der", options.cert)));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(tls_fixture(&format!(
        "{}.key.der",
        options.cert
    ))));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(provider);
    let builder = if options.tls12_only {
        builder.with_protocol_versions(&[&rustls::version::TLS12])
    } else {
        builder.with_safe_default_protocol_versions()
    }
    .expect("versions");
    let mut config = builder
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("server certificate");
    config.alpn_protocols = options.alpn.clone();
    Arc::new(config)
}

/// The running server. Dropping it shuts it down.
pub struct TestServer {
    pub addr: SocketAddr,
    pub scheme: &'static str,
    pub requests: Arc<Mutex<Vec<Recorded>>>,
    pub connections: Arc<AtomicUsize>,
    pub open_connections: Arc<AtomicUsize>,
    pub max_open_connections: Arc<AtomicUsize>,
    /// TLS handshakes that completed.
    pub handshakes: Arc<AtomicUsize>,
    /// The SNI host name of every completed TLS handshake.
    pub server_names: Arc<Mutex<Vec<Option<String>>>>,
    /// Set when a request arrived while an earlier one on the same
    /// connection had not been answered (HTTP/1.1 pipelining).
    pub pipelined: Arc<AtomicBool>,
    _runtime: tokio::runtime::Runtime,
}

#[derive(Clone)]
struct Shared {
    handler: Handler,
    requests: Arc<Mutex<Vec<Recorded>>>,
    pipelined: Arc<AtomicBool>,
}

impl TestServer {
    pub fn start(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> Self {
        Self::launch("127.0.0.1:0", None, Arc::new(handler))
    }

    /// A server speaking TLS; ALPN `h2` selects the HTTP/2 server.
    pub fn start_tls(
        options: TlsOptions,
        handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let config = server_tls_config(&options);
        Self::launch(options.bind, Some(config), Arc::new(handler))
    }

    /// Like [`TestServer::start_tls`], but `None` when the address cannot be
    /// bound (e.g. no IPv6 loopback).
    pub fn try_start_tls(
        options: TlsOptions,
        handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static,
    ) -> Option<Self> {
        let probe = std::net::TcpListener::bind(options.bind).ok()?;
        drop(probe);
        Some(Self::start_tls(options, handler))
    }

    fn launch(bind: &str, tls: Option<Arc<rustls::ServerConfig>>, handler: Handler) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let listener = runtime.block_on(TcpListener::bind(bind)).expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(AtomicUsize::new(0));
        let max_open = Arc::new(AtomicUsize::new(0));
        let handshakes = Arc::new(AtomicUsize::new(0));
        let server_names = Arc::new(Mutex::new(Vec::new()));
        let pipelined = Arc::new(AtomicBool::new(false));
        let shared = Shared {
            handler,
            requests: requests.clone(),
            pipelined: pipelined.clone(),
        };
        let scheme = if tls.is_some() { "https" } else { "http" };
        {
            let connections = connections.clone();
            let open = open.clone();
            let max_open = max_open.clone();
            let handshakes = handshakes.clone();
            let server_names = server_names.clone();
            let acceptor = tls.map(tokio_rustls::TlsAcceptor::from);
            runtime.spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let id = connections.fetch_add(1, Ordering::SeqCst) + 1;
                    let now_open = open.fetch_add(1, Ordering::SeqCst) + 1;
                    max_open.fetch_max(now_open, Ordering::SeqCst);
                    let shared = shared.clone();
                    let open = open.clone();
                    let acceptor = acceptor.clone();
                    let handshakes = handshakes.clone();
                    let server_names = server_names.clone();
                    tokio::spawn(async move {
                        match acceptor {
                            None => serve(stream, id, shared).await,
                            Some(acceptor) => {
                                if let Ok(tls) = acceptor.accept(stream).await {
                                    handshakes.fetch_add(1, Ordering::SeqCst);
                                    server_names
                                        .lock()
                                        .unwrap()
                                        .push(tls.get_ref().1.server_name().map(str::to_string));
                                    let h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
                                    if h2 {
                                        serve_h2(tls, id, shared).await;
                                    } else {
                                        serve(tls, id, shared).await;
                                    }
                                }
                            }
                        }
                        open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
        }
        Self {
            addr,
            scheme,
            requests,
            connections,
            open_connections: open,
            max_open_connections: max_open,
            handshakes,
            server_names,
            pipelined,
            _runtime: runtime,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}://{}{}", self.scheme, self.addr, path)
    }

    /// The URL with `host` instead of the IP literal (same port).
    pub fn url_with_host(&self, host: &str, path: &str) -> String {
        format!("{}://{host}:{}{path}", self.scheme, self.addr.port())
    }

    pub fn origin(&self) -> String {
        format!("{}://{}", self.scheme, self.addr)
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn last(&self) -> Recorded {
        self.requests().last().cloned().expect("a request")
    }

    pub fn connection_count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    pub fn open_connection_count(&self) -> usize {
        self.open_connections.load(Ordering::SeqCst)
    }
}

async fn read_request<S: AsyncRead + Unpin>(
    stream: &mut S,
    buffer: &mut Vec<u8>,
    connection: usize,
) -> Option<Recorded> {
    let header_end = loop {
        if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break position;
        }
        let mut chunk = [0u8; 8192];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
        if buffer.len() > 1 << 20 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    buffer.drain(..header_end + 4);
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    let length: usize = headers
        .iter()
        .find(|(n, _)| n == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    while buffer.len() < length {
        let mut chunk = [0u8; 8192];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
    let body: Vec<u8> = buffer.drain(..length).collect();
    Some(Recorded {
        method,
        target,
        headers,
        body,
        connection,
    })
}

async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    connection: usize,
    shared: Shared,
) {
    let mut buffer = Vec::new();
    while let Some(request) = read_request(&mut stream, &mut buffer, connection).await {
        if !buffer.is_empty() {
            // Another request arrived before this one was answered.
            shared.pipelined.store(true, Ordering::SeqCst);
        }
        shared.requests.lock().unwrap().push(request.clone());
        let reply = (shared.handler)(&request);
        if !reply.delay.is_zero() {
            tokio::time::sleep(reply.delay).await;
        }
        let head_only = request.method == "HEAD";
        let mut head = format!("HTTP/1.1 {} {}\r\n", reply.status, reply.reason);
        let has_header = |name: &str| {
            reply
                .headers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(name))
        };
        for (name, value) in &reply.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        let write_ok = match &reply.body {
            BodyKind::Fixed(body) => {
                if !has_header("content-length") && !has_header("transfer-encoding") {
                    head.push_str(&format!("content-length: {}\r\n", body.len()));
                }
                head.push_str("\r\n");
                let mut out = head.into_bytes();
                if !head_only {
                    out.extend_from_slice(body);
                }
                stream.write_all(&out).await.is_ok() && stream.flush().await.is_ok()
            }
            BodyKind::Chunked(chunks, pause) => {
                head.push_str("transfer-encoding: chunked\r\n\r\n");
                let mut ok = stream.write_all(head.as_bytes()).await.is_ok();
                for chunk in chunks {
                    if !ok {
                        break;
                    }
                    let mut piece = format!("{:x}\r\n", chunk.len()).into_bytes();
                    piece.extend_from_slice(chunk);
                    piece.extend_from_slice(b"\r\n");
                    ok = stream.write_all(&piece).await.is_ok() && stream.flush().await.is_ok();
                    if !pause.is_zero() {
                        tokio::time::sleep(*pause).await;
                    }
                }
                ok && stream.write_all(b"0\r\n\r\n").await.is_ok() && stream.flush().await.is_ok()
            }
            BodyKind::Raw(bytes) => {
                let _ = stream.write_all(bytes).await;
                let _ = stream.flush().await;
                false
            }
            BodyKind::RawKeepAlive(bytes) => {
                stream.write_all(bytes).await.is_ok() && stream.flush().await.is_ok()
            }
            BodyKind::RawKeepAliveThen {
                first,
                pause,
                later,
            } => {
                let ok = stream.write_all(first).await.is_ok() && stream.flush().await.is_ok();
                tokio::time::sleep(*pause).await;
                ok && stream.write_all(later).await.is_ok() && stream.flush().await.is_ok()
            }
            BodyKind::Trickle { bytes, interval } => {
                for byte in bytes {
                    if stream.write_all(&[*byte]).await.is_err() || stream.flush().await.is_err() {
                        break;
                    }
                    tokio::time::sleep(*interval).await;
                }
                false
            }
            BodyKind::Endless { prefix, filler } => {
                let mut ok = stream.write_all(prefix).await.is_ok();
                // Bounded so that a client that keeps reading cannot keep
                // the test running forever (8 GiB of filler at most).
                let mut written: u64 = 0;
                while ok && !filler.is_empty() && written < 8 << 30 {
                    ok = stream.write_all(filler).await.is_ok();
                    written += filler.len() as u64;
                }
                false
            }
            BodyKind::Hang => {
                wait_for_close(&mut stream).await;
                false
            }
            BodyKind::Close => false,
            BodyKind::Stall { total, sent } => {
                head.push_str(&format!("content-length: {total}\r\n\r\n"));
                let mut out = head.into_bytes();
                out.extend_from_slice(sent);
                let _ = stream.write_all(&out).await;
                let _ = stream.flush().await;
                wait_for_close(&mut stream).await;
                false
            }
        };
        if !write_ok || reply.close {
            let _ = stream.shutdown().await;
            return;
        }
    }
}

/// Waits (at most an hour) until the client closes the connection, so that
/// tests can observe whether the client released it.
async fn wait_for_close<S: AsyncRead + Unpin>(stream: &mut S) {
    let mut sink = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3600);
    loop {
        match tokio::time::timeout_at(deadline, stream.read(&mut sink)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
            Ok(Ok(_)) => {}
        }
    }
}

/// Serves HTTP/2 on an established (TLS) connection. Only `Fixed` bodies
/// are supported; other body kinds send an empty body.
async fn serve_h2<S>(stream: S, connection: usize, shared: Shared)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let Ok(mut conn) = h2::server::handshake(stream).await else {
        return;
    };
    while let Some(accepted) = conn.accept().await {
        let Ok((request, mut respond)) = accepted else {
            return;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let (parts, mut body) = request.into_parts();
            let mut data = Vec::new();
            while let Some(chunk) = body.data().await {
                let Ok(chunk) = chunk else { break };
                let _ = body.flow_control().release_capacity(chunk.len());
                data.extend_from_slice(&chunk);
            }
            let mut headers: Vec<(String, String)> = parts
                .headers
                .iter()
                .map(|(n, v)| {
                    (
                        n.as_str().to_string(),
                        String::from_utf8_lossy(v.as_bytes()).into_owned(),
                    )
                })
                .collect();
            if let Some(authority) = parts.uri.authority() {
                headers.push(("host".into(), authority.to_string()));
            }
            let recorded = Recorded {
                method: parts.method.to_string(),
                target: parts
                    .uri
                    .path_and_query()
                    .map_or_else(|| "/".to_string(), ToString::to_string),
                headers,
                body: data,
                connection,
            };
            shared.requests.lock().unwrap().push(recorded.clone());
            let reply = (shared.handler)(&recorded);
            if !reply.delay.is_zero() {
                tokio::time::sleep(reply.delay).await;
            }
            let mut builder = http::Response::builder().status(reply.status);
            for (name, value) in &reply.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let Ok(response) = builder.body(()) else {
                return;
            };
            let body = match reply.body {
                BodyKind::Fixed(body) => body,
                _ => Vec::new(),
            };
            let Ok(mut send) = respond.send_response(response, body.is_empty()) else {
                return;
            };
            if !body.is_empty() {
                let _ = send.send_data(bytes::Bytes::from(body), true);
            }
        });
    }
}
