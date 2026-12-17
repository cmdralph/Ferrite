//! Test support: a tiny threaded HTTP/1.1 server (one request per
//! connection, `Connection: close`), a fake [`EventSink`] that records
//! events and lets tests wait for them, and fixtures.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ferrite_engine::{EngineConfig, EngineEvent, EventSink, TabId, WebStorage};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{CompatLog, Size};
use ferrite_net::{NetConfig, NetService};

/// A request as the server saw it.
#[derive(Clone, Debug)]
pub struct Req {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Req {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A scripted response.
#[derive(Clone, Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub delay: Duration,
    /// Never answer (the connection stays open until the client leaves).
    pub hang: bool,
}

impl Resp {
    pub fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), content_type.into())],
            body: body.into(),
            delay: Duration::ZERO,
            hang: false,
        }
    }

    pub fn html(body: &str) -> Self {
        Self::new(200, "text/html; charset=utf-8", body)
    }

    pub fn redirect(status: u16, location: &str) -> Self {
        let mut r = Self::new(status, "text/plain", "");
        r.headers.push(("Location".into(), location.into()));
        r
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn delay(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }

    pub fn hang() -> Self {
        let mut r = Self::new(200, "text/html", "");
        r.hang = true;
        r
    }

    pub fn not_found() -> Self {
        Self::new(404, "text/plain", "")
    }
}

type Handler = Arc<dyn Fn(&Req) -> Resp + Send + Sync>;

/// A local HTTP server; dropping it stops accepting.
pub struct Server {
    pub addr: SocketAddr,
    requests: Arc<Mutex<Vec<Req>>>,
    stop: Arc<AtomicBool>,
}

impl Server {
    pub fn start(handler: impl Fn(&Req) -> Resp + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler: Handler = Arc::new(handler);
        {
            let requests = requests.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(stream) = stream else { continue };
                    let handler = handler.clone();
                    let requests = requests.clone();
                    let stop = stop.clone();
                    std::thread::spawn(move || serve(stream, &handler, &requests, &stop));
                }
            });
        }
        Self {
            addr,
            requests,
            stop,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    pub fn requests(&self) -> Vec<Req> {
        self.requests.lock().unwrap().clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.requests().into_iter().map(|r| r.path).collect()
    }

    pub fn count(&self, path: &str) -> usize {
        self.requests().iter().filter(|r| r.path == path).count()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn serve(stream: TcpStream, handler: &Handler, requests: &Mutex<Vec<Req>>, stop: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((n, v)) = h.split_once(':') {
            if n.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
            headers.push((n.trim().to_string(), v.trim().to_string()));
        }
    }
    let mut body = vec![0; content_length.min(1 << 20)];
    let _ = reader.read_exact(&mut body);
    let req = Req {
        method,
        path,
        headers,
        body,
    };
    requests.lock().unwrap().push(req.clone());
    let resp = handler(&req);
    let mut stream = stream;
    if resp.hang {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        return;
    }
    if !resp.delay.is_zero() {
        std::thread::sleep(resp.delay);
    }
    let reason = match resp.status {
        200 => "OK",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let mut head = format!("HTTP/1.1 {} {}\r\n", resp.status, reason);
    for (n, v) in &resp.headers {
        head.push_str(&format!("{n}: {v}\r\n"));
    }
    if resp.status != 304 {
        head.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes());
    if resp.status != 304 && req.method != "HEAD" {
        let _ = stream.write_all(&resp.body);
    }
    let _ = stream.flush();
}

/// Records events; tests wait on predicates over the recorded list.
#[derive(Default)]
pub struct FakeSink {
    events: Mutex<Vec<EngineEvent>>,
    changed: Condvar,
}

impl EventSink for FakeSink {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        self.events.lock().unwrap().push(event);
        self.changed.notify_all();
    }
}

impl FakeSink {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn events(&self) -> Vec<EngineEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.events.lock().unwrap().clear();
    }

    /// Wait until `pred` holds for the recorded events (10 s).
    pub fn wait_for(&self, what: &str, pred: impl Fn(&[EngineEvent]) -> bool) -> Vec<EngineEvent> {
        self.wait_for_within(Duration::from_secs(10), what, pred)
    }

    /// Wait until `pred` holds for the recorded events, at most `timeout`
    /// (tests of processes on a busy machine).
    pub fn wait_for_within(
        &self,
        timeout: Duration,
        what: &str,
        pred: impl Fn(&[EngineEvent]) -> bool,
    ) -> Vec<EngineEvent> {
        let deadline = Instant::now() + timeout;
        let mut events = self.events.lock().unwrap();
        loop {
            if pred(&events) {
                return events.clone();
            }
            let now = Instant::now();
            if now >= deadline {
                panic!(
                    "timed out waiting for {what}; events: {:#?}",
                    summarize(&events)
                );
            }
            // Short slices: predicates may also depend on outside state.
            let slice = (deadline - now).min(Duration::from_millis(20));
            events = self.changed.wait_timeout(events, slice).unwrap().0;
        }
    }

    /// Wait for `LoadFinished` or `LoadFailed`.
    pub fn wait_loaded(&self) -> Vec<EngineEvent> {
        self.wait_for("load end", |e| {
            e.iter().any(|e| {
                matches!(
                    e,
                    EngineEvent::LoadFinished | EngineEvent::LoadFailed { .. }
                )
            })
        })
    }

    /// Wait for `LoadFinished` specifically.
    pub fn wait_finished(&self) -> Vec<EngineEvent> {
        self.wait_for("LoadFinished", |e| {
            e.iter().any(|e| matches!(e, EngineEvent::LoadFinished))
        })
    }

    pub fn committed_urls(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                EngineEvent::Committed { url, .. } => Some(url),
                _ => None,
            })
            .collect()
    }

    /// The URLs the UI was told the document is at: new documents
    /// (`Committed`) and same-document changes (`DocumentUrlChanged`).
    pub fn document_urls(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                EngineEvent::Committed { url, .. }
                | EngineEvent::DocumentUrlChanged { url, .. } => Some(url),
                _ => None,
            })
            .collect()
    }

    pub fn titles(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                EngineEvent::TitleChanged(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    pub fn frames(&self) -> usize {
        self.events()
            .iter()
            .filter(|e| matches!(e, EngineEvent::Frame(_)))
            .count()
    }

    pub fn last_history(&self) -> Option<(bool, bool)> {
        self.events().into_iter().rev().find_map(|e| match e {
            EngineEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
            } => Some((can_go_back, can_go_forward)),
            _ => None,
        })
    }
}

