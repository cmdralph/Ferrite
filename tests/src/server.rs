//! A loopback HTTP server for the vendored WPT tree.
//!
//! testharness.js tests are served from `http://127.0.0.1:<port>/`, as WPT
//! serves them from `http://web-platform.test:8000/`. Many of them need an
//! HTTP origin: the engine rightly blocks `fetch()` and `XMLHttpRequest` from
//! `file:` pages (the html5lib variants of `html/syntax/parsing`), and a few
//! tests look at their own URL, MIME types, headers or origin.
//!
//! What it serves, and what it refuses:
//! - It binds `127.0.0.1` on a port the system chooses, and nothing else. It
//!   answers `GET` and `HEAD` (HTTP/1.1, one request per connection: every
//!   response says `Connection: close`); any other method gets 405.
//! - Only regular files below the WPT root, found by a path whose components
//!   are plain names (percent-decoded first; `.`, `..`, empty components, a
//!   `\` or a NUL are 404), after the path has been
//!   canonicalized: a symlink that leaves the root is 404, one that stays
//!   inside is followed. One file is served from outside the root: the
//!   report script `/resources/testharnessreport.js` comes from
//!   `tests/resources` ([`crate::paths`]). A directory with a trailing `/`
//!   serves its `index.html`. `.headers` files and Python handlers are never
//!   served.
//! - `Content-Type` by extension ([`mime_for`], the types WPT's server gives
//!   these files; unknown extensions are `application/octet-stream`). No
//!   charset is added to a type: as on WPT's server, the document or a
//!   `.headers` file says it.
//! - A `.headers` file next to a file (`x.html.headers`) sets or replaces
//!   response headers, one `Name: value` per line (blank lines and lines
//!   without a `:` are ignored; `Content-Length`, `Connection` and
//!   `Transfer-Encoding` are not settable). Not supported: wptserve's
//!   `.sub.headers`; the values of a `.headers` file next to a `.sub.` file
//!   are substituted like the file.
//! - `.any.html` / `.window.html` documents are built from the `.any.js` /
//!   `.window.js` file as wptserve builds them ([`crate::testharness::any_wrapper`]);
//!   worker variants (`.any.worker.html`, ...) are not served.
//! - Substitution in files with `.sub.` in the name ([`substitute`]):
//!   `{{host}}` (`127.0.0.1`), `{{ports[http][0]}}`, `{{location[server]}}`,
//!   `{{location[scheme]}}`, `{{location[host]}}`, `{{location[hostname]}}`,
//!   `{{location[port]}}`, `{{location[path]}}`, `{{location[query]}}` and
//!   `{{GET[name]}}` (HTML-escaped in markup documents). Anything else
//!   (`domains`, `hosts`, other ports, `headers`, `uuid()`, `file_hash()`,
//!   variables) makes the response a 500 that names it; discovery sees such
//!   files first ([`unsupported_substitution`]) and does not run their
//!   tests. There is only one host and one origin: tests that need
//!   `www1.web-platform.test` and the like cannot run, nor can `.https.`,
//!   `.h2.` and `.www.` tests.
//! - Not run: Python handlers (`.py`; WPT's `stash`, `slow.py`, ...: 404),
//!   `.asis` files, byte ranges, conditional requests, compression,
//!   keep-alive, TLS and WebSockets. A request that finds nothing is
//!   recorded ([`Server::take_misses`]): the runner puts what a test asked
//!   for in vain in the test's notes.
//!
//! Requests come from the page under test, so they are hostile input: the
//! request head is bounded (16 KiB, 100 headers), reads and writes have a
//! timeout, at most [`MAX_CONNECTIONS`] connections run at once (each in its
//! own thread), a file over [`MAX_FILE_BYTES`] is not served, and nothing in
//! a request chooses a file outside the root, a header name or a status.

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use url::Url;

use crate::paths::{Locations, REPORT_SCRIPT_PATH};
use crate::testharness;

/// The host the server listens on and its pages are loaded from.
pub const HOST: &str = "127.0.0.1";
/// What `127.0.0.1:<port>` is called in anything stored or compared
/// ([`neutralize_origin`]): WPT's own host and first HTTP port.
pub const NEUTRAL_HOST_PORT: &str = "web-platform.test:8000";
/// Most connections served at once; more are closed at once.
pub const MAX_CONNECTIONS: usize = 64;
/// Largest file that is served, in bytes.
pub const MAX_FILE_BYTES: u64 = 64 << 20;
/// Longest request line or header line, in bytes.
const MAX_LINE: usize = 8 << 10;
/// Most header lines of a request.
const MAX_HEADERS: usize = 100;
/// Most bytes of a request head.
const MAX_HEAD_BYTES: usize = 16 << 10;
/// Largest `.headers` file read, in bytes.
const MAX_HEADERS_FILE: u64 = 16 << 10;
/// How long a connection may take to send its request or take the response.
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// Most distinct requests kept for [`Server::take_misses`].
const MAX_MISSES: usize = 64;
/// Bytes of an unwanted request body read (and dropped) before closing.
const MAX_DRAIN: usize = 64 << 10;

/// The server. Dropping it stops it; connections in flight finish.
pub struct Server {
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
}

