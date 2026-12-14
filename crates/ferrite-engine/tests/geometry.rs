//! CSSOM View and Geometry Interfaces: `DOMRect`, element boxes and
//! sizes, `offset*`, `elementFromPoint`, script-driven scrolling of the
//! root and of nested scroll containers, `scrollIntoView`, and the
//! `scroll`, `scrollend` and `resize` events against animation frames.
//!
//! The Ahem test font makes text geometry exact: every character is one
//! em wide and the font's line box is one em tall.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod js;

use std::sync::Arc;
use std::time::Duration;

use common::{FakeSink, Resp, Server, config, net};
use ferrite_engine::{EngineCommand, EngineEvent, HeadlessPage, TabId, spawn_tab};
use ferrite_gfx::{Point, Size};
use ferrite_script::BoaEngine;

/// Evaluate `source` in its own block, so each snippet may declare its
/// own `const`s (a page's scripts share one global lexical scope); the
/// completion value of the block is the result.
fn eval(page: &mut HeadlessPage, source: &str) -> String {
    js::eval(page, &format!("{{ {source}\n}}"))
}

/// A scripted 800×600 page with the body margin removed.
fn page(body: &str) -> HeadlessPage {
    js::page(&format!(
        "<!doctype html><style>body {{ margin: 0 }} * {{ box-sizing: content-box }}</style>{body}"
    ))
}

/// A quirks mode page (no doctype), body margin removed.
fn quirks_page(body: &str) -> HeadlessPage {
    js::page(&format!("<style>body {{ margin: 0 }}</style>{body}"))
}

/// A scroll container with content larger than itself, a 3000px tall
/// page after it, and a marker inside at (140, 120).
const BOX: &str = "<div id=box style='width:100px;height:100px;overflow:auto'>\
    <div id=in style='position:relative;width:300px;height:400px'><div id=mark \
    style='position:absolute;left:140px;top:120px;width:10px;height:10px'></div></div></div>\
    <div style='height:3000px'></div>";

// ----------------------------------------------------------------------
// DOMRectReadOnly, DOMRect, DOMRectList
// ----------------------------------------------------------------------

#[test]
fn dom_rect_constructors_and_derived_edges() {
    js::on_tab_thread(|| {
        let mut p = page("");
        assert_eq!(
            eval(
                &mut p,
                "const r = new DOMRect(10, 20, 30, 40); \
                 [r.x, r.y, r.width, r.height, r.top, r.right, r.bottom, r.left].join()"
            ),
            "10,20,30,40,20,40,60,10"
        );
        // Defaults, and negative sizes flip the edges.
        assert_eq!(
            eval(
                &mut p,
                "const d = new DOMRect(); const n = new DOMRectReadOnly(10, 10, -4, -6); \
                 [d.x, d.width, n.top, n.bottom, n.left, n.right].join()"
            ),
            "0,0,4,10,6,10"
        );
        // NaN propagates to the derived edges; Infinity is kept.
        assert_eq!(
            eval(
                &mut p,
                "const q = new DOMRect(NaN, 1, 2, Infinity); \
                 [q.x, q.left, q.right, q.top, q.bottom].join()"
            ),
            "NaN,NaN,NaN,1,Infinity"
        );
        assert_eq!(
            eval(
                &mut p,
                "[DOMRect.prototype instanceof DOMRectReadOnly, \
                 new DOMRect() instanceof DOMRectReadOnly, \
                 Object.prototype.toString.call(new DOMRect()), DOMRect.length].join()"
            ),
            "true,true,[object DOMRect],0"
        );
    });
}

#[test]
fn dom_rect_setters_from_rect_and_to_json() {
    js::on_tab_thread(|| {
        let mut p = page("");
        assert_eq!(
            eval(
                &mut p,
                "const r = new DOMRect(1, 2, 3, 4); r.x = 5; r.width = '7'; r.height = NaN; \
                 [r.x, r.width, r.height, r.right, r.bottom].join()"
            ),
            "5,7,NaN,12,NaN"
        );
        // DOMRectReadOnly has no setters; the DOMRect ones refuse other
        // objects.
        assert_eq!(
            eval(
                &mut p,
                "const ro = new DOMRectReadOnly(1, 2, 3, 4); ro.x = 9; \
                 const set = Object.getOwnPropertyDescriptor(DOMRect.prototype, 'x').set; \
                 let e; try { set.call(ro, 1) } catch (x) { e = x.name } \
                 [ro.x, 'x' in Object.getOwnPropertyDescriptors(DOMRectReadOnly.prototype), e].join()"
            ),
            "1,true,TypeError"
        );
        assert_eq!(
            eval(
                &mut p,
                "const f = DOMRect.fromRect({ x: 1, y: 2, width: 3, height: 4 }); \
                 const g = DOMRectReadOnly.fromRect(); \
                 [f instanceof DOMRect, f.right, g instanceof DOMRect, g.width].join()"
            ),
            "true,4,false,0"
        );
        assert_eq!(
            eval(&mut p, "JSON.stringify(new DOMRect(1, 2, 3, 4))"),
            r#"{"x":1,"y":2,"width":3,"height":4,"top":2,"right":4,"bottom":6,"left":1}"#
        );
        assert_eq!(
            eval(
                &mut p,
                "let t; try { DOMRect.fromRect(5) } catch (x) { t = x.name } \
                 let u; try { DOMRectReadOnly.prototype.toJSON.call({}) } catch (x) { u = x.name } \
                 let v; try { Object.getOwnPropertyDescriptor(DOMRectReadOnly.prototype, 'top').get.call({}) } \
                 catch (x) { v = x.name } [t, u, v].join()"
            ),
            "TypeError,TypeError,TypeError"
        );
        // Subclasses.
        assert_eq!(
            eval(
                &mut p,
                "class R extends DOMRect { get area() { return this.width * this.height } } \
                 new R(0, 0, 3, 4).area"
            ),
            "12"
        );
    });
}

#[test]
fn client_rects_are_a_dom_rect_list() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a style='width:30px;height:10px'></div>");
        assert_eq!(
            eval(
                &mut p,
                "const l = a.getClientRects(); \
                 [l.length, l.item(0) === l[0], l[0] instanceof DOMRect, l.item(1), l[1], \
                  [...l].length, Object.prototype.toString.call(l)].join()"
            ),
            "1,true,true,,,1,[object DOMRectList]"
        );
        assert_eq!(
            eval(
                &mut p,
                "let e; try { DOMRectList.prototype.item.call({}, 0) } catch (x) { e = x.name } e"
            ),
            "TypeError"
        );
    });
}

// ----------------------------------------------------------------------
// Element boxes
// ----------------------------------------------------------------------

