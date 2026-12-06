//! Renders a showcase display list (every item type, Ahem text) with the
//! software compositor and writes it as a PNG.
//!
//! ```text
//! cargo run -p ferrite-compositor --no-default-features --example render_demo -- \
//!     out.png [scale] [x y width height]
//! ```
//!
//! The optional viewport (CSS px) zooms into a region of the showcase.

use std::sync::Arc;

use ferrite_compositor::FrameParams;
use ferrite_compositor::software::render_to_png;
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{Color, CornerRadii, GlyphId, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, ConicGradient, DisplayItem, DisplayList,
    ExtendMode, Filter, Glyph, GlyphRun, GradientStop, ImageData, ImageKey, ImageRendering,
    LinearGradient, RadialGradient, ScrollId, StackingContext,
};

fn hex(rgb: u32) -> Color {
    Color::from_hex_rgb(rgb)
}

fn rect(dl: &mut DisplayList, r: Rect, radii: CornerRadii, color: Color) {
    dl.push(DisplayItem::Rect {
        rect: r,
        radii,
        color,
    });
}

fn side(width: f32, color: Color, style: BorderStyle) -> BorderSide {
    BorderSide {
        width,
        color,
        style,
    }
}

fn border(dl: &mut DisplayList, r: Rect, radii: CornerRadii, sides: [BorderSide; 4]) {
    dl.push(DisplayItem::Border(Border {
        rect: r,
        radii,
        top: sides[0],
        right: sides[1],
        bottom: sides[2],
        left: sides[3],
    }));
}

fn stops(list: &[(f32, u32)]) -> Vec<GradientStop> {
    list.iter()
        .map(|&(offset, c)| GradientStop {
            offset,
            color: hex(c),
        })
        .collect()
}

fn text(dl: &mut DisplayList, s: &str, x: f32, baseline: f32, size: f32, color: Color) {
    let glyphs: Vec<Glyph> = s
        .chars()
        .enumerate()
        .map(|(i, c)| Glyph {
            id: GlyphId(c as u32),
            origin: Point::new(x + i as f32 * size, baseline),
        })
        .collect();
    let width = s.chars().count() as f32 * size;
    dl.push(DisplayItem::Text(GlyphRun {
        font: AHEM_FONT_ID,
        size,
        color,
        glyphs,
        bounds: Rect::new(x, baseline - 0.8 * size, width, size),
        is_color: false,
    }));
}

fn checkerboard(n: u32, cell: u32) -> ImageData {
    let mut rgba = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let on = ((x / cell) + (y / cell)).is_multiple_of(2);
            let c: [u8; 4] = if on {
                [30, 60, 200, 255]
            } else {
                [250, 200, 40, 255]
            };
            rgba.extend_from_slice(&c);
        }
    }
    ImageData {
        width: n,
        height: n,
        rgba,
    }
}

