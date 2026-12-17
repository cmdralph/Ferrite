//! Integration tests for `HeadlessPage`: blocking loads of HTML strings,
//! `file:` and `data:` URLs, subresources, image decoding and density,
//! determinism, timeouts, internal pages and debug dumps.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Resp, Server, net, png, png_data_url};
use ferrite_dom::Document;
use ferrite_engine::HeadlessPage;
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use url::Url;

fn offline() -> HeadlessPage {
    HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0))
}

fn online() -> HeadlessPage {
    HeadlessPage::new(Arc::new(AhemFont), Some(net()), Size::new(800.0, 600.0))
}

fn by_id(doc: &Document, id: &str) -> ferrite_dom::NodeId {
    doc.get_element_by_id(doc.root(), id)
        .unwrap_or_else(|| panic!("no #{id}"))
}

/// A fresh directory under the system temp dir.
fn temp_dir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ferrite-engine-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn offline_html_with_data_images_and_density() {
    let mut page = offline();
    let html = format!(
        "<title> Data  images </title>\
         <img id=a src='{}'>\
         <img id=b srcset='{} 2x'>\
         <img id=c src='{}' width=10>\
         <img id=bad src='data:image/png;base64,AAAA'>",
        png_data_url(4, 2),
        png_data_url(8, 4),
        png_data_url(4, 2),
    );
    page.load_html(&html, "https://example.test/dir/page.html");
    assert_eq!(page.title().as_deref(), Some("Data images"));
    let doc_ref = page.document();
    let doc = &*doc_ref;
    let res = page.image_resources();
    let a = res.by_node.get(&by_id(doc, "a")).copied().unwrap();
    assert_eq!((a.width, a.height), (4, 2));
    // 8×4 at 2x has a density-corrected natural size of 4×2.
    let b = res.by_node.get(&by_id(doc, "b")).copied().unwrap();
    assert_eq!((b.width, b.height), (4, 2));
    // The same URL shares one decoded image.
    let c = res.by_node.get(&by_id(doc, "c")).copied().unwrap();
    assert_eq!(a.key, c.key);
    assert!(!res.by_node.contains_key(&by_id(doc, "bad")));
    let decoded = page.image(b.key).unwrap();
    assert_eq!((decoded.width, decoded.height), (8, 4));
    assert_eq!(page.url(), "https://example.test/dir/page.html");
    assert_eq!(
        page.document().base_url.as_deref(),
        Some("https://example.test/dir/page.html")
    );
}

#[test]
fn rendering_is_deterministic() {
    let html = format!(
        "<style>p {{ color: red }}</style><p>Hello <b>world</b></p><img src='{}'>",
        png_data_url(3, 3)
    );
    let mut one = offline();
    one.load_html(&html, "https://example.test/");
    let first = one.render();
    let again = one.render();
    assert_eq!(*first, *again);
    let mut two = offline();
    two.load_html(&html, "https://example.test/");
    assert_eq!(*first, *two.render());
    assert!(first.validate().is_ok());
}

#[test]
fn base_url_follows_the_first_base_element() {
    let mut page = offline();
    page.load_html(
        "<base target=_blank><base href='https://cdn.test/assets/'><base href='https://ignored.test/'>",
        "https://example.test/page",
    );
    assert_eq!(
        page.document().base_url.as_deref(),
        Some("https://cdn.test/assets/")
    );
    let mut page = offline();
    page.load_html(
        "<base href='data:text/html,evil'>",
        "https://example.test/page",
    );
    assert_eq!(
        page.document().base_url.as_deref(),
        Some("https://example.test/page"),
        "data: base URLs fall back (HTML §4.2.3)"
    );
}

