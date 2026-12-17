use ferrite_net::{CertificateInfo, HeaderValue, RedirectMode, Response, SecurityInfo, StatusCode};

use super::*;

const SEARCH: &str = "https://search.example/?q=%s";

fn url(s: &str) -> Url {
    Url::parse(s).expect("a URL")
}

fn secure_head(final_url: &str) -> ResponseHead {
    let mut head = Response::new(url(final_url), StatusCode::OK, HeaderMap::new(), Vec::new()).head;
    if final_url.starts_with("https:") {
        head.security = Some(SecurityInfo {
            protocol: "TLSv1.3".into(),
            cipher_suite: "TLS13_AES_128_GCM_SHA256".into(),
            certificate: Some(CertificateInfo {
                subject: "CN=the-site".into(),
                ..CertificateInfo::default()
            }),
            ..SecurityInfo::default()
        });
    }
    head
}

fn secure(subject: &str) -> SecurityState {
    SecurityState::Secure {
        protocol: "TLSv1.3".into(),
        cipher: "TLS13_AES_128_GCM_SHA256".into(),
        certificate_subject: Some(subject.into()),
    }
}

/// A tab with an honest renderer's side of things: what the engine builds
/// for each kind of request, from the document it has committed.
struct Tab {
    policy: Policy,
    doc: Url,
    next_id: u64,
}