fn showcase() -> DisplayList {
    let mut dl = DisplayList::new(Size::new(960.0, 760.0), Color::WHITE);
    let ell = CornerRadii {
        top_left: Size::new(30.0, 15.0),
        top_right: Size::new(10.0, 10.0),
        bottom_right: Size::new(40.0, 20.0),
        bottom_left: Size::new(0.0, 0.0),
    };

    // Row 1: fills and borders.
    rect(
        &mut dl,
        Rect::new(20.0, 20.0, 90.0, 70.0),
        CornerRadii::ZERO,
        hex(0xE53935),
    );
    rect(
        &mut dl,
        Rect::new(130.0, 20.0, 90.0, 70.0),
        ell,
        hex(0x43A047),
    );
    border(
        &mut dl,
        Rect::new(240.0, 20.0, 90.0, 70.0),
        CornerRadii::ZERO,
        [
            side(8.0, hex(0xE53935), BorderStyle::Solid),
            side(12.0, hex(0x1E88E5), BorderStyle::Solid),
            side(16.0, hex(0x43A047), BorderStyle::Solid),
            side(4.0, hex(0xFDD835), BorderStyle::Solid),
        ],
    );
    border(
        &mut dl,
        Rect::new(350.0, 20.0, 90.0, 70.0),
        CornerRadii::uniform(20.0),
        [
            side(8.0, hex(0xE53935), BorderStyle::Solid),
            side(8.0, hex(0x1E88E5), BorderStyle::Solid),
            side(8.0, hex(0x43A047), BorderStyle::Solid),
            side(8.0, hex(0xFDD835), BorderStyle::Solid),
        ],
    );
    let styles = [
        BorderStyle::Dashed,
        BorderStyle::Dotted,
        BorderStyle::Double,
        BorderStyle::Groove,
        BorderStyle::Ridge,
        BorderStyle::Inset,
        BorderStyle::Outset,
    ];
    for (i, st) in styles.iter().enumerate() {
        let x = 460.0 + (i % 4) as f32 * 120.0;
        let y = if i < 4 { 20.0 } else { 110.0 };
        let radii = if i % 2 == 0 {
            CornerRadii::ZERO
        } else {
            CornerRadii::uniform(18.0)
        };
        let c = hex(0x8E24AA);
        border(
            &mut dl,
            Rect::new(x, y, 100.0, 70.0),
            radii,
            [side(9.0, c, *st); 4],
        );
    }
    // Mixed styles / colors with elliptical radii.
    border(
        &mut dl,
        Rect::new(20.0, 110.0, 200.0, 70.0),
        ell,
        [
            side(10.0, hex(0xE53935), BorderStyle::Dashed),
            side(6.0, hex(0x1E88E5), BorderStyle::Dotted),
            side(10.0, hex(0x43A047), BorderStyle::Solid),
            side(14.0, hex(0xFB8C00), BorderStyle::Double),
        ],
    );
    border(
        &mut dl,
        Rect::new(240.0, 110.0, 200.0, 70.0),
        CornerRadii::uniform(35.0),
        [side(3.0, hex(0x37474F), BorderStyle::Dotted); 4],
    );

    // Row 2: gradients.
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(20.0, 200.0, 200.0, 100.0),
        radii: CornerRadii::uniform(12.0),
        start: Point::new(20.0, 200.0),
        end: Point::new(220.0, 300.0),
        stops: stops(&[
            (0.0, 0xE53935),
            (0.33, 0xFDD835),
            (0.66, 0x43A047),
            (1.0, 0x1E88E5),
        ]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(240.0, 200.0, 200.0, 100.0),
        radii: CornerRadii::ZERO,
        start: Point::new(240.0, 200.0),
        end: Point::new(260.0, 200.0),
        stops: stops(&[
            (0.0, 0x263238),
            (0.5, 0x263238),
            (0.5, 0xECEFF1),
            (1.0, 0xECEFF1),
        ]),
        extend: ExtendMode::Repeat,
    }));
    dl.push(DisplayItem::RadialGradient(RadialGradient {
        rect: Rect::new(460.0, 200.0, 200.0, 100.0),
        radii: CornerRadii::uniform(50.0),
        center: Point::new(560.0, 250.0),
        radius_x: 100.0,
        radius_y: 50.0,
        stops: stops(&[(0.0, 0xFFFFFF), (0.5, 0xFB8C00), (1.0, 0x6A1B9A)]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::ConicGradient(ConicGradient {
        rect: Rect::new(680.0, 200.0, 100.0, 100.0),
        radii: CornerRadii::uniform(50.0),
        center: Point::new(730.0, 250.0),
        angle: 0.0,
        stops: stops(&[
            (0.0, 0xE53935),
            (0.25, 0xFDD835),
            (0.5, 0x43A047),
            (0.75, 0x1E88E5),
            (1.0, 0xE53935),
        ]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::ConicGradient(ConicGradient {
        rect: Rect::new(800.0, 200.0, 140.0, 100.0),
        radii: CornerRadii::ZERO,
        center: Point::new(870.0, 250.0),
        angle: 0.3,
        stops: stops(&[
            (0.0, 0x000000),
            (0.0625, 0x000000),
            (0.0625, 0xFFFFFF),
            (0.125, 0xFFFFFF),
        ]),
        extend: ExtendMode::Repeat,
    }));

    // Row 3: box shadows.
    let shadow =
        |rect: Rect, radii: CornerRadii, offset: Point, blur: f32, spread: f32, inset: bool| {
            DisplayItem::BoxShadow(BoxShadow {
                rect,
                radii,
                offset,
                blur_radius: blur,
                spread,
                color: Color::new(0.0, 0.0, 0.0, 0.6),
                inset,
            })
        };
    let b1 = Rect::new(40.0, 340.0, 120.0, 80.0);
    dl.push(shadow(
        b1,
        CornerRadii::ZERO,
        Point::new(8.0, 8.0),
        16.0,
        0.0,
        false,
    ));
    rect(&mut dl, b1, CornerRadii::ZERO, hex(0xFFF9C4));
    let b2 = Rect::new(210.0, 340.0, 120.0, 80.0);
    dl.push(shadow(
        b2,
        CornerRadii::uniform(20.0),
        Point::ZERO,
        8.0,
        10.0,
        false,
    ));
    rect(&mut dl, b2, CornerRadii::uniform(20.0), hex(0xB3E5FC));
    let b3 = Rect::new(380.0, 340.0, 120.0, 80.0);
    rect(&mut dl, b3, CornerRadii::uniform(16.0), hex(0xFFFFFF));
    dl.push(shadow(
        b3,
        CornerRadii::uniform(16.0),
        Point::new(6.0, 6.0),
        12.0,
        0.0,
        true,
    ));
    let b4 = Rect::new(550.0, 340.0, 120.0, 80.0);
    rect(&mut dl, b4, ell, hex(0xC8E6C9));
    dl.push(shadow(b4, ell, Point::ZERO, 0.0, 12.0, true));
    let b5 = Rect::new(720.0, 340.0, 120.0, 80.0);
    dl.push(DisplayItem::BoxShadow(BoxShadow {
        rect: b5,
        radii: CornerRadii::uniform(40.0),
        offset: Point::new(0.0, 10.0),
        blur_radius: 30.0,
        spread: -5.0,
        color: Color::new(0.1, 0.2, 0.9, 0.8),
        inset: false,
    }));
    rect(&mut dl, b5, CornerRadii::uniform(40.0), hex(0xFFFFFF));

    // Row 4: text, images.
    text(&mut dl, "Ahem Ép", 20.0, 490.0, 20.0, hex(0x212121));
    text(&mut dl, "XXXX", 20.5, 520.0, 10.0, hex(0xD81B60));
    text(
        &mut dl,
        "x x",
        20.25,
        545.0,
        16.0,
        Color::new(0.1, 0.3, 0.9, 0.5),
    );
    dl.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: Rect::new(0.0, 0.0, 120.0, 30.0),
        transform: Transform2D::rotation(-0.35).then(&Transform2D::translation(200.0, 520.0)),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: vec![],
        id: 1,
        fixed: false,
        isolate: false,
    }));
    text(&mut dl, "ROT", 0.0, 20.0, 20.0, hex(0x00897B));
    dl.push(DisplayItem::PopStackingContext);

    let key = ImageKey(1);
    dl.images.insert(key, Arc::new(checkerboard(8, 2)));
    dl.push(DisplayItem::Image {
        rect: Rect::new(320.0, 450.0, 100.0, 100.0),
        clip: Rect::new(320.0, 450.0, 100.0, 100.0),
        radii: CornerRadii::ZERO,
        image: key,
        rendering: ImageRendering::Pixelated,
    });
    dl.push(DisplayItem::Image {
        rect: Rect::new(440.0, 450.0, 100.0, 100.0),
        clip: Rect::new(440.0, 450.0, 100.0, 100.0),
        radii: CornerRadii::uniform(50.0),
        image: key,
        rendering: ImageRendering::Smooth,
    });

    // Row 5: groups, blends, filters, clips.
    let group = |id: u64, bounds: Rect, opacity: f32, blend: BlendMode, filters: Vec<Filter>| {
        DisplayItem::PushStackingContext(StackingContext {
            bounds,
            transform: Transform2D::IDENTITY,
            opacity,
            blend_mode: blend,
            filters,
            id,
            fixed: false,
            isolate: false,
        })
    };
    // Group opacity vs per-item opacity.
    dl.push(group(
        2,
        Rect::new(560.0, 440.0, 120.0, 120.0),
        0.5,
        BlendMode::Normal,
        vec![],
    ));
    rect(
        &mut dl,
        Rect::new(560.0, 440.0, 80.0, 80.0),
        CornerRadii::ZERO,
        hex(0xE53935),
    );
    rect(
        &mut dl,
        Rect::new(600.0, 480.0, 80.0, 80.0),
        CornerRadii::ZERO,
        hex(0x1E88E5),
    );
    dl.push(DisplayItem::PopStackingContext);
    // Multiply blend over a gradient.
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(700.0, 440.0, 240.0, 120.0),
        radii: CornerRadii::ZERO,
        start: Point::new(700.0, 0.0),
        end: Point::new(940.0, 0.0),
        stops: stops(&[(0.0, 0xFFFFFF), (1.0, 0x00BCD4)]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(group(
        3,
        Rect::new(710.0, 450.0, 100.0, 100.0),
        1.0,
        BlendMode::Multiply,
        vec![],
    ));
    rect(
        &mut dl,
        Rect::new(710.0, 450.0, 100.0, 100.0),
        CornerRadii::uniform(50.0),
        hex(0xFF7043),
    );
    dl.push(DisplayItem::PopStackingContext);
    dl.push(group(
        4,
        Rect::new(830.0, 460.0, 80.0, 80.0),
        1.0,
        BlendMode::Normal,
        vec![Filter::Blur(4.0)],
    ));
    rect(
        &mut dl,
        Rect::new(830.0, 460.0, 80.0, 80.0),
        CornerRadii::ZERO,
        hex(0x5E35B1),
    );
    dl.push(DisplayItem::PopStackingContext);

    // Nested rounded clips + rotated rounded clip.
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(20.0, 590.0, 160.0, 150.0),
        radii: CornerRadii::uniform(40.0),
    });
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(60.0, 560.0, 200.0, 200.0),
        radii: CornerRadii::uniform(100.0),
    });
    rect(
        &mut dl,
        Rect::new(0.0, 560.0, 300.0, 200.0),
        CornerRadii::ZERO,
        hex(0x3949AB),
    );
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: Rect::new(-60.0, -60.0, 120.0, 120.0),
        transform: Transform2D::rotation(0.5).then(&Transform2D::translation(340.0, 665.0)),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: vec![],
        id: 5,
        fixed: false,
        isolate: false,
    }));
    dl.push(DisplayItem::PushClip {
        rect: Rect::new(-50.0, -50.0, 100.0, 100.0),
        radii: CornerRadii::uniform(20.0),
    });
    dl.push(DisplayItem::LinearGradient(LinearGradient {
        rect: Rect::new(-60.0, -60.0, 120.0, 120.0),
        radii: CornerRadii::ZERO,
        start: Point::new(0.0, -60.0),
        end: Point::new(0.0, 60.0),
        stops: stops(&[(0.0, 0xFDD835), (1.0, 0xE53935)]),
        extend: ExtendMode::Clamp,
    }));
    dl.push(DisplayItem::PopClip);
    dl.push(DisplayItem::PopStackingContext);
    // Filters: grayscale + drop-shadow on a group.
    dl.push(group(
        6,
        Rect::new(440.0, 600.0, 220.0, 120.0),
        1.0,
        BlendMode::Normal,
        vec![
            Filter::DropShadow {
                offset: Point::new(6.0, 6.0),
                blur: 3.0,
                color: Color::new(0.0, 0.0, 0.0, 0.7),
            },
            Filter::Grayscale(0.5),
        ],
    ));
    rect(
        &mut dl,
        Rect::new(450.0, 610.0, 90.0, 90.0),
        CornerRadii::uniform(20.0),
        hex(0x43A047),
    );
    text(&mut dl, "AB", 555.0, 670.0, 40.0, hex(0xE53935));
    dl.push(DisplayItem::PopStackingContext);
    // Hue rotate / invert / sepia swatches.
    for (i, f) in [
        Filter::HueRotate(2.0),
        Filter::Invert(1.0),
        Filter::Sepia(1.0),
    ]
    .into_iter()
    .enumerate()
    {
        let r = Rect::new(700.0 + i as f32 * 80.0, 600.0, 60.0, 60.0);
        dl.push(group(10 + i as u64, r, 1.0, BlendMode::Normal, vec![f]));
        rect(&mut dl, r, CornerRadii::ZERO, hex(0x1E88E5));
        dl.push(DisplayItem::PopStackingContext);
    }
    // A scroll frame: a 220×50 window onto taller striped content, scrolled
    // down by 30px.
    dl.push(DisplayItem::PushScrollFrame {
        id: ScrollId(1),
        clip: Rect::new(700.0, 680.0, 240.0, 60.0),
        content_size: Size::new(240.0, 300.0),
        offset: Point::new(0.0, 30.0),
    });
    for i in 0..10 {
        let color = if i % 2 == 0 {
            hex(0x90A4AE)
        } else {
            hex(0xECEFF1)
        };
        rect(
            &mut dl,
            Rect::new(700.0, 680.0 + i as f32 * 15.0, 240.0, 15.0),
            CornerRadii::ZERO,
            color,
        );
    }
    text(&mut dl, "scroll", 710.0, 740.0, 12.0, hex(0x263238));
    dl.push(DisplayItem::PopScrollFrame);
    dl
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: render_demo <out.png> [scale] [x y width height]");
        std::process::exit(2);
    };
    let rest: Vec<f32> = args.filter_map(|s| s.parse::<f32>().ok()).collect();
    let scale = rest.first().copied().unwrap_or(1.0);
    // Optional viewport (CSS px) to zoom into a region of the showcase.
    let viewport = match rest.get(1..5) {
        Some([x, y, w, h]) => Rect::new(*x, *y, *w, *h),
        _ => Rect::new(0.0, 0.0, 960.0, 760.0),
    };
    let dl = showcase();
    let params = FrameParams {
        viewport,
        scale,
        clear_color: Color::from_hex_rgb(0xFAFAFA),
    };
    let started = std::time::Instant::now();
    let png = match render_to_png(&dl, &params, Arc::new(AhemFont)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("render failed: {e}");
            std::process::exit(1);
        }
    };
    let elapsed = started.elapsed();
    if let Err(e) = std::fs::write(&path, png) {
        eprintln!("cannot write {path}: {e}");
        std::process::exit(1);
    }
    println!("wrote {path} in {elapsed:?}");
}
