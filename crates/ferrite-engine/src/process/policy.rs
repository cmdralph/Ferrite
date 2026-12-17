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
//! - `file:`, `data:` and `ferrite:` pages are opened only where the user or
//!   a local document (`file:`, `data:` or `ferrite:`) asked for them. The
//!   user's part is a *credit*: what they typed (once), and one step of the
//!   history (Back, Forward, Reload) for each command, spent when it is
//!   used, and one by each commit or step within a document that follows
//!   (so that credits do not outlive the commands). A web page that has no
//!   credit cannot commit a local page, however often the tab showed it
//!   before.
//! - A step of the history may lead to a web page of the origin of a
//!   document this tab showed even if the browser never heard of its URL:
//!   a document that pushes a burst of URLs reports only the last one, and
//!   the entries before it are known to the renderer's history alone. Each
//!   step buys one such fetch (the credit is spent by the commit that ends
//!   it), so a renderer that was given one Back cannot make any number of
//!   requests as the user's own navigations.
//! - A request carries the committed document's origin and top-level site,
//!   and the document's right to local schemes; the browser sets them, and a
//!   wrong origin is refused. A document of an opaque origin (`data:`,
//!   `file:`, `about:`) is one origin to the browser, whatever the renderer
//!   makes of it: opaque origins do not survive the pipe, so the browser
//!   keeps the committed document's own. A cross-origin `no-cors` request
//!   has only the methods and headers that Fetch allows without a
//!   preflight, and a document's navigation is a plain `GET`. A referrer
//!   that is neither of the document's origin nor a resource the document
//!   loaded is replaced by the document's URL.
//! - A browser-initiated request (no origin) is for what the user asked for
//!   in this tab: what they typed, and the documents this tab showed.
//! - The address bar shows only URLs the browser fetched, or granted, for
//!   this tab, and its security state is what the browser saw in the
//!   response head. The browser itself tells the UI that a document was
//!   committed ([`Policy::commit`] returns the event), when it accepts the
//!   renderer's `Commit`; the renderer's own `Committed` is dropped. So the
//!   document the browser acts for is always the one in the address bar.
//! - A document gets a tuple origin (and with it `localStorage`, cookies and
//!   a request `Origin`) only if the browser delivered a response head for
//!   its URL from a navigation of this tab. An error page, or a page the
//!   renderer made up for a URL, has an opaque origin.
//! - `localStorage` is only that of the committed document's origin.
//!
//! What is *not* enforced (the limits of this pass): a tab keeps its process
//! when it goes to another site. A renderer that has been *taken over* can
//! therefore navigate to any `http(s)` URL (with the user's cookies, the
//! address bar shows that site then, with the lock the browser saw), get a
//! real response head, and then show its own content there, with that
//! site's `localStorage`, script-visible cookies and `Origin`. The
//! remedy is a new process for a cross-site navigation. A `no-cors`
//! response is opaque to the page, but its body does reach the renderer
//! process. The browser never sees the document being built, only what
//! crosses the pipe.
//!
//! All state is bounded: a fixed number of URLs, response heads and fetches.
//! URLs are kept as keyed 64-bit hashes (the key is random and stays in this
//! process), so that a `data:` URL of any size costs eight bytes, and a
//! renderer that guesses wrong is ended on the spot. The sets of URLs the
//! user's history may lead back to are large (a quarter of a million
//! documents, 65,536 steps within documents): the engine keeps 100 history
//! entries, but an entry stays reachable however many other documents the
//! tab showed since.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::time::Duration;

use ferrite_net::{
    Destination, HeaderMap, HeaderName, Method, NetError, Origin, Referrer, Request, RequestMode,
    ResponseHead, Site, is_cors_safelisted_method, is_no_cors_safelisted_request_header,
};
use url::Url;

use crate::engine::security_for;
use crate::fixup::fixup_input;
use crate::messages::{EngineCommand, EngineEvent, SecurityState};