#[test]
fn bounding_client_rect_of_boxes() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=a style='position:absolute;left:10px;top:20px;width:100px;height:50px;\
             border:5px solid;padding:3px'></div>\
             <div id=b style='margin-left:7px;width:40px;height:12px'></div>",
        );
        assert_eq!(
            eval(&mut p, "JSON.stringify(a.getBoundingClientRect())"),
            r#"{"x":10,"y":20,"width":116,"height":66,"top":20,"right":126,"bottom":86,"left":10}"#
        );
        assert_eq!(
            eval(
                &mut p,
                "const r = b.getBoundingClientRect(); [r.x, r.y, r.width, r.height].join()"
            ),
            "7,0,40,12"
        );
        // Each call returns a new, writable object.
        assert_eq!(
            eval(
                &mut p,
                "const r1 = b.getBoundingClientRect(); const r2 = b.getBoundingClientRect(); \
                 r1.x = 1; [r1 === r2, r2.x].join()"
            ),
            "false,7"
        );
    });
}

#[test]
fn text_boxes_are_exact_with_ahem() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div style='font:10px/10px Ahem'>\
             <span id=s>aaaa<br>bb</span> <b id=t>cc</b></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "[...s.getClientRects()].map(r => [r.x, r.y, r.width, r.height].join(':')).join('|')"
            ),
            "0:0:40:10|0:10:20:10"
        );
        assert_eq!(
            eval(
                &mut p,
                "const r = s.getBoundingClientRect(); [r.x, r.y, r.width, r.height].join()"
            ),
            "0,0,40,20"
        );
        // " " after the line break, then `cc`.
        assert_eq!(
            eval(
                &mut p,
                "const r = t.getBoundingClientRect(); [r.x, r.y, r.width, r.height].join()"
            ),
            "30,10,20,10"
        );
    });
}

#[test]
fn rects_follow_scrolling_and_fixed_boxes_stay() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div style='height:2000px'></div>\
             <div id=a style='height:10px;width:10px'></div>\
             <div id=f style='position:fixed;top:5px;left:6px;width:20px;height:20px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "a.getBoundingClientRect().top + ',' + f.getBoundingClientRect().top"
            ),
            "2000,5"
        );
        eval(&mut p, "scrollTo(0, 1000)");
        assert_eq!(
            eval(
                &mut p,
                "a.getBoundingClientRect().top + ',' + f.getBoundingClientRect().top"
            ),
            "1000,5"
        );
    });
}

#[test]
fn transforms_apply_to_client_rects_only() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=a style='margin-left:100px;width:40px;height:20px;\
             transform:translate(10px,5px)'></div>\
             <div id=b style='margin-left:100px;width:40px;height:20px;\
             transform:scale(2);transform-origin:0 0'>\
             <div id=c style='width:10px;height:10px'></div></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "const r = a.getBoundingClientRect(); [r.x, r.y, r.width, r.height].join()"
            ),
            "110,5,40,20"
        );
        assert_eq!(
            eval(
                &mut p,
                "const r = b.getBoundingClientRect(); [r.x, r.y, r.width, r.height].join()"
            ),
            "100,20,80,40"
        );
        // The ancestor's transform applies to descendants.
        assert_eq!(
            eval(
                &mut p,
                "const r = c.getBoundingClientRect(); [r.x, r.y, r.width, r.height].join()"
            ),
            "100,20,20,20"
        );
        // offset*, client* and scroll* ignore transforms.
        assert_eq!(
            eval(
                &mut p,
                "[a.offsetLeft, a.offsetTop, a.offsetWidth, b.offsetWidth, b.clientWidth].join()"
            ),
            "100,0,40,40,40"
        );
    });
}

#[test]
fn elements_without_boxes_measure_zero() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=none style='display:none'><p id=inner>x</p></div>\
             <div id=contents style='display:contents'><p id=kid style='height:10px'></p></div>",
        );
        // x, y, width, height, the rectangle count, client*, scroll*,
        // offsetWidth, and a null offsetParent (an empty string).
        let zeros = "0,0,0,0,0,0,0,0,0,0,0,0,0,0,";
        let probe = |id: &str| {
            format!(
                "const e = {id}; const r = e.getBoundingClientRect(); \
                 [r.x, r.y, r.width, r.height, e.getClientRects().length, e.clientTop, e.clientLeft, \
                  e.clientWidth, e.clientHeight, e.scrollWidth, e.scrollHeight, e.scrollTop, e.scrollLeft, \
                  e.offsetWidth, e.offsetParent].join()"
            )
        };
        for id in ["none", "inner", "contents"] {
            assert_eq!(eval(&mut p, &probe(id)), zeros, "{id}");
        }
        // A detached element and one in another document.
        let detached = "const e = document.createElement('div'); e.setAttribute('style', 'width:10px');  \
             [e.getBoundingClientRect().width, e.getClientRects().length, e.offsetWidth, e.clientWidth, \
              e.scrollWidth, e.offsetParent, e.offsetTop].join()";
        assert_eq!(eval(&mut p, detached), "0,0,0,0,0,,0");
        let other = "const d = document.implementation.createHTMLDocument('x'); \
             const e = d.body.appendChild(d.createElement('div')); \
             [e.getBoundingClientRect().height, e.clientHeight, d.elementFromPoint(1, 1), d.scrollingElement].join()";
        assert_eq!(eval(&mut p, other), "0,0,,");
        // The display:contents child does have a box.
        assert_eq!(
            eval(
                &mut p,
                "kid.getClientRects().length + ',' + kid.offsetHeight"
            ),
            "1,10"
        );
    });
}

#[test]
fn flushing_covers_pending_changes_and_repeated_reads_are_cheap() {
    js::on_tab_thread(|| {
        let mut p = page("<div id=a style='width:10px;height:10px'></div>");
        assert_eq!(
            eval(
                &mut p,
                "const before = a.offsetWidth; a.setAttribute('style', 'width:25px;height:10px'); \
                 [before, a.offsetWidth, a.getBoundingClientRect().width].join()"
            ),
            "10,25,25"
        );
        eval(&mut p, "a.offsetWidth");
        let laid_out = p.timings().layout_total;
        let styled = p.timings().restyle_total;
        eval(
            &mut p,
            "let s = 0; for (let i = 0; i < 500; i++) { s += a.offsetWidth + a.getBoundingClientRect().width + \
             a.clientHeight + a.scrollTop } s",
        );
        assert_eq!(p.timings().layout_total, laid_out);
        assert_eq!(p.timings().restyle_total, styled);
        // A change after the reads is measured again.
        assert_eq!(
            eval(
                &mut p,
                "a.setAttribute('style', 'width:25px;height:40px'); a.offsetHeight"
            ),
            "40"
        );
        assert!(p.timings().layout_total > laid_out);
    });
}

// ----------------------------------------------------------------------
// client*, scroll sizes, offset*
// ----------------------------------------------------------------------