#[test]
fn file_urls_load_stylesheets_and_images() {
    let dir = temp_dir();
    std::fs::write(
        dir.join("page.html"),
        "<!DOCTYPE html><html><head><title>File page</title>\
         <link rel=stylesheet href=style.css>\
         <link rel=stylesheet href=print.css media=print>\
         <link rel='alternate stylesheet' href=alt.css title=Alt>\
         <style title=Main>p{}</style><style title=Other>p{}</style><style>q{}</style>\
         </head><body><img id=pic src=pic.png><img id=missing src=missing.png></body></html>",
    )
    .unwrap();
    std::fs::write(dir.join("style.css"), "p { color: green }").unwrap();
    std::fs::write(dir.join("print.css"), "p { color: black }").unwrap();
    std::fs::write(dir.join("alt.css"), "p { color: blue }").unwrap();
    std::fs::write(dir.join("pic.png"), png(6, 5)).unwrap();
    let url = Url::from_file_path(dir.join("page.html")).unwrap();
    let mut page = online();
    page.load_url(url.as_str()).unwrap();
    assert_eq!(page.title().as_deref(), Some("File page"));
    let css = Url::from_file_path(dir.join("style.css")).unwrap();
    // Document order; print media and the alternate and non-preferred
    // titled sheets are not applied.
    assert_eq!(
        page.stylesheets(),
        vec![css.to_string(), "inline".to_string(), "inline".to_string()]
    );
    let doc_ref = page.document();
    let doc = &*doc_ref;
    let pic = page
        .image_resources()
        .by_node
        .get(&by_id(doc, "pic"))
        .copied()
        .unwrap();
    assert_eq!((pic.width, pic.height), (6, 5));
    assert!(
        !page
            .image_resources()
            .by_node
            .contains_key(&by_id(doc, "missing"))
    );
    drop(doc_ref);
    // Resizing to print-like widths does not lose state; rendering works.
    page.set_viewport(Size::new(320.0, 480.0));
    assert!(page.render().validate().is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn http_subresources_and_errors() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => {
            Resp::html("<title>Web</title><link rel=stylesheet href=/s.css><img id=i src=/i.png>")
        }
        "/s.css" => Resp::new(200, "text/css", "p{}"),
        "/wrong-type.css" => Resp::new(200, "text/plain", "p{}"),
        "/i.png" => Resp::new(200, "image/png", png(2, 2)),
        "/typed" => Resp::html("<link rel=stylesheet href=/wrong-type.css>"),
        "/zip" => Resp::new(200, "application/zip", vec![1, 2, 3]),
        _ => Resp::not_found(),
    });
    let mut page = online();
    page.load_url(&server.url("/")).unwrap();
    assert_eq!(page.stylesheets(), vec![server.url("/s.css")]);
    assert_eq!(page.image_resources().by_node.len(), 1);
    // A non-CSS Content-Type: accepted for a same-origin sheet in quirks
    // mode (no doctype), refused in no-quirks mode.
    let mut typed = online();
    typed.load_url(&server.url("/typed")).unwrap();
    assert_eq!(typed.stylesheets(), vec![server.url("/wrong-type.css")]);
    let mut strict = online();
    strict.load_html(
        &format!(
            "<!DOCTYPE html><link rel=stylesheet href='{}'>",
            server.url("/wrong-type.css")
        ),
        &server.url("/strict"),
    );
    assert!(strict.stylesheets().is_empty());
    assert!(
        strict
            .compat()
            .entries()
            .iter()
            .any(|e| e.feature.contains("non-CSS Content-Type"))
    );
    let err = online().load_url(&server.url("/zip")).unwrap_err();
    assert!(err.contains("Milestone 6"), "{err}");
}

#[test]
fn offline_loads_fail_cleanly() {
    let mut page = offline();
    let err = page.load_url("https://example.test/").unwrap_err();
    assert!(err.contains("offline") || err.contains("blocked"), "{err}");
    assert_eq!(page.title().as_deref(), Some("Blocked"));
    assert!(page.load_url("two words").is_err());
    page.load_url("data:text/plain,hello%20text").unwrap();
    assert!(page.dump_dom().contains("hello text"));
}

#[test]
fn compat_page_lists_reports() {
    let mut page = offline();
    page.load_html(
        "<script>alert(1)</script><iframe src=x></iframe><img src=data:image/svg+xml,%3Csvg%3E%3C/svg%3E>",
        "https://example.test/",
    );
    page.load_url("ferrite://compat").unwrap();
    assert_eq!(page.title().as_deref(), Some("Compatibility log"));
    let text = page.dump_dom();
    assert!(
        text.contains("script not executed (scripting disabled)"),
        "{text}"
    );
    assert!(text.contains("embedded content"), "{text}");
    assert!(text.contains("image format: SVG"), "{text}");
    assert!(text.contains("https://example.test/"), "{text}");
}

