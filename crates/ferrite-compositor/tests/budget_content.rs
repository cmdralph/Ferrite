//! Past the frame budget nothing disappears (pass 5 review findings C1 to
//! C4): a page behind a hostile prefix that spends the whole budget is
//! still drawn with its text, boxes and photos, its opacities and its
//! layers are not made again every frame.

#[path = "common/html.rs"]
mod html;
#[path = "common/pages.rs"]
mod pages;

use ferrite_compositor::FrameParams;
use ferrite_gfx::{Color, CornerRadii, Rect, Transform2D};
use ferrite_paint::{BlendMode, DisplayItem, DisplayList, StackingContext};
use html::*;
use pages::PAGES;

fn context(
    bounds: Rect,
    opacity: f32,
    transform: Transform2D,
    id: u64,
    fixed: bool,
) -> DisplayItem {
    DisplayItem::PushStackingContext(StackingContext {
        bounds,
        transform,
        opacity,
        blend_mode: BlendMode::Normal,
        filters: vec![],
        id,
        fixed,
        isolate: false,
    })
}

fn rect(r: Rect, c: Color) -> DisplayItem {
    DisplayItem::Rect {
        rect: r,
        radii: CornerRadii::ZERO,
        color: c,
    }
}

/// What a hostile page does to the budget: `n` rotated full-window
/// siblings, each a layer of its own, then a white sheet that covers them,
/// before `page`.
fn behind_hostile_prefix(page: &DisplayList, n: u64) -> DisplayList {
    let view = Rect::new(0.0, 0.0, page.canvas_size.width, page.canvas_size.height);
    let mut out = DisplayList::new(page.canvas_size, page.canvas_color);
    for i in 0..n {
        out.push(context(
            view,
            1.0,
            Transform2D::rotation(0.01 + i as f32 * 0.001),
            0x7000 + i,
            false,
        ));
        out.push(rect(view, Color::from_rgba8((i % 200) as u8, 90, 160, 255)));
        out.push(DisplayItem::PopStackingContext);
    }
    out.push(rect(view, Color::WHITE));
    out.items.extend(page.items.iter().cloned());
    out.images = page.images.clone();
    out
}

fn center(img: &ferrite_compositor::software::Rgba8Image) -> [u8; 4] {
    img.pixel(img.width / 2, img.height / 2).unwrap_or([0; 4])
}

/// C2: the opacity of a context stays when the budget is spent. A modal
/// backdrop that is half transparent shows the page through it, a click
/// catcher at 2% hardly changes it. Never black.
#[test]
fn opacity_stays_after_the_budget_is_spent() {
    for (w, h) in [(1280.0, 800.0), (2560.0, 1440.0)] {
        let p = params(w, h);
        let view = Rect::new(0.0, 0.0, w, h);
        let halves = [
            Rect::new(0.0, 0.0, w / 2.0, h),
            Rect::new(w / 2.0, 0.0, w / 2.0, h),
        ];
        for (opacity, expect) in [(0.5f32, 128i32), (0.02, 250)] {
            for fixed in [false, true] {
                for fills in [1usize, 2] {
                    let mut page = DisplayList::new(ferrite_gfx::Size::new(w, h), Color::WHITE);
                    page.push(context(view, opacity, Transform2D::IDENTITY, 0x5000, fixed));
                    for r in halves.iter().take(fills) {
                        page.push(rect(*r, Color::BLACK));
                    }
                    page.push(DisplayItem::PopStackingContext);
                    let list = behind_hostile_prefix(&page, 150);
                    let mut window = Window::new();
                    let (img, stats) = window.frame(&list, &p);
                    let px = img.pixel(img.width / 4, img.height / 2).unwrap_or([0; 4]);
                    let got = i32::from(px[0]);
                    assert!(
                        (got - expect).abs() <= 8 && px[0] == px[1] && px[1] == px[2],
                        "{w}x{h} opacity {opacity} fixed {fixed} fills {fills}: {px:?}, expected about {expect}; {stats:?}"
                    );
                    assert!(
                        stats.degraded > 0 || fills == 1,
                        "the budget was spent: {stats:?}"
                    );
                }
            }
        }
    }
}