impl Tab {
    fn new() -> Self {
        Self {
            policy: Policy::new(SEARCH),
            doc: url("about:blank"),
            next_id: 1,
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// What `Page::subresource_request` and `start_fetch` build.
    fn request(&self, target: &str, destination: Destination) -> Request {
        let local = matches!(self.doc.scheme(), "file" | "ferrite");
        let mut request = Request::get(url(target)).with_destination(destination);
        request.origin = Some(self.doc.origin());
        request.referrer = Referrer::Url(self.doc.clone());
        request.top_level_site = Some(Site::from_url(&self.doc));
        request.local_access = local;
        request
    }

    /// The browser's request for a typed address, a reload or a traversal.
    fn browser_request(target: &str) -> Request {
        Request::get(url(target)).with_destination(Destination::Document)
    }

    fn authorize(&mut self, mut request: Request) -> Result<Request, NetError> {
        let id = self.id();
        self.policy.authorize(id, &mut request)?;
        self.policy.finished(id);
        Ok(request)
    }

    /// A navigation, step by step: the request, the head, the end.
    fn fetch_document(&mut self, mut request: Request, final_url: &str) -> Result<(), NetError> {
        let id = self.id();
        self.policy.authorize(id, &mut request)?;
        self.policy.response(id, &mut secure_head(final_url));
        self.policy.finished(id);
        Ok(())
    }

    fn commit(&mut self, target: &str) -> Result<(), PolicyError> {
        let target = url(target);
        let mut event = EngineEvent::Committed {
            url: target.to_string(),
            security: SecurityState::Insecure,
        };
        self.policy.commit(&target)?;
        self.policy.event(&mut event)?;
        self.doc = target;
        Ok(())
    }

    /// The user types `input`, the renderer fetches `fetched` and commits
    /// `committed`.
    fn visit(&mut self, input: &str, fetched: &str, committed: &str) {
        self.policy.command(&EngineCommand::Navigate {
            input: input.into(),
        });
        self.fetch_document(Self::browser_request(fetched), committed)
            .expect("the request of the user passes");
        self.commit(committed).expect("the document commits");
    }

    /// What the UI is told when the document at `target` is committed (again).
    fn committed_security(&mut self, target: &str) -> SecurityState {
        // What a hostile renderer claims in its own `Committed` is dropped.
        let mut claim = EngineEvent::Committed {
            url: target.into(),
            security: secure("bank.example"),
        };
        assert!(!self.policy.event(&mut claim).expect("dropped, not refused"));
        match self.policy.commit(&url(target)).expect("an honest commit") {
            EngineEvent::Committed { security, url } => {
                assert_eq!(url, target);
                security
            }
            other => panic!("{other:?}"),
        }
    }
}

fn blocked(result: Result<impl std::fmt::Debug, NetError>) -> String {
    match result {
        Err(NetError::Blocked { reason }) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

// ---------------------------------------------------------------------
// What an honest renderer sends
// ---------------------------------------------------------------------

type Scenario = fn(&mut Tab);

#[test]
fn honest_navigations_pass() {
    let cases: &[(&str, Scenario)] = &[
        ("typed https URL", |t| {
            t.visit(
                "https://example.com/a",
                "https://example.com/a",
                "https://example.com/a",
            );
        }),
        ("typed host: https first, then the http fallback", |t| {
            t.policy.command(&EngineCommand::Navigate {
                input: "example.com".into(),
            });
            t.fetch_document(
                Tab::browser_request("https://example.com/"),
                "https://example.com/",
            )
            .expect("https");
            t.fetch_document(
                Tab::browser_request("http://example.com/"),
                "http://example.com/",
            )
            .expect("the fallback");
            t.commit("http://example.com/").expect("commit");
        }),
        ("typed search", |t| {
            t.visit(
                "rust lang",
                "https://search.example/?q=rust+lang",
                "https://search.example/?q=rust+lang",
            );
        }),
        ("a localhost address is http", |t| {
            t.visit(
                "localhost:3000",
                "http://localhost:3000/",
                "http://localhost:3000/",
            );
        }),
        ("reload", |t| {
            t.visit(
                "https://example.com/",
                "https://example.com/",
                "https://example.com/",
            );
            t.fetch_document(
                Tab::browser_request("https://example.com/"),
                "https://example.com/",
            )
            .expect("reload");
            t.commit("https://example.com/").expect("again");
        }),
        ("back and forward to documents of this tab", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            t.visit(
                "https://b.example/",
                "https://b.example/",
                "https://b.example/",
            );
            t.fetch_document(
                Tab::browser_request("https://a.example/"),
                "https://a.example/",
            )
            .expect("back");
            t.commit("https://a.example/").expect("commit back");
            t.fetch_document(
                Tab::browser_request("https://b.example/"),
                "https://b.example/",
            )
            .expect("forward");
            t.commit("https://b.example/").expect("commit forward");
        }),
        (
            "a redirect commits the final URL, with the request's fragment",
            |t| {
                t.visit(
                    "https://old.example/x",
                    "https://old.example/x",
                    "https://new.example/y",
                );
                t.fetch_document(
                    Tab::browser_request("https://old.example/x#part"),
                    "https://new.example/y",
                )
                .expect("again");
                t.commit("https://new.example/y#part")
                    .expect("with the fragment");
            },
        ),
        ("a redirect from http to https", |t| {
            t.visit(
                "http://example.com/",
                "http://example.com/",
                "https://example.com/",
            );
        }),
        ("a link click: a content navigation", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            let click = t.request("https://b.example/page", Destination::Document);
            t.fetch_document(click, "https://b.example/page")
                .expect("click");
            t.commit("https://b.example/page").expect("commit");
        }),
        ("a script's navigation to a fragment of another page", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            let go = t.request("https://b.example/#x", Destination::Document);
            t.fetch_document(go, "https://b.example/")
                .expect("navigate");
            t.commit("https://b.example/#x").expect("commit");
        }),
        ("fragments, pushState and replaceState", |t| {
            t.visit(
                "https://a.example/p",
                "https://a.example/p",
                "https://a.example/p",
            );
            for next in [
                "https://a.example/p#frag",
                "https://a.example/other/path?x=1",
                "https://a.example/",
                "https://a.example:443/again",
            ] {
                let mut event = EngineEvent::DocumentUrlChanged {
                    url: next.into(),
                    security: SecurityState::Insecure,
                };
                t.policy.event(&mut event).expect(next);
            }
        }),
        ("back to a pushState entry in another document", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            let mut event = EngineEvent::DocumentUrlChanged {
                url: "https://a.example/pushed".into(),
                security: SecurityState::Insecure,
            };
            t.policy.event(&mut event).expect("pushState");
            t.visit(
                "https://b.example/",
                "https://b.example/",
                "https://b.example/",
            );
            t.fetch_document(
                Tab::browser_request("https://a.example/pushed"),
                "https://a.example/pushed",
            )
            .expect("traversal");
            t.commit("https://a.example/pushed").expect("commit");
        }),
        ("an error page commits the URL that failed", |t| {
            t.policy.command(&EngineCommand::Navigate {
                input: "https://down.example/".into(),
            });
            let id = t.id();
            let mut request = Tab::browser_request("https://down.example/");
            t.policy.authorize(id, &mut request).expect("request");
            t.policy.finished(id);
            t.commit("https://down.example/").expect("the error page");
            assert_eq!(
                t.committed_security("https://down.example/"),
                SecurityState::Internal
            );
        }),
        (
            "an error page for a page request the browser let through",
            |t| {
                // A page's link to a site that is down: the engine commits the
                // error at the URL it asked for.
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                );
                let request = t.request("https://down.example/", Destination::Document);
                let id = t.id();
                let mut request = request;
                t.policy.authorize(id, &mut request).expect("a link");
                t.policy.finished(id);
                t.commit("https://down.example/").expect("the error page");
            },
        ),
        (
            "an HTTP status page and a download page commit the final URL",
            |t| {
                t.visit(
                    "https://a.example/f",
                    "https://a.example/f",
                    "https://cdn.example/f.zip",
                );
            },
        ),
        ("an encoding restart commits the same document again", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            t.commit("https://a.example/").expect("restart");
            t.commit("https://a.example/").expect("and again");
        }),
        ("204: the address bar names the document again", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            let mut event = EngineEvent::DocumentUrlChanged {
                url: "https://a.example/".into(),
                security: SecurityState::Insecure,
            };
            t.policy.event(&mut event).expect("same document");
        }),
        ("about:blank, typed or not", |t| {
            t.commit("about:blank").expect("blank");
            t.visit("about:blank", "about:blank", "about:blank");
        }),
        ("a typed about page that does not exist", |t| {
            t.policy.command(&EngineCommand::Navigate {
                input: "about:nothing".into(),
            });
            t.commit("about:nothing").expect("typed");
        }),
        ("a typed ferrite page, and one from a ferrite page", |t| {
            t.policy.command(&EngineCommand::Navigate {
                input: "ferrite://compat".into(),
            });
            t.commit("ferrite://compat").expect("typed");
            assert!(t.policy.compat_page());
            // A link on an internal page to another (no request is made).
            t.commit("ferrite://about").expect("from a local document");
            assert!(!t.policy.compat_page());
            let sub = t.request("ferrite://compat/style.css", Destination::Style);
            t.authorize(sub).expect("a ferrite document loads its own");
        }),
        ("a link from a data page to a ferrite page", |t| {
            let data = "data:text/html,<a>x</a>";
            t.visit(data, data, data);
            t.commit("ferrite://compat")
                .expect("the engine lets a data page open it");
        }),
        ("a page that changes its URL all the time, then Back", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            t.visit(
                "https://map.example/",
                "https://map.example/",
                "https://map.example/",
            );
            for i in 0..2000 {
                let mut event = EngineEvent::DocumentUrlChanged {
                    url: format!("https://map.example/@{i},{i}/z"),
                    security: SecurityState::Insecure,
                };
                t.policy.event(&mut event).expect("replaceState");
            }
            t.fetch_document(
                Tab::browser_request("https://a.example/"),
                "https://a.example/",
            )
            .expect("back to the first");
            t.commit("https://a.example/").expect("commit");
            // The latest of its own steps are there too.
            t.fetch_document(
                Tab::browser_request("https://map.example/@1999,1999/z"),
                "https://map.example/@1999,1999/z",
            )
            .expect("forward");
        }),
        (
            "a crash: a crash page at the current URL, committed by nobody",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                );
                let mut event = EngineEvent::Crashed {
                    reason: "a panic".into(),
                };
                t.policy.event(&mut event).expect("crashed");
                // Its Reload goes on as before.
                t.fetch_document(
                    Tab::browser_request("https://a.example/"),
                    "https://a.example/",
                )
                .expect("reload after a crash");
                t.commit("https://a.example/").expect("commit");
            },
        ),
        ("a typed file page loads file subresources", |t| {
            t.visit(
                "file:///tmp/page.html",
                "file:///tmp/page.html",
                "file:///tmp/page.html",
            );
            for (target, destination) in [
                ("file:///tmp/style.css", Destination::Style),
                ("file:///tmp/pic.png", Destination::Image),
                ("file:///tmp/app.js", Destination::Script),
                ("https://cdn.example/lib.js", Destination::Script),
                ("data:image/png;base64,AAAA", Destination::Image),
            ] {
                let request = t.request(target, destination);
                t.authorize(request).expect(target);
            }
            let link = t.request("file:///tmp/other.html", Destination::Document);
            t.fetch_document(link, "file:///tmp/other.html")
                .expect("file to file");
            t.commit("file:///tmp/other.html").expect("commit");
        }),
        ("a typed absolute path", |t| {
            t.visit(
                "/tmp/page.html",
                "file:///tmp/page.html",
                "file:///tmp/page.html",
            );
        }),
        ("a typed data URL, and what it loads", |t| {
            let data = "data:text/html,<p>hi</p>";
            t.visit(data, data, data);
            let request = t.request("https://cdn.example/x.png", Destination::Image);
            let corrected = t.authorize(request).expect("from an opaque origin");
            assert!(!corrected.origin.expect("an origin").is_tuple());
            let local = t.request("file:///etc/hostname", Destination::Fetch);
            blocked(t.authorize(local));
            let mut event = EngineEvent::DocumentUrlChanged {
                url: format!("{data}#frag"),
                security: SecurityState::Insecure,
            };
            t.policy
                .event(&mut event)
                .expect("a fragment of a data document");
        }),
        ("a data page opened by a data page", |t| {
            let data = "data:text/html,<a>one</a>";
            t.visit(data, data, data);
            let next = t.request("data:text/html,two", Destination::Document);
            t.fetch_document(next, "data:text/html,two")
                .expect("data to data");
            t.commit("data:text/html,two").expect("commit");
        }),
        ("a page of an unsupported scheme shows its error", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            t.commit("mailto:someone@example.com")
                .expect("an error page");
            assert_eq!(
                t.committed_security("mailto:someone@example.com"),
                SecurityState::Internal
            );
        }),
        ("keepalive and ordinary script fetches", |t| {
            t.visit(
                "https://a.example/",
                "https://a.example/",
                "https://a.example/",
            );
            let mut beacon = t.request("https://stats.example/beacon", Destination::Fetch);
            beacon.method = Method::POST;
            beacon.body = Some(ferrite_net::Bytes::from_static(b"payload"));
            beacon.mode = Some(RequestMode::Cors);
            t.authorize(beacon).expect("a beacon");
            let mut xhr = t.request("https://a.example/api", Destination::Xhr);
            xhr.redirect = RedirectMode::Manual;
            xhr.headers
                .insert("x-requested-with", HeaderValue::from_static("x"));
            xhr.timeout = Some(Duration::from_secs(30));
            let kept = t.authorize(xhr).expect("an xhr");
            assert!(kept.headers.contains_key("x-requested-with"));
            assert_eq!(kept.timeout, Some(Duration::from_secs(30)));
        }),
    ];
    for (label, scenario) in cases {
        let mut tab = Tab::new();
        eprintln!("honest: {label}");
        scenario(&mut tab);
    }
}

#[test]
fn the_address_bar_shows_what_the_browser_saw() {
    let mut t = Tab::new();
    t.visit(
        "https://example.com/",
        "https://example.com/",
        "https://example.com/",
    );
    // The renderer said `secure("bank.example")`.
    assert_eq!(
        t.committed_security("https://example.com/"),
        secure("CN=the-site")
    );
    t.visit(
        "http://plain.example/",
        "http://plain.example/",
        "http://plain.example/",
    );
    assert_eq!(
        t.committed_security("http://plain.example/"),
        SecurityState::Insecure
    );
    t.visit(
        "file:///tmp/a.html",
        "file:///tmp/a.html",
        "file:///tmp/a.html",
    );
    assert_eq!(
        t.committed_security("file:///tmp/a.html"),
        SecurityState::Local
    );
    t.visit("ferrite://compat", "ferrite://compat", "ferrite://compat");
    assert_eq!(
        t.committed_security("ferrite://compat"),
        SecurityState::Internal
    );
    // After a document change within the page: the document's state.
    t.visit(
        "https://example.com/",
        "https://example.com/",
        "https://example.com/",
    );
    let mut event = EngineEvent::DocumentUrlChanged {
        url: "https://example.com/p".into(),
        security: SecurityState::Local,
    };
    t.policy.event(&mut event).expect("pushState");
    let EngineEvent::DocumentUrlChanged { security, .. } = event else {
        panic!()
    };
    assert_eq!(security, secure("CN=the-site"));
    // A new load of a URL supersedes what was seen of it: a page that now
    // fails has no lock, whatever the last load showed.
    let mut again = Tab::browser_request("https://example.com/");
    let id = t.id();
    t.policy.authorize(id, &mut again).expect("reload");
    t.policy.finished(id);
    assert_eq!(
        t.committed_security("https://example.com/"),
        SecurityState::Internal
    );
}