struct Shared {
    /// The canonical WPT root.
    root: PathBuf,
    /// The canonical `testharnessreport.js` served for
    /// `/resources/testharnessreport.js`.
    report_script: Option<PathBuf>,
    addr: SocketAddr,
    stop: AtomicBool,
    active: AtomicUsize,
    misses: Mutex<BTreeSet<String>>,
}

impl Server {
    /// Serve the WPT tree of `locations`, with the report script of its
    /// `tests/resources`.
    pub fn for_locations(locations: &Locations) -> Result<Self, String> {
        Self::start(
            &locations.wpt_root,
            Some(&locations.resources_dir.join("testharnessreport.js")),
        )
    }

    /// Serve the files below `root` (and `report_script` as
    /// `/resources/testharnessreport.js`) on a free port of `127.0.0.1`.
    pub fn start(root: &Path, report_script: Option<&Path>) -> Result<Self, String> {
        let root = std::fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let report_script = report_script.and_then(|p| std::fs::canonicalize(p).ok());
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| format!("cannot bind {HOST}: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("local address: {e}"))?;
        let shared = Arc::new(Shared {
            root,
            report_script,
            addr,
            stop: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            misses: Mutex::new(BTreeSet::new()),
        });
        let accept = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("wpt-http".into())
                .spawn(move || accept_loop(&listener, &shared))
                .map_err(|e| format!("cannot start the server thread: {e}"))?
        };
        Ok(Self {
            shared,
            accept: Some(accept),
        })
    }

    /// The port the server listens on.
    pub fn port(&self) -> u16 {
        self.shared.addr.port()
    }

    /// `http://127.0.0.1:<port>` (no trailing slash).
    pub fn origin(&self) -> String {
        format!("http://{HOST}:{}", self.port())
    }

    /// The URL a WPT test id (or file id) is served at, with the id's
    /// `?query` and `#fragment`. `None` for an id that is not below the WPT
    /// root (`ferrite/…`, `about:blank`) or is malformed.
    pub fn url_for_id(&self, locations: &Locations, id: &str) -> Option<Url> {
        let file_url = locations.url_for_id(id)?;
        let rel = file_url
            .path()
            .strip_prefix(locations.wpt_root_url().path())?;
        let mut url = Url::parse(&format!("{}/", self.origin())).ok()?;
        url.set_path(rel);
        url.set_query(file_url.query());
        url.set_fragment(file_url.fragment());
        Some(url)
    }

    /// The requests that found nothing since the last call (sorted, each
    /// once, at most [`MAX_MISSES`]): `not found: /path`, `no Python handler
    /// for /path.py`, `not served: /path` for what is refused.
    pub fn take_misses(&self) -> Vec<String> {
        let mut set = self
            .shared
            .misses
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *set).into_iter().collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // Wake the accept call.
        let _ = TcpStream::connect_timeout(&self.shared.addr, Duration::from_secs(1));
        if let Some(h) = self.accept.take() {
            let _ = h.join();
        }
    }
}

/// `text` with every `127.0.0.1:<port>` replaced by [`NEUTRAL_HOST_PORT`]
/// (not when more digits follow the port).
pub fn neutralize_origin(text: &str, port: u16) -> String {
    let needle = format!("{HOST}:{port}");
    if !text.contains(&needle) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(&needle) {
        out.push_str(&rest[..i]);
        let after = &rest[i + needle.len()..];
        if after.starts_with(|c: char| c.is_ascii_digit()) {
            out.push_str(&needle);
        } else {
            out.push_str(NEUTRAL_HOST_PORT);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------
// Connections.
// ---------------------------------------------------------------------

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else { continue };
        if shared.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            shared.active.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let conn = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("wpt-http-conn".into())
            .spawn(move || {
                let _release = Release(&conn.active);
                let _ = serve(&conn, stream);
            });
        if spawned.is_err() {
            shared.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Gives a connection's slot back, also when the thread panics.
struct Release<'a>(&'a AtomicUsize);

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A parsed request head.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    method: String,
    /// The request target as sent (origin form: starts with `/`).
    target: String,
    /// The request has a body (`Content-Length` above 0 or chunked).
    has_body: bool,
}

/// Why a request head was refused: the status to answer with.
type Refusal = (u16, &'static str);

/// Read one line (up to and including `\n`) of at most `max` bytes.
/// `Ok(None)` at end of input before any byte.
fn read_line<R: BufRead>(reader: &mut R, max: usize) -> Result<Option<Vec<u8>>, Refusal> {
    let mut line = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX);
    let n = reader
        .by_ref()
        .take(limit)
        .read_until(b'\n', &mut line)
        .map_err(|_| (400, "unreadable request"))?;
    if n == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err((431, "line too long or incomplete"));
    }
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    Ok(Some(line))
}

/// Read a request head. `Ok(None)`: the client closed without sending.
fn read_request<R: BufRead>(reader: &mut R) -> Result<Option<Request>, Refusal> {
    let Some(line) = read_line(reader, MAX_LINE)? else {
        return Ok(None);
    };
    let line = std::str::from_utf8(&line).map_err(|_| (400, "request line is not text"))?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err((400, "malformed request line"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err((505, "only HTTP/1.x"));
    }
    let mut has_body = false;
    let mut total = line.len();
    for count in 0.. {
        if count >= MAX_HEADERS {
            return Err((431, "too many headers"));
        }
        let Some(header) = read_line(reader, MAX_LINE)? else {
            return Err((400, "request head is incomplete"));
        };
        if header.is_empty() {
            break;
        }
        total += header.len();
        if total > MAX_HEAD_BYTES {
            return Err((431, "request head too large"));
        }
        let header = String::from_utf8_lossy(&header);
        if let Some((name, value)) = header.split_once(':') {
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                has_body |= value.parse::<u64>().map_or(true, |n| n > 0);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                has_body = true;
            }
        }
    }
    Ok(Some(Request {
        method: method.to_string(),
        target: target.to_string(),
        has_body,
    }))
}

/// A response to write.
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn text(status: u16, message: &str) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())],
            body: format!("{status} {}: {message}\n", reason(status)).into_bytes(),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    }
}

