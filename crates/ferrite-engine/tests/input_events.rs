//! User input as DOM events (UI Events §3–§5, Pointer Events, HTML §6.6
//! focus, HTML §6.4.1 activation): pointer events before the
//! compatibility mouse events, mouse boundary events, `mousedown`/`mouseup`/
//! `click`/`dblclick`/`auxclick`/`contextmenu`, `wheel`, keyboard events,
//! default actions that listeners cancel (link following, keyboard and
//! wheel scrolling, focus), and the script-facing focus API
//! (`focus()`, `blur()`, `document.activeElement`, `document.hasFocus()`)
//! and `HTMLElement.click()`.
//!
//! Input runs through a real tab thread (the engine's input handling is
//! only reachable through [`EngineCommand::Input`]); listeners report what
//! they saw through `document.title`, which the tab sends as
//! [`EngineEvent::TitleChanged`].

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod js;

mod common;

use std::sync::Arc;

use common::{FakeSink, Resp, Server, config, net};
use ferrite_engine::messages::{Modifiers, MouseButton};
use ferrite_engine::{EngineCommand, EngineEvent, InputEvent, TabHandle, TabId, spawn_tab};
use ferrite_gfx::Point;
use ferrite_script::BoaEngine;
use js::eval;

// ----------------------------------------------------------------------
// Tab helpers
// ----------------------------------------------------------------------

/// A scripted tab.
fn tab(sink: &Arc<FakeSink>) -> TabHandle {
    let mut cfg = config(net());
    cfg.script = Some(Arc::new(BoaEngine));
    spawn_tab(TabId(7), cfg, None, sink.clone()).unwrap()
}

fn send(t: &TabHandle, event: InputEvent) {
    assert!(t.send(EngineCommand::Input(event)));
}

fn move_to(t: &TabHandle, x: f32, y: f32) {
    send(
        t,
        InputEvent::MouseMove {
            position: Point::new(x, y),
            modifiers: Modifiers::default(),
        },
    );
}

fn press(t: &TabHandle, x: f32, y: f32, button: MouseButton, click_count: u32) {
    send(
        t,
        InputEvent::MouseDown {
            position: Point::new(x, y),
            button,
            modifiers: Modifiers::default(),
            click_count,
        },
    );
}

fn release(t: &TabHandle, x: f32, y: f32, button: MouseButton) {
    send(
        t,
        InputEvent::MouseUp {
            position: Point::new(x, y),
            button,
            modifiers: Modifiers::default(),
        },
    );
}

fn click(t: &TabHandle, x: f32, y: f32) {
    press(t, x, y, MouseButton::Left, 1);
    release(t, x, y, MouseButton::Left);
}

fn key(t: &TabHandle, key: &str, modifiers: Modifiers) {
    send(
        t,
        InputEvent::KeyDown {
            key: key.to_string(),
            modifiers,
            repeat: false,
        },
    );
    send(
        t,
        InputEvent::KeyUp {
            key: key.to_string(),
            modifiers,
        },
    );
}

/// Whether a frame was sent after the last commit.
fn painted_after_commit(events: &[EngineEvent]) -> bool {
    let commit = events
        .iter()
        .rposition(|e| matches!(e, EngineEvent::Committed { .. }));
    let frame = events
        .iter()
        .rposition(|e| matches!(e, EngineEvent::Frame(_)));
    matches!((commit, frame), (Some(c), Some(f)) if f > c)
}

/// Load `url` and wait until it has finished loading and been painted
/// (hit testing needs layout).
fn load(t: &TabHandle, sink: &FakeSink, url: &str) {
    sink.clear();
    assert!(t.send(EngineCommand::Navigate {
        input: url.to_string()
    }));
    sink.wait_finished();
    sink.wait_for("a frame of the new document", painted_after_commit);
}

/// Wait until the document's title (the listeners' log) is `expected`.
fn wait_title(sink: &FakeSink, expected: &str) -> Vec<EngineEvent> {
    sink.wait_for(&format!("the title {expected:?}"), |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == expected))
    })
}