#[test]
fn load_timeout_cancels_unfinished_loads() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html("<title>Slow</title><img src=/hang.png>"),
        "/hang.png" => Resp::hang(),
        _ => Resp::not_found(),
    });
    let mut page = online();
    page.set_load_timeout(Duration::from_millis(300));
    let start = Instant::now();
    page.load_url(&server.url("/")).unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(page.title().as_deref(), Some("Slow"));
    assert!(
        page.compat()
            .entries()
            .iter()
            .any(|e| e.feature.contains("headless load timeout"))
    );
}

#[test]
fn dumps() {
    let mut page = offline();
    page.load_html(
        "<div id=x class='a b'><p>text</p></div>",
        "https://example.test/",
    );
    let list = page.render();
    assert!(page.dump_dom().contains("<html>"));
    let styles = page.dump_styles();
    assert!(styles.contains("div#x.a.b: display="), "{styles}");
    assert!(page.dump_layout().contains("content size"));
    assert!(page.dump_display_list().contains("canvas"));
    assert!(list.validate().is_ok());
}

#[test]
fn hostile_documents() {
    // Deep nesting, many images of one URL, absurd srcset and sizes.
    let mut html = String::new();
    for _ in 0..20_000 {
        html.push_str("<div>");
    }
    let img = png_data_url(1, 1);
    for _ in 0..2_000 {
        html.push_str(&format!("<img src='{img}'>"));
    }
    html.push_str(&format!(
        "<img srcset='{} 99999999999999999999w, x 1e400x, y -1x' sizes='(((((((( 1px'>",
        img
    ));
    let mut page = offline();
    let start = Instant::now();
    page.load_html(&html, "https://example.test/");
    let list = page.render();
    assert!(list.validate().is_ok());
    assert!(start.elapsed() < Duration::from_secs(20));
    let keys: std::collections::HashSet<_> = page
        .image_resources()
        .by_node
        .values()
        .map(|i| i.key)
        .collect();
    assert_eq!(keys.len(), 1, "one decode for one URL");
}

#[test]
fn text_and_image_documents_from_data_urls() {
    let mut page = offline();
    page.load_url("data:text/plain;charset=utf-8,a%0D%0Ab%3Cp%3E")
        .unwrap();
    let dom = page.dump_dom();
    assert!(dom.contains("<pre>"), "{dom}");
    assert!(dom.contains("\"a\nb<p>\""), "{dom}");
    page.load_url(&png_data_url(5, 7)).unwrap();
    let img = page
        .image_resources()
        .by_node
        .values()
        .next()
        .copied()
        .unwrap();
    assert_eq!((img.width, img.height), (5, 7));
}

/// Deep markup: `levels` repetitions of `open` (the parser caps the DOM at
/// 512 levels; anonymous boxes make the box tree deeper than the DOM).
fn deep_markup(open: &str, levels: usize) -> String {
    let mut html = String::from("<!DOCTYPE html><body>");
    for _ in 0..levels {
        html.push_str(open);
    }
    html.push_str("deep");
    html
}

const DEEP_OPENERS: &[&str] = &[
    "<div>",
    "<span><div>",
    "<table><tr><td>",
    "<div style='float:left'>",
    "<span style='display:inline-block'>",
    "<ol><li>",
    "<div style='position:absolute'>",
    "<div style='overflow:auto;max-height:400px'>",
    "<b><i><u>",
];