fn serve(shared: &Shared, stream: TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let (request, response) = match read_request(&mut reader) {
        Ok(Some(r)) => {
            let response = shared.respond(&r);
            (Some(r), response)
        }
        Ok(None) => return Ok(()),
        Err((status, why)) => (None, Response::text(status, why)),
    };
    let head_only = request.as_ref().is_some_and(|r| r.method == "HEAD");
    write_response(&stream, &response, head_only)?;
    // A body the client is still sending is read and dropped (a bounded
    // amount), so that closing does not reset the connection before the
    // client has read the answer.
    if request.as_ref().is_none_or(|r| r.has_body) {
        let _ = stream.shutdown(Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut sink = [0u8; 4096];
        let mut drained = 0;
        while drained < MAX_DRAIN {
            match reader.read(&mut sink) {
                Ok(0) | Err(_) => break,
                Ok(n) => drained += n,
            }
        }
    }
    Ok(())
}

fn write_response(mut stream: &TcpStream, response: &Response, head_only: bool) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        reason(response.status),
        response.body.len()
    );
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !head_only {
        stream.write_all(&response.body)?;
    }
    stream.flush()
}

// ---------------------------------------------------------------------
// Finding the file.
// ---------------------------------------------------------------------

/// What a request path names.
enum Located {
    /// A file (canonical path) and the name its type and substitution
    /// follow (the requested path's).
    File { file: PathBuf, requested: PathBuf },
    /// The document built from a `.any.js` / `.window.js` file.
    Wrapper { script: PathBuf, any: bool },
}

impl Shared {
    fn miss(&self, what: String) {
        // The engine asks for the page's icon by itself.
        if what.ends_with(": /favicon.ico") {
            return;
        }
        let mut set = self.misses.lock().unwrap_or_else(PoisonError::into_inner);
        if set.len() < MAX_MISSES {
            set.insert(what);
        }
    }

    fn respond(&self, request: &Request) -> Response {
        if request.method != "GET" && request.method != "HEAD" {
            let mut r = Response::text(405, "only GET and HEAD");
            r.headers.push(("Allow".into(), "GET, HEAD".into()));
            return r;
        }
        let target = request.target.as_str();
        if !target.starts_with('/') {
            return Response::text(400, "the target must be a path");
        }
        let target = target.split_once('#').map_or(target, |(t, _)| t);
        let (raw_path, query) = target.split_once('?').unwrap_or((target, ""));
        let Some(path) = percent_decode(raw_path) else {
            return Response::text(400, "bad percent-encoding");
        };
        let shown = display_path(&path);
        let located = if path.ends_with(b".py") {
            self.miss(format!("no Python handler for {shown}"));
            None
        } else {
            self.locate(&path, &shown)
        };
        let Some(located) = located else {
            return Response::text(404, "not found");
        };
        self.build(located, &path, query).unwrap_or_else(|r| r)
    }

    /// The file or wrapper `path` (decoded, starts with `/`) names.
    fn locate(&self, path: &[u8], shown: &str) -> Option<Located> {
        let not_found = || {
            self.miss(format!("not found: {shown}"));
            None
        };
        let not_served = || {
            self.miss(format!("not served: {shown}"));
            None
        };
        let Ok(path) = std::str::from_utf8(path) else {
            return not_found();
        };
        let Some(rel) = path.strip_prefix('/') else {
            return not_found();
        };
        if rel == REPORT_SCRIPT_PATH {
            return match &self.report_script {
                Some(file) => Some(Located::File {
                    file: file.clone(),
                    requested: file.clone(),
                }),
                None => not_found(),
            };
        }
        let mut components: Vec<&str> = rel.split('/').collect();
        // A trailing slash names the directory's `index.html`.
        if components.last() == Some(&"") {
            components.pop();
            components.push("index.html");
        }
        if components.is_empty()
            || components
                .iter()
                .any(|c| c.is_empty() || *c == "." || *c == ".." || c.contains(['\\', '\0']))
        {
            return not_found();
        }
        let mut requested = self.root.clone();
        requested.extend(&components);
        let name = components.last().copied().unwrap_or_default();
        if name.ends_with(".headers") || name.ends_with(".asis") {
            return not_served();
        }
        if let Some(file) = self.inside(&requested) {
            return Some(Located::File { file, requested });
        }
        // `x.any.html` and `x.window.html` come from `x.any.js` and
        // `x.window.js`.
        if let Some(stem) = name.strip_suffix(".html") {
            let any = stem.ends_with(".any");
            if any || stem.ends_with(".window") {
                let mut script = requested.clone();
                script.set_file_name(format!("{stem}.js"));
                if let Some(script) = self.inside(&script) {
                    return Some(Located::Wrapper { script, any });
                }
            }
        }
        not_found()
    }