fn scrolled(events: &[EngineEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, EngineEvent::ScrolledTo(_)))
}

/// Ahem 20px lines, no margins; `log(text)` appends to the title.
const HEAD: &str = "<!DOCTYPE html><style>body { margin: 0; font: 20px/20px Ahem }\
                    p, div { margin: 0 } .box { height: 100px }</style>\
                    <script>var log = [];\
                    function log1(text) { log.push(text); document.title = log.join(','); }\
                    function id(n) { return n.id || n.nodeName; }</script>";

fn site() -> Server {
    Server::start(|req| {
        let body = match req.path.as_str() {
            "/boundary" => {
                "<div id=a class=box>a</div><div id=b class=box>b</div>\
                 <div style='height: 2000px'></div>\
                 <script>['mouseover', 'mouseout', 'mouseenter', 'mouseleave', 'mousemove']\
                 .forEach(function (t) { window.addEventListener(t, function (e) {\
                   log1(e.type + ':' + id(e.target)); }, true); });\
                 document.getElementById('b').addEventListener('mousemove', function (e) {\
                   log1(e.clientX + '/' + e.clientY + '/' + e.screenY + '/' + e.buttons\
                     + '/' + e.isTrusted + '/' + (e.relatedTarget === null)); });</script>"
            }
            "/links" => {
                "<a id=one href=/one style='display: block; height: 100px'>one</a>\
                 <a id=two href=/two style='display: block; height: 100px'>two</a>\
                 <script>['mousedown', 'mouseup', 'click'].forEach(function (t) {\
                   window.addEventListener(t, function (e) {\
                     log1(e.type + ':' + id(e.target) + ':' + e.button + ':' + e.buttons\
                       + ':' + e.detail + ':' + e.cancelable); }, true); });\
                 document.getElementById('one').addEventListener('click', function (e) {\
                   e.preventDefault(); });</script>"
            }
            "/buttons" => {
                "<div id=a class=box>a</div>\
                 <script>['mousedown', 'mouseup', 'click', 'dblclick', 'auxclick',\
                   'contextmenu'].forEach(function (t) {\
                   window.addEventListener(t, function (e) {\
                     log1(e.type + ':' + e.button + ':' + e.buttons + ':' + e.detail\
                       + (t === 'click' || t === 'auxclick' || t === 'contextmenu'\
                          ? ':' + (e instanceof PointerEvent) : '')); }, true); });</script>"
            }
            "/wheel" => {
                "<div id=o style='height: 100px; overflow: auto'>\
                 <div id=s style='height: 1000px'>s</div></div>\
                 <script>window.addEventListener('wheel', function (e) {\
                   e.preventDefault(); log1('wheel:' + id(e.target) + ':' + e.deltaX + ':'\
                     + e.deltaY + ':' + e.deltaMode + ':' + e.cancelable + ':' + e.clientY);\
                 });</script>"
            }
            "/keys" => {
                "<div style='height: 3000px'>tall</div>\
                 <script>['keydown', 'keypress', 'keyup'].forEach(function (t) {\
                   window.addEventListener(t, function (e) {\
                     log1(e.type + ':' + e.key + ':' + e.code + ':' + e.shiftKey + ':'\
                       + id(e.target));\
                     if (e.key === 'ArrowDown' || e.key === 'q') e.preventDefault();\
                   }, true); });</script>"
            }
            "/focus" => {
                "<div id=f tabindex=0 class=box>f</div><div id=n class=box>n</div>\
                 <div id=c class=box>c</div>\
                 <script>['focus', 'blur', 'focusin', 'focusout'].forEach(function (t) {\
                   window.addEventListener(t, function (e) {\
                     log1(e.type + ':' + id(e.target) + ':' + id(document.activeElement)\
                       + ':' + (e.relatedTarget ? id(e.relatedTarget) : 'null')); }, true); });\
                 document.getElementById('c').addEventListener('mousedown', function (e) {\
                   e.preventDefault(); });\
                 window.addEventListener('mouseup', function (e) { log1('up'); });</script>"
            }
            "/pointer" => {
                "<div id=a class=box>a</div><div id=b class=box>b</div>\
                 <script>['pointerover', 'pointerenter', 'pointerout', 'pointerleave',\
                   'pointermove', 'pointerdown', 'pointerup', 'mouseover', 'mouseenter',\
                   'mouseout', 'mouseleave', 'mousemove', 'mousedown', 'mouseup', 'click']\
                 .forEach(function (t) { window.addEventListener(t, function (e) {\
                   var p = t.indexOf('pointer') === 0 && e instanceof PointerEvent\
                     ? '/' + [e.pointerId, e.pointerType, e.isPrimary, e.width, e.height,\
                              e.pressure, e.button, e.buttons, e.isTrusted].join('/')\
                     : '';\
                   log1(e.type + ':' + id(e.target) + p); }, true); });\
                 document.getElementById('b').addEventListener('pointerdown', function (e) {\
                   e.preventDefault(); });</script>"
            }
            "/fixed" => {
                "<div id=h style='position: fixed; top: 0; left: 0; width: 200px; height: 50px;\
                   cursor: pointer'>h</div>\
                 <div id=s style='height: 3000px'>s</div>\
                 <script>['mousemove', 'mousedown', 'click'].forEach(function (t) {\
                   window.addEventListener(t, function (e) {\
                     log1(e.type + ':' + id(e.target) + ':' + e.clientY); }, true); });</script>"
            }
            "/one" | "/two" => "<title>Target</title>",
            _ => return Resp::not_found(),
        };
        Resp::html(&format!("{HEAD}{body}"))
    })
}