/// Longest URL accepted, from the renderer or from the address bar.
pub(crate) const MAX_URL_LEN: usize = 2 << 20;
/// Longest text (error, link) passed on to the UI; longer text is cut.
pub(crate) const MAX_TEXT_LEN: usize = 1 << 20;
/// Longest title passed on to the UI (the tab shows at most 1,024
/// characters of it); longer text is cut.
pub(crate) const MAX_TITLE_LEN: usize = 8 << 10;
/// Longest hovered link passed on to the UI (the status bubble shows 2,048
/// characters of it).
pub(crate) const MAX_LINK_LEN: usize = 8 << 10;
/// Largest request body.
pub(crate) const MAX_REQUEST_BODY: usize = 256 << 20;
/// Most fetches in flight for one tab.
pub(crate) const MAX_IN_FLIGHT: usize = 16_384;
/// Longest deadline a request keeps; a longer one is shortened.
pub(crate) const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// URLs the user asked for in this tab: typed, or committed, most recent.
/// Eight bytes and a stamp each; large because a history entry stays
/// reachable (Back) however many documents the tab showed since.
const MAX_ASKED: usize = 1 << 18;
/// URLs reached by steps within a document (`pushState`, fragments), most
/// recent: a page that changes its URL all the time forgets only these.
const MAX_MOVED: usize = 1 << 16;
/// URLs the renderer may commit because it asked for them, most recent.
const MAX_GRANTS: usize = 256;
/// Response heads of documents kept for the address bar's security state.
const MAX_HEADS: usize = 64;
/// Credits of the user's commands that wait to be used.
const MAX_CREDITS: usize = 8;
/// Resources of the committed document remembered as possible referrers.
const MAX_LOADED: usize = 4096;
/// Web origins of the documents a tab showed that are remembered.
const MAX_VISITED: usize = 4096;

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
    /// A load failure for a URL that is not the committed document's.
    #[error("a load failed at {failed}, but the document is {document}")]
    FailedElsewhere { failed: String, document: String },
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

/// A most-recently-used set of keys, of a fixed capacity. Every operation
/// takes a constant time on average: an entry is a stamp in a map, and the
/// queue that finds the oldest holds stale stamps that are skipped, and
/// swept when they outnumber the live ones.
#[derive(Debug)]
struct Recent {
    stamps: HashMap<u64, u64>,
    order: VecDeque<(u64, u64)>,
    next: u64,
    capacity: usize,
}

impl Recent {
    fn new(capacity: usize) -> Self {
        Self {
            stamps: HashMap::new(),
            order: VecDeque::new(),
            next: 0,
            capacity,
        }
    }

    fn contains(&self, key: u64) -> bool {
        self.stamps.contains_key(&key)
    }

    /// Adds `key`, or makes it the most recent; the oldest goes at capacity.
    fn touch(&mut self, key: u64) {
        self.next += 1;
        self.stamps.insert(key, self.next);
        self.order.push_back((key, self.next));
        while self.stamps.len() > self.capacity {
            let Some((old, stamp)) = self.order.pop_front() else {
                break;
            };
            if self.stamps.get(&old) == Some(&stamp) {
                self.stamps.remove(&old);
            }
        }
        if self.order.len() > 2 * self.capacity + 16 {
            let stamps = &self.stamps;
            self.order
                .retain(|(key, stamp)| stamps.get(key) == Some(stamp));
        }
    }