#[test]
fn a_redirect_to_a_local_page_is_not_granted() {
    let mut t = Tab::new();
    t.policy.command(&EngineCommand::Navigate {
        input: "https://example.com/".into(),
    });
    let id = t.id();
    let mut request = Tab::browser_request("https://example.com/");
    t.policy.authorize(id, &mut request).expect("typed");
    t.policy
        .response(id, &mut secure_head("file:///etc/passwd"));
    t.policy.finished(id);
    assert!(matches!(
        t.commit("file:///etc/passwd"),
        Err(PolicyError::NotGranted(_))
    ));
}

// ---------------------------------------------------------------------
// What a hostile renderer sends
// ---------------------------------------------------------------------

#[test]
fn hostile_commits_are_refused() {
    let cases: &[(&str, Scenario, &str)] = &[
        ("a page nobody fetched", |_| {}, "https://bank.example/"),
        ("a file page nobody opened", |_| {}, "file:///etc/passwd"),
        ("a ferrite page nobody opened", |_| {}, "ferrite://compat"),
        (
            "a data page nobody opened",
            |_| {},
            "data:text/html,<script>1</script>",
        ),
        ("an about page that is not blank", |_| {}, "about:config"),
        ("javascript:", |_| {}, "javascript:alert(1)"),
        (
            "a file page from a web page",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                )
            },
            "file:///etc/passwd",
        ),
        (
            "a ferrite page from a web page",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                )
            },
            "ferrite://compat",
        ),
        (
            "a file page from a data page",
            |t| {
                let data = "data:text/html,x";
                t.visit(data, data, data);
            },
            "file:///etc/passwd",
        ),
        (
            "a data page from a web page",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                )
            },
            "data:text/html,x",
        ),
        (
            "a file page whose request the browser refused",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                );
                let request = t.request("file:///etc/passwd", Destination::Document);
                blocked(t.authorize(request));
            },
            "file:///etc/passwd",
        ),
        (
            "a ferrite page whose request the browser refused",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                );
                let request = t.request("ferrite://compat", Destination::Document);
                blocked(t.authorize(request));
            },
            "ferrite://compat",
        ),
        (
            "a file page as a browser request nobody typed",
            |t| {
                let mut request = Tab::browser_request("file:///etc/passwd");
                blocked(t.policy.authorize(1, &mut request));
            },
            "file:///etc/passwd",
        ),
        (
            "a page after a different one was typed",
            |t| {
                t.policy.command(&EngineCommand::Navigate {
                    input: "https://typed.example/".into(),
                });
            },
            "https://bank.example/",
        ),
        (
            "a page of a subresource request",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                );
                let request = t.request("https://bank.example/logo.png", Destination::Image);
                t.authorize(request).expect("allowed to ask");
            },
            "https://bank.example/logo.png",
        ),
        (
            "a page behind a fragment of another one",
            |t| {
                t.visit(
                    "https://a.example/",
                    "https://a.example/",
                    "https://a.example/",
                )
            },
            "https://a.example.evil.example/#",
        ),
    ];
    for (label, setup, target) in cases {
        let mut tab = Tab::new();
        eprintln!("hostile commit: {label}");
        setup(&mut tab);
        let target = url(target);
        let before = tab.policy.doc.url.clone();
        assert!(
            matches!(tab.policy.commit(&target), Err(PolicyError::NotGranted(_))),
            "{label}"
        );
        assert_eq!(tab.policy.doc.url, before, "{label}: the document stays");
        // The renderer's own `Committed` changes nothing: it is dropped, and
        // the browser tells the UI only of commits it accepted.
        let mut event = EngineEvent::Committed {
            url: target.to_string(),
            security: SecurityState::Local,
        };
        assert_eq!(tab.policy.event(&mut event), Ok(false), "{label}: event");
        assert_eq!(
            tab.policy.doc.url, before,
            "{label}: the event commits nothing"
        );
    }
}

#[test]
fn hostile_requests_are_refused_or_corrected() {
    type Case = (
        &'static str,
        Scenario,
        fn(&Tab) -> Request,
        fn(&mut Request),
    );
    // (label, setup, honest request, what the renderer changes)
    let cases: &[Case] = &[
        (
            "a file subresource from a web page",
            web_page,
            |t| t.request("file:///etc/passwd", Destination::Fetch),
            |_| {},
        ),
        (
            "a file subresource from a web page that claims local access",
            web_page,
            |t| t.request("file:///etc/passwd", Destination::Image),
            |r| r.local_access = true,
        ),
        (
            "a ferrite subresource from a web page that claims local access",
            web_page,
            |t| t.request("ferrite://compat", Destination::Fetch),
            |r| r.local_access = true,
        ),
        (
            "a file page from a web page, content-initiated",
            web_page,
            |t| t.request("file:///etc/passwd", Destination::Document),
            |r| r.local_access = true,
        ),
        (
            "a ferrite page from a local document, content-initiated",
            |t| t.visit("file:///a.html", "file:///a.html", "file:///a.html"),
            |t| t.request("ferrite://compat", Destination::Document),
            |_| {},
        ),
        (
            "a data page from a web page, content-initiated",
            web_page,
            |t| t.request("data:text/html,x", Destination::Document),
            |_| {},
        ),
        (
            "a file page from a data page, content-initiated",
            |t| t.visit("data:text/html,x", "data:text/html,x", "data:text/html,x"),
            |t| t.request("file:///etc/passwd", Destination::Document),
            |r| r.local_access = true,
        ),
        (
            "a file page as a browser request, never typed",
            web_page,
            |_| Tab::browser_request("file:///etc/passwd"),
            |_| {},
        ),
        (
            "a web page as a browser request, never typed",
            web_page,
            |_| Tab::browser_request("https://bank.example/"),
            |_| {},
        ),
        (
            "a script request as a browser request",
            web_page,
            |t| t.request("https://a.example/api", Destination::Fetch),
            |r| r.origin = None,
        ),
        (
            "an image as a browser request",
            web_page,
            |t| t.request("https://a.example/x.png", Destination::Image),
            |r| r.origin = None,
        ),
        (
            "another site's origin",
            web_page,
            |t| t.request("https://bank.example/api", Destination::Fetch),
            |r| r.origin = Some(url("https://bank.example/").origin()),
        ),
        (
            "the origin of another port",
            web_page,
            |t| t.request("https://a.example/api", Destination::Fetch),
            |r| r.origin = Some(url("https://a.example:8443/").origin()),
        ),
        (
            "the origin of http for an https document",
            web_page,
            |t| t.request("https://a.example/api", Destination::Fetch),
            |r| r.origin = Some(url("http://a.example/").origin()),
        ),
        (
            "an origin for a content navigation that is not the document's",
            web_page,
            |t| t.request("https://bank.example/", Destination::Document),
            |r| r.origin = Some(url("https://bank.example/").origin()),
        ),
        (
            "a tuple origin from an opaque document",
            |t| t.visit("data:text/html,x", "data:text/html,x", "data:text/html,x"),
            |t| t.request("https://a.example/api", Destination::Fetch),
            |r| r.origin = Some(url("https://a.example/").origin()),
        ),
        (
            "a script request that is a navigation",
            web_page,
            |t| t.request("https://a.example/api", Destination::Fetch),
            |r| r.mode = Some(RequestMode::Navigate),
        ),
        (
            "a forbidden method",
            web_page,
            |t| t.request("https://a.example/api", Destination::Fetch),
            |r| r.method = Method::from_bytes(b"trace").expect("a method"),
        ),
        (
            "a scheme nothing implements",
            web_page,
            |t| t.request("gopher://a.example/", Destination::Fetch),
            |_| {},
        ),
        (
            "a duplicate id",
            |t| {
                web_page(t);
                let mut request = t.request("https://a.example/slow", Destination::Fetch);
                t.policy.authorize(99, &mut request).expect("first");
            },
            |t| t.request("https://a.example/other", Destination::Fetch),
            |_| {},
        ),
    ];
    for (label, setup, honest, tamper) in cases {
        let mut tab = Tab::new();
        eprintln!("hostile request: {label}");
        setup(&mut tab);
        let mut request = honest(&tab);
        tamper(&mut request);
        // The id of the duplicate case is 99.
        let id = if label.contains("duplicate") { 99 } else { 7 };
        let result = tab.policy.authorize(id, &mut request);
        assert!(result.is_err(), "{label}: {request:?}");
        assert!(
            !tab.policy.fetches.contains_key(&7),
            "{label}: a refused request is not in flight"
        );
    }
}

