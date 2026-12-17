//! A document in UTF-16 and the ASCII-compatible resources it loads: its
//! external scripts and style sheets have no encoding of their own, and the
//! fallback is not UTF-16 (Encoding §4.3 "get an output encoding"; WPT
//! `html/syntax/parsing-html-fragments/the-input-byte-stream-003`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod js;

use std::sync::Arc;

use common::{Resp, Server};
use ferrite_engine::HeadlessPage;
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::BoaEngine;

fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn utf16be(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFE, 0xFF];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    bytes
}

fn server(encode: fn(&str) -> Vec<u8>) -> Server {
    let page = "<!DOCTYPE html><title>t</title>\
        <script src='/ascii.js'></script>\
        <script src='/utf8.js'></script>\
        <script src='/utf16.js' charset='utf-16le'></script>\
        <script src='/labelled.js'></script>\
        <link rel=stylesheet href='/c.css'>\
        <div id=box class='\u{c3}\u{153}\u{20ac}'>x</div>";
    Server::start(move |req| match req.path.as_str() {
        "/page" => Resp::new(200, "text/html", encode(page)),
        // No encoding anywhere: ASCII, then non-ASCII UTF-8.
        "/ascii.js" => Resp::new(200, "text/javascript", "window.ascii = 1;"),
        "/utf8.js" => Resp::new(200, "text/javascript", "window.utf8 = '\u{e9}'.length;"),
        // The `charset` attribute is explicit.
        "/utf16.js" => Resp::new(200, "text/javascript", utf16le("window.utf16 = 1;")),
        // A transport charset wins over the document.
        "/labelled.js" => Resp::new(
            200,
            "text/javascript; charset=windows-1252",
            b"window.labelled = '\xe9'.charCodeAt(0);".to_vec(),
        ),
        "/c.css" => Resp::new(
            200,
            "text/css",
            ".\u{c3}\u{153}\u{20ac} { width: 100px; display: block }",
        ),
        _ => Resp::not_found(),
    })
}

fn check(encode: fn(&str) -> Vec<u8>) {
    js::on_tab_thread(move || {
        let server = server(encode);
        let mut page = HeadlessPage::new(
            Arc::new(AhemFont),
            Some(common::net()),
            Size::new(800.0, 600.0),
        );
        page.set_script_engine(Some(Arc::new(BoaEngine)));
        page.load_url(&server.url("/page")).unwrap();
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
        assert!(
            js::eval(&mut page, "document.characterSet").starts_with("UTF-16"),
            "the document is UTF-16"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "[window.ascii, window.utf8, window.utf16, window.labelled].join()"
            ),
            "1,1,1,233"
        );
        // The style sheet is UTF-8, so its selector matches the class name
        // of the UTF-16 document.
        assert_eq!(
            js::eval(
                &mut page,
                "getComputedStyle(document.getElementById('box')).width"
            ),
            "100px"
        );
    });
}

#[test]
fn a_utf16le_document_loads_ascii_scripts_and_utf8_style_sheets() {
    check(utf16le);
}

#[test]
fn a_utf16be_document_loads_ascii_scripts_and_utf8_style_sheets() {
    check(utf16be);
}