// ----------------------------------------------------------------------
// Mouse
// ----------------------------------------------------------------------

#[test]
fn pointer_movement_fires_boundary_events_in_order() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/boundary"));
    move_to(&t, 10.0, 10.0);
    move_to(&t, 30.0, 150.0);
    // UI Events §5.3.3: over, enter (outermost first), move; then out and
    // leave at the old target before over and enter at the new one.
    wait_title(
        &sink,
        "mouseover:a,mouseenter:HTML,mouseenter:BODY,mouseenter:a,mousemove:a,\
         mouseout:a,mouseleave:a,mouseover:b,mouseenter:b,mousemove:b,\
         30/150/150/0/true/true",
    );
    // Leaving the page: out and leave from the innermost outward.
    send(&t, InputEvent::MouseLeave);
    wait_title(
        &sink,
        "mouseover:a,mouseenter:HTML,mouseenter:BODY,mouseenter:a,mousemove:a,\
         mouseout:a,mouseleave:a,mouseover:b,mouseenter:b,mousemove:b,\
         30/150/150/0/true/true,mouseout:b,mouseleave:b,mouseleave:BODY,mouseleave:HTML",
    );
}

#[test]
fn client_coordinates_are_relative_to_the_viewport() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/boundary"));
    // The UI scrolled the root by 50px: the page point (30, 150) is at
    // (30, 100) in the viewport.
    assert!(t.send(EngineCommand::ScrollTo(Point::new(0.0, 50.0))));
    move_to(&t, 30.0, 150.0);
    let events = wait_title(
        &sink,
        "mouseover:b,mouseenter:HTML,mouseenter:BODY,mouseenter:b,mousemove:b,\
         30/100/100/0/true/true",
    );
    assert!(!events.is_empty());
}

