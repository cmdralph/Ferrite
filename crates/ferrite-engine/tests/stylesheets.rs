//! Style sheet loading end to end through `HeadlessPage` and a local HTTP
//! server: `@import` (nested, relative, conditional, cyclic), `media`
//! attributes re-evaluated on device changes, and CSS Syntax 3 §3.2
//! decoding (transport charset, `@charset`, BOM, environment encoding).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{Resp, Server, net};
use ferrite_engine::HeadlessPage;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, Size};

fn online() -> HeadlessPage {
    HeadlessPage::new(Arc::new(AhemFont), Some(net()), Size::new(800.0, 600.0))
}

/// The computed `color` of `#id` (after a render).
fn color(page: &HeadlessPage, id: &str) -> Color {
    let doc_ref = page.document();
    let doc = &*doc_ref;
    let node = doc
        .get_element_by_id(doc.root(), id)
        .unwrap_or_else(|| panic!("no #{id}"));
    page.styles()
        .get(node)
        .unwrap_or_else(|| panic!("#{id} has no style"))
        .inherited
        .color
}

fn blue(b: u8) -> Color {
    Color::from_rgba8(0, 0, b, 255)
}

fn css(body: &str) -> Resp {
    Resp::new(200, "text/css", body)
}

#[test]
fn imports_nested_relative_conditional_and_cyclic() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><link rel=stylesheet href=/a.css>\
             <style>@import \"/inline.css\"; #g { color: rgb(0 0 70) }</style>\
             <p id=a>a<p id=b>b<p id=c>c<p id=d>d<p id=e>e<p id=f>f<p id=g>g",
        ),
        // Imports come first in their sheet, so a.css's own `#a` rule wins
        // over b.css's (CSS Cascade 5 §2: the imported rules are spliced in
        // place of the @import).
        "/a.css" => css("@import \"b.css\";\
             @import url(/sub/c.css) screen;\
             @import url(print.css) print;\
             #a { color: rgb(0 0 1) }"),
        // A cycle back to the linked sheet.
        "/b.css" => css("@import \"a.css\"; #a { color: red } #b { color: rgb(0 0 2) }"),
        // Relative to the imported sheet's own URL: /sub/d.css.
        "/sub/c.css" => css("@import \"d.css\"; #c { color: rgb(0 0 3) }"),
        // A cycle back to c.css, and a self-importing sheet.
        "/sub/d.css" => {
            css("@import \"/sub/c.css\"; @import \"../self.css\"; #d { color: rgb(0 0 4) }")
        }
        "/self.css" => css("@import \"self.css\"; #e { color: rgb(0 0 5) }"),
        "/print.css" => css("#f { color: red }"),
        "/inline.css" => css("#f { color: rgb(0 0 6) } #g { color: red }"),
        _ => Resp::not_found(),
    });
    let mut page = online();
    page.load_url(&server.url("/")).unwrap();
    let _ = page.render();
    assert_eq!(color(&page, "a"), blue(1));
    assert_eq!(color(&page, "b"), blue(2));
    assert_eq!(color(&page, "c"), blue(3));
    assert_eq!(color(&page, "d"), blue(4));
    assert_eq!(color(&page, "e"), blue(5));
    // print.css is fetched (as browsers do) but its media does not match.
    assert_eq!(color(&page, "f"), blue(6));
    // The inline sheet's own rule follows its import.
    assert_eq!(color(&page, "g"), blue(70));
    let mut imported = page.imported_stylesheets();
    imported.sort();
    let mut expected: Vec<String> = [
        "/b.css",
        "/inline.css",
        "/print.css",
        "/self.css",
        "/sub/c.css",
        "/sub/d.css",
    ]
    .iter()
    .map(|p| server.url(p))
    .collect();
    expected.sort();
    assert_eq!(imported, expected);
    // Every sheet is fetched exactly once; cycles stop.
    for path in ["/a.css", "/b.css", "/sub/c.css", "/sub/d.css", "/self.css"] {
        assert_eq!(server.count(path), 1, "{path}: {:?}", server.paths());
    }
    assert!(
        page.compat()
            .entries()
            .iter()
            .any(|e| e.feature.contains("@import cycle")),
        "{:?}",
        page.compat().entries()
    );
    assert!(page.failed_subresources().is_empty());
}

#[test]
fn failed_imports_are_reported_and_harmless() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html><link rel=stylesheet href=/a.css><link rel=stylesheet href=/gone.css><p id=a>a",
        ),
        "/a.css" => css("@import \"missing.css\"; @import \"typed.css\"; #a { color: rgb(0 0 1) }"),
        "/typed.css" => Resp::new(200, "text/html", "#a { color: red }"),
        _ => Resp::not_found(),
    });
    let mut page = online();
    page.load_url(&server.url("/")).unwrap();
    let _ = page.render();
    assert_eq!(color(&page, "a"), blue(1));
    let mut failed: Vec<(String, String)> = page
        .failed_subresources()
        .into_iter()
        .map(|f| (f.url, f.reason))
        .collect();
    failed.sort();
    assert_eq!(
        failed,
        vec![
            (server.url("/gone.css"), "HTTP 404 Not Found".to_string()),
            (server.url("/missing.css"), "HTTP 404 Not Found".to_string()),
            (
                server.url("/typed.css"),
                "Content-Type text/html is not text/css".to_string()
            ),
        ]
    );
    let t = page.timings();
    assert_eq!((t.subresources_requested, t.subresources_failed), (4, 3));
}