#[test]
fn deep_markup_renders_on_a_tab_sized_stack() {
    std::thread::Builder::new()
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(|| {
            for open in DEEP_OPENERS {
                let mut page = offline();
                page.load_html(&deep_markup(open, 1000), "https://example.test/");
                let list = page.render();
                assert!(list.validate().is_ok(), "{open}");
                // What a tab in its own process accepts (nothing honest is refused).
                assert!(list.validate_untrusted().is_ok(), "{open}");
                assert!(page.content_size().height > 0.0, "{open}");
                assert!(!page.dump_layout().is_empty());
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

/// How deep the open clips, stacking contexts, scroll frames and sticky
/// frames of a display list get.
fn nesting(list: &ferrite_paint::DisplayList) -> usize {
    use ferrite_paint::DisplayItem::*;
    let (mut open, mut deepest) = (0usize, 0usize);
    for item in &list.items {
        match item {
            PushClip { .. }
            | PushClipPath(_)
            | PushTextClip { .. }
            | PushStackingContext(_)
            | PushScrollFrame { .. }
            | PushStickyFrame(_) => {
                open += 1;
                deepest = deepest.max(open);
            }
            PopClip | PopStackingContext | PopScrollFrame | PopStickyFrame => {
                open = open.saturating_sub(1);
            }
            _ => {}
        }
    }
    deepest
}

/// The deepest documents the engine can paint nest well below the limit
/// (three times) a list from a renderer process may have
/// (`ferrite_paint::display_list::MAX_NESTING`): box trees stop at 1,000
/// levels, the parser at 512, painting nodes at 128 and clip chains at 256.
/// Worst case measured: 638 levels, with every effect on every box.
#[test]
fn deep_documents_stay_within_the_nesting_limit() {
    let every_effect = "opacity:.9;overflow:hidden;border-radius:5px;position:sticky;top:0;\
        clip-path:circle(50%);transform:translateX(1px);filter:blur(1px);\
        mix-blend-mode:multiply;isolation:isolate;background:red;\
        -webkit-background-clip:text;background-clip:text;color:transparent";
    let openers = [
        format!("<div style='{every_effect}'>"),
        format!("<span style='{every_effect}'><div style='{every_effect}'>"),
        format!("<table style='{every_effect}'><tr><td style='{every_effect}'>"),
        format!("<div style='{every_effect};position:absolute;z-index:1'>"),
        format!("<div style='{every_effect};overflow:auto;max-height:400px'>"),
        "<div style='overflow:auto;max-height:400px'>".to_owned(),
        "<div style='position:absolute;opacity:.9;overflow:hidden'>".to_owned(),
    ];
    std::thread::Builder::new()
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(move || {
            for open in &openers {
                let mut page = offline();
                page.load_html(&deep_markup(open, 1000), "https://example.test/");
                let list = page.render();
                let depth = nesting(&list);
                assert!(
                    depth * 3 <= ferrite_paint::display_list::MAX_NESTING,
                    "{depth} levels for {open}"
                );
                assert!(list.validate_untrusted().is_ok(), "{open}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn noscript_content_renders_as_markup() {
    // Scripting is disabled in Milestone 2 (the parser's scripting flag is
    // off, HTML §13.2.4.5), so <noscript> content is parsed as markup, in
    // <head> ("in head noscript") and in <body>, and rendered.
    let html = "<!DOCTYPE html><head><noscript><style>#n { color: rgb(0 0 7) }</style>\
                <link rel=stylesheet href='data:text/css,p{}'></noscript></head>\
                <body style='margin:0;font:10px/10px Ahem'><noscript><p id=n>visible <b id=b>bold</b></p></noscript>";
    let check = |page: &mut HeadlessPage| {
        let _ = page.render();
        let doc_ref = page.document();
        let doc = &*doc_ref;
        let n = by_id(doc, "n");
        let b = by_id(doc, "b");
        assert!(doc.is_html_element(b, &ferrite_dom::atoms::B));
        let color = page.styles().get(n).unwrap().inherited.color;
        assert_eq!(color, ferrite_gfx::Color::from_rgba8(0, 0, 7, 255));
        let boxes = page.layout().border_boxes(n);
        assert!(
            boxes.iter().any(|r| r.height() > 0.0),
            "<noscript> content is laid out: {boxes:?}"
        );
        assert_eq!(page.stylesheets().len(), 2, "{:?}", page.stylesheets());
    };
    let mut page = offline();
    page.load_html(html, "https://example.test/");
    check(&mut page);
    // The network path (`parse_document_bytes`) uses the same options.
    let mut page = offline();
    let encoded: String = html
        .chars()
        .map(|c| match c {
            '#' => "%23".to_string(),
            ' ' => "%20".to_string(),
            '%' => "%25".to_string(),
            c => c.to_string(),
        })
        .collect();
    page.load_url(&format!("data:text/html,{encoded}")).unwrap();
    check(&mut page);
}

/// HTML §4.8.7 "the object element": an `<object>` whose resource is an
/// image represents it (published to layout like an `<img>`'s); one whose
/// resource fails, is not an image, or has an unsupported `type` (here a
/// document type, which needs a content navigable) shows its fallback
/// content, so nested objects render: Acid2's three-level eyes.
#[test]
fn objects_show_images_or_their_fallback() {
    let html = format!(
        "<object id=a data='data:application/x-unknown,ERROR'>\
           <object id=b data='missing.html' type='text/html'>\
             <object id=c data='{png}'>ERROR</object>\
           </object>\
         </object>\
         <object id=d data='{png}' type='image/png'><span id=e>x</span></object>\
         <object id=f data='data:text/html,%3Cp%3Ehi' type='image/png'>f</object>\
         <object id=g data='data:application/octet-stream;base64,{b64}' type='image/png'>g</object>\
         <object id=h data='data:image/png;base64,AAAA'>h</object>\
         <object id=i>i</object>",
        png = png_data_url(3, 2),
        b64 = common::base64(&png(5, 4)),
    );
    let mut page = offline();
    page.load_html(&html, "https://example.test/page.html");
    page.render();
    let doc_ref = page.document();
    let doc = &*doc_ref;
    let shown = |id: &str| {
        page.image_resources()
            .by_node
            .get(&by_id(doc, id))
            .map(|i| (i.width, i.height))
    };
    assert_eq!(shown("a"), None, "an unknown type falls back");
    assert_eq!(shown("b"), None, "a document type falls back");
    assert_eq!(shown("c"), Some((3, 2)), "the innermost image shows");
    assert_eq!(shown("d"), Some((3, 2)));
    assert_eq!(shown("f"), None, "Content-Type text/html wins over type");
    assert_eq!(
        shown("g"),
        Some((5, 4)),
        "a binary resource takes the image type attribute"
    );
    assert_eq!(shown("h"), None, "an undecodable image falls back");
    assert_eq!(shown("i"), None);
    // Laid out: `c` is a 3×2 replaced box, `d`'s fallback is not rendered,
    // `a`'s fallback chain is.
    let c = page.layout().border_boxes(by_id(doc, "c"));
    assert_eq!(c.first().map(|r| r.size), Some(Size::new(3.0, 2.0)));
    assert!(page.layout().border_boxes(by_id(doc, "e")).is_empty());
    assert!(!page.layout().border_boxes(by_id(doc, "b")).is_empty());
    let compat: Vec<String> = page
        .compat()
        .entries()
        .iter()
        .map(|e| e.feature.to_string())
        .collect();
    assert!(
        compat
            .iter()
            .any(|f| f.contains("<object> with a document")),
        "{compat:?}"
    );
    assert!(
        !compat.iter().any(|f| f.contains("embedded content")),
        "{compat:?}"
    );
}

/// An `<object>` whose fetch fails (HTTP 404) shows its fallback; one that
/// arrives after the first layout turns into a replaced element then.
#[test]
fn objects_fall_back_on_http_errors_and_update_when_loaded() {
    let image = png(4, 4);
    let server = Server::start(move |req| match req.path.as_str() {
        "/img" => Resp::new(200, "image/png", image.clone()).delay(Duration::from_millis(200)),
        _ => Resp::not_found(),
    });
    let mut page = online();
    let html = "<object id=a data=/404><span id=fa>a</span></object>\
                <object id=b data=/img><span id=fb>b</span></object>";
    page.load_html(html, &server.url("/page"));
    page.render();
    let doc_ref = page.document();
    let doc = &*doc_ref;
    assert!(
        !page
            .image_resources()
            .by_node
            .contains_key(&by_id(doc, "a"))
    );
    assert!(!page.layout().border_boxes(by_id(doc, "fa")).is_empty());
    let b = by_id(doc, "b");
    assert_eq!(
        page.image_resources().by_node.get(&b).map(|i| i.width),
        Some(4)
    );
    assert!(page.layout().border_boxes(by_id(doc, "fb")).is_empty());
}

/// HTML §7.4.6.4 "scroll to the fragment": loading a URL with a fragment
/// scrolls the viewport so the indicated element's border box top is at
/// the top (clamped to the scrollable range); `#top` without such an
/// element is the top of the document. Both load paths (`load_html` with
/// a base URL, `load_url`) do it, and `scroll_position` reports it.
#[test]
fn fragments_scroll_headless_pages() {
    let html = "<style>body { margin: 0; font: 10px/10px Ahem } div { height: 1000px }</style>\
                <div></div><p id=target style='margin: 0; height: 10px'>t</p><div></div>\
                <p id=last style='margin: 0; height: 10px'>l</p>";
    let mut page = offline();
    page.load_html(html, "https://example.test/page#target");
    page.render();
    assert_eq!(page.scroll_position(), ferrite_gfx::Point::new(0.0, 1000.0));
    // The last element cannot reach the top: clamped to the canvas bottom.
    page.load_html(html, "https://example.test/page#last");
    page.render();
    assert_eq!(page.scroll_position().y, 2020.0 - 600.0);
    page.load_html(html, "https://example.test/page#top");
    page.render();
    assert_eq!(page.scroll_position(), ferrite_gfx::Point::ZERO);
    page.load_html(html, "https://example.test/page");
    page.render();
    assert_eq!(page.scroll_position(), ferrite_gfx::Point::ZERO);
    let dir = temp_dir();
    let file = dir.join("frag.html");
    std::fs::write(&file, html).unwrap();
    let mut url = Url::from_file_path(&file).unwrap();
    url.set_fragment(Some("target"));
    let mut page = online();
    page.load_url(url.as_str()).unwrap();
    page.render();
    assert_eq!(page.scroll_position(), ferrite_gfx::Point::new(0.0, 1000.0));
    let _ = std::fs::remove_dir_all(dir);
}

/// What the largest lists of an item look like, in a display list.
#[derive(Default, Debug)]
struct Extent {
    stops: usize,
    verbs: usize,
    filters: usize,
}

fn extent(list: &ferrite_paint::DisplayList) -> Extent {
    use ferrite_paint::DisplayItem::*;
    let mut e = Extent::default();
    for item in &list.items {
        match item {
            LinearGradient(g) => e.stops = e.stops.max(g.stops.len()),
            RadialGradient(g) => e.stops = e.stops.max(g.stops.len()),
            ConicGradient(g) => e.stops = e.stops.max(g.stops.len()),
            PushClipPath(p) => e.verbs = e.verbs.max(p.verbs.len()),
            PushStackingContext(c) => e.filters = e.filters.max(c.filters.len()),
            _ => {}
        }
    }
    e
}

/// Legal but extreme CSS: what the engine emits for it must pass what a tab
/// in its own process is held to (`validate_untrusted`), or its renderer
/// would be ended for a page that is merely odd. Long lists are made as long
/// as the CSS parser lets them be (gradients stop at about a thousand
/// stops, paths at 65,536 commands, `filter` is cut at 64 functions by
/// paint), and every number property is given values at the edge of `f32`.
#[test]
fn extreme_css_passes_the_untrusted_checks() {
    let stops = |n: usize| {
        let mut s = String::from("linear-gradient(red");
        for i in 0..n {
            s.push_str(&format!(",{}", ["blue", "lime", "red"][i % 3]));
        }
        s.push(')');
        s
    };
    let arcs = |n: usize| {
        let mut s = String::from("path(\"M 0 0");
        for _ in 0..n {
            s.push_str(" a 5 5 0 0 1 10 0");
        }
        s.push_str(" v 50 H 0 z\")");
        s
    };
    let points = |n: usize| {
        let mut s = String::from("polygon(0 0");
        for i in 0..n {
            s.push_str(&format!(",{}px {}px", i % 100, (i / 100) % 100));
        }
        s.push(')');
        s
    };
    // (style, a list that must reach this length: stops, verbs or filters).
    let mut cases: Vec<(String, Option<(&str, usize)>)> = vec![
        (format!("background:{}", stops(1000)), Some(("stops", 1000))),
        (format!("background:{}", stops(70_000)), None),
        (
            format!("background:repeating-{}", stops(1000)),
            Some(("stops", 1000)),
        ),
        (
            format!("clip-path:{};background:red", arcs(30_000)),
            Some(("verbs", 60_000)),
        ),
        (format!("clip-path:{};background:red", arcs(70_000)), None),
        (
            format!("clip-path:{};background:red", points(60_000)),
            Some(("verbs", 60_000)),
        ),
        (format!("clip-path:{};background:red", points(70_000)), None),
        (
            format!("filter:{};background:red", "blur(1px) ".repeat(200)),
            Some(("filters", 64)),
        ),
        (
            format!("box-shadow:{}1px 1px red", "1px 1px red,".repeat(5_000)),
            None,
        ),
    ];
    let templates = [
        "transform:scale({v})",
        "transform:scale({v}) scale({v}) translate({v}px,{v}px)",
        "transform:rotate({v}deg) skewX({v}deg)",
        "transform:matrix({v},0,0,{v},{v},{v})",
        "width:{v}px;height:{v}px",
        "margin:{v}px;padding:{v}px",
        "position:relative;top:{v}px;left:{v}px",
        "position:absolute;top:{v}px;right:{v}px;width:{v}px",
        "position:sticky;top:{v}px;left:{v}px;bottom:{v}px",
        "border:{v}px solid red;border-radius:{v}px",
        "outline:{v}px solid red;outline-offset:{v}px",
        "opacity:{v}",
        "filter:blur({v}px)",
        "filter:brightness({v}) contrast({v}) saturate({v})",
        "filter:hue-rotate({v}deg) drop-shadow({v}px {v}px {v}px red)",
        "box-shadow:{v}px {v}px {v}px {v}px red, inset {v}px {v}px {v}px red",
        "text-shadow:{v}px {v}px {v}px red",
        "font-size:{v}px;line-height:{v}px;letter-spacing:{v}px;word-spacing:{v}px",
        "background:linear-gradient({v}deg, red {v}px, blue {v}%)",
        "background:radial-gradient(circle {v}px at {v}px {v}px, red, blue)",
        "background:conic-gradient(from {v}deg at {v}px {v}px, red, blue)",
        "background:red;background-size:{v}px {v}px;background-position:{v}px {v}px",
        "clip-path:circle({v}px at {v}px {v}px)",
        "clip-path:inset({v}px round {v}px)",
        "clip-path:polygon({v}px {v}px, 0 0, 10px 10px)",
        "background:rgb({v} {v} {v} / {v});color:rgb({v} {v} {v})",
        "overflow:auto;border-radius:{v}px",
        "mix-blend-mode:multiply;opacity:{v}",
    ];
    let values = [
        "1e30",
        "3.4e38",
        "-3.4e38",
        "1e-40",
        "0.0000001",
        "16777217",
        "calc(1e38*1e38)",
    ];
    for template in templates {
        for v in values {
            cases.push((template.replace("{v}", v), None));
        }
    }
    std::thread::Builder::new()
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(move || {
            let mut failures = Vec::new();
            for (style, wanted) in &cases {
                // Nested, so that composed transforms and bounds can overflow.
                for nest in [1usize, 12] {
                    let mut html = String::from("<!DOCTYPE html><body>");
                    for _ in 0..nest {
                        html.push_str(&format!(
                            "<div style='width:100px;height:100px;background:red;{style}'>"
                        ));
                    }
                    html.push_str("text");
                    let mut page = offline();
                    page.load_html(&html, "https://example.test/");
                    let list = page.render();
                    let short = |s: &str| s.chars().take(60).collect::<String>();
                    if let Err(e) = list.validate_untrusted() {
                        failures.push(format!("{} (x{nest}): {e}", short(style)));
                    }
                    if let (Some((what, at_least)), 1) = (wanted, nest) {
                        let e = extent(&list);
                        let got = match *what {
                            "stops" => e.stops,
                            "verbs" => e.verbs,
                            _ => e.filters,
                        };
                        if got < *at_least {
                            failures.push(format!("{}: only {got} {what}", short(style)));
                        }
                    }
                }
            }
            assert!(failures.is_empty(), "{failures:#?}");
        })
        .unwrap()
        .join()
        .unwrap();
}