    /// The canonical form of `path` if it is a regular file below the root.
    /// A symlink is followed, and must lead to a file below the root too.
    fn inside(&self, path: &Path) -> Option<PathBuf> {
        let canonical = std::fs::canonicalize(path).ok()?;
        if !canonical.starts_with(&self.root) {
            return None;
        }
        std::fs::metadata(&canonical)
            .ok()
            .filter(|m| m.is_file())
            .map(|_| canonical)
    }

    fn build(&self, located: Located, path: &[u8], query: &str) -> Result<Response, Response> {
        let (file, requested) = match located {
            Located::Wrapper { script, any } => {
                let source = read_bounded(&script, MAX_FILE_BYTES)
                    .map_err(|e| Response::text(500, &e.to_string()))?;
                let meta = testharness::parse_any_js(&String::from_utf8_lossy(&source));
                if any && !meta.includes_window() {
                    self.miss(format!(
                        "not served: {} (no window global)",
                        display_path(path)
                    ));
                    return Err(Response::text(404, "the file has no window global"));
                }
                let name = script
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                return Ok(Response {
                    status: 200,
                    headers: vec![("Content-Type".into(), "text/html".into())],
                    body: testharness::any_wrapper(name, &meta, any).into_bytes(),
                });
            }
            Located::File { file, requested } => (file, requested),
        };
        let name = requested
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let mut body = read_bounded(&file, MAX_FILE_BYTES).map_err(|e| {
            self.miss(format!("not served: {}", display_path(path)));
            Response::text(404, &e.to_string())
        })?;
        let mut headers: Vec<(String, String)> =
            vec![("Content-Type".into(), mime_for(&name).into())];
        let mut sidecar = requested.clone().into_os_string();
        sidecar.push(".headers");
        if let Some(sidecar) = self.inside(Path::new(&sidecar))
            && let Ok(text) = read_bounded(&sidecar, MAX_HEADERS_FILE)
        {
            apply_headers_file(&String::from_utf8_lossy(&text), &mut headers);
        }
        if name.contains(".sub.") {
            let ctx = SubContext {
                port: self.addr.port(),
                path: &String::from_utf8_lossy(path),
                query,
                escape_html: is_markup(&name),
            };
            let fail = |e: String| Response::text(500, &e);
            body = substitute(&body, &ctx).map_err(fail)?;
            for (_, value) in &mut headers {
                let replaced = substitute(value.as_bytes(), &ctx).map_err(fail)?;
                *value = String::from_utf8_lossy(&replaced).into_owned();
            }
        }
        Ok(Response {
            status: 200,
            headers,
            body,
        })
    }
}

/// A request path for messages: printable ASCII, cut to 200 characters.
fn display_path(path: &[u8]) -> String {
    String::from_utf8_lossy(path)
        .chars()
        .take(200)
        .flat_map(char::escape_default)
        .collect()
}

/// Read at most `max` bytes of `path`; an error if the file is longer.
fn read_bounded(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut out = Vec::new();
    file.take(max.saturating_add(1)).read_to_end(&mut out)?;
    if u64::try_from(out.len()).unwrap_or(u64::MAX) > max {
        return Err(io::Error::other("file too large"));
    }
    Ok(out)
}

/// Decode `%XX` escapes. `None` for a `%` not followed by two hex digits.
fn percent_decode(s: &str) -> Option<Vec<u8>> {
    fn hex(b: u8) -> Option<u8> {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex(*bytes.get(i + 1)?)?;
            let lo = hex(*bytes.get(i + 2)?)?;
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------
// MIME types and `.headers` files.
// ---------------------------------------------------------------------

/// The `Content-Type` of a file name, by extension (case-insensitive).
pub fn mime_for(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map_or("", |(_, e)| e)
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "xhtml" | "xht" => "application/xhtml+xml",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "txt" | "text" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogg" | "oga" | "ogv" => "application/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// Whether a file of this name is markup (its substituted values are
/// HTML-escaped).
fn is_markup(name: &str) -> bool {
    matches!(
        mime_for(name),
        "text/html" | "application/xhtml+xml" | "application/xml" | "image/svg+xml"
    )
}

/// Apply the lines of a `.headers` file: a header of the same name
/// (case-insensitive) is replaced, others are added.
fn apply_headers_file(text: &str, headers: &mut Vec<(String, String)>) {
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        let token = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
        let reserved = ["content-length", "connection", "transfer-encoding"]
            .iter()
            .any(|r| name.eq_ignore_ascii_case(r));
        if !token || reserved || value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            continue;
        }
        match headers
            .iter_mut()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            Some(existing) => existing.1 = value.to_string(),
            None => headers.push((name.to_string(), value.to_string())),
        }
    }
}