#[test]
fn mouse_input_reaches_fixed_boxes_of_a_scrolled_page() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/fixed"));
    // The UI scrolled the root by 1000px: the fixed header is at the top of
    // the viewport, that is at the page point (30, 1010).
    assert!(t.send(EngineCommand::ScrollTo(Point::new(0.0, 1000.0))));
    move_to(&t, 30.0, 1010.0);
    sink.wait_for("the pointer cursor over the fixed box", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::CursorChanged(c) if *c == ferrite_engine::messages::CursorKind::Pointer))
    });
    click(&t, 30.0, 1010.0);
    wait_title(&sink, "mousemove:h:10,mousedown:h:10,click:h:10");
    // Below the box the page is hit.
    click(&t, 30.0, 1100.0);
    wait_title(
        &sink,
        "mousemove:h:10,mousedown:h:10,click:h:10,mousedown:s:100,click:s:100",
    );
}

#[test]
fn canceled_clicks_do_not_follow_links() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/links"));
    // `one` cancels its click: no navigation.
    click(&t, 10.0, 10.0);
    wait_title(
        &sink,
        "mousedown:one:0:1:1:true,mouseup:one:0:0:1:true,click:one:0:0:1:true",
    );
    // `two` does not: activation follows the link.
    click(&t, 10.0, 110.0);
    sink.wait_for("the navigation to /two", |events| {
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::Committed { url, .. } if url.ends_with("/two")))
    });
    sink.wait_finished();
    assert_eq!(
        sink.committed_urls(),
        vec![server.url("/links"), server.url("/two")]
    );
    assert_eq!(server.count("/one"), 0);
}

#[test]
fn double_auxiliary_and_secondary_clicks() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/buttons"));
    // A double click: the second press has click count 2.
    click(&t, 10.0, 10.0);
    press(&t, 10.0, 10.0, MouseButton::Left, 2);
    release(&t, 10.0, 10.0, MouseButton::Left);
    let double = "mousedown:0:1:1,mouseup:0:0:1,click:0:0:1:true,\
                  mousedown:0:1:2,mouseup:0:0:2,click:0:0:2:true,dblclick:0:0:2";
    wait_title(&sink, double);
    // The middle button: `auxclick`, not `click`.
    press(&t, 10.0, 10.0, MouseButton::Middle, 1);
    release(&t, 10.0, 10.0, MouseButton::Middle);
    let middle = format!("{double},mousedown:1:4:1,mouseup:1:0:1,auxclick:1:0:1:true");
    wait_title(&sink, &middle);
    // The secondary button: `contextmenu` (after `mousedown`, or after
    // `mouseup` on Windows) and `auxclick`.
    press(&t, 10.0, 10.0, MouseButton::Right, 1);
    release(&t, 10.0, 10.0, MouseButton::Right);
    let secondary = if cfg!(target_os = "windows") {
        "mousedown:2:2:1,mouseup:2:0:1,auxclick:2:0:1:true,contextmenu:2:0:0:true"
    } else {
        "mousedown:2:2:1,contextmenu:2:2:0:true,mouseup:2:0:1,auxclick:2:0:1:true"
    };
    wait_title(&sink, &format!("{middle},{secondary}"));
    // Buttons held together accumulate in `buttons`.
    press(&t, 10.0, 10.0, MouseButton::Left, 1);
    press(&t, 10.0, 10.0, MouseButton::Middle, 1);
    release(&t, 10.0, 10.0, MouseButton::Middle);
    release(&t, 10.0, 10.0, MouseButton::Left);
    wait_title(
        &sink,
        &format!(
            "{middle},{secondary},mousedown:0:1:1,mousedown:1:5:1,mouseup:1:1:1,\
             auxclick:1:1:1:true,mouseup:0:0:1,click:0:0:1:true"
        ),
    );
}