#[test]
fn client_and_scroll_sizes() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=a style='width:100px;height:50px;border:4px solid;border-left-width:6px;\
             overflow:auto'><div style='width:300px;height:200px'></div></div>\
             <div id=pad style='width:100px;height:50px;padding:3px 5px'></div>\
             <span id=inl>text</span>\
             <div id=small style='width:20px;height:20px;overflow:hidden'><div style='height:90px'></div></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "[a.clientTop, a.clientLeft, a.clientWidth, a.clientHeight, a.scrollWidth, \
                 a.scrollHeight, a.offsetWidth, a.offsetHeight].join()"
            ),
            "4,6,100,50,300,200,110,58"
        );
        assert_eq!(
            eval(
                &mut p,
                "[pad.clientWidth, pad.clientHeight, pad.offsetWidth, pad.scrollHeight].join()"
            ),
            "110,56,110,56"
        );
        // Inline boxes: zero.
        assert_eq!(
            eval(
                &mut p,
                "[inl.clientWidth, inl.clientHeight, inl.clientTop, inl.scrollWidth].join()"
            ),
            "0,0,0,0"
        );
        // Content that overflows a box that does not scroll still counts.
        assert_eq!(
            eval(&mut p, "[small.clientHeight, small.scrollHeight].join()"),
            "20,90"
        );
        // The root element: the viewport and the document's scrolling area.
        assert_eq!(
            eval(
                &mut p,
                "const e = document.documentElement; \
                 [e.clientWidth, e.clientHeight, e.scrollWidth, e.scrollHeight >= 600].join()"
            ),
            "800,600,800,true"
        );
    });
}

#[test]
fn root_sizes_with_wide_and_tall_content() {
    js::on_tab_thread(|| {
        let mut p = page("<div style='width:1200px;height:1500px'></div>");
        assert_eq!(
            eval(
                &mut p,
                "const e = document.documentElement; \
                 [e.clientWidth, e.clientHeight, e.scrollWidth, e.scrollHeight, \
                  document.body.clientWidth, document.body.scrollHeight].join()"
            ),
            "800,600,1200,1500,800,1500"
        );
    });
}

#[test]
fn offset_parents_and_offsets() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<style>body { padding-top: 1px }</style>\
             <div id=outer style='position:relative;margin:30px 0 0 40px;border:3px solid;\
             padding:2px;width:200px;height:100px;overflow:auto'>\
             <div id=mid style='margin:10px 0 0 15px;padding-top:5px;width:50px;height:20px'>\
             <div id=inner style='width:10px;height:10px'></div></div>\
             <div style='position:absolute;left:20px;top:25px;width:5px;height:5px' id=abs></div></div>\
             <table id=t style='margin-left:50px'><tr><td id=td style='padding:0;width:30px;height:12px'>\
             <span id=sp>a</span></td></tr></table>\
             <div id=fx style='position:fixed;left:9px;top:8px;width:4px;height:4px'></div>",
        );
        // outer: border box at (40, 31), padding edge at (43, 34).
        // mid: border box at (60, 46) -> (17, 12); inner is 5px lower.
        assert_eq!(
            eval(
                &mut p,
                "[mid.offsetParent === outer, mid.offsetLeft, mid.offsetTop, \
                  inner.offsetParent === outer, inner.offsetLeft, inner.offsetTop, \
                  abs.offsetParent === outer, abs.offsetLeft, abs.offsetTop].join()"
            ),
            "true,17,12,true,17,17,true,20,25"
        );
        assert_eq!(
            eval(
                &mut p,
                "[outer.offsetParent === document.body, outer.offsetLeft, outer.offsetTop, \
                  outer.offsetWidth, outer.offsetHeight].join()"
            ),
            "true,40,31,210,110"
        );
        // Static elements in a table use the cell.
        assert_eq!(
            eval(
                &mut p,
                "[sp.offsetParent === td, td.offsetParent === t, t.offsetParent === document.body, \
                  document.body.offsetParent, document.body.offsetTop, document.documentElement.offsetParent, \
                  fx.offsetParent].join()"
            ),
            "true,true,true,,0,,"
        );
        assert_eq!(eval(&mut p, "[fx.offsetLeft, fx.offsetTop].join()"), "9,8");
    });
}

#[test]
fn offsets_do_not_change_when_a_container_scrolls() {
    js::on_tab_thread(|| {
        let mut p = page(BOX);
        assert_eq!(
            eval(
                &mut p,
                "const before = [mark.offsetLeft, mark.offsetTop].join(); box.scrollTop = 50; box.scrollLeft = 30; \
                 [before, mark.offsetLeft, mark.offsetTop, mark.offsetParent === in_].join()"
                    .replace("in_", "document.getElementById('in')")
                    .as_str()
            ),
            "140,120,140,120,true"
        );
    });
}

#[test]
fn offset_sizes_of_split_inlines_use_the_bounding_box() {
    js::on_tab_thread(|| {
        let mut p = page("<div style='font:10px/10px Ahem'><span id=s>aaaa<br>bb</span></div>");
        assert_eq!(
            eval(
                &mut p,
                "[s.offsetLeft, s.offsetTop, s.offsetWidth, s.offsetHeight].join()"
            ),
            "0,0,40,20"
        );
    });
}

#[test]
fn quirks_mode_body_stands_for_the_viewport() {
    js::on_tab_thread(|| {
        let mut p = quirks_page("<div style='width:1000px;height:900px'></div>");
        assert_eq!(
            eval(
                &mut p,
                "const b = document.body; \
                 [document.compatMode, document.scrollingElement === b, \
                  b.clientWidth, b.clientHeight, b.scrollHeight, b.scrollWidth].join()"
            ),
            "BackCompat,true,800,600,900,1000"
        );
        // The root element is an ordinary box in quirks mode: its
        // scrollTop is 0 even when the viewport scrolled.
        assert_eq!(
            eval(
                &mut p,
                "const b = document.body, h = document.documentElement; b.scrollTop = 120; \
                 [window.scrollY, b.scrollTop, h.scrollTop].join()"
            ),
            "120,120,0"
        );
        assert_eq!(
            eval(
                &mut p,
                "document.documentElement.scrollTop = 50; window.scrollY"
            ),
            "120"
        );
        assert_eq!(
            eval(
                &mut p,
                "document.body.scrollTo(30, 40); [scrollX, scrollY].join()"
            ),
            "30,40"
        );
    });
}

#[test]
fn standards_mode_root_stands_for_the_viewport() {
    js::on_tab_thread(|| {
        let mut p = page("<div style='width:1000px;height:900px'></div>");
        assert_eq!(
            eval(
                &mut p,
                "[document.compatMode, document.scrollingElement === document.documentElement].join()"
            ),
            "CSS1Compat,true"
        );
        assert_eq!(
            eval(
                &mut p,
                "const b = document.body, h = document.documentElement; h.scrollTop = 100; h.scrollLeft = 25; \
                 [window.scrollY, window.scrollX, h.scrollTop, h.scrollLeft, b.scrollTop].join()"
            ),
            "100,25,100,25,0"
        );
        // Not past the end: 900 - 600 vertically, 1000 - 800 horizontally.
        assert_eq!(
            eval(
                &mut p,
                "document.documentElement.scrollTop = 10000; document.documentElement.scrollLeft = 10000; \
                 [scrollX, scrollY].join()"
            ),
            "200,300"
        );
    });
}