    fn clear(&mut self) {
        self.stamps.clear();
        self.order.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.stamps.len()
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
    /// Where the document is now: its URL after steps within it (`pushState`,
    /// fragments). `url` stays what was committed.
    current: Url,
    /// The browser's own origin for the document: a tuple origin for
    /// `http(s)` documents the browser fetched, otherwise opaque (and the
    /// same one every time asked).
    origin: Origin,
    /// An `http(s)` document the browser has no response for (an error page,
    /// or what a renderer made up) is opaque, but the engine names its
    /// requests with the origin of its URL: that is accepted as the
    /// document's own.
    claimed: Option<Origin>,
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
    /// Nobody asked for this page: the renderer may show it (an honest one
    /// shows its error page there), with no privileges at all.
    refused: bool,
}

impl Doc {
    fn new(url: Url, security: SecurityState, has_head: bool) -> Self {
        // Only `http(s)` documents the browser fetched have a tuple origin
        // here. `Url::origin` would give `blob:https://bank.example/x` the
        // bank's origin, and a made-up page the origin it names.
        let web = matches!(url.scheme(), "http" | "https");
        let (origin, claimed) = if web && has_head {
            (url.origin(), None)
        } else {
            (Origin::new_opaque(), web.then(|| url.origin()))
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
            claimed,
            local_access,
            opens_data,
            security,
            compat_page,
            refused: false,
            current: url.clone(),
            url,
        }
    }

    /// The document at `url` that the browser neither fetched nor was asked
    /// for: no origin but an opaque one, no local pages, no lock.
    fn refused(url: Url) -> Self {
        Self {
            local_access: false,
            opens_data: false,
            compat_page: false,
            refused: true,
            ..Self::new(url, SecurityState::Internal, false)
        }
    }

    /// Whether the document may go to this local page without the user: to
    /// itself (a reload), and where its links may lead.
    fn may_go_to(&self, url: &Url) -> bool {
        match url.scheme() {
            "file" if self.local_access => true,
            "data" if self.opens_data => true,
            _ => !self.refused && self.same_document(url),
        }
    }