// ---------------------------------------------------------------------
// Substitution (`.sub.` files).
// ---------------------------------------------------------------------

/// What a substituted file may look at.
pub struct SubContext<'a> {
    pub port: u16,
    /// The request path (decoded), `location[path]`.
    pub path: &'a str,
    /// The request's query without the `?`.
    pub query: &'a str,
    /// HTML-escape `{{GET[...]}}` values.
    pub escape_html: bool,
}

/// A supported expression.
#[derive(Debug, PartialEq, Eq)]
enum Expr<'a> {
    Host,
    HttpPort,
    Location(&'a str),
    Get(&'a str),
}

fn parse_expr(expr: &str) -> Option<Expr<'_>> {
    let expr = expr.trim();
    if expr == "host" {
        return Some(Expr::Host);
    }
    if expr == "ports[http][0]" {
        return Some(Expr::HttpPort);
    }
    let index = |name: &str| {
        expr.strip_prefix(name)
            .and_then(|r| r.strip_prefix('['))
            .and_then(|r| r.strip_suffix(']'))
    };
    if let Some(part) = index("location")
        && matches!(
            part,
            "server" | "scheme" | "host" | "hostname" | "port" | "path" | "pathname" | "query"
        )
    {
        return Some(Expr::Location(part));
    }
    index("GET").filter(|k| !k.is_empty()).map(Expr::Get)
}

/// The `{{…}}` expressions of `text`, as wptserve's `{{([^}]*)}}` finds
/// them: `(start, end, expression)` with `end` after the closing braces.
/// Linear in the text.
fn expressions(text: &[u8]) -> Vec<(usize, usize, &str)> {
    let mut found = Vec::new();
    let mut i = 0;
    // The first `}` at or after the current position, once looked for.
    let mut next_close: Option<usize> = None;
    while i + 1 < text.len() {
        if text[i] == b'{' && text[i + 1] == b'{' {
            let inner = i + 2;
            let close = match next_close {
                Some(c) if c >= inner => c,
                _ => match text[inner..].iter().position(|&b| b == b'}') {
                    Some(p) => inner + p,
                    // No `}` anywhere after: no expression can follow.
                    None => break,
                },
            };
            next_close = Some(close);
            if text.get(close + 1) == Some(&b'}')
                && let Ok(expr) = std::str::from_utf8(&text[inner..close])
            {
                found.push((i, close + 2, expr));
                i = close + 2;
                continue;
            }
        }
        i += 1;
    }
    found
}

/// The first `{{…}}` expression of `text` that [`substitute`] does not
/// support, if any. A file with such an expression cannot be served.
pub fn unsupported_substitution(text: &[u8]) -> Option<String> {
    expressions(text)
        .into_iter()
        .find(|(_, _, e)| parse_expr(e).is_none())
        .map(|(_, _, e)| format!("{{{{{}}}}}", e.trim().chars().take(80).collect::<String>()))
}