// ----------------------------------------------------------------------
// Scrolling elements
// ----------------------------------------------------------------------

#[test]
fn script_scrolls_containers_and_clamps() {
    js::on_tab_thread(|| {
        let mut p = page(BOX);
        assert_eq!(
            eval(&mut p, "[box.scrollTop, box.scrollLeft].join()"),
            "0,0"
        );
        assert_eq!(
            eval(
                &mut p,
                "box.scrollTop = 50; box.scrollLeft = 20; \
                 [box.scrollTop, box.scrollLeft, mark.getBoundingClientRect().top, \
                  mark.getBoundingClientRect().left].join()"
            ),
            "50,20,70,120"
        );
        // Beyond the end clamps to scrollHeight - clientHeight (400 - 100).
        assert_eq!(
            eval(
                &mut p,
                "box.scrollTop = 1e9; box.scrollLeft = -5; [box.scrollTop, box.scrollLeft].join()"
            ),
            "300,0"
        );
        // The scrolled content is what hit testing finds.
        assert_eq!(
            eval(
                &mut p,
                "box.scrollTop = 100; box.scrollLeft = 100; const hit = document.elementFromPoint(45, 25); \
                 const clipped = document.elementFromPoint(145, 25); \
                 [hit.id, clipped === document.body || clipped === document.documentElement, \
                  mark.getBoundingClientRect().top, mark.getBoundingClientRect().left].join()"
            ),
            "mark,true,20,40"
        );
        // scroll, scrollTo and scrollBy, both overloads.
        assert_eq!(
            eval(
                &mut p,
                "box.scroll(10, 20); const a = [box.scrollLeft, box.scrollTop].join(); \
                 box.scrollTo({ top: 70 }); const b = [box.scrollLeft, box.scrollTop].join(); \
                 box.scrollBy(5, 5); const c = [box.scrollLeft, box.scrollTop].join(); \
                 box.scrollBy({ left: -100, top: 1, behavior: 'smooth' }); \
                 const d = [box.scrollLeft, box.scrollTop].join(); \
                 box.scrollTo({}); const e = [box.scrollLeft, box.scrollTop].join(); [a, b, c, d, e].join('|')"
            ),
            "10,20|10,70|15,75|0,76|0,76"
        );
        assert_eq!(
            eval(
                &mut p,
                "[box.scroll.length, box.scrollTo.length, box.scrollBy.length].join()"
            ),
            "0,0,0"
        );
    });
}

#[test]
fn non_finite_scroll_arguments_become_zero() {
    js::on_tab_thread(|| {
        let mut p = page(BOX);
        assert_eq!(
            eval(
                &mut p,
                "box.scrollTop = 50; box.scrollTop = NaN; const a = box.scrollTop; \
                 box.scrollTop = 50; box.scrollTop = Infinity; const b = box.scrollTop; \
                 box.scrollTop = 50; box.scrollTo(NaN, -Infinity); const c = [box.scrollLeft, box.scrollTop].join(); \
                 box.scrollTo({ left: 30, top: 60 }); box.scrollTo({ left: Infinity }); \
                 const d = [box.scrollLeft, box.scrollTop].join(); \
                 box.scrollBy(NaN, Infinity); const e = [box.scrollLeft, box.scrollTop].join(); \
                 box.scrollTo({ top: 80 }); box.scrollBy({ top: -Infinity, left: 5 }); \
                 const f = [box.scrollLeft, box.scrollTop].join(); \
                 [a, b, c, d, e, f].join('|')"
            ),
            "0|0|0,0|0,60|0,60|5,80"
        );
        // The same for the root.
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 100); scrollTo(NaN, Infinity); const a = scrollY; \
                 scrollTo(0, 100); scrollBy(Infinity, NaN); const b = scrollY; \
                 scrollTo({ left: NaN, top: 7 }); [a, b, scrollX, scrollY].join()"
            ),
            "0,100,0,7"
        );
    });
}

#[test]
fn scroll_argument_errors() {
    js::on_tab_thread(|| {
        let mut p = page(BOX);
        assert_eq!(
            eval(
                &mut p,
                "const names = []; \
                 for (const f of [() => box.scrollTo(5), () => scrollTo(5), () => box.scrollBy('x'), \
                   () => box.scroll({ behavior: 'fast' }), () => scrollBy({ behavior: 7 }), \
                   () => box.scrollIntoView({ block: 'middle' }), () => box.scrollIntoView({ behavior: 'x' })]) { \
                   try { f(); names.push('ok') } catch (e) { names.push(e.name) } } names.join()"
            ),
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
        );
        // Valid enum values and absent or null options.
        assert_eq!(
            eval(
                &mut p,
                "box.scroll(undefined); box.scroll(null); scrollTo({ behavior: 'instant' }); \
                 scrollTo({ behavior: 'auto' }); scrollTo({ behavior: undefined }); 'ok'"
            ),
            "ok"
        );
        // Brand checks.
        assert_eq!(
            eval(
                &mut p,
                "const names = []; \
                 const get = (o, n) => Object.getOwnPropertyDescriptor(o, n); \
                 for (const f of [() => get(Element.prototype, 'scrollTop').get.call({}), \
                   () => get(Element.prototype, 'scrollTop').set.call(document, 1), \
                   () => Element.prototype.scrollTo.call(document.createTextNode('x')), \
                   () => Element.prototype.getBoundingClientRect.call({}), \
                   () => get(HTMLElement.prototype, 'offsetWidth').get.call(window), \
                   () => Document.prototype.elementFromPoint.call(box, 0, 0), \
                   () => scrollTo.call(box, 0, 0)]) { \
                   try { f(); names.push('ok') } catch (e) { names.push(e.name) } } names.join()"
            ),
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError"
        );
    });
}

