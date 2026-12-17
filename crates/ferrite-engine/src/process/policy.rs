//! What a renderer process may ask for, decided in the browser from what the
//! user did and what the browser itself fetched for the tab.
//!
//! Pure logic, no I/O: the process host feeds it what it forwards to the
//! renderer ([`Policy::command`]), what the renderer asks for
//! ([`Policy::authorize`], [`Policy::commit`]), what the network answers
//! ([`Policy::response`], [`Policy::finished`]) and what the renderer
//! reports ([`Policy::event`], [`Policy::storage`]).
//!
//! A renderer is hostile input. What is enforced, whatever it sends:
//!
//! - `file:` and `ferrite:` are opened only where the user asked for them or
//!   a local document (`file:` or `ferrite:`) did. A `data:` page may be
//!   opened by the user or by a local or `data:` document, as in the engine.
//! - A request carries the committed document's origin and top-level site,
//!   and the document's right to local schemes; the browser sets them, and a
//!   wrong origin is refused. A document of an opaque origin (`data:`,
//!   `file:`, `about:`) is one origin to the browser, whatever the renderer
//!   makes of it: opaque origins do not survive the pipe, so the browser
//!   keeps the committed document's own.
//! - A browser-initiated request (no origin) is for what the user asked for
//!   in this tab: what they typed, and the documents this tab showed.
//! - The address bar shows only URLs the browser fetched, or granted, for
//!   this tab, and its security state is what the browser saw in the
//!   response head; the renderer's claim is overwritten.
//! - `localStorage` is only that of the committed document's origin.
//!
//! What is *not* enforced (the limits of this pass): a renderer can still
//! ask for any `http(s)` URL with the cookies of the user, and can show its
//! own content under a URL the browser fetched for the tab. The browser
//! never sees the document being built, only what crosses the pipe.
//!
//! All state is bounded: a fixed number of URLs, response heads and fetches.
//! URLs are kept as keyed 64-bit hashes (the key is random and stays in this
//! process), so that a `data:` URL of any size costs eight bytes, and a
//! renderer that guesses wrong is ended on the spot.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::time::Duration;

use ferrite_net::{
    Destination, HeaderMap, HeaderName, Method, NetError, Origin, Referrer, Request, RequestMode,
    ResponseHead, Site,
};
use url::Url;

use crate::engine::security_for;
use crate::fixup::fixup_input;
use crate::messages::{EngineCommand, EngineEvent, SecurityState};

/// Longest URL accepted, from the renderer or from the address bar.
pub(crate) const MAX_URL_LEN: usize = 2 << 20;
/// Longest text (title, error, link) passed on to the UI; longer text is cut.
pub(crate) const MAX_TEXT_LEN: usize = 1 << 20;
/// Largest request body.
pub(crate) const MAX_REQUEST_BODY: usize = 256 << 20;
/// Most fetches in flight for one tab.
pub(crate) const MAX_IN_FLIGHT: usize = 16_384;
/// Longest deadline a request keeps; a longer one is shortened.
pub(crate) const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// URLs the user asked for in this tab: typed, or committed, most recent.
const MAX_ASKED: usize = 1024;
/// URLs reached by steps within a document (`pushState`, fragments), most
/// recent: a page that changes its URL all the time forgets only these.
const MAX_MOVED: usize = 256;
/// URLs the renderer may commit because it asked for them, most recent.
const MAX_GRANTS: usize = 256;
/// Response heads of documents kept for the address bar's security state.
const MAX_HEADS: usize = 64;

