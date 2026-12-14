//! End-to-end interaction tests: a [`BrowserWindow`] on GPUI's test
//! platform driving the **real engine** (`ferrite_engine::spawn_tab`, one
//! engine thread per tab, `ferrite-net` for `file:` URLs) with simulated
//! keystrokes, typed text, mouse moves, clicks and wheel events.
//!
//! Layout uses the Ahem test font (1em per glyph), so positions in the test
//! pages are exact. The window paints with a no-op GPUI text system: these
//! tests check behaviour (navigation, history, hit testing, scrolling,
//! zoom, tabs), not pixels (`ferrite --compare-backends` and
//! `tests/chrome_capture.rs` cover rendering).
//!
//! The engine runs on its own threads, so each step polls the GPUI test
//! executor until the expected engine events have been applied (with a
//! timeout), instead of `run_until_parked` alone.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_engine::messages::CursorKind;
use ferrite_engine::{EngineConfig, SecurityState, WebStorage};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{CompatLog, Size};
use ferrite_net::{NetConfig, NetService, Url};
use gpui::{
    Entity, Modifiers, MouseButton, NavigationDirection, NoopTextSystem, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext, point, px, size,
};

use super::{BrowserWindow, BrowserWindowOptions};
use crate::engine_bridge::RealEngine;
use crate::tab_model::PageState;

/// The platform's primary shortcut modifier.
const P: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};
const BACK: &str = if cfg!(target_os = "macos") {
    "cmd-["
} else {
    "alt-left"
};
const FORWARD: &str = if cfg!(target_os = "macos") {
    "cmd-]"
} else {
    "alt-right"
};

/// Generous: debug builds, a loaded machine.
const TIMEOUT: Duration = Duration::from_secs(30);

/// A temporary directory with the test pages, removed on drop.
struct Pages {
    dir: PathBuf,
}