/// What the address bar shows after `events`, as the UI keeps it: the URL
/// of the newest `Committed` or `DocumentUrlChanged`, or of a
/// `NavigationStarted` the user started.
pub fn address_bar(events: &[EngineEvent]) -> Option<String> {
    events.iter().fold(None, |bar, e| match e {
        EngineEvent::Committed { url, .. } | EngineEvent::DocumentUrlChanged { url, .. } => {
            Some(url.clone())
        }
        EngineEvent::NavigationStarted {
            url,
            browser_initiated: true,
        } => Some(url.clone()),
        _ => bar,
    })
}

/// A one-line description of each event (frames are large).
pub fn summarize(events: &[EngineEvent]) -> Vec<String> {
    events
        .iter()
        .map(|e| match e {
            EngineEvent::Frame(f) => format!("Frame#{} damage={:?}", f.epoch, f.damage),
            EngineEvent::Favicon(f) => {
                format!("Favicon({:?})", f.as_ref().map(|d| (d.width, d.height)))
            }
            other => format!("{other:?}"),
        })
        .collect()
}

pub fn net() -> Arc<NetService> {
    NetService::new(NetConfig {
        worker_threads: 1,
        ..NetConfig::default()
    })
    .unwrap()
}

pub fn config(net: Arc<NetService>) -> EngineConfig {
    EngineConfig {
        net,
        text: Arc::new(AhemFont),
        search_url: "https://search.example/?q=%s".into(),
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        compat: CompatLog::new(),
        script: None,
        storage: WebStorage::in_memory(),
    }
}

/// A solid PNG.
pub fn png(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbaImage::new(width, height);
    for p in img.pixels_mut() {
        *p = image::Rgba([200, 30, 30, 255]);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// `data:image/png;base64,...` for a solid PNG.
pub fn png_data_url(width: u32, height: u32) -> String {
    format!("data:image/png;base64,{}", base64(&png(width, height)))
}

pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}