#[test]
fn nested_containers_scroll_independently() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=outer style='width:200px;height:200px;overflow:scroll'>\
             <div style='height:50px'></div>\
             <div id=inner style='width:100px;height:100px;overflow:auto'>\
             <div style='width:100px;height:300px'></div><div id=t style='width:10px;height:10px'></div>\
             <div style='height:190px'></div></div>\
             <div style='height:800px'></div></div>",
        );
        assert_eq!(eval(&mut p, "t.getBoundingClientRect().top"), "350");
        assert_eq!(
            eval(
                &mut p,
                "inner.scrollTop = 200; outer.scrollTop = 30; \
                 [inner.scrollTop, outer.scrollTop, t.getBoundingClientRect().top, \
                  inner.getBoundingClientRect().top].join()"
            ),
            // t: 50 (spacer) + 300 - 200 (inner) - 30 (outer) = 120; inner: 50 - 30 = 20.
            "200,30,120,20"
        );
        // The offsets survive relayout while the containers exist.
        assert_eq!(
            eval(
                &mut p,
                "outer.firstElementChild.setAttribute('style', 'height:60px'); \
                 [inner.scrollTop, outer.scrollTop, t.getBoundingClientRect().top].join()"
            ),
            "200,30,130"
        );
        // A container that shrinks below its offset is clamped.
        assert_eq!(
            eval(
                &mut p,
                "inner.firstElementChild.setAttribute('style', 'width:100px;height:0px'); [inner.scrollTop, inner.scrollHeight].join()"
            ),
            "100,200"
        );
        // And one that stops being a container forgets it.
        assert_eq!(
            eval(
                &mut p,
                "outer.scrollTop = 0; inner.setAttribute('style', 'width:100px;height:100px;overflow:visible'); const a = inner.scrollTop; \
                 inner.setAttribute('style', 'width:100px;height:100px;overflow:auto'); [a, inner.scrollTop].join()"
            ),
            "0,0"
        );
    });
}

#[test]
fn overflow_hidden_scrolls_by_script_but_not_overflow_clip() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=h style='width:50px;height:50px;overflow:hidden'><div style='height:200px'></div></div>\
             <div id=c style='width:50px;height:50px;overflow:clip'><div style='height:200px'></div></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "h.scrollTop = 40; c.scrollTop = 40; [h.scrollTop, c.scrollTop].join()"
            ),
            "40,0"
        );
    });
}

#[test]
fn scroll_into_view_scrolls_every_ancestor() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div style='height:1000px'></div>\
             <div id=box style='width:100px;height:100px;overflow:auto'>\
             <div style='height:300px'></div><div id=t style='width:10px;height:20px'></div>\
             <div style='height:300px'></div></div><div style='height:1000px'></div>",
        );
        // block: start (the default): the target's top aligns with the
        // container's, then the container's with the viewport's.
        assert_eq!(
            eval(
                &mut p,
                "t.scrollIntoView(); [box.scrollTop, scrollY, t.getBoundingClientRect().top].join()"
            ),
            "300,1000,0"
        );
        // End alignment: 320 - 100 inside the box, then the target's bottom
        // (1100 in the page) meets the viewport's bottom.
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 0); box.scrollTop = 0; t.scrollIntoView(false); \
                 [box.scrollTop, scrollY, t.getBoundingClientRect().bottom].join()"
            ),
            "220,500,600"
        );
    });
}

#[test]
fn scroll_into_view_follows_the_element_through_scaled_containers() {
    js::on_tab_thread(|| {
        // Scrolling the inner container by 150 moves the element by 75
        // on screen (it is scaled by one half); the outer container then
        // takes up what is left, so the element ends at its top.
        let mut p = page(
            "<div id=o style='width:100px;height:100px;overflow:auto'><div style='height:50px'></div>\
             <div id=i style='width:100px;height:100px;overflow:auto;transform:scale(0.5);transform-origin:0 0'>\
             <div style='height:300px'></div><div id=t style='height:20px;width:10px'></div>\
             <div style='height:300px'></div></div><div style='height:400px'></div></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "t.scrollIntoView(); [i.scrollTop, o.scrollTop, t.getBoundingClientRect().top].join()"
            ),
            "150,125,0"
        );
    });
}

/// `n` nested scroll containers around one inline element broken into `m`
/// lines (one box piece per line).
fn nested_containers_page(n: usize, m: usize) -> HeadlessPage {
    let mut html = String::new();
    for _ in 0..n {
        html.push_str("<div style='overflow:auto;height:50px'><p style='height:9px;margin:0'></p>");
    }
    html.push_str("<span id=s>");
    for _ in 0..m {
        html.push_str("x<br>");
    }
    html.push_str("</span>");
    for _ in 0..n {
        html.push_str("</div>");
    }
    page(&html)
}

#[test]
fn scroll_into_view_costs_containers_plus_pieces() {
    js::on_tab_thread(|| {
        // The work is containers + pieces. A rectangle recomputed per
        // container, each piece walking every container, would be some 4e8
        // steps here (minutes in a debug build); the bound only has to
        // separate that from linear work, so it is generous.
        let (n, m) = (200, 10_000);
        let mut p = nested_containers_page(n, m);
        // Warm: layout and the geometry index.
        assert_eq!(
            eval(&mut p, "s.getClientRects().length"),
            m.to_string(),
            "one piece per line"
        );
        let start = std::time::Instant::now();
        let r = eval(&mut p, "s.scrollIntoView(); s.getBoundingClientRect().top");
        let took = start.elapsed();
        assert!(
            took < Duration::from_secs(5),
            "scrollIntoView took {took:?} for {n} containers and {m} pieces"
        );
        // The element ends up aligned in the innermost container (the
        // outer ones clip it away: their content is as tall as themselves).
        assert!(r.parse::<f64>().is_ok(), "{r}");
        let start = std::time::Instant::now();
        eval(
            &mut p,
            "for (let i = 0; i < 20; i++) s.getBoundingClientRect()",
        );
        let took = start.elapsed();
        assert!(
            took < Duration::from_secs(5),
            "getBoundingClientRect took {took:?} for {n} containers and {m} pieces"
        );
    });
}

#[test]
fn scroll_into_view_alignments() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=box style='width:100px;height:100px;overflow:auto'>\
             <div style='height:300px'></div><div id=t style='width:10px;height:20px'></div>\
             <div style='height:300px'></div></div>",
        );
        let at = |p: &mut HeadlessPage, call: &str| {
            eval(
                p,
                &format!("box.scrollTop = 0; {call}; box.scrollTop + ',' + box.scrollLeft"),
            )
        };
        assert_eq!(at(&mut p, "t.scrollIntoView()"), "300,0");
        assert_eq!(at(&mut p, "t.scrollIntoView(true)"), "300,0");
        assert_eq!(at(&mut p, "t.scrollIntoView(false)"), "220,0");
        assert_eq!(at(&mut p, "t.scrollIntoView({ block: 'end' })"), "220,0");
        assert_eq!(at(&mut p, "t.scrollIntoView({ block: 'center' })"), "260,0");
        assert_eq!(
            at(&mut p, "t.scrollIntoView({ block: 'nearest' })"),
            "220,0"
        );
        assert_eq!(
            at(&mut p, "t.scrollIntoView({ behavior: 'smooth' })"),
            "300,0"
        );
        assert_eq!(at(&mut p, "t.scrollIntoView(null)"), "300,0");
        // Nearest does nothing when the target is visible already.
        assert_eq!(
            eval(
                &mut p,
                "box.scrollTop = 290; t.scrollIntoView({ block: 'nearest' }); box.scrollTop"
            ),
            "290"
        );
        // And aligns the near edge when it is above.
        assert_eq!(
            eval(
                &mut p,
                "box.scrollTop = 310; t.scrollIntoView({ block: 'nearest' }); box.scrollTop"
            ),
            "300"
        );
    });
}

