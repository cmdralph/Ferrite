//! Display lists of honest pages: what real sites paint, at a 1280x800
//! viewport, to be composited at scale 2 through the capabilities of the GPUI
//! backend. Each one must be drawn without any simplification on a cold
//! frame (`tests/honest_pages.rs`) and is timed by `examples/worst_case.rs`.
#![allow(dead_code)]

use std::sync::Arc;

use ferrite_gfx::test_font::AHEM_FONT_ID;
use ferrite_gfx::{Color, CornerRadii, GlyphId, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, BoxShadow, ConicGradient, DisplayItem, DisplayList, ExtendMode, Filter, Glyph,
    GlyphRun, GradientStop, ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient,
    StackingContext,
};

pub const VIEW: Rect = Rect::new(0.0, 0.0, 1280.0, 800.0);

pub fn list() -> DisplayList {
    DisplayList::new(Size::new(VIEW.width(), VIEW.height()), Color::WHITE)
}

fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgba8(r, g, b, 255)
}

fn fill(rect: Rect, radii: CornerRadii, color: Color) -> DisplayItem {
    DisplayItem::Rect { rect, radii, color }
}

/// Eight stops of a page-like palette, evenly spaced.
fn eight_stops() -> Vec<GradientStop> {
    [
        (250, 120, 90),
        (250, 200, 80),
        (140, 220, 110),
        (60, 190, 200),
        (70, 120, 230),
        (140, 90, 220),
        (220, 90, 180),
        (250, 120, 90),
    ]
    .iter()
    .enumerate()
    .map(|(i, (r, g, b))| GradientStop {
        offset: i as f32 / 7.0,
        color: rgb(*r, *g, *b),
    })
    .collect()
}

pub fn radial() -> DisplayItem {
    DisplayItem::RadialGradient(RadialGradient {
        rect: VIEW,
        radii: CornerRadii::ZERO,
        center: Point::new(640.0, 400.0),
        radius_x: 760.0,
        radius_y: 480.0,
        stops: eight_stops(),
        extend: ExtendMode::Clamp,
    })
}

pub fn conic() -> DisplayItem {
    DisplayItem::ConicGradient(ConicGradient {
        rect: VIEW,
        radii: CornerRadii::ZERO,
        center: Point::new(640.0, 400.0),
        angle: 0.3,
        stops: eight_stops(),
        extend: ExtendMode::Clamp,
    })
}

/// A diagonal linear gradient (not along a pixel axis).
pub fn linear() -> DisplayItem {
    DisplayItem::LinearGradient(LinearGradient {
        rect: VIEW,
        radii: CornerRadii::ZERO,
        start: Point::new(100.0, 0.0),
        end: Point::new(1180.0, 800.0),
        stops: eight_stops(),
        extend: ExtendMode::Clamp,
    })
}

fn translucent(item: DisplayItem) -> DisplayItem {
    match item {
        DisplayItem::RadialGradient(mut g) => {
            for s in &mut g.stops {
                s.color.a = 0.6;
            }
            DisplayItem::RadialGradient(g)
        }
        other => other,
    }
}

pub fn single(item: DisplayItem) -> DisplayList {
    let mut dl = list();
    dl.push(item);
    dl
}

/// Two full-viewport gradients, the second translucent over the first.
pub fn stacked(first: DisplayItem, second: DisplayItem) -> DisplayList {
    let mut dl = list();
    dl.push(first);
    dl.push(translucent(second));
    dl
}

fn glyphs(n: usize, size: f32, origin: Point, color: Color) -> GlyphRun {
    GlyphRun {
        font: AHEM_FONT_ID,
        size,
        color,
        glyphs: (0..n)
            .map(|i| Glyph {
                id: GlyphId(u32::from(b'X')),
                origin: Point::new(origin.x + i as f32 * size, origin.y),
            })
            .collect(),
        bounds: Rect::new(origin.x, origin.y - size, n as f32 * size, size * 1.5),
        is_color: false,
    }
}

fn context(opacity: f32, blend: BlendMode, filters: Vec<Filter>, bounds: Rect) -> DisplayItem {
    DisplayItem::PushStackingContext(StackingContext {
        bounds,
        transform: Transform2D::IDENTITY,
        opacity,
        blend_mode: blend,
        filters,
        id: 1,
        fixed: false,
        isolate: false,
    })
}