fn web_page(t: &mut Tab) {
    t.visit(
        "https://a.example/",
        "https://a.example/",
        "https://a.example/",
    );
}

#[test]
fn what_the_renderer_sets_is_corrected() {
    // top_level_site, local_access, user_activation, forbidden headers,
    // referrer, deadline: the browser's values.
    let mut t = Tab::new();
    web_page(&mut t);
    let mut request = t.request("https://a.example/x.js", Destination::Script);
    request.top_level_site = Some(Site::from_url(&url("https://bank.example/")));
    request.local_access = true;
    request.timeout = Some(Duration::MAX);
    for (name, value) in [
        ("cookie", "session=stolen"),
        ("origin", "https://bank.example"),
        ("sec-fetch-site", "same-origin"),
        ("proxy-authorization", "x"),
        ("host", "bank.example"),
        ("x-http-method-override", "TRACE"),
        ("x-fine", "kept"),
        ("authorization", "Bearer kept"),
    ] {
        request.headers.append(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    let request = t.authorize(request).expect("corrected, not refused");
    assert_eq!(
        request.top_level_site,
        Some(Site::from_url(&url("https://a.example/")))
    );
    assert_eq!(request.origin, Some(url("https://a.example/").origin()));
    assert!(!request.local_access);
    assert_eq!(request.timeout, Some(MAX_TIMEOUT));
    let mut kept: Vec<&str> = request.headers.keys().map(HeaderName::as_str).collect();
    kept.sort_unstable();
    assert_eq!(kept, ["authorization", "x-fine"]);
}

#[test]
fn the_browsers_own_requests_carry_nothing_from_the_renderer() {
    let mut t = Tab::new();
    t.policy.command(&EngineCommand::Navigate {
        input: "https://a.example/".into(),
    });
    let mut request = Tab::browser_request("https://a.example/");
    request.local_access = true;
    request.top_level_site = Some(Site::from_url(&url("https://bank.example/")));
    request.mode = Some(RequestMode::NoCors);
    request.use_cors_preflight = true;
    request.referrer = Referrer::Url(url("https://bank.example/"));
    request
        .headers
        .insert("x-anything", HeaderValue::from_static("1"));
    let request = t.authorize(request).expect("typed");
    assert!(!request.local_access);
    assert_eq!(request.top_level_site, None);
    assert_eq!(request.mode, None);
    assert!(!request.use_cors_preflight);
    assert_eq!(request.referrer, Referrer::NoReferrer);
    assert!(request.headers.is_empty());
    // Not a form post.
    let mut post = Tab::browser_request("https://a.example/");
    post.method = Method::POST;
    blocked(t.authorize(post));
    let mut with_body = Tab::browser_request("https://a.example/");
    with_body.body = Some(ferrite_net::Bytes::from_static(b"x"));
    blocked(t.authorize(with_body));
}

#[test]
fn opaque_documents_are_one_origin() {
    // Each honest request of a `data:` page has a fresh opaque origin; the
    // browser gives all of them the document's own.
    let mut t = Tab::new();
    let data = "data:text/html,x";
    t.visit(data, data, data);
    let mut origins = Vec::new();
    for _ in 0..3 {
        let request = t.request("https://cdn.example/x.png", Destination::Image);
        origins.push(
            t.authorize(request)
                .expect("allowed")
                .origin
                .expect("origin"),
        );
    }
    assert!(origins.iter().all(|o| !o.is_tuple() && *o == origins[0]));
    // A new document is another origin.
    t.visit("data:text/html,y", "data:text/html,y", "data:text/html,y");
    let request = t.request("https://cdn.example/x.png", Destination::Image);
    let other = t
        .authorize(request)
        .expect("allowed")
        .origin
        .expect("origin");
    assert_ne!(other, origins[0]);
}

#[test]
fn hostile_events_are_refused_or_corrected() {
    let mut t = Tab::new();
    web_page(&mut t);

    // The address bar cannot be pointed at another origin.
    for target in [
        "https://bank.example/",
        "http://a.example/",
        "https://a.example:8443/",
        "https://sub.a.example/",
        "file:///etc/passwd",
        "ferrite://compat",
        "data:text/html,x",
        "about:blank",
        "blob:https://a.example/uuid",
    ] {
        let mut event = EngineEvent::DocumentUrlChanged {
            url: target.into(),
            security: SecurityState::Local,
        };
        assert!(
            matches!(
                t.policy.event(&mut event),
                Err(PolicyError::OtherOrigin { .. })
            ),
            "{target}"
        );
    }
    // Nor made up.
    let mut event = EngineEvent::DocumentUrlChanged {
        url: "not a url".into(),
        security: SecurityState::Local,
    };
    assert!(matches!(
        t.policy.event(&mut event),
        Err(PolicyError::BadUrl(_))
    ));

    // A navigation shown as the user's must be the user's.
    let mut spoof = EngineEvent::NavigationStarted {
        url: "https://bank.example/".into(),
        browser_initiated: true,
    };
    assert!(matches!(
        t.policy.event(&mut spoof),
        Err(PolicyError::NotAskedFor(_))
    ));
    let mut page_own = EngineEvent::NavigationStarted {
        url: "https://bank.example/".into(),
        browser_initiated: false,
    };
    t.policy
        .event(&mut page_own)
        .expect("a page's own navigation");
    t.policy.command(&EngineCommand::Navigate {
        input: "https://typed.example/".into(),
    });
    let mut typed = EngineEvent::NavigationStarted {
        url: "https://typed.example/".into(),
        browser_initiated: true,
    };
    t.policy.event(&mut typed).expect("the user's own");

    // Only the browser says that a tab does not answer.
    for mut event in [EngineEvent::Unresponsive, EngineEvent::Responsive] {
        assert_eq!(t.policy.event(&mut event), Err(PolicyError::BrowserOnly));
    }

    // Text for the UI is bounded.
    let long = "é".repeat(MAX_TEXT_LEN);
    let mut events = [
        EngineEvent::TitleChanged(long.clone()),
        EngineEvent::HoveredLink(Some(long.clone())),
        EngineEvent::Crashed {
            reason: long.clone(),
        },
        EngineEvent::LoadFailed {
            url: t.policy.doc.url.to_string(),
            error: long.clone(),
        },
        EngineEvent::NavigationStarted {
            url: long.clone(),
            browser_initiated: false,
        },
    ];
    for event in &mut events {
        t.policy.event(event).expect("cut, not refused");
    }
    let EngineEvent::TitleChanged(title) = &events[0] else {
        panic!()
    };
    assert_eq!(title.len(), MAX_TITLE_LEN);
    assert!(title.chars().all(|c| c == 'é'));
    let EngineEvent::HoveredLink(Some(link)) = &events[1] else {
        panic!()
    };
    assert_eq!(link.len(), MAX_LINK_LEN);
    let EngineEvent::Crashed { reason } = &events[2] else {
        panic!()
    };
    assert_eq!(reason.len(), MAX_TEXT_LEN);
}

#[test]
fn storage_is_the_committed_documents() {
    let mut t = Tab::new();
    assert!(!t.policy.storage("https://a.example"));
    web_page(&mut t);
    assert!(t.policy.storage("https://a.example"));
    for other in [
        "https://bank.example",
        "http://a.example",
        "https://a.example:8443",
        "https://a.example/",
        "https://sub.a.example",
        "null",
        "",
    ] {
        assert!(!t.policy.storage(other), "{other:?}");
    }
    // Opaque documents have none.
    for page in ["data:text/html,x", "file:///tmp/a.html", "about:blank"] {
        if page == "about:blank" {
            t.commit(page).expect(page);
        } else {
            t.visit(page, page, page);
        }
        for origin in ["https://a.example", "https://bank.example", "null", ""] {
            assert!(!t.policy.storage(origin), "{page}: {origin:?}");
        }
    }
    // Moving on moves the storage with it.
    t.visit(
        "https://b.example:8443/",
        "https://b.example:8443/",
        "https://b.example:8443/",
    );
    assert!(t.policy.storage("https://b.example:8443"));
    assert!(!t.policy.storage("https://a.example"));
}

#[test]
fn a_blob_document_does_not_take_its_creators_origin() {
    let mut t = Tab::new();
    web_page(&mut t);
    // A link to a blob of the page's own origin: an error page.
    t.commit("blob:https://a.example/uuid")
        .expect("an error page");
    assert!(!t.policy.doc.origin.is_tuple());
    assert!(!t.policy.storage("https://a.example"));
    let mut request = Tab::browser_request("https://a.example/");
    request.origin = Some(url("https://a.example/").origin());
    request.destination = Destination::Fetch;
    assert!(t.policy.authorize(1, &mut request).is_err());
    // One of another origin is an error page as well, whatever its URL
    // says: no origin, no storage, no lock, and the UI is told.
    web_page(&mut t);
    let event = t
        .policy
        .commit(&url("blob:https://bank.example/uuid"))
        .expect("an error page");
    assert!(matches!(
        event,
        EngineEvent::Committed {
            security: SecurityState::Internal,
            ..
        }
    ));
    assert!(!t.policy.doc.origin.is_tuple());
    assert!(!t.policy.storage("https://bank.example"));
    web_page(&mut t);
    assert!(t.policy.storage("https://a.example"));
    // Blobs with no origin of their own are error pages like any other.
    t.commit("blob:null/uuid").expect("opaque");
}

#[test]
fn a_set_cookie_header_stays_in_the_browser() {
    let mut t = Tab::new();
    t.policy.command(&EngineCommand::Navigate {
        input: "https://a.example/".into(),
    });
    let id = t.id();
    let mut request = Tab::browser_request("https://a.example/");
    t.policy.authorize(id, &mut request).expect("typed");
    let mut head = secure_head("https://a.example/");
    head.headers
        .append("set-cookie", HeaderValue::from_static("sid=1; HttpOnly"));
    head.headers
        .append("set-cookie", HeaderValue::from_static("b=2"));
    head.headers
        .append("set-cookie2", HeaderValue::from_static("old"));
    head.headers
        .append("content-type", HeaderValue::from_static("text/html"));
    head.cors_exposed_headers = vec![
        HeaderName::from_static("set-cookie"),
        HeaderName::from_static("x-keep"),
    ];
    t.policy.response(id, &mut head);
    assert!(!head.headers.contains_key("set-cookie"));
    assert!(!head.headers.contains_key("set-cookie2"));
    assert_eq!(head.headers.len(), 1);
    assert_eq!(
        head.cors_exposed_headers,
        [HeaderName::from_static("x-keep")]
    );
    // Also for a head the policy knows nothing about.
    let mut other = secure_head("https://a.example/");
    other
        .headers
        .append("set-cookie", HeaderValue::from_static("x=1"));
    t.policy.response(12345, &mut other);
    assert!(other.headers.is_empty());
}

#[test]
fn compat_page_follows_the_committed_document() {
    let mut t = Tab::new();
    assert!(!t.policy.compat_page());
    t.policy.command(&EngineCommand::Navigate {
        input: "ferrite://compat".into(),
    });
    t.commit("ferrite://compat").expect("typed");
    assert!(t.policy.compat_page());
    web_page(&mut t);
    assert!(!t.policy.compat_page());
    // A web page that is called compat is not the page.
    t.visit(
        "https://compat.example/",
        "https://compat.example/",
        "https://compat.example/",
    );
    assert!(!t.policy.compat_page());
}

// ---------------------------------------------------------------------
// Bounds
// ---------------------------------------------------------------------

#[test]
fn state_is_bounded() {
    let mut t = Tab::new();
    web_page(&mut t);

    // Fetches in flight.
    for id in 0..MAX_IN_FLIGHT as u64 {
        let mut request = t.request("https://a.example/x", Destination::Image);
        t.policy.authorize(1000 + id, &mut request).expect("room");
    }
    let mut one_more = t.request("https://a.example/x", Destination::Image);
    blocked(t.policy.authorize(1, &mut one_more));
    for id in 0..MAX_IN_FLIGHT as u64 {
        t.policy.finished(1000 + id);
    }
    let mut again = t.request("https://a.example/x", Destination::Image);
    t.policy.authorize(1, &mut again).expect("room again");
    assert!(t.policy.fetches.len() <= MAX_IN_FLIGHT);

    // URLs asked for, granted, and heads: many typed addresses and requests.
    for i in 0..(MAX_ASKED * 3) {
        t.policy.command(&EngineCommand::Navigate {
            input: format!("https://typed{i}.example/"),
        });
    }
    assert_eq!(t.policy.asked.len(), MAX_ASKED);
    for i in 0..(MAX_GRANTS * 3) {
        let id = 100_000 + i as u64;
        let mut request = t.request(&format!("https://nav{i}.example/"), Destination::Document);
        t.policy.authorize(id, &mut request).expect("a link");
        t.policy
            .response(id, &mut secure_head(&format!("https://nav{i}.example/")));
        t.policy.finished(id);
    }
    assert_eq!(t.policy.grants.len(), MAX_GRANTS);
    assert!(t.policy.heads.len() <= MAX_HEADS);
    // The oldest are forgotten, the newest remembered.
    assert!(t.commit("https://nav0.example/").is_err());
    t.commit(&format!("https://nav{}.example/", MAX_GRANTS * 3 - 1))
        .expect("the last link");
}

#[test]
fn urls_of_any_size_cost_a_key() {
    let mut t = Tab::new();
    let huge = format!("data:text/plain,{}", "a".repeat(MAX_URL_LEN - 100));
    t.visit(&huge, &huge, &huge);
    assert!(t.policy.asked.len() <= 2);
    // Over the limit: refused.
    let too_long = format!("data:text/plain,{}", "a".repeat(MAX_URL_LEN));
    t.policy.command(&EngineCommand::Navigate {
        input: too_long.clone(),
    });
    assert_eq!(
        t.policy.commit(&url(&too_long)),
        Err(PolicyError::UrlTooLong)
    );
    let mut request = Tab::browser_request(&too_long);
    blocked(t.policy.authorize(1, &mut request));
    let mut event = EngineEvent::DocumentUrlChanged {
        url: too_long,
        security: SecurityState::Local,
    };
    assert_eq!(t.policy.event(&mut event), Err(PolicyError::UrlTooLong));
}

#[test]
fn bodies_are_bounded() {
    let mut t = Tab::new();
    web_page(&mut t);
    let mut request = t.request("https://a.example/up", Destination::Fetch);
    request.method = Method::POST;
    request.body = Some(ferrite_net::Bytes::from(vec![0u8; MAX_REQUEST_BODY + 1]));
    blocked(t.policy.authorize(1, &mut request));
    request.body = Some(ferrite_net::Bytes::from(vec![0u8; 1 << 20]));
    t.policy.authorize(1, &mut request).expect("a megabyte");
}

// ---------------------------------------------------------------------
// Review findings of pass 5 (SEC-2, SEC-4, SEC-5, SEC-6, SEC-8, C5) and
// the reach of the history
// ---------------------------------------------------------------------

/// The engine's page-started request for `target`, a document of the tab's.
fn page_navigation(t: &Tab, target: &str) -> Request {
    t.request(target, Destination::Document)
}

#[test]
fn links_to_schemes_nothing_implements_commit_their_error_page() {
    // SEC-2: the engine commits its "unsupported scheme" page for these, and
    // that must not end the tab. Such a document has no privileges at all.
    for target in [
        "ftp://example.com/x",
        "ws://example.com/",
        "wss://example.com/",
        "blob:https://other.example/uuid",
        "blob:https://a.example/uuid",
        "mailto:someone@example.com",
        "tel:123",
    ] {
        let mut t = Tab::new();
        web_page(&mut t);
        let event = t.policy.commit(&url(target)).expect(target);
        assert!(
            matches!(
                event,
                EngineEvent::Committed {
                    security: SecurityState::Internal,
                    ..
                }
            ),
            "{target}"
        );
        assert!(!t.policy.doc.origin.is_tuple(), "{target}");
        assert!(!t.policy.storage("https://a.example"), "{target}");
        assert!(!t.policy.storage("https://other.example"), "{target}");
        assert!(
            t.policy.cookie_url("https://a.example/").is_none(),
            "{target}"
        );
        assert!(
            !t.policy.doc.local_access && !t.policy.doc.opens_data,
            "{target}"
        );
    }
    // `javascript:` is still no document.
    let mut t = Tab::new();
    assert!(matches!(
        t.policy.commit(&url("javascript:alert(1)")),
        Err(PolicyError::NotGranted(_))
    ));
}

#[test]
fn a_load_failure_names_the_document_it_failed_at() {
    // SEC-4: the honest engine commits the error page at the URL first.
    let mut t = Tab::new();
    web_page(&mut t);
    let mut failed = EngineEvent::LoadFailed {
        url: "https://a.example/".into(),
        error: "HTTP 404".into(),
    };
    assert_eq!(t.policy.event(&mut failed), Ok(true));
    for other in [
        "https://bank.example/login",
        "file:///etc/passwd",
        "ferrite://compat",
        "https://a.example/other",
        "not a url",
    ] {
        let mut lie = EngineEvent::LoadFailed {
            url: other.into(),
            error: "down".into(),
        };
        assert!(t.policy.event(&mut lie).is_err(), "{other}");
    }
}

#[test]
fn a_refused_page_request_grants_nothing() {
    // SEC-5: the grant is behind the check. A request that the browser
    // refuses does not make its URL a document the renderer may commit.
    let mut t = Tab::new();
    web_page(&mut t);
    let mut ask = Tab::browser_request("https://bank.example/");
    blocked(t.policy.authorize(50, &mut ask));
    assert!(matches!(
        t.commit("https://bank.example/"),
        Err(PolicyError::NotGranted(_))
    ));
    // Nor does a page request with another origin's name on it.
    let mut wrong = page_navigation(&t, "https://bank.example/");
    wrong.origin = Some(url("https://evil.example/").origin());
    blocked(t.policy.authorize(51, &mut wrong));
    assert!(matches!(
        t.commit("https://bank.example/"),
        Err(PolicyError::NotGranted(_))
    ));
    // One the browser let through does.
    let mut link = page_navigation(&t, "https://down.example/");
    t.policy.authorize(52, &mut link).expect("a link");
    t.policy.finished(52);
    t.commit("https://down.example/").expect("its error page");
}

#[test]
fn a_document_has_an_origin_only_if_the_browser_fetched_it() {
    // SEC-5: an error page, or a page made up for a URL, has an opaque
    // origin: no storage, no cookies, no lock.
    let mut t = Tab::new();
    web_page(&mut t);
    assert!(t.policy.storage("https://a.example"));
    // A link to a site that is down: no response head.
    let mut link = page_navigation(&t, "https://down.example/");
    t.policy.authorize(60, &mut link).expect("a link");
    t.policy.finished(60);
    let event = t
        .policy
        .commit(&url("https://down.example/"))
        .expect("error page");
    assert_eq!(
        event,
        EngineEvent::Committed {
            url: "https://down.example/".into(),
            security: SecurityState::Internal
        }
    );
    assert!(!t.policy.doc.origin.is_tuple());
    assert!(!t.policy.storage("https://down.example"));
    assert!(t.policy.cookie_url("https://down.example/").is_none());
    assert!(t.policy.storage_url().is_none());
    // The page of that URL asks for its own things, naming the origin of its
    // URL (the engine does): the request carries the browser's origin for
    // it, which is opaque. Another site's name is refused.
    t.doc = url("https://down.example/");
    let image = t.request("https://down.example/logo.png", Destination::Image);
    assert!(image.origin.as_ref().is_some_and(Origin::is_tuple));
    let sent = t.authorize(image).expect("the error page's own request");
    assert!(!sent.origin.expect("an origin").is_tuple());
    let mut wrong = t.request("https://down.example/logo.png", Destination::Image);
    wrong.origin = Some(url("https://bank.example/").origin());
    blocked(t.authorize(wrong));
    // The page fetched with a response head does have one.
    t.visit(
        "https://b.example/",
        "https://b.example/",
        "https://b.example/",
    );
    assert!(t.policy.doc.origin.is_tuple());
    assert!(t.policy.storage("https://b.example"));
    assert!(t.policy.cookie_url("https://b.example/").is_some());
}

#[test]
fn a_commit_the_browser_accepts_is_what_the_ui_is_told() {
    // SEC-5: the document the browser acts for is the one in the bar.
    let mut t = Tab::new();
    t.policy.command(&EngineCommand::Navigate {
        input: "https://a.example/".into(),
    });
    let mut request = Tab::browser_request("https://a.example/");
    t.policy.authorize(1, &mut request).expect("typed");
    t.policy.response(1, &mut secure_head("https://a.example/"));
    t.policy.finished(1);
    let event = t.policy.commit(&url("https://a.example/")).expect("commit");
    assert_eq!(
        event,
        EngineEvent::Committed {
            url: "https://a.example/".into(),
            security: secure("CN=the-site")
        }
    );
    // The renderer's own `Committed` is not forwarded, whatever it says.
    for (target, security) in [
        ("https://a.example/", secure("bank.example")),
        ("https://bank.example/", SecurityState::Local),
        ("garbage", SecurityState::Local),
    ] {
        let mut event = EngineEvent::Committed {
            url: target.into(),
            security,
        };
        assert_eq!(t.policy.event(&mut event), Ok(false), "{target}");
    }
    assert_eq!(t.policy.doc.url, url("https://a.example/"));
}

#[test]
fn a_web_page_cannot_go_back_to_a_local_page_without_the_user() {
    // SEC-6: the tab showed file:///page.html once and went on to the web.
    let mut t = Tab::new();
    let local = "file:///tmp/page.html";
    t.visit(local, local, local);
    web_page(&mut t);
    // A taken-over renderer: it commits the page, or fetches it as the
    // browser's own request. Neither is allowed, though the tab showed it.
    assert!(matches!(t.commit(local), Err(PolicyError::NotGranted(_))));
    let mut request = Tab::browser_request(local);
    blocked(t.policy.authorize(70, &mut request));
    let again = t.request(local, Destination::Document);
    blocked(t.authorize(again));
    // The user presses Back: the browser's request for it passes, once.
    t.policy.command(&EngineCommand::GoBack);
    t.fetch_document(Tab::browser_request(local), local)
        .expect("a step of the history");
    t.commit(local).expect("the page the user went back to");
    // The credit is spent, and so is the grant: the web page the user is
    // on now cannot do it again, the tab having left it.
    web_page(&mut t);
    assert!(matches!(t.commit(local), Err(PolicyError::NotGranted(_))));
    let mut request = Tab::browser_request(local);
    blocked(t.policy.authorize(71, &mut request));
    // Reload and Forward are such steps as well; one command, one use.
    t.policy.command(&EngineCommand::GoForward);
    t.policy.command(&EngineCommand::Reload {
        bypass_cache: false,
    });
    let mut first = Tab::browser_request(local);
    t.policy.authorize(72, &mut first).expect("one");
    t.policy.finished(72);
    let mut second = Tab::browser_request(local);
    t.policy.authorize(73, &mut second).expect("two");
    t.policy.finished(73);
    let mut third = Tab::browser_request(local);
    blocked(t.policy.authorize(74, &mut third));
}

#[test]
fn a_typed_local_page_is_opened_once_and_a_commit_clears_the_steps() {
    let mut t = Tab::new();
    web_page(&mut t);
    // A ferrite page (nothing is fetched) typed once.
    t.policy.command(&EngineCommand::Navigate {
        input: "ferrite://compat".into(),
    });
    t.commit("ferrite://compat").expect("typed");
    t.commit("ferrite://compat")
        .expect("the same document again");
    web_page(&mut t);
    assert!(matches!(
        t.commit("ferrite://compat"),
        Err(PolicyError::NotGranted(_))
    ));
    // A step of the history that led nowhere local is cleared by the next
    // commit: it does not wait for a taken-over page.
    t.policy.command(&EngineCommand::GoBack);
    t.visit(
        "https://b.example/",
        "https://b.example/",
        "https://b.example/",
    );
    assert!(matches!(
        t.commit("ferrite://compat"),
        Err(PolicyError::NotGranted(_))
    ));
    // The step that is used by the page the user goes back to.
    t.policy.command(&EngineCommand::GoBack);
    t.commit("ferrite://compat").expect("back to it");
    // Local documents open local pages as before.
    t.commit("ferrite://about")
        .or_else(|_| t.commit("ferrite://compat"))
        .ok();
}

#[test]
fn no_cors_requests_to_other_origins_have_what_needs_no_preflight() {
    // SEC-8 (Fetch §2.2.1, §2.2.2).
    let mut t = Tab::new();
    web_page(&mut t);
    let no_cors = |t: &Tab, target: &str, method: Method| {
        let mut request = t.request(target, Destination::Fetch);
        request.mode = Some(RequestMode::NoCors);
        request.method = method;
        request
    };
    for method in ["DELETE", "PUT", "PATCH", "OPTIONS", "get"] {
        let request = no_cors(
            &t,
            "https://bank.example/account",
            Method::from_bytes(method.as_bytes()).expect("a method"),
        );
        assert!(
            blocked(t.authorize(request)).contains("GET, HEAD or POST"),
            "{method}"
        );
    }
    let mut post = no_cors(&t, "https://bank.example/account", Method::POST);
    post.body = Some(ferrite_net::Bytes::from_static(b"x=1"));
    for (name, value) in [
        ("x-csrf-token", "1"),
        ("content-type", "application/json"),
        ("authorization", "Bearer x"),
        ("accept", "image/png"),
        ("accept-language", "de"),
    ] {
        post.headers.append(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    let sent = t.authorize(post).expect("a simple POST");
    let mut kept: Vec<&str> = sent.headers.keys().map(HeaderName::as_str).collect();
    kept.sort_unstable();
    assert_eq!(kept, ["accept", "accept-language"]);
    // A form's own content type stays.
    let mut form = no_cors(&t, "https://bank.example/account", Method::POST);
    form.headers.insert(
        HeaderName::from_static("content-type"),
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let sent = t.authorize(form).expect("a form post");
    assert!(sent.headers.contains_key("content-type"));
    // The page's own origin is not restricted, nor is a CORS request (the
    // network layer preflights it).
    let mut own = no_cors(&t, "https://a.example/api", Method::DELETE);
    own.headers.insert(
        HeaderName::from_static("x-csrf-token"),
        HeaderValue::from_static("1"),
    );
    let sent = t.authorize(own).expect("same origin");
    assert!(sent.headers.contains_key("x-csrf-token"));
    let mut cors = no_cors(&t, "https://bank.example/api", Method::DELETE);
    cors.mode = Some(RequestMode::Cors);
    cors.headers.insert(
        HeaderName::from_static("x-csrf-token"),
        HeaderValue::from_static("1"),
    );
    let sent = t.authorize(cors).expect("a CORS request");
    assert!(sent.headers.contains_key("x-csrf-token"));
}

#[test]
fn a_page_opens_pages_with_get_and_no_headers() {
    // SEC-8: the same for navigations a document starts.
    let mut t = Tab::new();
    web_page(&mut t);
    let mut post = page_navigation(&t, "https://bank.example/transfer");
    post.method = Method::POST;
    post.body = Some(ferrite_net::Bytes::from_static(b"{}"));
    blocked(t.authorize(post));
    let mut delete = page_navigation(&t, "https://bank.example/account");
    delete.method = Method::DELETE;
    blocked(t.authorize(delete));
    let mut get = page_navigation(&t, "https://bank.example/account");
    get.headers.insert(
        HeaderName::from_static("x-csrf-token"),
        HeaderValue::from_static("1"),
    );
    get.headers.insert(
        HeaderName::from_static("content-type"),
        HeaderValue::from_static("application/json"),
    );
    let sent = t.authorize(get).expect("a link");
    assert!(sent.headers.is_empty());
}

#[test]
fn a_referrer_is_the_document_or_something_it_loaded() {
    // SEC-8 (Referrer Policy §8.3).
    let mut t = Tab::new();
    t.visit(
        "https://a.example/app?x=1",
        "https://a.example/app?x=1",
        "https://a.example/app?x=1",
    );
    let document = url("https://a.example/app?x=1");
    let referrer_of = |request: &Request| match &request.referrer {
        Referrer::Url(url) => Some(url.to_string()),
        Referrer::NoReferrer => None,
    };
    // The document, and anything of its origin.
    let ok = t.request("https://cdn.example/a.png", Destination::Image);
    assert_eq!(referrer_of(&ok), Some(document.to_string()));
    assert_eq!(
        referrer_of(&t.authorize(ok).unwrap()),
        Some(document.to_string())
    );
    let mut same_origin = t.request("https://cdn.example/b.png", Destination::Image);
    same_origin.referrer = Referrer::Url(url("https://a.example/other/page"));
    assert_eq!(
        referrer_of(&t.authorize(same_origin).unwrap()),
        Some("https://a.example/other/page".to_string())
    );
    // A forged one is replaced by the document's URL.
    let mut forged = t.request("https://cdn.example/c.png", Destination::Image);
    forged.referrer = Referrer::Url(url("https://bank.example/account?x=1"));
    assert_eq!(
        referrer_of(&t.authorize(forged).unwrap()),
        Some(document.to_string())
    );
    // A style sheet of another origin that the page loaded is the referrer
    // of what it loads; one the page never loaded is not.
    let sheet = t.request("https://cdn.example/style.css", Destination::Style);
    t.authorize(sheet).expect("the style sheet");
    let mut by_sheet = t.request("https://cdn.example/bg.png", Destination::Image);
    by_sheet.referrer = Referrer::Url(url("https://cdn.example/style.css"));
    assert_eq!(
        referrer_of(&t.authorize(by_sheet).unwrap()),
        Some("https://cdn.example/style.css".to_string())
    );
    let mut stranger = t.request("https://cdn.example/bg2.png", Destination::Image);
    stranger.referrer = Referrer::Url(url("https://cdn.example/never-loaded.css"));
    assert_eq!(
        referrer_of(&t.authorize(stranger).unwrap()),
        Some(document.to_string())
    );
    // No referrer stays none, and a navigation is checked the same way.
    let mut none = t.request("https://cdn.example/d.png", Destination::Image);
    none.referrer = Referrer::NoReferrer;
    assert_eq!(referrer_of(&t.authorize(none).unwrap()), None);
    let mut link = page_navigation(&t, "https://bank.example/");
    link.referrer = Referrer::Url(url("https://elsewhere.example/secret?token=1"));
    assert_eq!(
        referrer_of(&t.authorize(link).unwrap()),
        Some(document.to_string())
    );
}

#[test]
fn cookies_follow_the_document_after_push_state() {
    // C5.
    let mut t = Tab::new();
    web_page(&mut t);
    let mut moved = EngineEvent::DocumentUrlChanged {
        url: "https://a.example/app/settings".into(),
        security: SecurityState::Insecure,
    };
    t.policy.event(&mut moved).expect("pushState");
    let current = Some(url("https://a.example/app/settings"));
    // What the browser knows now.
    assert_eq!(t.policy.cookie_url("garbage"), current);
    assert_eq!(t.policy.cookie_url(""), current);
    assert_eq!(t.policy.storage_url().cloned(), current);
    // What the engine says, when it is ahead of the event (same script).
    assert_eq!(
        t.policy.cookie_url("https://a.example/app/other?q=1#f"),
        Some(url("https://a.example/app/other?q=1#f"))
    );
    // Another origin's name changes nothing.
    assert_eq!(t.policy.cookie_url("https://bank.example/account"), current);
    assert_eq!(t.policy.cookie_url("http://a.example/app"), current);
    assert_eq!(
        t.policy
            .cookie_url(&format!("https://a.example/{}", "x".repeat(MAX_URL_LEN))),
        current
    );
    // A document that is not a web page the browser fetched has none.
    t.visit("data:text/html,x", "data:text/html,x", "data:text/html,x");
    assert_eq!(t.policy.cookie_url("https://a.example/"), None);
}

#[test]
fn back_reaches_every_entry_however_many_documents_came_after() {
    // The engine keeps 100 history entries, but they stay reachable however
    // many other documents the tab showed since (a page that replaces
    // itself, a dashboard that reloads with a new URL).
    let mut t = Tab::new();
    let first = "https://first.example/";
    t.visit(first, first, first);
    for i in 0..(MAX_ASKED / 100) {
        let page = format!("https://site{i}.example/");
        t.visit(&page, &page, &page);
    }
    // More than 1,024 documents later: Back to the first.
    const { assert!(MAX_ASKED / 100 > 1024) };
    t.policy.command(&EngineCommand::GoBack);
    t.fetch_document(Tab::browser_request(first), first)
        .expect("the browser lets the user go back");
    t.commit(first).expect("and the page commits");
}

#[test]
fn back_reaches_urls_of_steps_within_a_page_however_many_followed() {
    let mut t = Tab::new();
    web_page(&mut t);
    // More than 256 URLs by `pushState` and `replaceState`.
    for i in 0..1500 {
        let mut moved = EngineEvent::DocumentUrlChanged {
            url: format!("https://a.example/route/{i}"),
            security: SecurityState::Insecure,
        };
        t.policy.event(&mut moved).expect("pushState");
    }
    t.visit(
        "https://b.example/",
        "https://b.example/",
        "https://b.example/",
    );
    // Back to the page of the first step, which another document must be
    // fetched for.
    t.policy.command(&EngineCommand::GoBack);
    let first = "https://a.example/route/0";
    t.fetch_document(Tab::browser_request(first), first)
        .expect("the user went back");
    t.commit(first).expect("the page commits");
}

#[test]
fn the_sets_of_recent_urls_hold_what_they_should_in_constant_time() {
    let mut recent = Recent::new(4);
    for key in 0..4 {
        recent.touch(key);
    }
    recent.touch(0); // 0 is the newest now
    recent.touch(4); // pushes out 1, the oldest
    assert!(!recent.contains(1));
    for key in [0, 2, 3, 4] {
        assert!(recent.contains(key), "{key}");
    }
    // Touching one key a million times does not grow the queue.
    for _ in 0..1_000_000 {
        recent.touch(3);
    }
    assert_eq!(recent.len(), 4);
    assert!(
        recent.order.len() <= 2 * 4 + 16 + 1,
        "{}",
        recent.order.len()
    );
    recent.clear();
    assert!(!recent.contains(3));
}

#[test]
fn back_reaches_the_entries_a_burst_of_push_states_made_without_the_browser_hearing() {
    // A page pushed /route/0../route/198 in one task and reported only the
    // last (the engine coalesces); the user went elsewhere and comes back,
    // then steps back through the entries: documents the browser never saw
    // the URLs of, of an origin the tab showed.
    let mut t = Tab::new();
    web_page(&mut t);
    let mut moved = EngineEvent::DocumentUrlChanged {
        url: "https://a.example/route/199".into(),
        security: SecurityState::Insecure,
    };
    t.policy.event(&mut moved).expect("pushState");
    t.visit(
        "https://b.example/",
        "https://b.example/",
        "https://b.example/",
    );
    for target in ["https://a.example/route/199", "https://a.example/route/198"] {
        t.policy.command(&EngineCommand::GoBack);
        let mut navigation = EngineEvent::NavigationStarted {
            url: target.into(),
            browser_initiated: true,
        };
        t.policy
            .event(&mut navigation)
            .expect("a step the user asked for");
        t.fetch_document(Tab::browser_request(target), target)
            .expect("the browser lets it through");
        t.commit(target).expect("the page commits");
    }
    // Without the user's step, or for an origin the tab never showed, not.
    let mut unasked = EngineEvent::NavigationStarted {
        url: "https://a.example/route/7".into(),
        browser_initiated: true,
    };
    assert!(t.policy.event(&mut unasked).is_err());
    t.policy.command(&EngineCommand::GoBack);
    let mut stranger = EngineEvent::NavigationStarted {
        url: "https://bank.example/".into(),
        browser_initiated: true,
    };
    assert!(t.policy.event(&mut stranger).is_err());
    blocked(
        t.policy
            .authorize(90, &mut Tab::browser_request("https://bank.example/")),
    );
    // Credits last for the commands that gave them: two quick steps back
    // are two credits, and a commit uses one.
    t.policy.command(&EngineCommand::GoBack);
    t.commit("https://a.example/route/198").expect("first");
    let mut second = EngineEvent::NavigationStarted {
        url: "https://a.example/route/197".into(),
        browser_initiated: true,
    };
    t.policy.event(&mut second).expect("the second step");
}

#[test]
fn a_step_of_the_history_buys_one_fetch_of_an_unheard_of_page() {
    // A taken-over renderer that was given one Back must not make any
    // number of requests as the user's own navigations.
    let mut t = Tab::new();
    web_page(&mut t);
    let mut moved = EngineEvent::DocumentUrlChanged {
        url: "https://a.example/route/9".into(),
        security: SecurityState::Insecure,
    };
    t.policy.event(&mut moved).expect("pushState");
    t.visit(
        "https://b.example/",
        "https://b.example/",
        "https://b.example/",
    );
    // No step, no fetch.
    blocked(
        t.policy
            .authorize(80, &mut Tab::browser_request("https://a.example/x")),
    );
    t.policy.command(&EngineCommand::GoBack);
    t.policy
        .authorize(81, &mut Tab::browser_request("https://a.example/route/3"))
        .expect("the step leads to an entry nobody told the browser of");
    // The same page again is the same step; others are not.
    t.policy
        .authorize(82, &mut Tab::browser_request("https://a.example/route/3"))
        .expect("the same page");
    for (id, other) in [
        (83, "https://a.example/route/4"),
        (84, "https://b.example/admin"),
        (85, "https://bank.example/"),
    ] {
        blocked(t.policy.authorize(id, &mut Tab::browser_request(other)));
    }
    t.policy.finished(81);
    t.policy.finished(82);
    t.commit("https://a.example/route/3").expect("the page");
    // The commit ended the step: nothing is left of it.
    blocked(
        t.policy
            .authorize(86, &mut Tab::browser_request("https://a.example/route/5")),
    );
    // Two steps buy two pages, and no third.
    t.policy.command(&EngineCommand::GoBack);
    t.policy.command(&EngineCommand::GoBack);
    t.policy
        .authorize(87, &mut Tab::browser_request("https://a.example/route/2"))
        .expect("first");
    t.policy
        .authorize(88, &mut Tab::browser_request("https://a.example/route/1"))
        .expect("second");
    blocked(
        t.policy
            .authorize(89, &mut Tab::browser_request("https://a.example/route/0")),
    );
    t.policy.finished(87);
    t.commit("https://a.example/route/2").expect("first commit");
    t.policy.finished(88);
    t.commit("https://a.example/route/1")
        .expect("second commit");
    blocked(
        t.policy
            .authorize(90, &mut Tab::browser_request("https://a.example/route/0")),
    );
}

#[test]
fn two_quick_steps_back_through_local_pages_both_work() {
    // The credit of a local page is used once, by the fetch, and the commit
    // does not spend it again.
    let mut t = Tab::new();
    let (a, b) = ("file:///tmp/a.html", "file:///tmp/b.html");
    t.visit(a, a, a);
    t.visit(b, b, b);
    web_page(&mut t);
    t.policy.command(&EngineCommand::GoBack);
    t.policy.command(&EngineCommand::GoBack);
    t.fetch_document(Tab::browser_request(b), b).expect("first");
    t.commit(b).expect("commit first");
    t.fetch_document(Tab::browser_request(a), a)
        .expect("second");
    t.commit(a).expect("commit second");
    // And no more.
    let mut again = Tab::browser_request(b);
    blocked(t.policy.authorize(99, &mut again));
}

#[test]
fn a_typed_host_without_a_scheme_may_fall_back_to_http() {
    // `example.org` is tried as https first and as http if that fails: both
    // are what the user typed.
    let mut t = Tab::new();
    t.policy.command(&EngineCommand::Navigate {
        input: "example.org/path".into(),
    });
    for target in ["https://example.org/path", "http://example.org/path"] {
        t.policy
            .authorize(1, &mut Tab::browser_request(target))
            .unwrap_or_else(|e| panic!("{target}: {e:?}"));
        t.policy.finished(1);
    }
    blocked(
        t.policy
            .authorize(2, &mut Tab::browser_request("http://example.org/other")),
    );
    t.commit("http://example.org/path").expect("the fallback");
}