/// A renderer did something no honest renderer does. The host ends it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PolicyError {
    /// A URL is longer than [`MAX_URL_LEN`].
    #[error("a URL is longer than {MAX_URL_LEN} bytes")]
    UrlTooLong,
    /// A URL does not parse.
    #[error("not a URL: {0}")]
    BadUrl(String),
    /// A document was committed that the browser neither fetched nor
    /// granted for this tab.
    #[error("committed {0}, which the browser did not fetch or grant for this tab")]
    NotGranted(String),
    /// The document's URL changed to another origin.
    #[error("the document at {from} moved to {to}, which is another origin")]
    OtherOrigin { from: String, to: String },
    /// A navigation was reported as the user's that the user did not ask for.
    #[error("a navigation to {0} was reported as started by the user")]
    NotAskedFor(String),
    /// An event that only the browser may send.
    #[error("the renderer sent an event that only the browser sends")]
    BrowserOnly,
}

/// A URL for an error message: short, and never the whole of a megabyte.
fn shorten(url: &str) -> String {
    let mut s = url.to_string();
    clip(&mut s, 200);
    s
}

/// Cuts `text` to at most `max` bytes, at a character boundary.
fn clip(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

/// A small most-recently-used set of keys. Every operation takes time
/// proportional to the (fixed) capacity.
#[derive(Debug)]
struct Recent {
    keys: VecDeque<u64>,
    capacity: usize,
}

impl Recent {
    fn new(capacity: usize) -> Self {
        Self {
            keys: VecDeque::new(),
            capacity,
        }
    }

    fn contains(&self, key: u64) -> bool {
        self.keys.contains(&key)
    }

    /// Adds `key`, or makes it the most recent; the oldest goes at capacity.
    fn touch(&mut self, key: u64) {
        if let Some(i) = self.keys.iter().position(|k| *k == key) {
            self.keys.remove(i);
        }
        self.keys.push_back(key);
        if self.keys.len() > self.capacity {
            self.keys.pop_front();
        }
    }
}

/// What a fetch in flight is.
#[derive(Clone, Copy, Debug)]
enum Fetch {
    /// A top-level navigation for the URL with this key.
    Navigation(u64),
    /// Anything else.
    Resource,
}

/// The committed document, as the browser knows it.
#[derive(Debug)]
struct Doc {
    url: Url,
    /// The browser's own origin for the document: a tuple origin for
    /// `http(s)`, otherwise opaque (and the same one every time asked).
    origin: Origin,
    site: Site,
    /// May the document's requests load `file:` and `ferrite:` (the
    /// engine's `Page::local_access`).
    local_access: bool,
    /// May the document open `data:` pages (the engine's `privileged`:
    /// `file:`, `data:` and `ferrite:` documents).
    opens_data: bool,
    security: SecurityState,
    storage_origin: Option<String>,
    compat_page: bool,
}

impl Doc {
    fn new(url: Url, security: SecurityState) -> Self {
        // Only `http(s)` documents have a tuple origin here. `Url::origin`
        // would give `blob:https://bank.example/x` the bank's origin.
        let origin = match url.scheme() {
            "http" | "https" => url.origin(),
            _ => Origin::new_opaque(),
        };
        let scheme = url.scheme();
        let local_access = matches!(scheme, "file" | "ferrite");
        let opens_data = matches!(scheme, "file" | "data" | "ferrite");
        // The engine names an internal page by its host, or its path.
        let compat_page = scheme == "ferrite"
            && url
                .host_str()
                .map_or_else(|| url.path().trim_matches('/'), |h| h)
                .eq_ignore_ascii_case("compat");
        Self {
            site: Site::from_origin(&origin),
            storage_origin: origin.is_tuple().then(|| origin.ascii_serialization()),
            origin,
            local_access,
            opens_data,
            security,
            compat_page,
            url,
        }
    }

    #[allow(clippy::expect_used, reason = "`about:blank` is a URL")]
    fn blank() -> Self {
        Self::new(
            Url::parse("about:blank").expect("about:blank is a URL"),
            SecurityState::Internal,
        )
    }

    /// Whether `url` is the document's own URL after a step within it (a
    /// fragment, `pushState`): of one origin, as the engine's own rule has
    /// it (a document of an opaque origin can change only query and
    /// fragment).
    fn same_document(&self, url: &Url) -> bool {
        if self.origin.is_tuple() {
            url.scheme() == self.url.scheme() && url.origin() == self.origin
        } else {
            url.scheme() == self.url.scheme()
                && url.host_str() == self.url.host_str()
                && url.path() == self.url.path()
        }
    }
}

/// What a renderer may ask for. See the module docs.
pub(crate) struct Policy {
    search_url: String,
    hasher: RandomState,
    doc: Doc,
    /// Documents the user asked for in this tab (typed, or committed and so
    /// shown): what a browser-initiated request may be for.
    asked: Recent,
    /// URLs of steps within a document, which Back and Forward may lead
    /// back to (kept apart, so that they cannot push out `asked`).
    moved: Recent,
    /// Further URLs the renderer may commit: those it asked for (a page that
    /// fails to load commits its error page at the URL that failed) and the
    /// final URLs of the responses the browser saw.
    grants: Recent,
    /// The security state of the documents the browser fetched, by URL.
    heads: VecDeque<(u64, SecurityState)>,
    fetches: HashMap<u64, Fetch>,
}

impl Policy {
    /// A policy for a tab with no document: `about:blank`. `search_url` is
    /// the engine's, so that what the user types means the same here.
    pub fn new(search_url: &str) -> Self {
        Self {
            search_url: search_url.to_string(),
            hasher: RandomState::new(),
            doc: Doc::blank(),
            asked: Recent::new(MAX_ASKED),
            moved: Recent::new(MAX_MOVED),
            grants: Recent::new(MAX_GRANTS),
            heads: VecDeque::new(),
            fetches: HashMap::new(),
        }
    }

    /// The key of `url`, without its fragment.
    fn key(&self, url: &Url) -> u64 {
        let s = url.as_str();
        let s = url.fragment().map_or(s, |f| &s[..s.len() - f.len() - 1]);
        self.hasher.hash_one(s)
    }

    /// Whether the user asked for the URL with this key in this tab: typed
    /// it, or was shown it.
    fn user_asked(&self, key: u64) -> bool {
        self.asked.contains(key) || self.moved.contains(key)
    }

    /// The user asked for something: what may now be opened. Call it for
    /// every command forwarded to the renderer, and for the input the tab
    /// starts with.
    pub fn command(&mut self, command: &EngineCommand) {
        // Reload, Back and Forward lead to documents this tab showed, which
        // are known already.
        let EngineCommand::Navigate { input } = command else {
            return;
        };
        if input.len() > MAX_URL_LEN {
            return;
        }
        if let Some(fixed) = fixup_input(input, &self.search_url) {
            let key = self.key(&fixed.url);
            self.asked.touch(key);
            if let Some(fallback) = fixed.http_fallback {
                let key = self.key(&fallback);
                self.asked.touch(key);
            }
        }
    }

    /// Check and correct a request before it is made. An `Err` is only a
    /// failed fetch.
    pub fn authorize(&mut self, id: u64, request: &mut Request) -> Result<(), NetError> {
        let blocked = |reason: &str| NetError::Blocked {
            reason: reason.to_string(),
        };
        if self.fetches.contains_key(&id) {
            return Err(blocked("a request with this id is in flight"));
        }
        if self.fetches.len() >= MAX_IN_FLIGHT {
            return Err(blocked("too many requests in flight"));
        }
        if request.url.as_str().len() > MAX_URL_LEN {
            return Err(blocked("the URL is too long"));
        }
        if request
            .body
            .as_ref()
            .is_some_and(|b| b.len() > MAX_REQUEST_BODY)
        {
            return Err(blocked("the request body is too large"));
        }
        if is_forbidden_method(request.method.as_str()) {
            return Err(blocked("forbidden method"));
        }
        strip_forbidden_headers(&mut request.headers);
        request.timeout = request.timeout.map(|t| t.min(MAX_TIMEOUT));
        let scheme = request.url.scheme().to_string();
        let key = self.key(&request.url);

        if request.destination.is_navigation() {
            // A page that cannot load shows its error at the URL that
            // failed, even when what it asked for was refused: web URLs
            // are open to every renderer anyway.
            if request.destination == Destination::Document
                && matches!(scheme.as_str(), "http" | "https")
            {
                self.grants.touch(key);
            }
            self.check_navigation(request, key, &scheme)?;
            if request.destination == Destination::Document {
                self.grants.touch(key);
                // A new load of the URL supersedes what was seen of it.
                self.heads.retain(|(k, _)| *k != key);
                self.fetches.insert(id, Fetch::Navigation(key));
            } else {
                self.fetches.insert(id, Fetch::Resource);
            }
            return Ok(());
        }

        // A subresource or a script's request: always the document's.
        self.check_origin(request)?;
        if request.effective_mode() == RequestMode::Navigate {
            return Err(blocked("a subresource cannot be fetched as a navigation"));
        }
        match scheme.as_str() {
            "http" | "https" | "data" => {}
            "about" if request.url.path() == "blank" => {}
            "file" | "ferrite" if self.doc.local_access => {}
            "file" | "ferrite" => {
                return Err(blocked(&format!("web content may not load {scheme}: URLs")));
            }
            _ => return Err(NetError::UnsupportedScheme(scheme)),
        }
        self.fetches.insert(id, Fetch::Resource);
        Ok(())
    }

    /// The origin, top-level site and local access of a request made by the
    /// committed document are the browser's: refuse another origin, set the
    /// rest.
    fn check_origin(&self, request: &mut Request) -> Result<(), NetError> {
        let wrong = || NetError::Blocked {
            reason: "the request's origin is not the document's".to_string(),
        };
        match &request.origin {
            None => return Err(wrong()),
            Some(origin) if self.doc.origin.is_tuple() => {
                if *origin != self.doc.origin {
                    return Err(wrong());
                }
            }
            // The origin of a `data:` or `file:` document is opaque, and
            // opaque origins do not cross the pipe: any opaque origin is
            // the document's.
            Some(origin) => {
                if origin.is_tuple() {
                    return Err(wrong());
                }
            }
        }
        request.origin = Some(self.doc.origin.clone());
        request.top_level_site = Some(self.doc.site.clone());
        request.local_access = self.doc.local_access;
        Ok(())
    }

    /// A navigation: by the user (no origin), or by the document.
    fn check_navigation(
        &self,
        request: &mut Request,
        key: u64,
        scheme: &str,
    ) -> Result<(), NetError> {
        let blocked = |reason: &str| NetError::Blocked {
            reason: reason.to_string(),
        };
        // The mode of a navigation is the destination's.
        request.mode = None;
        request.use_cors_preflight = false;
        match request.origin {
            None => {
                if request.destination != Destination::Document {
                    return Err(blocked("only a page is opened by the browser"));
                }
                if !self.user_asked(key) {
                    return Err(blocked("the user did not ask for this page in this tab"));
                }
                if request.method != Method::GET || request.body.is_some() {
                    return Err(blocked("the browser opens pages with GET"));
                }
                request.headers.clear();
                request.referrer = Referrer::NoReferrer;
                request.top_level_site = None;
                request.local_access = false;
                Ok(())
            }
            Some(_) => {
                self.check_origin(request)?;
                match scheme {
                    "http" | "https" => Ok(()),
                    "file" if self.doc.local_access => Ok(()),
                    "data" if self.doc.opens_data => Ok(()),
                    // `ferrite:` and `about:` pages are made in the
                    // renderer, never fetched.
                    _ => Err(blocked("web content may not open this URL")),
                }
            }
        }
    }

    /// A response head is about to be delivered. It is for the renderer
    /// afterwards: the cookies of the response stay with the browser (the
    /// cookie jar is the network layer's), so `Set-Cookie` is taken out of
    /// it, `HttpOnly` ones above all.
    pub fn response(&mut self, id: u64, head: &mut ResponseHead) {
        for name in ["set-cookie", "set-cookie2"] {
            head.headers.remove(name);
        }
        head.cors_exposed_headers
            .retain(|name| !matches!(name.as_str(), "set-cookie" | "set-cookie2"));
        let Some(Fetch::Navigation(requested)) = self.fetches.get(&id).copied() else {
            return;
        };
        // A redirect leads to another web URL, never to a local page.
        let key = self.key(&head.url);
        if !matches!(head.url.scheme(), "http" | "https") && key != requested {
            return;
        }
        self.grants.touch(key);
        let security = security_for(&head.url, head.security.as_ref());
        self.heads.retain(|(k, _)| *k != key);
        self.heads.push_back((key, security));
        if self.heads.len() > MAX_HEADS {
            self.heads.pop_front();
        }
    }

    /// The fetch is over (finished, failed or cancelled).
    pub fn finished(&mut self, id: u64) {
        self.fetches.remove(&id);
    }

    /// The renderer commits a document (sent before the document loads
    /// anything). The document must be one the browser fetched or granted
    /// for this tab, or the user asked for; the requests that follow carry
    /// its origin.
    pub fn commit(&mut self, url: &Url) -> Result<(), PolicyError> {
        if url.as_str().len() > MAX_URL_LEN {
            return Err(PolicyError::UrlTooLong);
        }
        let key = self.key(url);
        let granted = self.user_asked(key) || self.grants.contains(key);
        let allowed = match url.scheme() {
            "about" => url.path() == "blank" || granted,
            // Opened by a document that may open them: no request is made.
            "ferrite" => granted || self.doc.opens_data,
            "file" | "data" | "http" | "https" => granted,
            "javascript" => false,
            // A scheme nothing implements: the renderer shows its error
            // page, with no request made. Such a document has an opaque
            // origin and no privileges. But `blob:https://bank.example/x`
            // has the bank's origin by the URL Standard: only as the
            // document's own, or as something the browser granted.
            _ => {
                let origin = url.origin();
                !origin.is_tuple() || origin == self.doc.origin || granted
            }
        };
        if !allowed {
            return Err(PolicyError::NotGranted(shorten(url.as_str())));
        }
        let security = self.security_of(url, key);
        self.asked.touch(key);
        self.doc = Doc::new(url.clone(), security);
        Ok(())
    }

    /// What the address bar shows for a document at `url`: what the browser
    /// saw of the response, if it fetched the document. An error page, or a
    /// page the renderer makes up, has no lock.
    fn security_of(&self, url: &Url, key: u64) -> SecurityState {
        match url.scheme() {
            "http" | "https" => self
                .heads
                .iter()
                .find(|(k, _)| *k == key)
                .map_or(SecurityState::Internal, |(_, s)| s.clone()),
            "file" | "data" | "ferrite" | "about" => security_for(url, None),
            _ => SecurityState::Internal,
        }
    }

    /// Check an event on its way to the UI, and put the security state the
    /// browser knows into `Committed` and `DocumentUrlChanged`.
    pub fn event(&mut self, event: &mut EngineEvent) -> Result<(), PolicyError> {
        match event {
            EngineEvent::Committed { url, security } => {
                // The commit the renderer announced ([`Policy::commit`]) is
                // the document; one that was not announced is checked now.
                let parsed = parse(url)?;
                if self.doc.url == parsed {
                    // The same document again (an encoding restart, a
                    // reload): what the browser saw of it since.
                    let key = self.key(&parsed);
                    self.doc.security = self.security_of(&parsed, key);
                } else {
                    self.commit(&parsed)?;
                }
                *security = self.doc.security.clone();
            }
            EngineEvent::DocumentUrlChanged { url, security } => {
                let parsed = parse(url)?;
                if !self.doc.same_document(&parsed) {
                    return Err(PolicyError::OtherOrigin {
                        from: shorten(self.doc.url.as_str()),
                        to: shorten(url),
                    });
                }
                let key = self.key(&parsed);
                self.moved.touch(key);
                *security = self.doc.security.clone();
            }
            EngineEvent::NavigationStarted {
                url,
                browser_initiated,
            } => {
                if *browser_initiated {
                    let parsed = parse(url)?;
                    if !self.user_asked(self.key(&parsed)) {
                        return Err(PolicyError::NotAskedFor(shorten(url)));
                    }
                } else {
                    clip(url, MAX_TEXT_LEN);
                }
            }
            EngineEvent::LoadFailed { url, error } => {
                clip(url, MAX_TEXT_LEN);
                clip(error, MAX_TEXT_LEN);
            }
            EngineEvent::TitleChanged(text) => clip(text, MAX_TEXT_LEN),
            EngineEvent::HoveredLink(Some(text)) => clip(text, MAX_TEXT_LEN),
            EngineEvent::Crashed { reason } => clip(reason, MAX_TEXT_LEN),
            EngineEvent::Unresponsive | EngineEvent::Responsive => {
                return Err(PolicyError::BrowserOnly);
            }
            EngineEvent::Frame(_)
            | EngineEvent::LoadProgress(_)
            | EngineEvent::LoadFinished
            | EngineEvent::HistoryChanged { .. }
            | EngineEvent::CursorChanged(_)
            | EngineEvent::HoveredLink(None)
            | EngineEvent::ContentSizeChanged(_)
            | EngineEvent::ScrolledTo(_)
            | EngineEvent::Favicon(_)
            | EngineEvent::AnimationFrameRequested => {}
        }
        Ok(())
    }

    /// Whether the document may use this origin's storage: the committed
    /// document's own, as `Origin::ascii_serialization` writes it, and only
    /// if it is a tuple origin.
    pub fn storage(&self, origin: &str) -> bool {
        self.doc.storage_origin.as_deref() == Some(origin)
    }

    /// The committed document's URL if it is a web page (`http` or `https`):
    /// the document whose `document.cookie` a renderer may read and write.
    pub fn web_document(&self) -> Option<&Url> {
        matches!(self.doc.url.scheme(), "http" | "https").then_some(&self.doc.url)
    }

    /// `ferrite://compat` is the committed document: it may ask for the
    /// browser's compatibility log.
    pub fn compat_page(&self) -> bool {
        self.doc.compat_page
    }
}

/// Parses a URL a renderer sent as text.
fn parse(url: &str) -> Result<Url, PolicyError> {
    if url.len() > MAX_URL_LEN {
        return Err(PolicyError::UrlTooLong);
    }
    Url::parse(url).map_err(|_| PolicyError::BadUrl(shorten(url)))
}

/// Fetch §2.2.1 "forbidden method".
fn is_forbidden_method(method: &str) -> bool {
    ["CONNECT", "TRACE", "TRACK"]
        .iter()
        .any(|m| m.eq_ignore_ascii_case(method))
}

/// Fetch §2.2.2 "forbidden request-header": a document cannot set these, so
/// a renderer that does is not honest. They are removed, not refused.
fn is_forbidden_request_header(name: &HeaderName, value: &[u8]) -> bool {
    let name = name.as_str();
    if matches!(
        name,
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) || name.starts_with("proxy-")
        || name.starts_with("sec-")
    {
        return true;
    }
    matches!(
        name,
        "x-http-method" | "x-http-method-override" | "x-method-override"
    ) && String::from_utf8_lossy(value)
        .split(',')
        .any(|m| is_forbidden_method(m.trim()))
}

fn strip_forbidden_headers(headers: &mut HeaderMap) {
    if headers
        .iter()
        .any(|(name, value)| is_forbidden_request_header(name, value.as_bytes()))
    {
        let kept: HeaderMap = headers
            .iter()
            .filter(|(name, value)| !is_forbidden_request_header(name, value.as_bytes()))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        *headers = kept;
    }
}

#[cfg(test)]
mod tests;