impl Pages {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ferrite-ui-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the test page directory");
        // `one.html`: a 200x100 link at the top, a 3000px spacer, and a
        // second link at y = 3100 (only reachable by scrolling).
        let style = "<style>body { margin: 0; font: 20px Ahem; } \
             a { display: block; width: 200px; height: 100px; background: #00f; } \
             .tall { height: 3000px; }</style>";
        write(
            &dir,
            "one.html",
            &format!(
                "<!doctype html><title>One</title>{style}\
                 <a href=\"two.html\">next</a><div class=tall></div>\
                 <a href=\"three.html\">far</a>"
            ),
        );
        write(
            &dir,
            "two.html",
            &format!("<!doctype html><title>Two</title>{style}<p>second page"),
        );
        write(
            &dir,
            "three.html",
            &format!("<!doctype html><title>Three</title>{style}<div class=tall></div>"),
        );
        Self { dir }
    }

    fn url(&self, file: &str) -> String {
        Url::from_file_path(self.dir.join(file))
            .map(String::from)
            .expect("an absolute path is a file URL")
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write(dir: &Path, name: &str, html: &str) {
    std::fs::write(dir.join(name), html).expect("write a test page");
}

fn open(cx: &mut TestAppContext) -> (Entity<BrowserWindow>, &mut VisualTestContext) {
    cx.update(crate::init);
    let net = NetService::new(NetConfig::default()).expect("start the network service");
    let config = EngineConfig {
        net,
        text: Arc::new(AhemFont),
        search_url: "https://search.invalid/?q=%s".to_owned(),
        viewport: Size::new(1000.0, 600.0),
        device_pixel_ratio: 1.0,
        compat: CompatLog::new(),
        script: None,
        storage: WebStorage::in_memory(),
    };
    let text = Arc::new(GpuiTextSystem::new(Arc::new(NoopTextSystem::new())));
    let (view, cx) = cx.add_window_view(|window, cx| {
        BrowserWindow::new(
            BrowserWindowOptions {
                text_system: text,
                engine: std::rc::Rc::new(RealEngine::new(config)),
                // One blank tab, address bar focused.
                urls: Vec::new(),
                size: size(px(1000.), px(700.)),
                compat: None,
            },
            window,
            cx,
        )
    });
    cx.run_until_parked();
    (view, cx)
}

/// Poll the GPUI executor (engine events arrive from other threads) until
/// `done` holds.
fn wait_for(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn page(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext) -> PageState {
    cx.update(|_, app| view.read(app).active_page().cloned())
        .expect("an active tab")
}

/// Wait until the active tab shows the finished page titled `title`.
fn wait_for_page(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext, title: &str) {
    wait_for(cx, &format!("the page titled {title:?}"), |cx| {
        let p = page(view, cx);
        p.title == title && !p.loading && p.frame_after_load
    });
}

fn bar_text(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext) -> String {
    cx.update(|_, app| view.read(app).address_bar().read(app).text().to_owned())
}

fn content_origin(
    view: &Entity<BrowserWindow>,
    cx: &mut VisualTestContext,
) -> gpui::Point<gpui::Pixels> {
    cx.update(|_, app| view.read(app).content_bounds.get().map(|b| b.origin))
        .expect("the content area was laid out")
}

fn scroll_y(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext) -> f32 {
    cx.update(|_, app| {
        view.read(app)
            .tabs
            .active()
            .map_or(0.0, |t| t.surface.borrow().scroll_position().y)
    })
}

#[test]
fn typing_clicking_hovering_history_scrolling_zoom_and_tabs_with_the_real_engine() {
    let pages = Pages::new("interaction");
    let mut cx = TestAppContext::single();
    let (view, cx) = open(&mut cx);
    let one = pages.url("one.html");
    let two = pages.url("two.html");
    let three = pages.url("three.html");

    // 1. Type a URL into the (focused) address bar and press Enter.
    cx.simulate_input(&one);
    cx.simulate_keystrokes("enter");
    wait_for_page(&view, cx, "One");
    let p = page(&view, cx);
    assert_eq!(p.url, one);
    assert_eq!(p.security, Some(SecurityState::Local));
    assert_eq!(bar_text(&view, cx), one);
    let indicator = cx.update(|_, app| view.read(app).address_bar().read(app).security().cloned());
    assert_eq!(indicator, Some(SecurityState::Local));
    // Loaded: no progress bar.
    assert_eq!(cx.debug_bounds("load-progress"), None);
    assert_eq!(cx.window_title().as_deref(), Some("One"));
    let list = p.display_list.expect("a frame");
    assert_eq!(list.canvas_size.height, 3200.0);

    // 2. Hovering the link shows its URL and the pointer cursor.
    let origin = content_origin(&view, cx);
    let on_link = point(origin.x + px(50.), origin.y + px(50.));
    cx.simulate_mouse_move(on_link, None, Modifiers::default());
    wait_for(cx, "the hovered link", |cx| {
        let p = page(&view, cx);
        p.hovered_link.as_deref() == Some(two.as_str()) && p.cursor == CursorKind::Pointer
    });
    // Off the link: the arrow again.
    cx.simulate_mouse_move(
        point(origin.x + px(500.), origin.y + px(50.)),
        None,
        Modifiers::default(),
    );
    wait_for(cx, "the link to be unhovered", |cx| {
        let p = page(&view, cx);
        p.hovered_link.is_none() && p.cursor == CursorKind::Default
    });

    // 3. Clicking the link navigates.
    cx.simulate_click(on_link, Modifiers::default());
    wait_for_page(&view, cx, "Two");
    assert_eq!(page(&view, cx).url, two);
    assert_eq!(bar_text(&view, cx), two);
    assert!(page(&view, cx).can_go_back);

    // 4. Back and forward (keyboard shortcuts).
    cx.simulate_keystrokes(BACK);
    wait_for_page(&view, cx, "One");
    assert!(page(&view, cx).can_go_forward);
    cx.simulate_keystrokes(FORWARD);
    wait_for_page(&view, cx, "Two");
    cx.simulate_keystrokes(BACK);
    wait_for_page(&view, cx, "One");

    // 5. Wheel scrolling moves the root scroller (UI-side) and the engine
    // follows: a click on the far link, 3100px down, lands on it. (Before
    // input was sent in page coordinates this click hit the spacer.)
    let viewport_h = cx.update(|_, app| {
        view.read(app)
            .content_bounds
            .get()
            .map_or(0.0, |b| f32::from(b.size.height))
    });
    cx.simulate_mouse_move(on_link, None, Modifiers::default());
    wait_for(cx, "the link to be hovered", |cx| {
        page(&view, cx).hovered_link.as_deref() == Some(two.as_str())
    });
    cx.simulate_event(ScrollEvent {
        position: on_link,
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let max = 3200.0 - viewport_h;
    assert_eq!(scroll_y(&view, cx), max);
    // The link scrolled away from under the resting pointer: hover follows
    // the content without a mouse move.
    wait_for(cx, "the hover to follow the scrolled content", |cx| {
        let p = page(&view, cx);
        p.hovered_link.is_none() && p.cursor == CursorKind::Default
    });
    let far_y = 3100.0 - max + 50.0;
    let on_far = point(origin.x + px(50.), origin.y + px(far_y));
    cx.simulate_mouse_move(on_far, None, Modifiers::default());
    wait_for(cx, "the far link to be hovered", |cx| {
        page(&view, cx).hovered_link.as_deref() == Some(three.as_str())
    });
    cx.simulate_click(on_far, Modifiers::default());
    wait_for_page(&view, cx, "Three");

    // 6. Keyboard scrolling (the page has focus after a click).
    assert_eq!(scroll_y(&view, cx), 0.0);
    cx.simulate_keystrokes("space");
    let after_space = scroll_y(&view, cx);
    assert!(after_space > 0.0, "space did not scroll");
    cx.simulate_keystrokes("end");
    assert_eq!(scroll_y(&view, cx), 3000.0 - viewport_h);
    cx.simulate_keystrokes("home");
    assert_eq!(scroll_y(&view, cx), 0.0);
    cx.simulate_keystrokes("down");
    assert_eq!(scroll_y(&view, cx), 40.0);

    // 7. Zoom: the engine lays the page out for the zoomed viewport (a
    // narrower canvas in CSS px).
    let width_before = page(&view, cx)
        .display_list
        .map_or(0.0, |l| l.canvas_size.width);
    cx.simulate_keystrokes(&format!("{P}-= {P}-= {P}-= {P}-= {P}-="));
    wait_for(cx, "a frame laid out at 200% zoom", |cx| {
        page(&view, cx)
            .display_list
            .is_some_and(|l| (l.canvas_size.width - width_before / 2.0).abs() < 1.0)
    });
    cx.simulate_keystrokes(&format!("{P}-0"));
    wait_for(cx, "a frame laid out at 100% zoom", |cx| {
        page(&view, cx)
            .display_list
            .is_some_and(|l| (l.canvas_size.width - width_before).abs() < 1.0)
    });

    // 8. New tab: blank, active, address bar focused; navigate it; close it.
    cx.simulate_keystrokes(&format!("{P}-t"));
    assert_eq!(cx.update(|_, app| view.read(app).tab_count()), 2);
    assert_eq!(bar_text(&view, cx), "");
    cx.simulate_input(&two);
    cx.simulate_keystrokes("enter");
    wait_for_page(&view, cx, "Two");
    cx.simulate_keystrokes(&format!("{P}-w"));
    assert_eq!(cx.update(|_, app| view.read(app).tab_count()), 1);
    wait_for(cx, "the first tab to be shown again", |cx| {
        page(&view, cx).title == "Three"
    });
    assert_eq!(bar_text(&view, cx), three);
}

/// A click of the mouse's Back or Forward button over the page is one step,
/// also between entries of one document (the traversal is then over before
/// the button comes up).
#[test]
fn the_mouses_back_and_forward_buttons_move_one_entry() {
    let pages = Pages::new("mouse-buttons");
    let mut cx = TestAppContext::single();
    let (view, cx) = open(&mut cx);
    let one = pages.url("one.html");
    for url in [one.clone(), format!("{one}#a"), format!("{one}#b")] {
        cx.simulate_keystrokes(&format!("{P}-l"));
        cx.simulate_input(&url);
        cx.simulate_keystrokes("enter");
        wait_for(cx, &url, |cx| {
            let p = page(&view, cx);
            p.url == url && !p.loading
        });
    }
    let origin = content_origin(&view, cx);
    let at = point(origin.x + px(500.), origin.y + px(300.));
    let click = |cx: &mut VisualTestContext, direction| {
        let button = MouseButton::Navigate(direction);
        cx.simulate_mouse_down(at, button, Modifiers::default());
        // The press is over: the window has its effect.
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        cx.simulate_mouse_up(at, button, Modifiers::default());
    };
    let at_entry = |cx: &mut VisualTestContext, hash: &str, back: bool, forward: bool| {
        let url = format!("{one}{hash}");
        wait_for(cx, &format!("{url} {back} {forward}"), |cx| {
            let p = page(&view, cx);
            p.url == url && p.can_go_back == back && p.can_go_forward == forward
        });
    };
    at_entry(cx, "#b", true, false);
    // One step back, undone by one step forward.
    click(cx, NavigationDirection::Back);
    at_entry(cx, "#a", true, true);
    cx.simulate_keystrokes(FORWARD);
    at_entry(cx, "#b", true, false);
    // Two steps back, then one forward with the mouse.
    cx.simulate_keystrokes(BACK);
    at_entry(cx, "#a", true, true);
    cx.simulate_keystrokes(BACK);
    at_entry(cx, "", false, true);
    click(cx, NavigationDirection::Forward);
    at_entry(cx, "#a", true, true);
    cx.simulate_keystrokes(BACK);
    at_entry(cx, "", false, true);
}

#[test]
fn a_failed_load_shows_the_engine_error_page() {
    let pages = Pages::new("failure");
    let mut cx = TestAppContext::single();
    let (view, cx) = open(&mut cx);
    let missing = pages.url("missing.html");
    cx.simulate_input(&missing);
    cx.simulate_keystrokes("enter");
    wait_for(cx, "the load to fail and the error page to paint", |cx| {
        let p = page(&view, cx);
        p.load_error.is_some() && !p.loading && p.frame_after_load
    });
    // The engine painted its own error document; the UI draws no overlay.
    let list = page(&view, cx).display_list.expect("the error page");
    assert!(!list.items.is_empty());
    assert_eq!(cx.debug_bounds("page-overlay"), None);
}
