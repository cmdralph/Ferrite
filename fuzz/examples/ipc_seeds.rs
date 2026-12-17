//! Writes the seed corpora of the IPC targets (`corpus/ipc_decode`,
//! `corpus/ipc_framing`, `corpus/ipc_display_list`) from real values:
//! requests and responses built with `ferrite-net`'s types, mirrors of the
//! engine's commands and events, display lists painted from small pages,
//! and the lists of the compositor corpus, all encoded with `ferrite-ipc`.
//! Deterministic; the files are named by a hash of their content.
//!
//! ```sh
//! cargo run --release --manifest-path fuzz/Cargo.toml --example ipc_seeds
//! ```

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use ferrite_fuzz::compositor::generate;
use ferrite_fuzz::ipc::{
    EngineCommandLike, EngineEventLike, FrameLike, InputEventLike, Modifiers, MouseButton,
    SecurityStateLike, Tree, page_display_list,
};
use ferrite_gfx::{
    FamilyName, FontAnnouncement, FontDescriptor, FontId, FontMetrics, FontRecipe, GlyphId,
    ImageData, Point, Rect, Size,
};
use ferrite_ipc::{to_bytes, write_handshake, write_message};
use ferrite_net::{
    Bytes, CertificateInfo, FetchEvent, FetchSummary, HeaderMap, HeaderValue, HttpVersion, Method,
    NetError, Request, RequestId, ResponseHead, ResponseType, SecurityInfo, Span, StatusCode,
    Timing, Url,
};
use ferrite_paint::DisplayList;

fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
    match to_bytes(value) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("cannot encode a seed: {e}");
            std::process::exit(1);
        }
    }
}

fn url(s: &str) -> Url {
    match Url::parse(s) {
        Ok(url) => url,
        Err(e) => {
            eprintln!("{s}: {e}");
            std::process::exit(1);
        }
    }
}

/// FNV-1a, for file names.
fn name(bytes: &[u8]) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    format!("{h:016x}")
}

struct Corpus {
    dir: PathBuf,
}

impl Corpus {
    fn new(root: &Path, target: &str) -> Self {
        let dir = root.join("corpus").join(target);
        // The directory is rebuilt from scratch: it holds seeds only (the
        // fuzzer's own finds go to `work/`).
        let _ = fs::remove_dir_all(&dir);
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("{}: {e}", dir.display());
            std::process::exit(1);
        }
        Self { dir }
    }

    fn put(&self, bytes: &[u8]) {
        let path = self.dir.join(name(bytes));
        if let Err(e) = fs::write(&path, bytes) {
            eprintln!("{}: {e}", path.display());
            std::process::exit(1);
        }
    }

    fn typed(&self, selector: u8, payload: &[u8]) {
        let mut bytes = vec![selector];
        bytes.extend_from_slice(payload);
        self.put(&bytes);
    }
}

fn requests() -> Vec<Request> {
    let mut plain = Request::get(url("https://example.com/"));
    plain.referrer_policy = ferrite_net::ReferrerPolicy::default();
    let mut post = Request::new(
        Method::POST,
        url("https://user:pw@example.com:8443/a/b?q=1&r=\u{e9}#frag"),
    );
    post.headers
        .append("content-type", HeaderValue::from_static("application/json"));
    post.headers
        .append("x-repeat", HeaderValue::from_static("one"));
    post.headers
        .append("x-repeat", HeaderValue::from_static("two"));
    post.body = Some(Bytes::from_static(b"{\"a\": [1, 2, 3]}"));
    post.timeout = Some(Duration::new(12, 345_678_901));
    post.user_activated = true;
    let mut big = Request::get(url("http://[2001:db8::1]/path/to/something"));
    for i in 0..40 {
        if let Ok(value) = HeaderValue::from_str(&format!("value number {i}"))
            && let Ok(name) = ferrite_net::HeaderName::from_bytes(format!("x-h-{i}").as_bytes())
        {
            big.headers.append(name, value);
        }
    }
    vec![plain, post, big]
}