#[test]
fn mouse_input_fires_pointer_events_before_mouse_events() {
    // Pointer Events §4.1.3 and §11.2: a user agent exposing PointerEvent
    // fires the mouse's pointer events before the compatibility mouse
    // events (pointerId 1, pointerType "mouse", primary, 1×1, pressure 0.5
    // while a button is down, button -1 when no button changed).
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/pointer"));
    move_to(&t, 10.0, 10.0);
    click(&t, 10.0, 10.0);
    let first = "pointerover:a/1/mouse/true/1/1/0/-1/0/true,\
                 pointerenter:HTML/1/mouse/true/1/1/0/-1/0/true,\
                 pointerenter:BODY/1/mouse/true/1/1/0/-1/0/true,\
                 pointerenter:a/1/mouse/true/1/1/0/-1/0/true,\
                 mouseover:a,mouseenter:HTML,mouseenter:BODY,mouseenter:a,\
                 pointermove:a/1/mouse/true/1/1/0/-1/0/true,mousemove:a,\
                 pointerdown:a/1/mouse/true/1/1/0.5/0/1/true,mousedown:a,\
                 pointerup:a/1/mouse/true/1/1/0/0/0/true,mouseup:a,click:a";
    wait_title(&sink, first);
    // Moving to `b`: the pointer's boundary events, then the mouse's.
    move_to(&t, 10.0, 150.0);
    let second = format!(
        "{first},pointerout:a/1/mouse/true/1/1/0/-1/0/true,\
         pointerleave:a/1/mouse/true/1/1/0/-1/0/true,\
         pointerover:b/1/mouse/true/1/1/0/-1/0/true,\
         pointerenter:b/1/mouse/true/1/1/0/-1/0/true,\
         mouseout:a,mouseleave:a,mouseover:b,mouseenter:b,\
         pointermove:b/1/mouse/true/1/1/0/-1/0/true,mousemove:b"
    );
    wait_title(&sink, &second);
}

#[test]
fn a_canceled_pointerdown_prevents_compatibility_mouse_events() {
    // Pointer Events §11.2 "PREVENT MOUSE EVENT flag": after `b` cancels
    // pointerdown, mousedown, mousemove and mouseup are not fired until
    // the button is released; boundary events and click still are.
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/pointer"));
    move_to(&t, 10.0, 150.0);
    let entered = "pointerover:b/1/mouse/true/1/1/0/-1/0/true,\
                   pointerenter:HTML/1/mouse/true/1/1/0/-1/0/true,\
                   pointerenter:BODY/1/mouse/true/1/1/0/-1/0/true,\
                   pointerenter:b/1/mouse/true/1/1/0/-1/0/true,\
                   mouseover:b,mouseenter:HTML,mouseenter:BODY,mouseenter:b,\
                   pointermove:b/1/mouse/true/1/1/0/-1/0/true,mousemove:b";
    wait_title(&sink, entered);
    press(&t, 10.0, 150.0, MouseButton::Left, 1);
    move_to(&t, 20.0, 150.0);
    release(&t, 20.0, 150.0, MouseButton::Left);
    let pressed = format!(
        "{entered},pointerdown:b/1/mouse/true/1/1/0.5/0/1/true,\
         pointermove:b/1/mouse/true/1/1/0.5/-1/1/true,\
         pointerup:b/1/mouse/true/1/1/0/0/0/true,click:b"
    );
    wait_title(&sink, &pressed);
    // Released: mouse events again.
    move_to(&t, 30.0, 150.0);
    wait_title(
        &sink,
        &format!("{pressed},pointermove:b/1/mouse/true/1/1/0/-1/0/true,mousemove:b"),
    );
}

#[test]
fn wheel_events_are_cancelable() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/wheel"));
    sink.clear();
    send(
        &t,
        InputEvent::Wheel {
            position: Point::new(10.0, 50.0),
            delta: Point::new(0.0, 30.0),
            modifiers: Modifiers::default(),
        },
    );
    // The listener canceled it, so the container is not scrolled (the
    // offsets are engine-internal; the event's fields are checked here).
    wait_title(&sink, "wheel:s:0:30:0:true:50");
}

// ----------------------------------------------------------------------
// Keyboard
// ----------------------------------------------------------------------