#[test]
fn scroll_into_view_horizontal_and_root() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div style='width:3000px;height:3000px'>\
             <div id=t style='position:absolute;left:1500px;top:2000px;width:100px;height:40px'></div></div>",
        );
        // `inline` defaults to nearest: the near edge is beyond the
        // viewport, so the far edge aligns (1600 - 800).
        assert_eq!(
            eval(&mut p, "t.scrollIntoView(); [scrollX, scrollY].join()"),
            "800,2000"
        );
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 0); t.scrollIntoView({ block: 'center', inline: 'center' }); [scrollX, scrollY].join()"
            ),
            "1150,1720"
        );
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 0); t.scrollIntoView({ block: 'end', inline: 'end' }); [scrollX, scrollY].join()"
            ),
            "800,1440"
        );
        // A target already in view stays.
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(1450, 1990); t.scrollIntoView({ block: 'nearest', inline: 'nearest' }); [scrollX, scrollY].join()"
            ),
            "1450,1990"
        );
        // A fixed element does not move the viewport.
        assert_eq!(
            eval(
                &mut p,
                "const f = document.body.appendChild(document.createElement('div')); \
                 f.setAttribute('style', 'position:fixed;top:10px;left:10px;width:5px;height:5px'); \
                 scrollTo(0, 100); f.scrollIntoView(); scrollY"
            ),
            "100"
        );
    });
}

/// r2-dom-css-2: a scroll container inside a fixed box is compared with
/// the target in viewport coordinates, which the page scroll does not move.
#[test]
fn scroll_into_view_in_a_fixed_scroller_ignores_the_page_scroll() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=panel style='position:fixed;top:0;left:0;width:200px;height:300px;overflow:auto'>\
             <div style='height:500px'></div><div id=t style='height:20px'></div>\
             <div style='height:3000px'></div></div><div style='height:5000px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 1000); t.scrollIntoView(); [panel.scrollTop, scrollY].join()"
            ),
            "500,1000"
        );
        // Already visible: stays.
        assert_eq!(
            eval(
                &mut p,
                "panel.scrollTop = 400; t.scrollIntoView({ block: 'nearest' }); panel.scrollTop"
            ),
            "400"
        );
    });
}

#[test]
fn check_visibility() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=a style='opacity:0'><p id=b>x</p></div><p id=c style='visibility:hidden'>y</p>\
             <p id=d>z</p><div style='display:none'><p id=e>w</p></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "[a.checkVisibility(), b.checkVisibility(), b.checkVisibility({ checkOpacity: true }), \
                  b.checkVisibility({ opacityProperty: true }), c.checkVisibility(), \
                  c.checkVisibility({ checkVisibilityCSS: true }), c.checkVisibility({ visibilityProperty: true }), \
                  d.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true, contentVisibilityAuto: true }), \
                  e.checkVisibility(), document.createElement('p').checkVisibility(), \
                  document.documentElement.checkVisibility()].join()"
            ),
            "true,true,false,false,true,false,false,true,false,false,true"
        );
        assert_eq!(
            eval(
                &mut p,
                "let t; try { d.checkVisibility(5) } catch (e) { t = e.name } t"
            ),
            "TypeError"
        );
    });
}

// ----------------------------------------------------------------------
// The root
// ----------------------------------------------------------------------

#[test]
fn root_scrolling_is_visible_at_once_and_clamped() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div style='height:1000px;width:900px'></div><div id=a style='height:10px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 250); [scrollY, pageYOffset, a.getBoundingClientRect().top].join()"
            ),
            "250,250,750"
        );
        assert_eq!(
            eval(&mut p, "scrollBy(30, 5); [scrollX, scrollY].join()"),
            "30,255"
        );
        assert_eq!(
            eval(
                &mut p,
                "scroll({ left: 1e9, top: 1e9 }); [scrollX, scrollY].join()"
            ),
            // 900 - 800 wide, 1010 - 600 tall.
            "100,410"
        );
        assert_eq!(
            eval(&mut p, "scrollTo({ top: 3 }); [scrollX, scrollY].join()"),
            "100,3"
        );
        assert_eq!(
            eval(&mut p, "scrollTo(-20, -20); [scrollX, scrollY].join()"),
            "0,0"
        );
        // The engine took the position over.
        eval(&mut p, "scrollTo(40, 60)");
        assert_eq!(p.scroll_position(), Point::new(40.0, 60.0));
    });
}

#[test]
fn root_scroll_applies_once_and_later_scrolls_win() {
    js::on_tab_thread(|| {
        let mut p = page("<div style='height:2000px'></div>");
        eval(&mut p, "scrollTo(0, 100)");
        assert_eq!(p.scroll_position(), Point::new(0.0, 100.0));
        // The last request counts; scrolling back to where the engine
        // is leaves nothing pending.
        eval(&mut p, "scrollTo(0, 400); scrollTo(0, 100)");
        assert_eq!(p.scroll_position(), Point::new(0.0, 100.0));
        eval(&mut p, "scrollTo(0, 700)");
        assert_eq!(eval(&mut p, "scrollY"), "700");
        assert_eq!(p.scroll_position(), Point::new(0.0, 700.0));
    });
}

#[test]
fn window_scroll_members_are_window_operations() {
    js::on_tab_thread(|| {
        let mut p = page("<p>x</p>");
        assert_eq!(
            eval(
                &mut p,
                "['scroll', 'scrollTo', 'scrollBy'].map(n => \
                 typeof Object.getOwnPropertyDescriptor(window, n).value + (n in Window.prototype)).join()"
            ),
            "functionfalse,functionfalse,functionfalse"
        );
        // `this` may be undefined or the window.
        assert_eq!(
            eval(
                &mut p,
                "const s = scrollTo; s(0, 0); scrollTo.call(window, 0, 0); 'ok'"
            ),
            "ok"
        );
    });
}

// ----------------------------------------------------------------------
// elementFromPoint, elementsFromPoint, scrollingElement
// ----------------------------------------------------------------------