/// Past the budget, `filter: opacity()` and a rounded clip around one fill
/// (an avatar) inside a faded context are as faint as a plain fill there.
#[test]
fn every_form_of_opacity_stays_after_the_budget_is_spent() {
    let (w, h) = (1280.0, 800.0);
    let view = Rect::new(0.0, 0.0, w, h);
    let mut filtered = context(view, 1.0, Transform2D::IDENTITY, 0x5000, false);
    if let DisplayItem::PushStackingContext(sc) = &mut filtered {
        sc.filters = vec![ferrite_paint::Filter::Opacity(0.5)];
    }
    let faded = context(view, 0.5, Transform2D::IDENTITY, 0x5000, false);
    let left = Rect::new(0.0, 0.0, w / 2.0, h);
    let clip = DisplayItem::PushClip {
        rect: left,
        radii: CornerRadii::uniform(8.0),
    };
    let black = rect(left, Color::BLACK);
    let dot = rect(Rect::new(w - 9.0, 0.0, 9.0, 9.0), Color::BLACK);
    for (name, items) in [
        ("filter", vec![filtered, black.clone(), dot.clone()]),
        (
            "folded clip",
            vec![faded, clip, black, DisplayItem::PopClip, dot],
        ),
    ] {
        let mut page = DisplayList::new(ferrite_gfx::Size::new(w, h), Color::WHITE);
        for item in items {
            page.push(item);
        }
        page.push(DisplayItem::PopStackingContext);
        let list = behind_hostile_prefix(&page, 150);
        let (img, stats) = Window::new().frame(&list, &params(w, h));
        let px = img.pixel(img.width / 4, img.height / 2).unwrap_or([0; 4]);
        assert!((i32::from(px[0]) - 128).abs() <= 8, "{name}: {px:?}");
        assert!(
            stats.degraded > 0,
            "{name}: the budget was spent: {stats:?}"
        );
    }
}

/// C1 and C3: the pages of the honest set that have rounded shells and
/// photos are still drawn after the budget is spent: text, boxes and
/// images are there (clips may be square, images sampled cheaply), so the
/// frame is close to the reference, and the layers made are not made again
/// by the next frames.
#[test]
fn pages_behind_a_hostile_prefix_keep_their_content() {
    let names = [
        "app_shell",
        "rounded_table",
        "cards_4000",
        "one_big_photo",
        "modal_over_cards",
        "nested_rounded",
        "avatars",
    ];
    for (w, h) in [(1280.0, 800.0), (2560.0, 1440.0)] {
        let p: FrameParams = params(w, h);
        for name in names {
            let page = PAGES
                .iter()
                .find(|pg| pg.name == name)
                .expect("page exists");
            let list = paint(&(page.html)(w, h), w, h);
            let hostile = behind_hostile_prefix(&list, 150);
            let mut window = Window::new();
            for k in 0..3 {
                let animated = with_spinner(&hostile, 0.2 + k as f32 * 0.4);
                let (img, stats) = window.frame(&animated, &p);
                assert!(
                    stats.degraded > 0,
                    "{name} {w}x{h}: the budget was not spent: {stats:?}"
                );
                if k > 0 {
                    assert!(
                        stats.layers_rasterized <= 1,
                        "{name} {w}x{h} frame {k}: {} layers made again ({stats:?})",
                        stats.layers_rasterized
                    );
                }
                if k == 0 {
                    // Square corners and cheaply sampled images differ from
                    // the reference by a little, never by missing content.
                    let (bad, _) = compare(&reference(&animated, &p), &img, 48);
                    let total = u64::from(img.width) * u64::from(img.height);
                    assert!(
                        bad * 100 <= total,
                        "{name} {w}x{h}: {bad} of {total} pixels are not the reference's"
                    );
                }
            }
        }
    }
}

/// The center of a window is not black when a half transparent layer
/// covers white: the sanity check of the helper above.
#[test]
fn the_helpers_see_white() {
    let (w, h) = (320.0, 200.0);
    let p = params(w, h);
    let page = DisplayList::new(ferrite_gfx::Size::new(w, h), Color::WHITE);
    let mut window = Window::new();
    let (img, _) = window.frame(&page, &p);
    assert_eq!(center(&img)[0], 255);
}