#[test]
fn media_attributes_follow_the_device() {
    let server = Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(
            "<!DOCTYPE html>\
             <link rel=stylesheet href=/wide.css media='screen and (min-width: 600px)'>\
             <style media='(max-width: 599px)'>#p { color: rgb(0 0 2) }</style>\
             <style media='print'>#p { color: red }</style>\
             <style media='(unknown-feature)'>#p { color: red }</style>\
             <p id=p>p",
        ),
        "/wide.css" => css("#p { color: rgb(0 0 1) }"),
        _ => Resp::not_found(),
    });
    let mut page = online();
    page.load_url(&server.url("/")).unwrap();
    let _ = page.render();
    assert_eq!(color(&page, "p"), blue(1));
    assert_eq!(page.stylesheets(), vec![server.url("/wide.css")]);
    page.set_viewport(Size::new(500.0, 600.0));
    let _ = page.render();
    assert_eq!(color(&page, "p"), blue(2));
    assert_eq!(page.stylesheets(), vec!["inline".to_string()]);
    page.set_viewport(Size::new(1000.0, 600.0));
    let _ = page.render();
    assert_eq!(color(&page, "p"), blue(1));
    // The sheet was fetched once.
    assert_eq!(server.count("/wide.css"), 1);
}

#[test]
fn stylesheet_encodings() {
    let server = Server::start(|req| match req.path.as_str() {
        // A windows-1252 document: é = E9, ï = EF, à = E0, ü = FC.
        "/" => Resp::new(
            200,
            "text/html; charset=windows-1252",
            b"<!DOCTYPE html>\
              <link rel=stylesheet href=/env.css>\
              <link rel=stylesheet href=/utf8.css>\
              <link rel=stylesheet href=/at-charset.css>\
              <link rel=stylesheet href=/bom.css>\
              <p id=a class=\"caf\xe9\">a<p id=b class=\"na\xefve\">b\
              <p id=c class=\"\xe0\">c<p id=d class=\"\xfc\">d<p id=e class=\"\xe9t\xe9\">e"
                .to_vec(),
        ),
        // No charset anywhere: the document's encoding (environment).
        "/env.css" => Resp::new(
            200,
            "text/css",
            b"@import \"imported.css\"; .caf\xe9 { color: rgb(0 0 1) }".to_vec(),
        ),
        // Imported sheets inherit the importing sheet's encoding.
        "/imported.css" => Resp::new(200, "text/css", b".\xe0 { color: rgb(0 0 3) }".to_vec()),
        // The transport charset wins over the environment.
        "/utf8.css" => Resp::new(
            200,
            "text/css; charset=utf-8",
            b".na\xc3\xafve { color: rgb(0 0 2) }".to_vec(),
        ),
        // `@charset` when there is no transport charset (ISO-8859-15 has
        // ü at FC like windows-1252, so use UTF-8 bytes to tell them apart).
        "/at-charset.css" => Resp::new(
            200,
            "text/css",
            b"@charset \"utf-8\"; .\xc3\xbc { color: rgb(0 0 4) }".to_vec(),
        ),
        // A BOM beats the transport charset.
        "/bom.css" => Resp::new(
            200,
            "text/css; charset=windows-1252",
            b"\xef\xbb\xbf.\xc3\xa9t\xc3\xa9 { color: rgb(0 0 5) }".to_vec(),
        ),
        _ => Resp::not_found(),
    });
    let mut page = online();
    page.load_url(&server.url("/")).unwrap();
    let _ = page.render();
    assert_eq!(color(&page, "a"), blue(1));
    assert_eq!(color(&page, "b"), blue(2));
    assert_eq!(color(&page, "c"), blue(3));
    assert_eq!(color(&page, "d"), blue(4));
    assert_eq!(color(&page, "e"), blue(5));
}

#[test]
fn inline_sheets_resolve_against_the_document_base_url() {
    let server = Server::start(|req| match req.path.as_str() {
        "/dir/page" => Resp::html(
            "<!DOCTYPE html><base href=/assets/>\
             <style>@import \"theme.css\";</style><p id=p>p",
        ),
        "/assets/theme.css" => css("#p { color: rgb(0 0 9) }"),
        _ => Resp::not_found(),
    });
    let mut page = online();
    page.load_url(&server.url("/dir/page")).unwrap();
    let _ = page.render();
    assert_eq!(color(&page, "p"), blue(9));
    assert_eq!(
        page.imported_stylesheets(),
        vec![server.url("/assets/theme.css")]
    );
}