#[test]
fn element_from_point_and_elements_from_point() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=a style='position:absolute;left:0;top:0;width:100px;height:100px'>\
             <div id=b style='position:absolute;left:10px;top:10px;width:30px;height:30px'></div></div>\
             <div id=c style='position:absolute;left:20px;top:20px;width:30px;height:30px;z-index:5'></div>\
             <div id=far style='position:absolute;left:0;top:1500px;width:50px;height:50px'></div>\
             <div id=sp style='height:2000px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "[document.elementFromPoint(5, 5).id, document.elementFromPoint(15, 15).id, \
                  document.elementFromPoint(25, 25).id, document.elementFromPoint(300, 300).id].join()"
            ),
            "a,b,c,sp"
        );
        assert_eq!(
            eval(
                &mut p,
                "document.elementsFromPoint(25, 25).map(e => e.id || e.localName).join()"
            ),
            "c,b,a,sp,body,html"
        );
        assert_eq!(
            eval(
                &mut p,
                "document.elementsFromPoint(300, 300).map(e => e.id || e.localName).join()"
            ),
            "sp,body,html"
        );
        // Outside the viewport.
        assert_eq!(
            eval(
                &mut p,
                "[document.elementFromPoint(-1, 5), document.elementFromPoint(5, 601), \
                  document.elementFromPoint(801, 5), document.elementsFromPoint(-1, -1).length].join()"
            ),
            ",,,0"
        );
        // Viewport coordinates: scrolled content.
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 1400); document.elementFromPoint(10, 120).id"
            ),
            "far"
        );
        // Non-finite arguments are TypeErrors (`double`, not `unrestricted`).
        assert_eq!(
            eval(
                &mut p,
                "const names = []; for (const f of [() => document.elementFromPoint(NaN, 0), \
                   () => document.elementFromPoint(0, Infinity), () => document.elementsFromPoint(-Infinity, 0), \
                   () => document.elementFromPoint(0), () => document.elementsFromPoint()]) { \
                   try { f(); names.push('ok') } catch (e) { names.push(e.name) } } names.join()"
            ),
            "TypeError,TypeError,TypeError,TypeError,TypeError"
        );
        // Strings convert as doubles.
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 0); document.elementFromPoint('15.5', '15.5').id"
            ),
            "b"
        );
    });
}

#[test]
fn hit_testing_ignores_pointer_events_none() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=below style='width:50px;height:50px'></div>\
             <div id=above style='position:absolute;left:0;top:0;width:50px;height:50px;pointer-events:none'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "[document.elementFromPoint(5, 5).id, \
                 document.elementsFromPoint(5, 5).map(e => e.id || e.localName).join('/')].join()"
            ),
            "below,below/body/html"
        );
    });
}

#[test]
fn hit_testing_finds_fixed_boxes_of_a_scrolled_page() {
    js::on_tab_thread(|| {
        // Fixed boxes are laid out in viewport coordinates: with the root
        // scrolled they still sit at the same viewport point as
        // getBoundingClientRect() says.
        let mut p = page(
            "<div id=h style='position:fixed;top:0;left:0;width:100%;height:50px'>\
             <span id=in style='display:block;width:20px;height:20px'></span></div>\
             <div id=sp style='height:3000px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 1000); \
                 [document.elementFromPoint(10, 10).id, document.elementsFromPoint(10, 10)[0].id, \
                  document.elementsFromPoint(10, 10).map(e => e.id || e.localName).join('/'), \
                  h.getBoundingClientRect().top].join()"
            ),
            "in,in,in/h/sp/body/html,0"
        );
        // Below the fixed box the page shows through.
        assert_eq!(
            eval(
                &mut p,
                "[document.elementFromPoint(10, 60).id, document.elementFromPoint(100, 10).id].join()"
            ),
            "sp,h"
        );
        // The box does not stay where it would be in the page.
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 0); document.elementFromPoint(10, 40).id"
            ),
            "h"
        );
        // Anchored to the bottom edge.
        let mut p = page(
            "<div id=f style='position:fixed;bottom:0;left:0;width:100%;height:50px'></div>\
             <div id=sp style='height:3000px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 700); [document.elementFromPoint(10, 580).id, document.elementFromPoint(10, 540).id].join()"
            ),
            "f,sp"
        );
    });
}

#[test]
fn hit_testing_finds_fixed_boxes_in_every_nesting() {
    js::on_tab_thread(|| {
        // An overlay covering a document that is shorter than the viewport.
        let mut p = page("<div id=ov style='position:fixed;left:0;top:0;right:0;bottom:0'></div>");
        assert_eq!(eval(&mut p, "document.elementFromPoint(400, 300).id"), "ov");
        // A fixed box inside another one, and one hoisted out of a clipping
        // and a positioned ancestor: all are pinned to the viewport.
        let mut p = page(
            "<div id=o style='position:fixed;top:0;left:0;width:200px;height:200px'>\
             <div id=i style='position:fixed;top:100px;left:100px;width:50px;height:50px'></div></div>\
             <div style='position:relative;z-index:1;overflow:hidden;width:10px;height:10px'>\
             <div id=c style='position:fixed;top:300px;left:300px;width:50px;height:50px'></div></div>\
             <div id=sp style='height:3000px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "scrollTo(0, 1000); [document.elementFromPoint(120, 120).id, \
                 document.elementFromPoint(20, 20).id, document.elementFromPoint(320, 320).id, \
                 document.elementFromPoint(320, 220).id].join()"
            ),
            "i,o,c,sp"
        );
        // A fixed box inside a transformed ancestor is positioned against
        // the ancestor and scrolls with the page.
        let mut p = page(
            "<div id=t style='transform:translateX(0);height:3000px'>\
             <div id=f style='position:fixed;top:0;left:0;width:100px;height:50px'></div></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "[document.elementFromPoint(10, 10).id, \
                 (scrollTo(0, 1000), document.elementFromPoint(10, 10).id), \
                 f.getBoundingClientRect().top].join()"
            ),
            "f,t,-1000"
        );
    });
}

#[test]
fn hit_testing_follows_what_is_painted_for_a_transformed_root() {
    js::on_tab_thread(|| {
        // Paint does not pin fixed boxes inside a root that is faded,
        // so they scroll with the page there.
        let mut p = js::page(
            "<!doctype html><style>html { opacity: .9 } body { margin: 0 }</style>\
             <div id=f style='position:fixed;top:0;left:0;width:100px;height:50px'></div>\
             <div id=sp style='height:3000px'></div>",
        );
        assert_eq!(
            eval(
                &mut p,
                "[document.elementFromPoint(10, 10).id, \
                 (scrollTo(0, 1000), document.elementFromPoint(10, 10).id), \
                 f.getBoundingClientRect().top].join()"
            ),
            "f,sp,-1000"
        );
    });
}

// ----------------------------------------------------------------------
// Scroll and resize events
// ----------------------------------------------------------------------

const TALL: &str = "<div id=box style='width:100px;height:100px;overflow:auto'>\
    <div style='height:500px'></div></div><div style='height:3000px'></div>";

