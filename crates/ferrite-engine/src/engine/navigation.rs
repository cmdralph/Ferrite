//! Navigation and session history: starting a navigation, committing its
//! document, fragment navigations and history traversal (HTML §7.4).

use super::*;
use crate::history::{ScrollRestoration, display_title};
use crate::script::bindings::{self, navigation::NavigationRequest};

/// Whether a document may navigate to `url` (a hyperlink or a script, as
/// opposed to the user): only `http(s):` and `about:blank` in general,
/// `file:` URLs from documents with local access, and `ferrite:` and
/// `data:` URLs only from privileged ones.
fn content_may_open(url: &Url, local_access: bool, privileged: bool) -> bool {
    match url.scheme() {
        "http" | "https" => true,
        "about" => url.path() == "blank",
        "file" => local_access,
        "ferrite" | "data" => privileged,
        _ => true,
    }
}

/// Whether the documents at `a` and `b` are of one origin (a document of an
/// opaque origin, such as a `file:` or `data:` page, only of itself: the
/// same URL but for its query and fragment).
fn same_origin(a: &Url, b: &Url) -> bool {
    let (oa, ob) = (a.origin(), b.origin());
    if oa.is_tuple() || ob.is_tuple() {
        return oa == ob;
    }
    a.scheme() == b.scheme() && a.host_str() == b.host_str() && a.path() == b.path()
}

impl Engine {
    /// Address-bar input (see [`crate::fixup`]).
    pub(crate) fn navigate_input(&mut self, input: &str) {
        let Some(fixed) = fixup_input(input, &self.setup.search_url) else {
            return;
        };
        self.begin_navigation(NavRequest {
            url: fixed.url,
            fallback: fixed.http_fallback,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: true,
            restore_scroll: None,
            browser_initiated: true,
        });
    }

    /// Navigate the browser to an absolute URL (headless `load_url`).
    pub(crate) fn navigate_url(&mut self, url: Url) {
        self.begin_navigation(NavRequest {
            url,
            fallback: None,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: false,
            restore_scroll: None,
            browser_initiated: true,
        });
    }

    /// Commit an already parsed HTML document at `url` (headless
    /// `load_html`).
    pub(crate) fn commit_parsed_html(&mut self, doc: ferrite_dom::Document, url: Url) {
        self.commit_html(doc, None, url);
    }

    /// Commit an HTML document at `url` (headless `load_html`); `parser`:
    /// still being parsed, with scripting.
    pub(super) fn commit_html(
        &mut self,
        doc: ferrite_dom::Document,
        parser: Option<ParserState>,
        url: Url,
    ) {
        self.cancel_navigation();
        let security = security_for(&url, None);
        let req = NavRequest {
            url: url.clone(),
            fallback: None,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: false,
            restore_scroll: None,
            browser_initiated: false,
        };
        self.load_finished_sent = false;
        let extras = DocExtras {
            scripting: parser.is_some(),
            parser,
            ..DocExtras::default()
        };
        self.commit_page(req, doc, url, DocKind::Html, security, extras);
    }

    /// Parse (with scripting, when it applies) and commit an HTML string as
    /// the document at `url` (headless `load_html`).
    pub(crate) fn load_html_document(&mut self, html: &str, url: Url) {
        let log = self.compat().clone();
        log.scope(Some(Arc::from(url.as_str())), || {
            if self.scripting_for(&url, DocKind::Html) {
                let (doc, parser) = start_html_text(html);
                self.commit_html(doc, Some(parser), url);
                return;
            }
            let start = Instant::now();
            let doc = ferrite_html::parse_document(html, &crate::documents::parse_options());
            let parse = start.elapsed();
            self.commit_parsed_html(doc, url);
            self.page.borrow_mut().timings.parse = parse;
        });
    }

    /// Build and commit the document for a synthetic `200 OK` response at
    /// `url` with `content_type` and `body`, exactly as a navigation
    /// response (headless `load_bytes`: XML documents in reftests).
    pub(crate) fn commit_response(&mut self, body: Vec<u8>, content_type: &str, url: Url) {
        self.cancel_navigation();
        let req = NavRequest {
            url: url.clone(),
            fallback: None,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: false,
            restore_scroll: None,
            browser_initiated: false,
        };
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(content_type) {
            headers.insert(HeaderName::from_static("content-type"), value);
        }
        let response = Response::new(url, StatusCode::OK, headers, body);
        self.load_finished_sent = false;
        self.finish_navigation(req, response, Duration::ZERO);
    }

