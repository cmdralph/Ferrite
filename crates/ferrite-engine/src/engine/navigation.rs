//! Navigation and session history: starting a navigation, committing its
//! document, fragment navigations and history traversal (HTML §7.4).

use super::*;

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
        };
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(content_type) {
            headers.insert(HeaderName::from_static("content-type"), value);
        }
        let response = Response::new(url, StatusCode::OK, headers, body);
        self.load_finished_sent = false;
        self.finish_navigation(req, response, Duration::ZERO);
    }

    pub(super) fn begin_navigation(&mut self, mut req: NavRequest) {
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
        {
            let allowed = match url.scheme() {
                "http" | "https" => true,
                "about" => url.path() == "blank",
                "file" => *local_access,
                "ferrite" | "data" => *privileged,
                _ => true,
            };
            if !allowed {
                tracing::debug!("blocked a content-initiated navigation to {url}");
                return;
            }
        }
        self.fire_before_unload();
        self.cancel_navigation();
        self.send(EngineEvent::NavigationStarted {
            url: url.to_string(),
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
            self.send(EngineEvent::LoadFinished);
            self.load_finished_sent = true;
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
            self.send(EngineEvent::LoadFinished);
            self.load_finished_sent = true;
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
        extras: DocExtras,
    ) {
        self.nav = None;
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
        let page = PageRef::new(Page::new(init, self.env.clone()));
        let old = std::mem::replace(&mut self.page, page);
        old.borrow_mut().cancel_all();
        drop(old);
        if extras.scripting
            && let Some(engine) = &self.setup.script
        {
            self.script = Some(ScriptRuntime::new(&**engine, self.page.clone()));
        }
        self.reset_document_state();
        self.attach_script_runtime();
        let title = self.display_title();
        let entry = HistoryEntry {
            url: url.clone(),
            title: title.clone(),
            scroll: Point::ZERO,
            doc_id: self.page.borrow().id,
        };
        let previous_scroll = self.history.current().map(|e| e.scroll);
        match req.kind {
            NavKind::Push => self.history.push(entry),
            NavKind::Replace => self.history.replace(entry),
            NavKind::Reload => {
                let scroll = previous_scroll.unwrap_or(Point::ZERO);
                self.history.replace(HistoryEntry { scroll, ..entry });
                self.pending_scroll = Some(PendingScroll::Restore(scroll));
            }
            NavKind::Traverse(i) => {
                self.history.set_index(i);
                let scroll = self.history.get(i).map(|e| e.scroll).unwrap_or(Point::ZERO);
                if let Some(e) = self.history.entry_mut(i) {
                    *e = HistoryEntry { scroll, ..entry };
                }
                self.pending_scroll = Some(PendingScroll::Restore(scroll));
            }
        }
        if let Some(p) = req.restore_scroll {
            self.pending_scroll = Some(PendingScroll::Restore(p));
        }
        if self.pending_scroll.is_none()
            && let Some(f) = url.fragment()
        {
            self.pending_scroll = Some(PendingScroll::Fragment(f.to_string()));
        }
        self.history.retain_doc(self.page.borrow().id);
        self.load_finished_sent = false;
        self.send(EngineEvent::Committed {
            url: url.to_string(),
            security,
        });
        self.send(EngineEvent::TitleChanged(title));
        self.send(EngineEvent::Favicon(None));
        self.send_history();
        self.set_progress(0.5);
        self.page.borrow_mut().take_title_changed();
        // Parse the rest and run the scripts that are ready.
        self.run_scripts();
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
        let title = match &self.page.borrow().title {
            Some(t) => t.clone(),
            None if self.page.borrow().kind == DocKind::Blank => String::new(),
            None => self.page.borrow().url.to_string(),
        };
        ellipsize(&title, MAX_TITLE_LEN)
    }

    pub(super) fn send_history(&self) {
        self.send(EngineEvent::HistoryChanged {
            can_go_back: self.history.can_go_back(),
            can_go_forward: self.history.can_go_forward(),
        });
    }

    /// HTML §7.4.2.3.3 "navigate to a fragment": same document, new
    /// session history entry, scroll to the indicated part, update
    /// `:target`.
    pub(super) fn navigate_to_fragment(&mut self, url: Url, kind: NavKind) {
        self.page.borrow_mut().set_url(url.clone());
        let entry = HistoryEntry {
            url: url.clone(),
            title: self.display_title(),
            scroll: self.scroll,
            doc_id: self.page.borrow().id,
        };
        if kind == NavKind::Replace {
            self.history.replace(entry);
        } else {
            self.history.push(entry);
        }
        self.pending_scroll = None;
        let fragment = url.fragment().unwrap_or("").to_string();
        self.scroll_to_fragment(&fragment);
        self.send(EngineEvent::Committed {
            url: url.to_string(),
            security: self.page.borrow().security.clone(),
        });
        self.send_history();
    }

    /// Scroll to the indicated part of the document and set `:target`.
    /// Returns false when the target has no box yet.
    pub(super) fn scroll_to_fragment(&mut self, fragment: &str) -> bool {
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
        let url = self
            .history
            .current()
            .map(|e| e.url.clone())
            .unwrap_or_else(|| self.page.borrow().url.clone());
        self.begin_navigation(NavRequest {
            url,
            fallback: None,
            kind: NavKind::Reload,
            initiator: Initiator::Browser,
            // A normal reload revalidates; a hard reload bypasses the cache.
            cache_mode: if bypass_cache {
                CacheMode::Reload
            } else {
                CacheMode::NoCache
            },
            user_activated: true,
            restore_scroll: None,
        });
    }

    pub(super) fn stop(&mut self) {
        self.cancel_navigation();
        self.page.borrow_mut().cancel_all();
        if !self.load_finished_sent {
            self.load_finished_sent = true;
            self.send(EngineEvent::LoadFinished);
        }
    }

    /// HTML §7.4.6 "traverse the history by a delta".
    pub(super) fn traverse(&mut self, delta: isize) {
        let Some(target) = self.history.offset(delta) else {
            return;
        };
        let Some(entry) = self.history.get(target).cloned() else {
            return;
        };
        if entry.doc_id == self.page.borrow().id && entry.doc_id != 0 {
            // Same document: a fragment traversal.
            self.cancel_navigation();
            self.history.set_index(target);
            self.page.borrow_mut().set_url(entry.url.clone());
            let fragment = entry.url.fragment().unwrap_or("").to_string();
            let indicated = self.page.borrow().indicated_part(&fragment);
            match indicated {
                Indicated::Element(n) => self.page.borrow_mut().set_target(Some(n)),
                _ => self.page.borrow_mut().set_target(None),
            }
            self.scroll_root_to(entry.scroll);
            self.send(EngineEvent::Committed {
                url: entry.url.to_string(),
                security: self.page.borrow().security.clone(),
            });
            self.send_history();
            return;
        }
        self.begin_navigation(NavRequest {
            url: entry.url,
            fallback: None,
            kind: NavKind::Traverse(target),
            initiator: Initiator::Browser,
            cache_mode: CacheMode::ForceCache,
            user_activated: false,
            restore_scroll: Some(entry.scroll),
        });
    }
}