fn head(security: bool) -> ResponseHead {
    let mut headers = HeaderMap::new();
    headers.append("content-type", HeaderValue::from_static("text/html"));
    headers.append("set-cookie", HeaderValue::from_static("a=b; HttpOnly"));
    headers.append("set-cookie", HeaderValue::from_static("c=d; Path=/"));
    ResponseHead {
        request_id: RequestId(7),
        url: url("https://example.com/final?x"),
        url_list: vec![
            url("http://example.com/start"),
            url("https://example.com/final?x"),
        ],
        status: StatusCode::OK,
        status_text: "OK".into(),
        headers,
        version: HttpVersion::H2,
        timing: Timing {
            start_time: UNIX_EPOCH + Duration::new(1_800_000_000, 5),
            redirect: Some(Span {
                start: Duration::from_millis(1),
                end: Duration::from_millis(40),
            }),
            fetch_start: Duration::from_millis(41),
            dns: Some(Span {
                start: Duration::from_millis(41),
                end: Duration::from_micros(45_500),
            }),
            connect: None,
            tls: None,
            request_sent: Some(Duration::from_millis(91)),
            first_byte: Some(Duration::from_millis(120)),
            end: None,
            reused_connection: true,
            connection_id: Some(3),
        },
        security: security.then(|| SecurityInfo {
            protocol: "TLSv1.3".into(),
            cipher_suite: "TLS13_AES_128_GCM_SHA256".into(),
            key_exchange_group: Some("X25519".into()),
            alpn: Some("h2".into()),
            resumed: false,
            certificate: Some(CertificateInfo {
                subject: "CN=example.com".into(),
                issuer: "CN=Example CA".into(),
                not_before: Some("2026-01-01 00:00:00 UTC".into()),
                not_after: None,
                subject_alt_names: vec!["example.com".into(), "*.example.com".into()],
                serial_number: "0a1b".into(),
            }),
            certificate_chain_length: 3,
        }),
        remote_addr: Some(SocketAddr::from(([203, 0, 113, 9], 443))),
        from_cache: false,
        revalidated: false,
        redirected: true,
        response_type: ResponseType::Basic,
        cors_exposed_headers: Vec::new(),
    }
}

fn announcements() -> Vec<FontAnnouncement> {
    let metrics = FontMetrics {
        ascent: 900.0,
        descent: 200.0,
        line_gap: 0.0,
        x_height: 500.0,
        cap_height: 700.0,
        underline_offset: 100.0,
        underline_thickness: 50.0,
        zero_advance: 600.0,
        units_per_em: 1000,
    };
    vec![
        FontAnnouncement {
            font: FontId(2),
            recipe: FontRecipe::Descriptor(FontDescriptor {
                families: vec![FamilyName::Named("Helvetica Neue".into())],
                ..FontDescriptor::default()
            }),
            metrics,
            sample: vec![GlyphId(36), GlyphId(37), GlyphId(38)],
        },
        FontAnnouncement {
            font: FontId(9),
            recipe: FontRecipe::Fallback {
                base: FontId(2),
                text: "\u{6f22}\u{5b57}".into(),
            },
            metrics,
            sample: vec![GlyphId(1201), GlyphId(88)],
        },
    ]
}

fn tree() -> Tree {
    Tree::List(vec![
        Tree::Unit,
        Tree::Leaf(7),
        Tree::Pair(Box::new(Tree::Leaf(1)), Some(Box::new(Tree::Unit))),
        Tree::Map(std::collections::BTreeMap::from([
            (
                1,
                Tree::Text {
                    s: "grüße".into(),
                    c: '🦀',
                },
            ),
            (900, Tree::Bytes(vec![0, 1, 254, 255])),
        ])),
        Tree::Numbers {
            a: i64::MIN,
            b: u64::MAX,
            c: -0.0,
            d: f64::MAX,
            e: i16::MIN,
            f: true,
            g: (u16::MAX, i8::MIN, i32::MAX, u32::MAX),
        },
    ])
}