    /// The user started a navigation from the browser's own UI: what they
    /// did on the page before is no gesture a script may use against it
    /// (HTML §6.4.2 transient activation is consumed).
    fn clear_transient_activation(&self) {
        if let Some(runtime) = &self.script {
            bindings::events::clear_transient_activation(&runtime.host);
        }
    }

    pub(super) fn begin_navigation(&mut self, mut req: NavRequest) {
        if req.browser_initiated {
            self.clear_transient_activation();
        }
        let url = req.url.clone();
        if url.scheme() == "javascript" {
            report(
                CompatArea::Script,
                "javascript: URL (not supported yet)",
                &ellipsize(url.as_str(), 200),
            );
            return;
        }
        // HTML §7.4.2.2 "navigate": history handling "auto" becomes
        // "replace" when the URL equals the active document's URL.
        if req.kind == NavKind::Push
            && url == self.page.borrow().url
            && self.page.borrow().kind != DocKind::Blank
        {
            req.kind = NavKind::Replace;
        }
        // HTML §7.4.2.2 "navigate" step: same document with a fragment →
        // "navigate to a fragment" (not for reloads and traversals).
        if matches!(req.kind, NavKind::Push | NavKind::Replace)
            && url.fragment().is_some()
            && self.page.borrow().kind != DocKind::Error
            && equal_except_fragment(&url, &self.page.borrow().url)
        {
            self.cancel_navigation();
            self.navigate_to_fragment(url, req.kind);
            return;
        }
        if let Initiator::Content {
            local_access,
            privileged,
            ..
        } = &req.initiator
            && !content_may_open(&url, *local_access, *privileged)
        {
            tracing::debug!("blocked a content-initiated navigation to {url}");
            return;
        }
        self.fire_before_unload();
        // The bar shows the target of a navigation the user started; one
        // the page starts instead names the document on screen again, not
        // the target that was just cancelled.
        let replaced_the_users = self.browser_navigation_in_flight() && !req.browser_initiated;
        self.cancel_navigation();
        if replaced_the_users {
            self.send_current_url();
        }
        self.send(EngineEvent::NavigationStarted {
            url: url.to_string(),
            browser_initiated: req.browser_initiated,
        });
        self.load_finished_sent = false;
        self.progress = 0.05;
        self.send(EngineEvent::LoadProgress(0.05));
        match url.scheme() {
            "about" => {
                if url.path() == "blank" {
                    let doc = internal_document("");
                    self.commit_document(doc, url, DocKind::Blank, None, None, &req);
                } else {
                    let html = internal_pages::not_found_page(url.as_str());
                    self.commit_document(
                        internal_document(&html),
                        url,
                        DocKind::Error,
                        None,
                        None,
                        &req,
                    );
                }
            }
            "ferrite" => {
                let name = url
                    .host_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| url.path().trim_matches('/').to_string())
                    .to_ascii_lowercase();
                let entries = self.setup.compat.entries();
                let dropped = self.setup.compat.dropped();
                let (html, kind) = match internal_pages::page_for(&name, &entries, dropped) {
                    Some(html) => (html, DocKind::Internal),
                    None => (internal_pages::not_found_page(url.as_str()), DocKind::Error),
                };
                self.commit_document(internal_document(&html), url, kind, None, None, &req);
            }
            "http" | "https" | "file" | "data" => self.start_fetch(req),
            scheme => {
                report(CompatArea::Net, "URL scheme (unsupported)", scheme);
                let error = NetError::UnsupportedScheme(scheme.to_string());
                self.commit_error(&req, &error);
            }
        }
    }

    pub(super) fn start_fetch(&mut self, req: NavRequest) {
        let mut request = Request::get(req.url.clone()).with_destination(Destination::Document);
        request.cache_mode = req.cache_mode;
        request.user_activated = req.user_activated;
        if let Initiator::Content {
            origin,
            referrer,
            policy,
            local_access,
            ..
        } = &req.initiator
        {
            request.origin = Some(origin.clone());
            request.referrer = referrer.clone().map_or(Referrer::NoReferrer, Referrer::Url);
            request.referrer_policy = *policy;
            request.local_access = *local_access;
        }
        let (token, canceller) =
            self.env
                .loader
                .fetch(request, SinkMode::Navigation, MAX_DOCUMENT_BYTES);
        self.nav = Some(Navigation {
            token,
            canceller,
            request: req,
            expected: None,
            progress: 0.05,
            started: Instant::now(),
        });
    }

    pub(super) fn cancel_navigation(&mut self) {
        if let Some(nav) = self.nav.take()
            && let Some(c) = nav.canceller
        {
            c.cancel();
        }
    }

    /// The navigation response head arrived: refuse downloads and
    /// `204`/`205` early, without fetching the body.
    pub(super) fn nav_head(&mut self, head: ResponseHead) {
        let status = head.status.as_u16();
        let attachment = head
            .header_str("content-disposition")
            .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("attachment"));
        let mime = head.mime_type();
        let known_unsupported = mime.as_ref().is_some_and(|m| {
            let essence = m.essence();
            !matches!(
                essence.as_str(),
                "unknown/unknown" | "application/unknown" | "*/*" | "application/octet-stream"
            ) && matches!(classify(Some(m), b"", false), ContentKind::Unsupported(_))
        });
        let Some(nav) = self.nav.as_mut() else {
            return;
        };
        nav.expected = head
            .header_str("content-length")
            .and_then(|v| v.trim().parse::<u64>().ok());
        nav.progress = 0.1;
        if status == 204 || status == 205 {
            // HTML §7.4.2.2: no content means no navigation.
            if let Some(nav) = self.nav.take()
                && let Some(c) = nav.canceller
            {
                c.cancel();
            }
            self.end_without_commit();
            return;
        }
        if (attachment || known_unsupported) && head.ok() {
            let Some(nav) = self.nav.take() else {
                return;
            };
            if let Some(c) = &nav.canceller {
                c.cancel();
            }
            let essence = mime
                .map(|m| m.essence())
                .unwrap_or_else(|| "attachment".into());
            self.commit_unsupported(nav.request, &head.url, &essence);
        }
    }

    pub(super) fn nav_done(&mut self, nav: Navigation, result: Result<Box<Response>, NetError>) {
        match result {
            Ok(response) => {
                let network = nav.started.elapsed();
                self.finish_navigation(nav.request, *response, network);
            }
            Err(error) if error.is_cancelled() => {}
            Err(error) => {
                if error.is_connection_failure()
                    && let Some(fallback) = nav.request.fallback.clone()
                {
                    // Rule 5 of the input fixup: typed hosts fall back to
                    // http:// when https:// cannot connect.
                    let mut req = nav.request;
                    req.url = fallback;
                    req.fallback = None;
                    self.begin_navigation(req);
                    return;
                }
                self.commit_error(&nav.request, &error);
            }
        }
    }

    /// HTML §7.5 "load a document": build the document for a response.
    pub(super) fn finish_navigation(
        &mut self,
        req: NavRequest,
        response: Response,
        network: Duration,
    ) {
        let head = &response.head;
        let mut url = head.url.clone();
        // Fetch §4.4 step: a redirect target without a fragment keeps the
        // request's fragment.
        if url.fragment().is_none()
            && let Some(f) = req.url.fragment()
        {
            url.set_fragment(Some(f));
        }
        let status = head.status.as_u16();
        if status == 204 || status == 205 {
            self.end_without_commit();
            return;
        }
        check_panic_trigger(url.as_str());
        let mime = head.mime_type();
        let charset = mime.as_ref().and_then(|m| m.charset().map(str::to_string));
        let kind = classify(mime.as_ref(), &response.body, url.scheme() == "file");
        let security = security_for(&url, head.security.as_ref());
        let policy = head
            .header_str("referrer-policy")
            .and_then(ReferrerPolicy::from_header_value);
        if !head.ok() && response.body.is_empty() {
            // An HTTP error with nothing to show: our own error document,
            // and a failed load. (Error statuses with a body show the
            // server's page, as every browser does.)
            let reason = head.status.canonical_reason().unwrap_or("");
            let html = internal_pages::http_status_page(url.as_str(), status, reason);
            let doc = internal_document(&html);
            let extras = DocExtras {
                policy,
                ..DocExtras::default()
            };
            self.commit_page(req, doc, url.clone(), DocKind::Error, security, extras);
            self.send(EngineEvent::LoadFailed {
                url: url.to_string(),
                error: format!("HTTP {status} {reason}").trim_end().to_string(),
            });
            return;
        }
        let log = self.setup.compat.clone();
        let scope_url: Arc<str> = Arc::from(url.as_str());
        log.scope(Some(scope_url), || match kind {
            ContentKind::Xml | ContentKind::Svg => {
                // HTML §7.5.2 "loading XML documents" (crate::documents).
                let start = Instant::now();
                let mut loaded = if kind == ContentKind::Svg {
                    svg_document(&response.body, charset.as_deref(), &url)
                } else {
                    xml_document(&response.body, charset.as_deref(), &url)
                };
                // DOM §4.5 "content type": `createElement` creates HTML
                // elements in XHTML documents (DOM §4.6).
                loaded.doc.content_type = mime.as_ref().map(|m| Arc::from(m.essence().as_str()));
                let parse = start.elapsed();
                if let Some(e) = &loaded.error {
                    tracing::info!(url = %url, "{e}");
                }
                let extras = DocExtras {
                    title: loaded.title,
                    policy,
                    encoding: Some(loaded.encoding),
                    scripting: self.scripting_for(&url, DocKind::Html),
                    ..DocExtras::default()
                };
                // XML documents are web documents like HTML ones (the
                // Document's own `kind` says XML).
                self.commit_page(req, loaded.doc, url, DocKind::Html, security, extras);
                self.page.borrow_mut().timings.parse = parse;
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Html if self.scripting_for(&url, DocKind::Html) => {
                let (doc, parser, encoding) =
                    start_html_bytes(response.body.to_vec(), charset.as_deref(), None);
                let extras = DocExtras {
                    policy,
                    encoding: Some(encoding),
                    scripting: true,
                    parser: Some(parser),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Html, security, extras);
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Html => {
                let start = Instant::now();
                let (doc, encoding) = html_document(&response.body, charset.as_deref());
                let parse = start.elapsed();
                let extras = DocExtras {
                    policy,
                    encoding: Some(encoding),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Html, security, extras);
                self.page.borrow_mut().timings.parse = parse;
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Text => {
                let (doc, encoding) = text_document(&response.body, charset.as_deref());
                let extras = DocExtras {
                    title: Some(file_name_title(&url)),
                    policy,
                    encoding: Some(encoding),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Text, security, extras);
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Image => {
                let doc = image_document(&url);
                let extras = DocExtras {
                    title: Some(file_name_title(&url)),
                    policy,
                    prefetched: Some((url.clone(), response.body.clone())),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Image, security, extras);
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Unsupported(essence) => {
                self.commit_unsupported(req, &url, &essence);
            }
        });
    }

    pub(super) fn commit_unsupported(&mut self, req: NavRequest, url: &Url, essence: &str) {
        let html = internal_pages::unsupported_type_page(url.as_str(), essence);
        let doc = internal_document(&html);
        let security = security_for(url, None);
        self.commit_page(
            req,
            doc,
            url.clone(),
            DocKind::Error,
            security,
            DocExtras::default(),
        );
        self.send(EngineEvent::LoadFailed {
            url: url.to_string(),
            error: format!("cannot display {essence} (downloads arrive in Milestone 6)"),
        });
    }

    pub(super) fn commit_error(&mut self, req: &NavRequest, error: &NetError) {
        let url = req.url.clone();
        let html = internal_pages::net_error_page(url.as_str(), error);
        let doc = internal_document(&html);
        let request = NavRequest {
            url: url.clone(),
            fallback: None,
            kind: req.kind,
            initiator: Initiator::Browser,
            cache_mode: req.cache_mode,
            user_activated: false,
            restore_scroll: None,
            browser_initiated: req.browser_initiated,
        };
        self.commit_page(
            request,
            doc,
            url.clone(),
            DocKind::Error,
            SecurityState::Internal,
            DocExtras::default(),
        );
        self.send(EngineEvent::LoadFailed {
            url: url.to_string(),
            error: error.to_string(),
        });
    }

    pub(super) fn commit_document(
        &mut self,
        doc: ferrite_dom::Document,
        url: Url,
        kind: DocKind,
        title: Option<String>,
        policy: Option<ReferrerPolicy>,
        req: &NavRequest,
    ) {
        let security = security_for(&url, None);
        let request = NavRequest {
            url: req.url.clone(),
            fallback: None,
            kind: req.kind,
            initiator: Initiator::Browser,
            cache_mode: req.cache_mode,
            user_activated: false,
            restore_scroll: req.restore_scroll,
            browser_initiated: req.browser_initiated,
        };
        let extras = DocExtras {
            title,
            policy,
            ..DocExtras::default()
        };
        self.commit_page(request, doc, url, kind, security, extras);
    }

    /// Replace the page with a new document and update history (HTML
    /// §7.4.2.? "finalize a cross-document navigation").
    pub(super) fn commit_page(
        &mut self,
        req: NavRequest,
        doc: ferrite_dom::Document,
        url: Url,
        kind: DocKind,
        security: SecurityState,
        mut extras: DocExtras,
    ) {
        // A navigation still in flight is dropped with its fetch (the one
        // this commits was taken by now), except for an encoding restart,
        // which replaces only the document.
        if !extras.restart {
            self.cancel_navigation();
        }
        let init = PageInit {
            doc,
            url: url.clone(),
            kind,
            security: security.clone(),
            title_override: extras.title,
            referrer_policy: extras.policy,
            prefetched: extras.prefetched,
            cache_mode: req.cache_mode,
            device: self.device.clone(),
            encoding: extras.encoding.unwrap_or(encoding_rs::UTF_8),
            scripting: extras.scripting,
            parser: extras.parser,
        };
        // The old document is unloaded and its realm goes first (its host
        // holds the page).
        self.unload_document();
        // Before the new document can ask for anything (the beacons of the
        // old one's unload handlers have been sent, with its origin).
        self.sink.committing(self.tab, &url);
        let page = PageRef::new(Page::new(init, self.env.clone()));
        let old = std::mem::replace(&mut self.page, page);
        old.borrow_mut().cancel_all();
        drop(old);
        if extras.scripting
            && let Some(engine) = &self.setup.script
        {
            let runtime = ScriptRuntime::new(&**engine, self.page.clone());
            bindings::navigation::attach(&runtime.host, self.history.clone());
            self.script = Some(runtime);
        }
        self.reset_document_state();
        self.attach_script_runtime();
        self.publish_storage_origin();
        let title = self.display_title();
        let mut entry = HistoryEntry::new(
            url.clone(),
            title.clone(),
            Point::ZERO,
            self.page.borrow().id,
        );
        // What the entry brings from the one it replaces: its state, scroll
        // position and scroll restoration mode (HTML §7.4.6.1 "reload" keeps
        // them, traversal restores them), but not when the response was
        // redirected (HTML "create navigation params by fetching" resets
        // the classic history API state on every redirect, and a redirect
        // may lead to another origin) or the entry's URL is another
        // origin's.
        let inheritable = |old: HistoryEntry| {
            (equal_except_fragment(&url, &req.url) && same_origin(&old.url, &url)).then_some(old)
        };
        let mut inherited = None;
        match req.kind {
            NavKind::Push => self.history.push(entry),
            NavKind::Replace => {
                // A document committed again after an encoding change.
                inherited = extras.inherit.take();
                if let Some(old) = &inherited {
                    entry.inherit(old);
                }
                self.history.replace(entry);
            }
            NavKind::Reload(id) | NavKind::Traverse(id) => {
                match self
                    .history
                    .index_of(id)
                    .and_then(|i| self.history.get(i).map(|old| (i, old)))
                {
                    Some((i, old)) => {
                        inherited = inheritable(old);
                        if let Some(old) = &inherited {
                            entry.inherit(old);
                        }
                        self.history.replace_at(i, entry);
                    }
                    // The entry is gone (a `pushState()` or another
                    // navigation dropped it): a new one, with nothing from
                    // another.
                    None => self.history.push(entry),
                }
            }
        }
        if let Some(old) = &inherited
            && old.scroll_restoration == ScrollRestoration::Auto
        {
            self.pending_scroll = Some(PendingScroll::Restore(old.scroll));
        }
        if inherited.is_some()
            && let Some(p) = req.restore_scroll
        {
            self.pending_scroll = Some(PendingScroll::Restore(p));
        }
        if self.pending_scroll.is_none()
            && let Some(f) = url.fragment()
        {
            self.pending_scroll = Some(PendingScroll::Fragment(f.to_string()));
        }
        self.inherited_entry = inherited;
        self.history.retain_doc(self.page.borrow().id);
        self.load_finished_sent = false;
        self.send(EngineEvent::Committed {
            url: url.to_string(),
            security,
        });
        self.send(EngineEvent::TitleChanged(title));
        self.send(EngineEvent::Favicon(None));
        self.send_history();
        if extras.restart && self.nav.is_some() {
            self.announce_pending_navigation();
        } else {
            self.set_progress(0.5);
        }
        self.page.borrow_mut().take_title_changed();
        // Parse the rest and run the scripts that are ready.
        self.run_scripts();
    }

    /// Tell the UI about the navigation in flight again, after a commit
    /// (which the UI takes for the end of what it showed): its URL, if the
    /// user started it, and its progress.
    fn announce_pending_navigation(&mut self) {
        let Some(nav) = &self.nav else {
            return;
        };
        let (url, browser_initiated, progress) = (
            nav.request.url.to_string(),
            nav.request.browser_initiated,
            nav.progress,
        );
        self.send(EngineEvent::NavigationStarted {
            url,
            browser_initiated,
        });
        self.progress = progress;
        self.send(EngineEvent::LoadProgress(progress));
    }

    pub(super) fn reset_document_state(&mut self) {
        self.scroll = Point::ZERO;
        self.last_emitted_scroll = None;
        self.pending_scroll = None;
        self.layouts_seen = 0;
        self.frame.last = None;
        self.frame.painted_region = None;
        self.hover.clear();
        self.active.clear();
        self.pressed_link = None;
        if self.hovered_link.take().is_some() {
            self.send(EngineEvent::HoveredLink(None));
        }
        if self.cursor != CursorKind::Default {
            self.cursor = CursorKind::Default;
            self.send(EngineEvent::CursorChanged(CursorKind::Default));
        }
    }

    /// The title shown for the current page.
    pub(super) fn display_title(&self) -> String {
        display_title(&self.page.borrow())
    }

    pub(super) fn send_history(&self) {
        self.send(EngineEvent::HistoryChanged {
            can_go_back: self.history.can_go_back(),
            can_go_forward: self.history.can_go_forward(),
        });
    }

    /// HTML §7.4.2.3.3 "navigate to a fragment": same document, new
    /// session history entry, scroll to the indicated part, update
    /// `:target`, then `popstate` and `hashchange` (HTML §7.4.6.3 "update
    /// document for history step application").
    pub(super) fn navigate_to_fragment(&mut self, url: Url, kind: NavKind) {
        let old_url = self.page.borrow().url.clone();
        self.page.borrow_mut().set_url(url.clone());
        let mut entry = HistoryEntry::new(
            url.clone(),
            self.display_title(),
            self.scroll,
            self.page.borrow().id,
        );
        if let Some(current) = self.history.current() {
            entry.scroll_restoration = current.scroll_restoration;
        }
        if kind == NavKind::Replace {
            self.history.replace(entry);
        } else {
            self.history.push(entry);
        }
        self.pending_scroll = None;
        let fragment = url.fragment().unwrap_or("").to_string();
        self.scroll_to_fragment(&fragment);
        self.send_same_document_change();
        self.send_history();
        self.fire_history_events(&old_url, &url);
    }

    /// Tell the UI the document's URL (and security state) as they are
    /// now, the document itself being the one it shows.
    pub(super) fn send_document_url_changed(&self) {
        let (url, security) = {
            let page = self.page.borrow();
            (page.url.to_string(), page.security.clone())
        };
        self.send(EngineEvent::DocumentUrlChanged { url, security });
    }

    /// The address bar, which may show the URL of a navigation that ended
    /// or was replaced, names the document on screen again. A tab that
    /// has no document yet (its initial blank page, no history entry) has
    /// nothing to name: the URL the user typed stays.
    fn send_current_url(&self) {
        if self.page.borrow().kind == DocKind::Blank && self.history.current().is_none() {
            return;
        }
        self.send_document_url_changed();
    }

    /// Tell the UI where the document is after a step within it (a
    /// fragment navigation, a traversal, `pushState()`): the URL, and for a
    /// document without a `<title>`, whose title is its URL, the title.
    pub(super) fn send_same_document_change(&self) {
        self.send_document_url_changed();
        if self.page.borrow().title.is_none() {
            self.send(EngineEvent::TitleChanged(self.display_title()));
        }
    }

    /// A navigation ended without a document to commit (`204`, `205`):
    /// the load is over, and the address bar names the document on screen
    /// again.
    fn end_without_commit(&mut self) {
        self.send_current_url();
        self.send(EngineEvent::LoadFinished);
        self.load_finished_sent = true;
    }

    /// HTML §7.4.6.3 "update document for history step application" for a
    /// step within the document: `popstate`, and `hashchange` if the
    /// fragment changed. What the listeners ask for is left to the next
    /// event loop turn ([`bindings::navigation::has_pending`]), so
    /// listeners that navigate again cannot recurse the engine.
    pub(super) fn fire_history_events(&mut self, old: &Url, new: &Url) {
        let Some(runtime) = self.script.as_mut() else {
            return;
        };
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || {
            bindings::navigation::update_document(&mut *runtime.realm, &runtime.host, old, new);
        });
    }

    /// What the document's script left for the engine (the hook of
    /// [`Engine::apply_script_requests`]): the UI is told about URL and
    /// history changes `pushState()` and fragment navigations made (once,
    /// however many there were), and a requested navigation, reload or
    /// traversal starts. Returns whether one started.
    pub(super) fn apply_navigation_requests(&mut self) -> bool {
        let Some(runtime) = self.script.as_ref() else {
            return false;
        };
        let pending = bindings::navigation::take_pending(&runtime.host);
        if pending.committed {
            self.send_same_document_change();
            self.send_history();
        }
        if pending.scrolled_to_fragment {
            // A restored position is void. If the fragment named nothing yet
            // (the parser has not reached the element), HTML §7.4.6.4 "try
            // to scroll to the fragment" goes on trying with the
            // document's URL fragment: after the next layouts, until the
            // document has loaded. (The hook runs after the script, by
            // which time the parser may have finished: whether the
            // document is "still loading" cannot decide this.)
            let fragment = pending
                .fragment_unresolved
                .then(|| self.page.borrow().url.fragment().map(str::to_string))
                .flatten();
            self.pending_scroll = fragment.map(PendingScroll::Fragment);
        }
        let Some(request) = pending.request else {
            return false;
        };
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        let gesture = pending.activated;
        log.scope(Some(url), || match request {
            NavigationRequest::Navigate { url, replace } => {
                self.navigate_from_script(url, replace, gesture);
            }
            NavigationRequest::Reload => {
                if gesture || !self.browser_navigation_in_flight() {
                    self.reload_with(false, false);
                }
            }
            NavigationRequest::Traverse(delta) => self.traverse_from_script(delta, gesture),
        });
        true
    }

    /// Whether a navigation the user started from the browser's UI waits
    /// for its response. A page's navigation without a user gesture is
    /// ignored meanwhile (HTML §7.4.2.2 "navigate": a navigation the
    /// browser started is not the page's to cancel), or a page could keep
    /// the user from ever leaving it.
    pub(super) fn browser_navigation_in_flight(&self) -> bool {
        self.nav
            .as_ref()
            .is_some_and(|nav| nav.request.browser_initiated)
    }

    /// Start the navigation a script requested (`location.href = …`,
    /// `assign`, `replace`): content-initiated with the document's origin,
    /// referrer and policy, so every check on content navigations applies;
    /// a script is never trusted to open `ferrite:`, `file:` (unless it
    /// runs from a `file:` page) or `data:` URLs.
    fn navigate_from_script(&mut self, url: Url, replace: bool, gesture: bool) {
        if !gesture && self.browser_navigation_in_flight() {
            return;
        }
        let initiator = {
            let page = self.page.borrow();
            Initiator::Content {
                origin: page.url.origin(),
                referrer: Some(page.url.clone()),
                policy: page.referrer_policy(),
                local_access: page.local_access(),
                privileged: false,
            }
        };
        self.begin_navigation(NavRequest {
            url,
            fallback: None,
            kind: if replace {
                NavKind::Replace
            } else {
                NavKind::Push
            },
            initiator,
            cache_mode: CacheMode::Default,
            user_activated: false,
            restore_scroll: None,
            browser_initiated: false,
        });
    }

    /// Scroll to the indicated part of the document and set `:target`.
    /// Returns false when the target has no box yet.
    pub(super) fn scroll_to_fragment(&mut self, fragment: &str) -> bool {
        // Where the element is depends on what script changed so far.
        self.page.borrow_mut().flush_layout();
        let indicated = self.page.borrow().indicated_part(fragment);
        match indicated {
            Indicated::Top => {
                self.page.borrow_mut().set_target(None);
                self.scroll_root_to(Point::ZERO);
                true
            }
            Indicated::Element(node) => {
                self.page.borrow_mut().set_target(Some(node));
                let position = self.page.borrow().scroll_position_for(node, self.scroll);
                match position {
                    Some(p) => {
                        self.scroll_root_to(p);
                        true
                    }
                    None => false,
                }
            }
            Indicated::Nothing => {
                self.page.borrow_mut().set_target(None);
                false
            }
        }
    }

    pub(super) fn reload(&mut self, bypass_cache: bool) {
        self.reload_with(bypass_cache, true);
    }

    /// Reload the current entry; `user_activated`: the user asked for it
    /// (not a script).
    fn reload_with(&mut self, bypass_cache: bool, user_activated: bool) {
        let (url, id) = self.history.current().map_or_else(
            || (self.page.borrow().url.clone(), 0),
            |e| (e.url.clone(), e.id),
        );
        self.begin_navigation(NavRequest {
            url,
            fallback: None,
            kind: NavKind::Reload(id),
            initiator: Initiator::Browser,
            // A normal reload revalidates; a hard reload bypasses the cache.
            cache_mode: if bypass_cache {
                CacheMode::Reload
            } else {
                CacheMode::NoCache
            },
            user_activated,
            restore_scroll: None,
            browser_initiated: user_activated,
        });
    }

    pub(super) fn stop(&mut self) {
        if self.nav.is_some() {
            self.cancel_navigation();
            self.send_current_url();
        }
        self.page.borrow_mut().cancel_all();
        if !self.load_finished_sent {
            self.load_finished_sent = true;
            self.send(EngineEvent::LoadFinished);
        }
    }

    /// A traversal a script asked for (`history.go()`): within the document
    /// it is always fine; to another document it must pass the checks a
    /// content navigation to that entry's URL would, so a web page cannot
    /// reach `ferrite:`, `data:` or (from the web) `file:` entries.
    fn traverse_from_script(&mut self, delta: isize, gesture: bool) {
        let Some(target) = self.history.offset(delta) else {
            return;
        };
        let Some(entry) = self.history.get(target) else {
            return;
        };
        let same_document = entry.doc_id == self.page.borrow().id && entry.doc_id != 0;
        let local_access = self.page.borrow().local_access();
        if !same_document && !content_may_open(&entry.url, local_access, false) {
            tracing::debug!("blocked a script traversal to {}", entry.url);
            return;
        }
        if !gesture && self.browser_navigation_in_flight() {
            // The page may not cancel what the user started. A traversal
            // to another document is ignored; one within the document
            // happens, and the user's navigation goes on.
            if same_document {
                self.traverse_in_document(target, entry);
            }
            return;
        }
        self.traverse(delta, false);
    }

    /// HTML §7.4.6 "traverse the history by a delta".
    /// `browser_initiated`: from the Back and Forward buttons, not a script.
    pub(super) fn traverse(&mut self, delta: isize, browser_initiated: bool) {
        if browser_initiated {
            self.clear_transient_activation();
        }
        let Some(target) = self.history.offset(delta) else {
            return;
        };
        let Some(entry) = self.history.get(target) else {
            return;
        };
        if entry.doc_id == self.page.borrow().id && entry.doc_id != 0 {
            // Same document: a fragment or `pushState` traversal.
            self.cancel_navigation();
            self.traverse_in_document(target, entry);
            return;
        }
        let restore_scroll =
            (entry.scroll_restoration == ScrollRestoration::Auto).then_some(entry.scroll);
        let id = entry.id;
        self.begin_navigation(NavRequest {
            url: entry.url,
            fallback: None,
            kind: NavKind::Traverse(id),
            initiator: Initiator::Browser,
            cache_mode: CacheMode::ForceCache,
            user_activated: false,
            restore_scroll,
            browser_initiated,
        });
    }

    /// HTML §7.4.6.3 "update document for history step application" for
    /// the entry `target` of this document: its URL becomes the document's,
    /// `popstate` fires with its state, the scroll position is restored
    /// (unless the entry's scroll restoration is "manual"), then
    /// `hashchange` follows if the fragment differs.
    fn traverse_in_document(&mut self, target: usize, entry: HistoryEntry) {
        let old_url = self.page.borrow().url.clone();
        self.history.set_index(target);
        self.page.borrow_mut().set_url(entry.url.clone());
        let fragment = entry.url.fragment().unwrap_or("").to_string();
        let indicated = self.page.borrow().indicated_part(&fragment);
        match indicated {
            Indicated::Element(n) => self.page.borrow_mut().set_target(Some(n)),
            _ => self.page.borrow_mut().set_target(None),
        }
        self.send_same_document_change();
        self.send_history();
        let page_id = self.page.borrow().id;
        // Where to restore, as the entry had it before the listeners ran:
        // they may replace the state of this very entry, which saves the
        // scroll position the page has by then.
        let (entry_id, position) = (entry.id, entry.scroll);
        self.fire_history_events(&old_url, &entry.url);
        // Where a listener scrolled, before the position is restored.
        self.apply_geometry_requests();
        // A listener may have navigated again; then its entry decides. The
        // mode may have changed too (`history.scrollRestoration`).
        let restore = self.page.borrow().id == page_id
            && self.history.current().is_some_and(|e| {
                e.id == entry_id && e.scroll_restoration == ScrollRestoration::Auto
            });
        if restore {
            // The position is clamped to what the listeners made of the
            // layout.
            self.page.borrow_mut().flush_layout();
            self.scroll_root_to(position);
        }
    }
}