#[test]
fn keys_fire_keydown_keypress_and_keyup() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/keys"));
    key(&t, "a", Modifiers::default());
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    key(&t, "A", shift);
    // Not printable: no keypress. Canceled keydown: no keypress either.
    key(&t, "Escape", Modifiers::default());
    key(&t, "q", Modifiers::default());
    wait_title(
        &sink,
        "keydown:a:KeyA:false:BODY,keypress:a:KeyA:false:BODY,keyup:a:KeyA:false:BODY,\
         keydown:A:KeyA:true:BODY,keypress:A:KeyA:true:BODY,keyup:A:KeyA:true:BODY,\
         keydown:Escape:Escape:false:BODY,keyup:Escape:Escape:false:BODY,\
         keydown:q:KeyQ:false:BODY,keyup:q:KeyQ:false:BODY",
    );
}

#[test]
fn canceled_keydown_suppresses_keyboard_scrolling() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/keys"));
    sink.clear();
    key(&t, "ArrowDown", Modifiers::default());
    let events = wait_title(
        &sink,
        "keydown:ArrowDown:ArrowDown:false:BODY,keyup:ArrowDown:ArrowDown:false:BODY",
    );
    assert!(!scrolled(&events), "a canceled keydown scrolled");
    // Not canceled: the default action scrolls the root.
    key(&t, "PageDown", Modifiers::default());
    sink.wait_for("keyboard scrolling", scrolled);
}

// ----------------------------------------------------------------------
// Focus
// ----------------------------------------------------------------------

#[test]
fn pressing_focuses_the_focusable_area_unless_canceled() {
    let server = site();
    let sink = FakeSink::new();
    let t = tab(&sink);
    load(&t, &sink, &server.url("/focus"));
    // A focusable element: focus, then focusin.
    click(&t, 10.0, 10.0);
    let first = "focus:f:f:null,focusin:f:f:null,up";
    wait_title(&sink, first);
    // A canceled mousedown keeps the focus where it was.
    click(&t, 10.0, 250.0);
    let second = format!("{first},up");
    wait_title(&sink, &second);
    // Pressing something not focusable focuses the viewport: blur, then
    // focusout, with the body as the active element.
    click(&t, 10.0, 150.0);
    wait_title(
        &sink,
        &format!("{second},blur:f:BODY:null,focusout:f:BODY:null,up"),
    );
}

// ----------------------------------------------------------------------
// The focus API and click() (no input involved)
// ----------------------------------------------------------------------

const FOCUS_PAGE: &str = "<!DOCTYPE html><button id=b>b</button><input id=i>\
                          <div id=n>n</div><div id=t tabindex=-1>t</div>\
                          <button id=d disabled>d</button>\
                          <fieldset disabled><legend><button id=l>l</button></legend>\
                          <button id=x>x</button></fieldset>\
                          <a id=a href='#here'>a</a><a id=nohref>n</a>\
                          <script>var log = [];\
                          ['focus', 'blur', 'focusin', 'focusout'].forEach(function (t) {\
                            window.addEventListener(t, function (e) {\
                              log.push(e.type + ':' + e.target.id + ':'\
                                + (e.relatedTarget ? e.relatedTarget.id : 'null') + ':'\
                                + e.bubbles); }, true); });</script>";