/// A full-viewport rounded container (overflow clip) holding rounded cards,
/// each with a blurred box shadow and its own overflow clip.
pub fn cards() -> DisplayList {
    let mut dl = list();
    let page = Rect::new(0.0, 0.0, 1280.0, 800.0);
    dl.push(DisplayItem::PushClip {
        rect: page,
        radii: CornerRadii::uniform(24.0),
    });
    dl.push(fill(page, CornerRadii::ZERO, rgb(240, 242, 246)));
    for row in 0..3 {
        for col in 0..4 {
            let card = Rect::new(
                32.0 + col as f32 * 305.0,
                32.0 + row as f32 * 250.0,
                277.0,
                218.0,
            );
            dl.push(DisplayItem::BoxShadow(BoxShadow {
                rect: card,
                radii: CornerRadii::uniform(16.0),
                offset: Point::new(0.0, 6.0),
                blur_radius: 24.0,
                spread: 0.0,
                color: Color::from_rgba8(0, 0, 0, 60),
                inset: false,
            }));
            dl.push(DisplayItem::PushClip {
                rect: card,
                radii: CornerRadii::uniform(16.0),
            });
            dl.push(fill(card, CornerRadii::ZERO, rgb(255, 255, 255)));
            dl.push(fill(
                Rect::new(card.x(), card.y(), card.width(), 100.0),
                CornerRadii::ZERO,
                rgb(90 + 40 * col as u8, 140, 200 - 30 * row as u8),
            ));
            dl.push(DisplayItem::Text(glyphs(
                8,
                16.0,
                Point::new(card.x() + 16.0, card.y() + 140.0),
                Color::BLACK,
            )));
            dl.push(DisplayItem::PopClip);
        }
    }
    dl.push(DisplayItem::PopClip);
    dl
}

/// Four nested near-full-viewport rounded overflow clips.
pub fn nested_clips() -> DisplayList {
    let mut dl = list();
    for i in 0..4 {
        let d = i as f32 * 4.0;
        let r = Rect::new(d, d, VIEW.width() - 2.0 * d, VIEW.height() - 2.0 * d);
        dl.push(DisplayItem::PushClip {
            rect: r,
            radii: CornerRadii::uniform(28.0 - 4.0 * i as f32),
        });
        dl.push(fill(r, CornerRadii::ZERO, rgb(40 + 50 * i as u8, 90, 180)));
    }
    for _ in 0..4 {
        dl.push(DisplayItem::PopClip);
    }
    dl
}

/// A full-viewport opacity group with a gradient and text.
pub fn opacity_group() -> DisplayList {
    let mut dl = list();
    dl.push(context(0.85, BlendMode::Normal, vec![], VIEW));
    dl.push(radial());
    dl.push(DisplayItem::Text(glyphs(
        20,
        48.0,
        Point::new(80.0, 200.0),
        Color::WHITE,
    )));
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// A page with a box blurred by 20 px (`filter: blur(20px)`) in the middle,
/// and a blending box over it whose layer holds its backdrop.
pub fn blurred_backdrop() -> DisplayList {
    let mut dl = list();
    let boxr = Rect::new(340.0, 100.0, 600.0, 600.0);
    dl.push(fill(VIEW, CornerRadii::ZERO, rgb(230, 235, 245)));
    dl.push(context(
        1.0,
        BlendMode::Normal,
        vec![Filter::Blur(20.0)],
        boxr,
    ));
    dl.push(fill(boxr, CornerRadii::uniform(20.0), rgb(60, 110, 220)));
    dl.push(DisplayItem::PopStackingContext);
    dl.push(context(1.0, BlendMode::Multiply, vec![], boxr));
    dl.push(fill(
        Rect::new(400.0, 160.0, 480.0, 480.0),
        CornerRadii::ZERO,
        rgb(250, 200, 120),
    ));
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// A full-viewport image with a rounded clip and `filter: brightness(1.2)`.
pub fn filtered_image() -> DisplayList {
    let mut dl = list();
    let (w, h) = (1280u32, 800u32);
    let rgba: Vec<u8> = (0..(w * h) as usize)
        .flat_map(|i| {
            let (x, y) = (i % w as usize, i / w as usize);
            [(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255]
        })
        .collect();
    if let Some(img) = ImageData::new(w, h, rgba) {
        dl.images.insert(ImageKey(1), Arc::new(img));
    }
    dl.push(context(
        1.0,
        BlendMode::Normal,
        vec![Filter::Brightness(1.2)],
        VIEW,
    ));
    dl.push(DisplayItem::PushClip {
        rect: VIEW,
        radii: CornerRadii::uniform(32.0),
    });
    dl.push(DisplayItem::Image {
        rect: VIEW,
        clip: VIEW,
        radii: CornerRadii::ZERO,
        image: ImageKey(1),
        rendering: ImageRendering::Auto,
    });
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopStackingContext);
    dl
}

/// A page with several of the above at once, as real pages have: a
/// gradient behind rounded cards with shadows, and a blurred box with a
/// blended one over it. All layers are cold on the first frame.
pub fn kitchen_sink() -> DisplayList {
    let mut dl = single(radial());
    for page in [cards(), blurred_backdrop()] {
        dl.items.extend(page.items);
        dl.images.extend(page.images);
    }
    dl
}

/// Every honest page: name and list.
pub fn pages() -> Vec<(&'static str, DisplayList)> {
    vec![
        ("radial_8", single(radial())),
        ("conic_8", single(conic())),
        ("linear_8", single(linear())),
        ("radial_over_conic", stacked(conic(), radial())),
        ("conic_over_linear", stacked(linear(), conic())),
        ("cards", cards()),
        ("nested_clips_4", nested_clips()),
        ("opacity_group", opacity_group()),
        ("blurred_backdrop", blurred_backdrop()),
        ("filtered_image", filtered_image()),
        ("kitchen_sink", kitchen_sink()),
    ]
}
