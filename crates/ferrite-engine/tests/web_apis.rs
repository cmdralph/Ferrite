//! Web APIs working together, the way a single-page application uses them:
//! `fetch()` fills the document, `pushState()` and `popstate` switch
//! views, `localStorage` remembers, a `MutationObserver` watches, and
//! `element.style`, `getComputedStyle()` and geometry agree with layout.
//! The details of each API are in its own test file.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod js;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Resp, Server};
use ferrite_engine::HeadlessPage;
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_script::BoaEngine;

const APP: &str = "<!doctype html><title>app</title>\
<style>body{margin:0} .row{height:20px} .row.on{height:30px}</style>\
<div id=app></div>\
<script>\
var log = [];\
new MutationObserver(function (rs) {\
  log.push('observed:' + rs.map(function (r) { return r.type === 'attributes' ? r.attributeName : r.addedNodes.length; }).join('+'));\
}).observe(app, { childList: true, attributes: true, subtree: true });\
function render(view, rows) {\
  app.innerHTML = rows.map(function (r) { return '<div class=row>' + r + '</div>'; }).join('');\
  document.title = view;\
  log.push('render:' + view + ':' + app.getBoundingClientRect().height);\
}\
function go(view, push) {\
  return fetch('/api/' + view).then(function (r) {\
    if (!r.ok) throw new Error('HTTP ' + r.status);\
    return r.json();\
  }).then(function (data) {\
    if (push) history.pushState({ view: view, rows: data.rows }, '', '/' + view);\
    localStorage.setItem('last', JSON.stringify({ view: view }));\
    render(view, data.rows);\
  });\
}\
addEventListener('popstate', function (e) {\
  if (e.state) render(e.state.view, e.state.rows);\
});\
</script>";

fn app_server() -> Server {
    Server::start(|req| match req.path.as_str() {
        "/" => Resp::html(APP),
        "/api/list" => Resp::new(200, "application/json", r#"{"rows":["a","b","c"]}"#),
        "/api/detail" => Resp::new(200, "application/json", r#"{"rows":["d"]}"#),
        _ => Resp::not_found(),
    })
}

fn open(server: &Server) -> HeadlessPage {
    let mut page = HeadlessPage::new(
        Arc::new(AhemFont),
        Some(common::net()),
        Size::new(800.0, 600.0),
    );
    page.set_script_engine(Some(Arc::new(BoaEngine)));
    page.load_url(&server.url("/")).unwrap();
    page
}

/// Keep the page's loop going until `condition` is true.
fn wait_for(page: &mut HeadlessPage, condition: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while js::eval(page, &format!("String(!!({condition}))")) != "true" {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {condition}; log: {}; console: {:?}",
            js::eval(page, "log.join('|')"),
            js::errors(page)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_single_page_app_renders_navigates_and_goes_back() {
    js::on_tab_thread(|| {
        let server = app_server();
        let mut page = open(&server);
        js::run_clean(&mut page, "go('list', true)");
        wait_for(&mut page, "document.title === 'list'");
        js::run_clean(&mut page, "go('detail', true)");
        wait_for(&mut page, "document.title === 'detail'");
        assert_eq!(
            js::eval(
                &mut page,
                "[location.pathname, history.length, history.state.view, app.children.length].join()"
            ),
            "/detail,3,detail,1"
        );
        // Back: the entry's state renders the first view without a fetch.
        js::run_clean(&mut page, "history.back()");
        wait_for(&mut page, "document.title === 'list'");
        assert_eq!(
            js::eval(
                &mut page,
                "[location.pathname, history.state.rows.join('+'), app.textContent, localStorage.last].join()"
            ),
            r#"/list,a+b+c,abc,{"view":"detail"}"#
        );
        assert_eq!(
            js::eval(&mut page, "log.join('|')"),
            "render:list:60|observed:3|render:detail:20|observed:1|render:list:60|observed:3",
            "geometry is right inside each task and observers run after it"
        );
        assert_eq!(server.count("/"), 1, "the document was loaded once");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn style_writes_are_observed_and_laid_out() {
    js::on_tab_thread(|| {
        let server = app_server();
        let mut page = open(&server);
        js::run_clean(
            &mut page,
            "render('x', ['1', '2']); var row = app.firstChild, seen = [];\
             new MutationObserver(function (rs) {\
               rs.forEach(function (r) { seen.push(r.attributeName + ':' + r.oldValue); });\
             }).observe(row, { attributes: true, attributeOldValue: true });",
        );
        assert_eq!(
            js::eval(
                &mut page,
                "row.style.height = '50px'; row.style.height = '50px';\
                 row.style.setProperty('--x', '1');\
                 [getComputedStyle(row).height, app.getBoundingClientRect().height,\
                  app.lastChild.getBoundingClientRect().top].join()"
            ),
            "50px,70,50"
        );
        // One record per write that changed the attribute.
        assert_eq!(
            js::eval(&mut page, "seen.join('|')"),
            "style:null|style:height: 50px;"
        );
        assert_eq!(
            js::eval(
                &mut page,
                "row.removeAttribute('style'); row.classList.add('on');\
                 [row.style.height, getComputedStyle(row).height, app.scrollHeight].join()"
            ),
            ",30px,50"
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn fetched_bodies_and_stored_values_move_between_apis() {
    js::on_tab_thread(|| {
        let server = app_server();
        let mut page = open(&server);
        js::run_clean(
            &mut page,
            "var out = '';\
             fetch('/api/list').then(function (r) { return r.blob(); }).then(function (blob) {\
               var form = new FormData(); form.append('f', blob, 'list.json');\
               return new Response(form).formData();\
             }).then(function (form) {\
               var file = form.get('f');\
               return file.arrayBuffer().then(function (b) {\
                 history.replaceState({ name: file.name, bytes: b }, '');\
                 return new Response(history.state.bytes).json();\
               });\
             }).then(function (j) { out = history.state.name + ':' + j.rows.join('+'); },\
                     function (e) { out = String(e); });",
        );
        wait_for(&mut page, "out");
        assert_eq!(js::eval(&mut page, "out"), "list.json:a+b+c");
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}