/// `text` with its `{{…}}` expressions replaced (see the module docs).
/// An error names the unsupported expression or the query parameter that
/// is missing.
pub fn substitute(text: &[u8], ctx: &SubContext<'_>) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len());
    let mut last = 0;
    for (start, end, expr) in expressions(text) {
        out.extend_from_slice(&text[last..start]);
        let value = match parse_expr(expr) {
            None => {
                return Err(format!(
                    "unsupported substitution {{{{{}}}}}",
                    expr.trim().chars().take(80).collect::<String>()
                ));
            }
            Some(Expr::Host) => HOST.to_string(),
            Some(Expr::HttpPort) => ctx.port.to_string(),
            Some(Expr::Location(part)) => match part {
                "server" => format!("http://{HOST}:{}", ctx.port),
                "scheme" => "http".to_string(),
                "host" => format!("{HOST}:{}", ctx.port),
                "hostname" => HOST.to_string(),
                "port" => ctx.port.to_string(),
                "path" | "pathname" => ctx.path.to_string(),
                _ if ctx.query.is_empty() => String::new(),
                _ => format!("?{}", ctx.query),
            },
            Some(Expr::Get(key)) => {
                let found = url::form_urlencoded::parse(ctx.query.as_bytes())
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned());
                let Some(v) = found else {
                    return Err(format!("no query parameter {key:?} for {{{{GET[{key}]}}}}"));
                };
                if ctx.escape_html { escape_html(&v) } else { v }
            }
        };
        out.extend_from_slice(value.as_bytes());
        last = end;
        if u64::try_from(out.len()).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
            return Err("the substituted file is too large".to_string());
        }
    }
    out.extend_from_slice(&text[last..]);
    Ok(out)
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch WPT root with a few files, and a `secret.txt` outside it.
    struct Tree {
        dir: PathBuf,
        root: PathBuf,
    }

    impl Tree {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ferrite-srv-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let root = dir.join("wpt");
            std::fs::create_dir_all(root.join("a")).unwrap();
            std::fs::write(dir.join("secret.txt"), "secret").unwrap();
            let tree = Self { dir, root };
            tree.write("a/x.html", "<p>x</p>");
            tree.write("a/data.dat", "dat");
            tree.write("a/style.css", "p{}");
            tree.write("index.html", "root index");
            tree
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }

        fn server(&self) -> Server {
            let report = self.dir.join("report.js");
            std::fs::write(&report, "report").unwrap();
            Server::start(&self.root, Some(&report)).unwrap()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    struct Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Answer {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }

    /// Send `raw` and read the whole answer.
    fn send(server: &Server, raw: &[u8]) -> Answer {
        let mut stream = TcpStream::connect(server.shared.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(raw).unwrap();
        let mut all = Vec::new();
        let _ = stream.read_to_end(&mut all);
        let split = all
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no head in {:?}", String::from_utf8_lossy(&all)));
        let head = String::from_utf8_lossy(&all[..split]).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers = lines
            .filter_map(|l| l.split_once(": "))
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        Answer {
            status,
            headers,
            body: all[split + 4..].to_vec(),
        }
    }

    fn get(server: &Server, target: &str) -> Answer {
        send(
            server,
            format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
        )
    }

    #[test]
    fn serves_files_with_their_types_and_binds_loopback_only() {
        let tree = Tree::new("serve");
        let server = tree.server();
        assert_eq!(server.shared.addr.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(server.port(), 0);
        let r = get(&server, "/a/x.html");
        assert_eq!((r.status, r.text()), (200, "<p>x</p>".to_string()));
        assert_eq!(r.header("content-type"), Some("text/html"));
        assert_eq!(r.header("content-length"), Some("8"));
        assert_eq!(r.header("connection"), Some("close"));
        assert_eq!(
            get(&server, "/a/style.css").header("content-type"),
            Some("text/css")
        );
        assert_eq!(
            get(&server, "/a/data.dat").header("content-type"),
            Some("application/octet-stream")
        );
        // A query and a fragment are not part of the path; the index of a directory.
        assert_eq!(get(&server, "/a/x.html?v=1#f").status, 200);
        assert_eq!(get(&server, "/").text(), "root index");
        assert_eq!(get(&server, "/a/").status, 404);
        // The report script comes from outside the root.
        assert_eq!(
            get(&server, "/resources/testharnessreport.js").text(),
            "report"
        );
        // HEAD: the headers of GET, no body.
        let head = send(&server, b"HEAD /a/x.html HTTP/1.1\r\n\r\n");
        assert_eq!(head.status, 200);
        assert_eq!(head.header("content-length"), Some("8"));
        assert!(head.body.is_empty());
        // Other methods.
        let post = send(
            &server,
            b"POST /a/x.html HTTP/1.1\r\nContent-Length: 4\r\n\r\nbody",
        );
        assert_eq!(post.status, 405);
        assert_eq!(post.header("allow"), Some("GET, HEAD"));
        assert_eq!(
            send(&server, b"DELETE /a/x.html HTTP/1.1\r\n\r\n").status,
            405
        );
    }

    #[test]
    fn nothing_outside_the_root_is_served() {
        let tree = Tree::new("traversal");
        let server = tree.server();
        for target in [
            "/../secret.txt",
            "/a/../../secret.txt",
            "/%2e%2e/secret.txt",
            "/%2E%2E/secret.txt",
            "/a/%2e%2e/%2e%2e/secret.txt",
            "/a/..%2fsecret.txt",
            "/a%2f..%2f..%2fsecret.txt",
            "/a/..\\..\\secret.txt",
            "/a%5c..%5c..%5csecret.txt",
            "//secret.txt",
            "/a//x.html",
            "/./a/x.html",
            "/a/x.html%00.txt",
            "/%00",
            "/a/x.html/",
            "/a/x.html.headers",
        ] {
            let r = get(&server, target);
            assert_eq!(r.status, 404, "{target}: {}", r.text());
            assert!(!r.text().contains("secret"), "{target}");
        }
        assert_eq!(get(&server, "/a/%zz").status, 400);
        assert_eq!(get(&server, "/a/%4").status, 400);
        // Not an origin-form target.
        assert_eq!(get(&server, "http://127.0.0.1/a/x.html").status, 400);
        assert_eq!(get(&server, "*").status, 400);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_may_not_lead_out_of_the_root() {
        use std::os::unix::fs::symlink;
        let tree = Tree::new("symlinks");
        symlink(tree.dir.join("secret.txt"), tree.root.join("a/leak.txt")).unwrap();
        symlink(&tree.dir, tree.root.join("up")).unwrap();
        symlink(tree.root.join("a/x.html"), tree.root.join("a/alias.html")).unwrap();
        // A link to a file that is not there at all.
        symlink(tree.dir.join("nothing"), tree.root.join("a/dangling")).unwrap();
        // The sidecar of a file may not be a link out either.
        tree.write("a/h.html", "h");
        symlink(
            tree.dir.join("secret.txt"),
            tree.root.join("a/h.html.headers"),
        )
        .unwrap();
        let server = tree.server();
        for target in ["/a/leak.txt", "/up/secret.txt", "/a/dangling"] {
            let r = get(&server, target);
            assert_eq!(r.status, 404, "{target}");
            assert!(!r.text().contains("secret"), "{target}");
        }
        // Inside the root a link is followed: also one that goes out and
        // comes back, because the file it names is below the root.
        assert_eq!(get(&server, "/a/alias.html").text(), "<p>x</p>");
        assert_eq!(get(&server, "/up/wpt/a/x.html").text(), "<p>x</p>");
        let h = get(&server, "/a/h.html");
        assert_eq!(h.status, 200);
        assert_eq!(h.header("secret"), None);
    }

    #[test]
    fn headers_files_set_and_replace_headers() {
        let tree = Tree::new("headers");
        tree.write("a/c.html", "c");
        tree.write(
            "a/c.html.headers",
            "Content-Type: text/html; charset=iso-8859-15\nX-Custom:  a b \nnot a header\n\
             Content-Length: 1\nConnection: keep-alive\nbad name: x\n\nContent-Language: fr\n",
        );
        let server = tree.server();
        let r = get(&server, "/a/c.html");
        assert_eq!(
            r.header("content-type"),
            Some("text/html; charset=iso-8859-15")
        );
        assert_eq!(r.header("x-custom"), Some("a b"));
        assert_eq!(r.header("content-language"), Some("fr"));
        assert_eq!(
            r.header("content-length"),
            Some("1"),
            "the real length: one byte"
        );
        assert_eq!(r.header("connection"), Some("close"));
        assert_eq!(
            r.headers
                .iter()
                .filter(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                .count(),
            1
        );
        assert_eq!(get(&server, "/a/c.html.headers").status, 404);
    }

    #[test]
    fn sub_files_are_substituted_and_the_rest_is_not() {
        let tree = Tree::new("sub");
        tree.write(
            "a/s.sub.html",
            "{{host}}|{{ports[http][0]}}|{{location[server]}}|{{location[scheme]}}|\
             {{location[host]}}|{{location[hostname]}}|{{location[port]}}|{{location[path]}}|\
             [{{location[query]}}]|{{GET[a]}}|{{ GET[b] }}|{x}|{{a}",
        );
        tree.write("a/plain.html", "{{host}}");
        tree.write("a/bad.sub.js", "var h = '{{domains[www1]}}';");
        tree.write("a/get.sub.js", "{{GET[k]}}");
        tree.write("a/v.sub.html", "x");
        tree.write("a/v.sub.html.headers", "X-Origin: {{location[server]}}\n");
        let server = tree.server();
        let port = server.port();
        let r = get(&server, "/a/s.sub.html?a=1%262&b=%3Cb%3E");
        assert_eq!(
            r.text(),
            format!(
                "127.0.0.1|{port}|http://127.0.0.1:{port}|http|127.0.0.1:{port}|127.0.0.1|{port}|\
                 /a/s.sub.html|[?a=1%262&b=%3Cb%3E]|1&amp;2|&lt;b&gt;|{{x}}|{{{{a}}"
            )
        );
        assert_eq!(get(&server, "/a/plain.html").text(), "{{host}}");
        let bad = get(&server, "/a/bad.sub.js");
        assert_eq!(bad.status, 500);
        assert!(bad.text().contains("{{domains[www1]}}"), "{}", bad.text());
        assert_eq!(
            get(&server, "/a/get.sub.js").status,
            500,
            "no such parameter"
        );
        // Scripts are not HTML-escaped.
        assert_eq!(get(&server, "/a/get.sub.js?k=%3C").text(), "<");
        assert_eq!(
            get(&server, "/a/v.sub.html").header("x-origin"),
            Some(format!("http://127.0.0.1:{port}").as_str())
        );
        assert_eq!(
            unsupported_substitution(b"{{host}} {{GET[x]}} {{ports[https][0]}} {{uuid()}}"),
            Some("{{ports[https][0]}}".to_string())
        );
        assert_eq!(
            unsupported_substitution(b"{{host}} {{ports[http][0]}} {x} {{"),
            None
        );
        assert_eq!(
            unsupported_substitution(b"{{hosts[alt][]}}").as_deref(),
            Some("{{hosts[alt][]}}")
        );
        // Many opening braces: linear, and an expression only where wptserve
        // finds one.
        let many = "{{".repeat(200_000);
        assert_eq!(unsupported_substitution(many.as_bytes()), None);
        let braces = format!("{}x}}}}", "{{ ".repeat(100_000));
        assert_eq!(expressions(braces.as_bytes()).len(), 1);
        let unclosed = format!("{}}}", "{{ ".repeat(100_000));
        assert!(expressions(unclosed.as_bytes()).is_empty());
    }

    #[test]
    fn wrappers_python_handlers_and_misses() {
        let tree = Tree::new("wrap");
        tree.write(
            "a/t.any.js",
            "// META: script=/a/util.js\ntest(() => {}, 'x');",
        );
        tree.write("a/t.window.js", "test(() => {}, 'w');");
        tree.write("a/nowindow.any.js", "// META: global=worker\n");
        tree.write("a/real.any.html", "real");
        tree.write("a/real.any.js", "x");
        let server = tree.server();
        let any = get(&server, "/a/t.any.html?variant");
        assert_eq!(any.status, 200);
        assert_eq!(any.header("content-type"), Some("text/html"));
        let text = any.text();
        assert!(text.contains("src=\"/resources/testharness.js\""), "{text}");
        assert!(text.contains("src=\"/a/util.js\""), "{text}");
        assert!(text.contains("src=\"t.any.js\""), "{text}");
        assert!(text.contains("self.GLOBAL"), "{text}");
        let window = get(&server, "/a/t.window.html").text();
        assert!(window.contains("src=\"t.window.js\"") && !window.contains("self.GLOBAL"));
        assert_eq!(get(&server, "/a/real.any.html").text(), "real");
        assert_eq!(get(&server, "/a/nowindow.any.html").status, 404);
        assert_eq!(get(&server, "/a/t.any.worker.html").status, 404);
        assert_eq!(get(&server, "/a/none.html").status, 404);
        assert_eq!(get(&server, "/common/slow.py?delay=1").status, 404);
        assert_eq!(get(&server, "/favicon.ico").status, 404);
        let misses = server.take_misses();
        assert_eq!(
            misses,
            [
                "no Python handler for /common/slow.py",
                "not found: /a/none.html",
                "not found: /a/t.any.worker.html",
                "not served: /a/nowindow.any.html (no window global)",
            ]
        );
        assert!(server.take_misses().is_empty());
    }

    #[test]
    fn hostile_requests_get_answers_not_panics() {
        let tree = Tree::new("hostile");
        let server = tree.server();
        assert_eq!(send(&server, b"garbage\r\n\r\n").status, 400);
        assert_eq!(send(&server, b"GET / HTTP/2.0\r\n\r\n").status, 505);
        assert_eq!(send(&server, b"GET /a b HTTP/1.1\r\n\r\n").status, 400);
        let long = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_LINE));
        assert_eq!(send(&server, long.as_bytes()).status, 431);
        let many = format!(
            "GET / HTTP/1.1\r\n{}\r\n",
            "X: y\r\n".repeat(MAX_HEADERS + 1)
        );
        assert_eq!(send(&server, many.as_bytes()).status, 431);
        let wide = format!(
            "GET / HTTP/1.1\r\n{}\r\n",
            format!("X: {}\r\n", "y".repeat(4000)).repeat(5)
        );
        assert_eq!(send(&server, wide.as_bytes()).status, 431);
        // Non-UTF-8 bytes in the target.
        assert_eq!(send(&server, b"GET /\xff\xfe HTTP/1.1\r\n\r\n").status, 400);
        assert_eq!(get(&server, "/%ff%fe").status, 404);
        // A client that connects and leaves, or sends half a head, costs nothing.
        drop(TcpStream::connect(server.shared.addr).unwrap());
        let mut half = TcpStream::connect(server.shared.addr).unwrap();
        half.write_all(b"GET / HTT").unwrap();
        drop(half);
        assert_eq!(get(&server, "/a/x.html").status, 200);
    }

    #[test]
    fn many_clients_at_once() {
        let tree = Tree::new("parallel");
        let server = Arc::new(tree.server());
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let server = server.clone();
                std::thread::spawn(move || {
                    (0..25).all(|_| {
                        let r = get(&server, "/a/x.html");
                        r.status == 200 && r.text() == "<p>x</p>"
                    })
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().unwrap());
        }
        assert_eq!(server.shared.active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn dropping_the_server_stops_it() {
        let tree = Tree::new("drop");
        let server = tree.server();
        let addr = server.shared.addr;
        assert_eq!(get(&server, "/a/x.html").status, 200);
        drop(server);
        assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_err());
    }

    #[test]
    fn ids_become_urls_and_the_port_is_hidden() {
        let locations = Locations::from_env().unwrap();
        let server = Server::for_locations(&locations).unwrap();
        locations.note_server_port(server.port());
        let url = server
            .url_for_id(&locations, "html/x.html?file=a%20b#top")
            .unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "http://127.0.0.1:{}/html/x.html?file=a%20b#top",
                server.port()
            )
        );
        assert!(server.url_for_id(&locations, "ferrite/a.html").is_none());
        assert!(server.url_for_id(&locations, "../x").is_none());
        let shown = format!("see {} and {}x", url, server.origin());
        assert_eq!(
            locations.neutralize(&shown),
            "see http://web-platform.test:8000/html/x.html?file=a%20b#top and http://web-platform.test:8000x"
        );
        // A longer port number is another address.
        let longer = format!("http://127.0.0.1:{}0/x", server.port());
        assert_eq!(locations.neutralize(&longer), longer);
        assert_eq!(
            neutralize_origin("127.0.0.1:80 127.0.0.1:8 127.0.0.1", 8),
            "127.0.0.1:80 web-platform.test:8000 127.0.0.1"
        );
    }

    #[test]
    fn real_files_get_real_types() {
        for (name, mime) in [
            ("a.html", "text/html"),
            ("a.xht", "application/xhtml+xml"),
            ("a.XHTML", "application/xhtml+xml"),
            ("a.js", "text/javascript"),
            ("a.css", "text/css"),
            ("a.json", "application/json"),
            ("a.svg", "image/svg+xml"),
            ("a.xml", "application/xml"),
            ("a.png", "image/png"),
            ("a.woff2", "font/woff2"),
            ("a.dat", "application/octet-stream"),
            ("noextension", "application/octet-stream"),
        ] {
            assert_eq!(mime_for(name), mime, "{name}");
        }
    }
}