const PAGES: &[&str] = &[
    "<!DOCTYPE html><body style=\"margin:8px\"><h1>Title</h1><p>Some text in a paragraph that wraps across more than one line of the page.</p></body>",
    "<!DOCTYPE html><style>div{background:#369;border:3px solid #c30;border-radius:12px;padding:6px;box-shadow:2px 2px 6px #000;opacity:.9;margin:4px}\
     .b{overflow:hidden;border-radius:20px;height:40px}.c{transform:rotate(3deg);background:linear-gradient(90deg,red,blue)}</style>\
     <div>One</div><div class=b>Clipped text that is longer than the box</div><div class=c>Rotated</div>",
    "<!DOCTYPE html><style>.g{display:grid;grid-template-columns:repeat(3,1fr);gap:4px}.g>*{background:#ddd;padding:4px}\
     p{filter:blur(1px);mix-blend-mode:multiply;clip-path:circle(40%)}</style><div class=g><span>a</span><span>b</span><span>c</span><span>d</span></div><p>Blend and filter</p>",
];

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let decode = Corpus::new(&root, "ipc_decode");
    for request in requests() {
        decode.typed(0, &encode(&request));
    }
    decode.typed(1, &encode(&head(true)));
    decode.typed(1, &encode(&head(false)));
    decode.typed(2, &encode(&FetchEvent::Head(Box::new(head(false)))));
    decode.typed(
        2,
        &encode(&FetchEvent::Data(Bytes::from_static(b"<html>body</html>"))),
    );
    decode.typed(
        2,
        &encode(&FetchEvent::Done(Ok(Box::new(FetchSummary {
            request_id: RequestId(7),
            timing: head(false).timing,
            encoded_body_size: 1234,
            decoded_body_size: 5678,
        })))),
    );
    decode.typed(
        2,
        &encode(&FetchEvent::Done(Err(NetError::InvalidUrl(
            "no scheme".into(),
        )))),
    );
    let position = Point::new(10.5, 20.0);
    let modifiers = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let commands = [
        EngineCommandLike::Navigate {
            input: "wikipedia.org".into(),
        },
        EngineCommandLike::Reload { bypass_cache: true },
        EngineCommandLike::Resize {
            viewport: Size::new(1280.0, 800.0),
            device_pixel_ratio: 2.0,
        },
        EngineCommandLike::SetZoom(1.25),
        EngineCommandLike::ScrollTo(position),
        EngineCommandLike::Input(InputEventLike::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers,
            click_count: 2,
        }),
        EngineCommandLike::Input(InputEventLike::KeyDown {
            key: "ArrowDown".into(),
            modifiers,
            repeat: false,
        }),
        EngineCommandLike::Input(InputEventLike::TextInput {
            text: "h\u{e9}llo".into(),
        }),
        EngineCommandLike::Input(InputEventLike::Wheel {
            position,
            delta: Point::new(0.0, -120.0),
            modifiers,
        }),
        EngineCommandLike::Stop,
        EngineCommandLike::Shutdown,
    ];
    for command in &commands {
        decode.typed(3, &encode(command));
    }
    let page = page_display_list(PAGES[0], Size::new(400.0, 300.0));
    let events = [
        EngineEventLike::Frame(FrameLike {
            display_list: Box::new(page),
            damage: Some(vec![Rect::new(0.0, 0.0, 100.0, 50.0)]),
            epoch: 5,
            scroll: Point::new(0.0, 12.0),
        }),
        EngineEventLike::Committed {
            url: "https://example.com/".into(),
            security: SecurityStateLike::Secure {
                protocol: "TLSv1.3".into(),
                cipher: "TLS13_AES_128_GCM_SHA256".into(),
                certificate_subject: Some("CN=example.com".into()),
            },
        },
        EngineEventLike::NavigationStarted {
            url: "https://example.com/".into(),
            browser_initiated: true,
        },
        EngineEventLike::TitleChanged("A title".into()),
        EngineEventLike::LoadProgress(0.5),
        EngineEventLike::LoadFailed {
            url: "https://example.com/".into(),
            error: "connection refused".into(),
        },
        EngineEventLike::HoveredLink(Some("https://example.com/next".into())),
        EngineEventLike::ContentSizeChanged(Size::new(800.0, 4000.0)),
        EngineEventLike::Crashed {
            reason: "panic".into(),
        },
    ];
    for event in &events {
        decode.typed(4, &encode(event));
    }
    let announcements = announcements();
    decode.typed(
        5,
        &encode(&page_display_list(PAGES[1], Size::new(400.0, 300.0))),
    );
    decode.typed(6, &encode(&announcements[0]));
    decode.typed(6, &encode(&announcements[1]));
    decode.typed(7, &encode(&announcements));
    if let Some(image) = ImageData::new(2, 2, (0..16).collect()) {
        decode.typed(8, &encode(&image));
    }
    decode.typed(9, &encode(&tree()));

    // Framing: [flags, count, sizes..., stream].
    let framing = Corpus::new(&root, "ipc_framing");
    let mut stream = Vec::new();
    let _ = write_handshake(&mut stream);
    let mut messages = Vec::new();
    for payload in [
        encode(&head(false)),
        encode(&FetchEvent::Data(Bytes::from_static(b"abc"))),
        Vec::new(),
        vec![7; 300],
    ] {
        let _ = write_message(&mut messages, &payload);
    }
    stream.extend_from_slice(&messages);
    for (flags, sizes) in [
        (0x08u8, &[][..]),
        (0x09, &[0][..]),
        (0x01, &[2, 5, 0][..]),
        (0x0c, &[3][..]),
        (0x02, &[1, 100][..]),
    ] {
        let mut input = vec![flags, sizes.len() as u8];
        input.extend_from_slice(sizes);
        input.extend_from_slice(&stream);
        framing.put(&input);
    }
    framing.put(&[0, 0]);
    // A header that announces more than there is, and one over the limit.
    framing.put(&[0, 1, 0, 0xff, 0xff, 0xff, 0x7f, 1, 2, 3]);
    framing.put(&[2, 0, 5, 0, 0, 0, 1, 2]);

    // Display lists: [flags, caps (2 bytes), encoded list], and the
    // compositor corpus through the generator ([flags | 1, caps, input]).
    let lists = Corpus::new(&root, "ipc_display_list");
    let mut valid = 0;
    let mut total = 0;
    for (i, html) in PAGES.iter().enumerate() {
        let list: DisplayList = page_display_list(html, Size::new(400.0, 300.0));
        for flags in [0u8, 0x42, 0x0c] {
            let mut input = vec![flags + (i as u8) * 0x20, 0xff, 0x7f];
            input.extend_from_slice(&encode(&list));
            lists.put(&input);
        }
    }
    let mut seeds: Vec<PathBuf> = match fs::read_dir(root.join("corpus/compositor_display_list")) {
        Ok(entries) => entries.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => Vec::new(),
    };
    seeds.sort();
    for path in seeds {
        let Ok(data) = fs::read(&path) else { continue };
        let scene = generate(&data);
        total += 1;
        let mut with_images = scene.list.clone();
        for item in &scene.list.items {
            if let ferrite_paint::DisplayItem::Image { image, .. } = item
                && let Some(pixel) = ImageData::new(1, 1, vec![0; 4])
            {
                with_images
                    .images
                    .insert(*image, std::sync::Arc::new(pixel));
            }
        }
        if with_images.validate_untrusted().is_ok() {
            valid += 1;
        }
        for flags in [0x81u8, 0x01] {
            let mut input = vec![flags, 0xff, 0x7f];
            input.extend_from_slice(&data);
            lists.put(&input);
        }
        let mut raw = vec![0x04, 0xff, 0x7f];
        raw.extend_from_slice(&encode(&scene.list));
        lists.put(&raw);
    }
    println!(
        "{valid} of {total} generated compositor lists pass validate_untrusted; seeds written to {}",
        root.join("corpus").display()
    );
}