#[test]
fn scroll_events_fire_once_per_frame_before_animation_frame_callbacks() {
    js::on_tab_thread(|| {
        let mut p = page(TALL);
        eval(
            &mut p,
            "window.log = []; \
             document.addEventListener('scroll', e => log.push('doc:' + e.type + ':' + e.bubbles + ':' + (e.target === document))); \
             window.addEventListener('scroll', e => log.push('win:' + e.type + ':' + (e.target === document))); \
             window.addEventListener('scrollend', e => log.push('win:' + e.type)); \
             requestAnimationFrame(() => log.push('raf')); \
             scrollTo(0, 100); scrollTo(0, 200); scrollBy(0, 50); 'ok'",
        );
        assert_eq!(eval(&mut p, "log.join()"), "");
        p.render();
        // One scroll event for the three scrolls, before the callback, then scrollend.
        assert_eq!(
            eval(&mut p, "log.join()"),
            "doc:scroll:true:true,win:scroll:true,win:scrollend,raf"
        );
        // Nothing more without another scroll.
        eval(&mut p, "log.length = 0");
        p.render();
        assert_eq!(eval(&mut p, "log.length"), "0");
        // A listener that scrolls again gets its event at the next update.
        eval(
            &mut p,
            "document.addEventListener('scroll', () => { if (scrollY < 400) scrollBy(0, 100) }, { once: true }); \
             scrollBy(0, 1)",
        );
        p.render();
        assert_eq!(
            eval(&mut p, "log.filter(x => x.startsWith('doc:')).length"),
            "1"
        );
        p.render();
        assert_eq!(
            eval(&mut p, "log.filter(x => x.startsWith('doc:')).length"),
            "2"
        );
    });
}

#[test]
fn element_scroll_events_do_not_bubble_and_come_once() {
    js::on_tab_thread(|| {
        let mut p = page(TALL);
        eval(
            &mut p,
            "window.log = []; \
             box.addEventListener('scroll', e => log.push('box:' + e.bubbles + ':' + (e.target === box))); \
             box.addEventListener('scrollend', () => log.push('box:end')); \
             document.addEventListener('scroll', () => log.push('doc-bubble')); \
             window.addEventListener('scroll', e => log.push('win-capture:' + (e.target === box)), true); \
             box.scrollTop = 10; box.scrollTop = 20; box.scrollLeft = 0; scrollTo(0, 5); 'ok'",
        );
        p.render();
        // The box scrolled first. Its event does not bubble; the capturing
        // window listener sees it.
        assert_eq!(
            eval(&mut p, "log.join()"),
            "win-capture:true,box:false:true,win-capture:false,doc-bubble,box:end"
        );
        // An unchanged position is no scroll.
        eval(&mut p, "log.length = 0; box.scrollTop = 20; scrollTo(0, 5)");
        p.render();
        assert_eq!(eval(&mut p, "log.length"), "0");
    });
}

fn scripted_tab(html: &'static str) -> (Arc<FakeSink>, ferrite_engine::TabHandle, Server) {
    let sink = FakeSink::new();
    let server = Server::start(move |_| Resp::html(html));
    let mut cfg = config(net());
    cfg.script = Some(Arc::new(BoaEngine));
    let tab = spawn_tab(TabId(1), cfg, None, sink.clone()).unwrap();
    assert!(tab.send(EngineCommand::Navigate {
        input: server.url("/")
    }));
    sink.wait_finished();
    // The scroll range is known once the layout reported the content size.
    sink.wait_for("the content size", |e| {
        e.iter()
            .any(|e| matches!(e, EngineEvent::ContentSizeChanged(s) if s.height >= 3000.0))
    });
    sink.clear();
    (sink, tab, server)
}

#[test]
fn scrolling_by_the_user_asks_for_a_frame_and_fires_events() {
    js::on_tab_thread(|| {
        let (sink, tab, _server) = scripted_tab(
            "<!doctype html><body style='margin:0'><div style='height:3000px'></div><script>\
             addEventListener('scroll', () => { document.title = 'scrolled ' + scrollY })</script>",
        );
        // A listener exists and no animation frame callback does: the
        // engine asks for a frame anyway.
        assert!(tab.send(EngineCommand::ScrollTo(Point::new(0.0, 120.0))));
        sink.wait_for("an animation frame request", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::AnimationFrameRequested))
        });
        assert!(tab.send(EngineCommand::AnimationFrame));
        sink.wait_for("the scroll listener", |e| {
            e.iter()
                .any(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "scrolled 120"))
        });
    });
}

#[test]
fn scrolling_asks_for_no_frame_when_nobody_listens() {
    js::on_tab_thread(|| {
        let (sink, tab, _server) =
            scripted_tab("<!doctype html><body style='margin:0'><div style='height:3000px'></div>");
        assert!(tab.send(EngineCommand::ScrollTo(Point::new(0.0, 120.0))));
        assert!(tab.send(EngineCommand::ScrollTo(Point::new(0.0, 240.0))));
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !sink
                .events()
                .iter()
                .any(|e| matches!(e, EngineEvent::AnimationFrameRequested)),
            "{:?}",
            common::summarize(&sink.events())
        );
    });
}

#[test]
fn resize_fires_once_per_frame_before_scroll_and_animation_frames() {
    js::on_tab_thread(|| {
        let mut p = page("<div style='height:3000px'></div>");
        eval(
            &mut p,
            "window.log = []; \
             addEventListener('resize', e => log.push('resize:' + innerWidth + 'x' + innerHeight + ':' + e.bubbles)); \
             addEventListener('scroll', () => log.push('scroll')); \
             requestAnimationFrame(() => log.push('raf'));",
        );
        // The first frame sees no change.
        p.render();
        assert_eq!(eval(&mut p, "log.join()"), "raf");
        eval(
            &mut p,
            "log.length = 0; requestAnimationFrame(() => log.push('raf'))",
        );
        p.set_viewport(Size::new(500.0, 400.0));
        p.set_viewport(Size::new(520.0, 410.0));
        eval(&mut p, "scrollTo(0, 10)");
        p.render();
        assert_eq!(
            eval(&mut p, "log.join()"),
            "resize:520x410:false,scroll,raf"
        );
        eval(&mut p, "log.length = 0");
        p.render();
        assert_eq!(eval(&mut p, "log.length"), "0");
        // The same size again is no resize.
        p.set_viewport(Size::new(520.0, 410.0));
        p.render();
        assert_eq!(eval(&mut p, "log.length"), "0");
    });
}

#[test]
fn body_event_handler_attributes_get_scroll_and_resize_events() {
    js::on_tab_thread(|| {
        let mut p = js::page(
            "<!doctype html><body onscroll=\"window.n = (window.n || 0) + 1\" \
             onresize=\"window.r = (window.r || 0) + 1\" style='margin:0'><div style='height:3000px'></div>",
        );
        eval(&mut p, "scrollTo(0, 50)");
        p.set_viewport(Size::new(700.0, 500.0));
        p.render();
        assert_eq!(eval(&mut p, "[window.n, window.r].join()"), "1,1");
    });
}

#[test]
fn element_onscroll_attribute_gets_the_event() {
    js::on_tab_thread(|| {
        let mut p = page(
            "<div id=box onscroll=\"window.hits = (window.hits || 0) + 1\" \
             style='width:50px;height:50px;overflow:auto'><div style='height:300px'></div></div>",
        );
        eval(&mut p, "box.scrollTop = 30");
        p.render();
        assert_eq!(eval(&mut p, "window.hits"), "1");
    });
}