#[test]
fn focus_and_blur_move_the_focused_element() {
    js::on_tab_thread(|| {
        let mut page = js::page(FOCUS_PAGE);
        assert_eq!(
            eval(
                &mut page,
                "[document.activeElement === document.body, document.hasFocus()].join()"
            ),
            "true,true"
        );
        assert_eq!(
            eval(
                &mut page,
                "var b = document.getElementById('b'), i = document.getElementById('i');\
                 b.focus(); i.focus(); \
                 [document.activeElement.id, log.join(' ')].join('|')"
            ),
            "i|focus:b:null:false focusin:b:null:true blur:b:i:false focusout:b:i:true \
             focus:i:b:false focusin:i:b:true"
        );
        // Not focusable: no change. Focusable with tabindex=-1: focused.
        assert_eq!(
            eval(
                &mut page,
                "log = []; document.getElementById('n').focus();\
                 document.getElementById('d').focus(); document.getElementById('x').focus();\
                 document.getElementById('nohref').focus();\
                 var a = document.activeElement.id;\
                 document.getElementById('t').focus(); a + '|' + document.activeElement.id"
            ),
            "i|t"
        );
        // A button in the disabled fieldset's first legend is not disabled.
        assert_eq!(
            eval(
                &mut page,
                "document.getElementById('l').focus(); document.activeElement.id"
            ),
            "l"
        );
        // blur() of something not focused does nothing; of the focused
        // element, focuses the viewport.
        assert_eq!(
            eval(
                &mut page,
                "log = []; document.getElementById('a').blur();\
                 var before = document.activeElement.id;\
                 document.getElementById('l').blur();\
                 [before, document.activeElement === document.body, log.join(' ')].join('|')"
            ),
            "l|true|blur:l:null:false focusout:l:null:true"
        );
        // A removed focused element loses focus (the focus fixup rule).
        assert_eq!(
            eval(
                &mut page,
                "var b = document.getElementById('b'); b.focus(); b.remove();\
                 document.activeElement === document.body"
            ),
            "true"
        );
        assert!(js::errors(&page).is_empty(), "{:?}", js::errors(&page));
    });
}

#[test]
fn focus_listeners_can_redirect_focus() {
    js::on_tab_thread(|| {
        let mut page = js::page(FOCUS_PAGE);
        // A blur listener that focuses something else wins: the original
        // focus change is abandoned.
        assert_eq!(
            eval(
                &mut page,
                "var b = document.getElementById('b'), i = document.getElementById('i'),\
                     t = document.getElementById('t');\
                 b.focus();\
                 b.addEventListener('blur', function () { t.focus(); }, { once: true });\
                 i.focus(); document.activeElement.id"
            ),
            "t"
        );
        // focus() during focus() is bounded and does not recurse forever.
        assert_eq!(
            eval(
                &mut page,
                "var n = 0;\
                 function bounce(e) { n++; (e.target === b ? i : b).focus(); }\
                 b.addEventListener('focus', bounce); i.addEventListener('focus', bounce);\
                 b.focus();\
                 b.removeEventListener('focus', bounce); i.removeEventListener('focus', bounce);\
                 n > 0 && n < 100"
            ),
            "true"
        );
    });
}

#[test]
fn click_fires_an_untrusted_click_once() {
    js::on_tab_thread(|| {
        let mut page = js::page(FOCUS_PAGE);
        assert_eq!(
            eval(
                &mut page,
                "var b = document.getElementById('b'), seen = [];\
                 b.addEventListener('click', function (e) {\
                   seen.push([e.isTrusted, e.bubbles, e.cancelable, e.composed,\
                     e instanceof PointerEvent, e.button, e.detail].join());\
                   b.click(); });\
                 document.addEventListener('click', function () { seen.push('doc'); });\
                 b.click(); seen.join('|')"
            ),
            "false,true,true,true,true,0,0|doc"
        );
        // Disabled form controls do not fire click.
        assert_eq!(
            eval(
                &mut page,
                "var n = 0; ['d', 'x', 'l'].forEach(function (id) {\
                   var e = document.getElementById(id);\
                   e.addEventListener('click', function () { n++; });\
                   e.click(); }); n"
            ),
            "1"
        );
        // Any HTML element can be clicked; it does not focus it.
        assert_eq!(
            eval(
                &mut page,
                "var hit = false, n = document.getElementById('n');\
                 n.addEventListener('click', function () { hit = true; });\
                 n.click(); hit + ':' + (document.activeElement === document.body)"
            ),
            "true:true"
        );
        // Brand checks.
        assert_eq!(
            eval(
                &mut page,
                "try { HTMLElement.prototype.click.call(document); 'no' }\
                 catch (e) { e instanceof TypeError }"
            ),
            "true"
        );
    });
}
