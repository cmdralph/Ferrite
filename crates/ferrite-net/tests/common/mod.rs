//! A scriptable raw-TCP HTTP/1.1 server for offline integration tests. It
//! parses requests itself so tests can send arbitrary (also malformed)
//! responses and observe exactly what the client sent.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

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
    /// Raw bytes written verbatim instead of a formatted response.
    Raw(Vec<u8>),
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

/// The running server. Dropping it shuts it down.
pub struct TestServer {
    pub addr: SocketAddr,
    pub requests: Arc<Mutex<Vec<Recorded>>>,
    pub connections: Arc<AtomicUsize>,
    pub open_connections: Arc<AtomicUsize>,
    pub max_open_connections: Arc<AtomicUsize>,
    _runtime: tokio::runtime::Runtime,
}

impl TestServer {
    pub fn start(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let listener = runtime
            .block_on(TcpListener::bind("127.0.0.1:0"))
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(AtomicUsize::new(0));
        let max_open = Arc::new(AtomicUsize::new(0));
        let handler: Handler = Arc::new(handler);
        {
            let requests = requests.clone();
            let connections = connections.clone();
            let open = open.clone();
            let max_open = max_open.clone();
            runtime.spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let id = connections.fetch_add(1, Ordering::SeqCst) + 1;
                    let now_open = open.fetch_add(1, Ordering::SeqCst) + 1;
                    max_open.fetch_max(now_open, Ordering::SeqCst);
                    let handler = handler.clone();
                    let requests = requests.clone();
                    let open = open.clone();
                    tokio::spawn(async move {
                        serve(stream, id, handler, requests).await;
                        open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
        }
        Self {
            addr,
            requests,
            connections,
            open_connections: open,
            max_open_connections: max_open,
            _runtime: runtime,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.addr)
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
}

async fn read_request(
    stream: &mut TcpStream,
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

async fn serve(
    mut stream: TcpStream,
    connection: usize,
    handler: Handler,
    requests: Arc<Mutex<Vec<Recorded>>>,
) {
    let mut buffer = Vec::new();
    while let Some(request) = read_request(&mut stream, &mut buffer, connection).await {
        requests.lock().unwrap().push(request.clone());
        let reply = handler(&request);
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
                stream.write_all(&out).await.is_ok()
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
                ok && stream.write_all(b"0\r\n\r\n").await.is_ok()
            }
            BodyKind::Raw(bytes) => {
                let _ = stream.write_all(bytes).await;
                false
            }
            BodyKind::Hang => {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                false
            }
            BodyKind::Close => false,
            BodyKind::Stall { total, sent } => {
                head.push_str(&format!("content-length: {total}\r\n\r\n"));
                let mut out = head.into_bytes();
                out.extend_from_slice(sent);
                let _ = stream.write_all(&out).await;
                let _ = stream.flush().await;
                tokio::time::sleep(Duration::from_secs(3600)).await;
                false
            }
        };
        if !write_ok || reply.close {
            let _ = stream.shutdown().await;
            return;
        }
    }
}