    #[allow(clippy::expect_used, reason = "`about:blank` is a URL")]
    fn blank() -> Self {
        Self::new(
            Url::parse("about:blank").expect("about:blank is a URL"),
            SecurityState::Internal,
            false,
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
    /// Further URLs the renderer may commit because the browser let it ask
    /// for them (a page that fails to load commits its error page at the URL
    /// that failed). Cleared by each commit, but for the navigations still
    /// in flight.
    grants: Recent,
    /// The security state of the documents the browser fetched, by URL.
    heads: VecDeque<(u64, SecurityState)>,
    fetches: HashMap<u64, Fetch>,
    /// Local pages (`file:`, `data:`, `ferrite:`, `about:`) the user typed
    /// and that have not been opened yet.
    typed: VecDeque<u64>,
    /// Steps of the history (Back, Forward, Reload) the user asked for and
    /// that have not led anywhere local yet.
    steps: usize,
    /// How many of those credits fetches were allowed under (one fetch
    /// each, spent by the commit that ends the step).
    used: usize,
    /// Resources the committed document loaded: what its requests may name
    /// as their referrer, besides the document itself.
    loaded: Recent,
    /// The web origins of the documents this tab showed (by a hash of the
    /// origin): a step of the history may lead to any URL of them (see
    /// [`Policy::may_open`]).
    visited: Recent,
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
            typed: VecDeque::new(),
            steps: 0,
            used: 0,
            loaded: Recent::new(MAX_LOADED),
            visited: Recent::new(MAX_VISITED),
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

    /// Whether the browser may fetch this page for the history of the tab:
    /// the user asked for it in this tab, or it is of the origin of a
    /// document this tab showed (a document that pushes a burst of URLs
    /// reports only the last of them; the entries before it are known to
    /// the renderer's history alone). Scripts step through the history too
    /// (`history.back()`, `location.reload()`), so no command of the user
    /// is needed: web pages can open each other anyway.
    fn may_open(&self, url: &Url, key: u64) -> bool {
        self.user_asked(key)
            || self.doc.may_go_to(url)
            || (matches!(url.scheme(), "http" | "https")
                && self.visited.contains(self.hasher.hash_one(url.origin())))
    }

    /// A commit ends the step that led to it: its credit, and the fetch
    /// that was allowed under it, are spent.
    fn spend_step(&mut self) {
        self.steps = self.steps.saturating_sub(1);
        self.used = self.used.saturating_sub(1);
    }

    /// Spend the credit of a user command that leads to the local page with
    /// this key: the user typed it, or asked for a step of the history and
    /// the tab showed the page before.
    fn take_credit(&mut self, key: u64) -> bool {
        if let Some(i) = self.typed.iter().position(|k| *k == key) {
            self.typed.remove(i);
            return true;
        }
        if self.used < self.steps && self.user_asked(key) {
            self.used += 1;
            return true;
        }
        false
    }

    /// The user asked for something: what may now be opened. Call it for
    /// every command forwarded to the renderer, and for the input the tab
    /// starts with.
    pub fn command(&mut self, command: &EngineCommand) {
        match command {
            // Back, Forward and Reload lead to documents this tab showed,
            // which are known already; each is one credit for a local one.
            EngineCommand::Reload { .. } | EngineCommand::GoBack | EngineCommand::GoForward => {
                self.steps = (self.steps + 1).min(MAX_CREDITS);
            }
            EngineCommand::Navigate { input } => {
                if input.len() > MAX_URL_LEN {
                    return;
                }
                if let Some(fixed) = fixup_input(input, &self.search_url) {
                    let key = self.key(&fixed.url);
                    self.asked.touch(key);
                    if !matches!(fixed.url.scheme(), "http" | "https") {
                        self.typed.push_back(key);
                        if self.typed.len() > MAX_CREDITS {
                            self.typed.pop_front();
                        }
                    }
                    if let Some(fallback) = fixed.http_fallback {
                        let key = self.key(&fallback);
                        self.asked.touch(key);
                    }
                }
            }
            _ => {}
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
            // Only what passed the checks may be committed: a page that
            // cannot load shows its error at the URL that failed, but a
            // renderer that was refused has no claim to it.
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
        // Fetch §2.2.1, §2.2.2: a `no-cors` request is one that needs no
        // preflight, so it has such a method and such headers. Also to the
        // document's own origin: a redirect can lead to another.
        if request.effective_mode() == RequestMode::NoCors
            && matches!(scheme.as_str(), "http" | "https")
        {
            if !is_cors_safelisted_method(&request.method) {
                return Err(blocked("a no-cors request may only be GET, HEAD or POST"));
            }
            retain_no_cors_headers(&mut request.headers);
        }
        if matches!(scheme.as_str(), "http" | "https") {
            self.loaded.touch(key);
        }
        self.fetches.insert(id, Fetch::Resource);
        Ok(())
    }

    /// Whether `url` is of the committed document's own origin.
    fn same_origin(&self, url: &Url) -> bool {
        self.doc.origin.is_tuple() && url.origin() == self.doc.origin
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
            // the document's. So is the origin an error page's URL names.
            Some(origin) => {
                if origin.is_tuple() && self.doc.claimed.as_ref() != Some(origin) {
                    return Err(wrong());
                }
            }
        }
        request.origin = Some(self.doc.origin.clone());
        request.top_level_site = Some(self.doc.site.clone());
        request.local_access = self.doc.local_access;
        // Referrer Policy §8.3: the document, or what it loaded.
        if let Referrer::Url(referrer) = &request.referrer
            && !self.may_refer(referrer)
        {
            request.referrer = Referrer::Url(self.doc.current.clone());
        }
        Ok(())
    }

    /// Whether `url` may be the referrer of the committed document's
    /// request: the document itself, anything of its origin, or a resource
    /// the document loaded (a style sheet is the referrer of its images).
    fn may_refer(&self, url: &Url) -> bool {
        let key = self.key(url);
        key == self.key(&self.doc.url)
            || key == self.key(&self.doc.current)
            || self.same_origin(url)
            || self.loaded.contains(key)
    }

    /// A navigation: by the user (no origin), or by the document.
    fn check_navigation(
        &mut self,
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
                let url = request.url.clone();
                if !self.may_open(&url, key) {
                    return Err(blocked("the user did not ask for this page in this tab"));
                }
                if request.method != Method::GET || request.body.is_some() {
                    return Err(blocked("the browser opens pages with GET"));
                }
                // A local page needs the user's command just now, not only
                // that the tab showed it once.
                if !matches!(scheme, "http" | "https")
                    && !self.doc.may_go_to(&url)
                    && !self.take_credit(key)
                {
                    return Err(blocked("the user did not ask for this local page just now"));
                }
                request.headers.clear();
                request.referrer = Referrer::NoReferrer;
                request.top_level_site = None;
                request.local_access = false;
                Ok(())
            }
            Some(_) => {
                self.check_origin(request)?;
                // A page opens pages the way a link does: with GET (the
                // engine makes no other), and sends no headers of its own.
                if request.method != Method::GET || request.body.is_some() {
                    return Err(blocked("a page opens pages with GET"));
                }
                request.headers.clear();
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
    ///
    /// Returns what the UI is told: [`EngineEvent::Committed`] with the
    /// URL, and the security state the browser knows. The renderer's own
    /// `Committed` is dropped ([`Policy::event`]).
    pub fn commit(&mut self, url: &Url) -> Result<EngineEvent, PolicyError> {
        if url.as_str().len() > MAX_URL_LEN {
            return Err(PolicyError::UrlTooLong);
        }
        let key = self.key(url);
        // The document again (an encoding restart, also after the page
        // changed its URL; recovery): nothing new is opened.
        let same = !self.doc.refused && self.doc.same_document(url);
        let web = matches!(url.scheme(), "http" | "https");
        let allowed = match url.scheme() {
            "about" => url.path() == "blank" || same || self.take_credit(key),
            // Made in the renderer, no request: opened by a document that
            // may open them, or by the user.
            "ferrite" => same || self.doc.opens_data || self.take_credit(key),
            // Fetched: by a user command or a local document, which the
            // browser let through.
            "file" | "data" => same || self.grants.contains(key),
            "http" | "https" => same || self.user_asked(key) || self.grants.contains(key),
            "javascript" => return Err(PolicyError::NotGranted(shorten(url.as_str()))),
            // A scheme nothing implements: the renderer shows its error
            // page, with no request made. Such a document has an opaque
            // origin and no privileges.
            _ => true,
        };
        if !allowed {
            // Not an offence: a page can step back to a local page, or race
            // with the user's own steps. The renderer shows what it likes
            // there, but the page has no rights.
            self.doc = Doc::refused(url.clone());
            self.spend_step();
            self.forget_document();
            return Ok(EngineEvent::Committed {
                url: url.to_string(),
                security: SecurityState::Internal,
            });
        }
        let has_head = web && self.heads.iter().any(|(k, _)| *k == key);
        // A navigation that failed shows its error page at its URL, also if
        // that is of the document's origin; a restart has neither a new
        // head nor a navigation, and stays the document that it was.
        let restart =
            web && same && !has_head && !self.grants.contains(key) && self.doc.origin.is_tuple();
        let security = if restart {
            self.doc.security.clone()
        } else {
            self.security_of(url, key)
        };
        let again = same && (restart || *url == self.doc.url);
        self.asked.touch(key);
        if web {
            self.visited.touch(self.hasher.hash_one(url.origin()));
        }
        self.doc = Doc::new(url.clone(), security.clone(), has_head || restart);
        self.spend_step();
        if !again {
            self.forget_document();
        }
        Ok(EngineEvent::Committed {
            url: url.to_string(),
            security,
        })
    }

    /// What the document before this one allowed is over: only navigations
    /// still in flight keep their grants.
    fn forget_document(&mut self) {
        self.loaded.clear();
        self.grants.clear();
        let live: Vec<u64> = self
            .fetches
            .values()
            .filter_map(|fetch| match fetch {
                Fetch::Navigation(key) => Some(*key),
                Fetch::Resource => None,
            })
            .collect();
        for key in live {
            self.grants.touch(key);
        }
    }

    /// Whether `origin` is what the URL of the document names, though the
    /// document has no right to it (an error page): no offence, but it gets
    /// nothing.
    pub fn claims(&self, origin: &str) -> bool {
        (self.doc.claimed.as_ref()).is_some_and(|c| c.ascii_serialization() == origin)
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
    /// browser knows into `DocumentUrlChanged`. Returns whether to forward
    /// it: the renderer's `Committed` is not (the browser sends its own,
    /// when it accepts the `Commit`).
    pub fn event(&mut self, event: &mut EngineEvent) -> Result<bool, PolicyError> {
        match event {
            EngineEvent::Committed { .. } => return Ok(false),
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
                // (The credit of a Back that is still on its way is not spent
                // here: the page may change its URL at any time.)
                self.doc.current = parsed;
                *security = self.doc.security.clone();
            }
            EngineEvent::NavigationStarted {
                url,
                browser_initiated,
            } => {
                if *browser_initiated {
                    let parsed = parse(url)?;
                    let key = self.key(&parsed);
                    if !self.may_open(&parsed, key) {
                        return Err(PolicyError::NotAskedFor(shorten(url)));
                    }
                } else {
                    clip(url, MAX_TEXT_LEN);
                }
            }
            EngineEvent::LoadFailed { url, error } => {
                // The honest engine commits its error page first, at the
                // URL that failed.
                if parse(url)? != self.doc.url {
                    return Err(PolicyError::FailedElsewhere {
                        failed: shorten(url),
                        document: shorten(self.doc.url.as_str()),
                    });
                }
                clip(error, MAX_TEXT_LEN);
            }
            EngineEvent::TitleChanged(text) => clip(text, MAX_TITLE_LEN),
            EngineEvent::HoveredLink(Some(text)) => clip(text, MAX_LINK_LEN),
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
        Ok(true)
    }

    /// Whether the document may use this origin's storage: the committed
    /// document's own, as `Origin::ascii_serialization` writes it, and only
    /// if it is a tuple origin.
    pub fn storage(&self, origin: &str) -> bool {
        self.doc.storage_origin.as_deref() == Some(origin)
    }

    /// Where the committed document is now, if it has a `localStorage`: the
    /// URL of its storage notices.
    pub fn storage_url(&self) -> Option<&Url> {
        self.doc
            .storage_origin
            .is_some()
            .then_some(&self.doc.current)
    }

    /// The URL whose cookies the committed document reads and writes, if it
    /// is a web page (`http` or `https`) that the browser fetched: where
    /// the document is now. `claimed` is the URL the renderer's engine
    /// names (after `pushState` it is not the committed one, and the event
    /// that tells the browser comes later): it is used if it is of the
    /// document's own origin, and ignored otherwise.
    pub fn cookie_url(&self, claimed: &str) -> Option<Url> {
        if !self.doc.origin.is_tuple() {
            return None;
        }
        let claimed = (claimed.len() <= MAX_URL_LEN)
            .then(|| Url::parse(claimed).ok())
            .flatten()
            .filter(|url| self.doc.same_document(url));
        Some(claimed.unwrap_or_else(|| self.doc.current.clone()))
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

/// Fetch §2.2.2: a `no-cors` request keeps only the headers that are
/// "no-CORS-safelisted"; the page's others are removed, as a user agent
/// does that makes no preflight for it.
fn retain_no_cors_headers(headers: &mut HeaderMap) {
    if headers
        .iter()
        .any(|(name, value)| !is_no_cors_safelisted_request_header(name.as_str(), value.as_bytes()))
    {
        let kept: HeaderMap = headers
            .iter()
            .filter(|(name, value)| {
                is_no_cors_safelisted_request_header(name.as_str(), value.as_bytes())
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        *headers = kept;
    }
}

#[cfg(test)]
mod tests;
