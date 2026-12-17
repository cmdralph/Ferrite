//! A one-time differential run (pass 5): random lists of nested clips,
//! groups and transforms, rendered by the software backend, so that two
//! versions of the backend can be compared pixel for pixel. Set
//! `FERRITE_DIFF_OUT` to a directory to write `seed-N.rgba` (the raw
//! pixels) for each of `FERRITE_DIFF_SEEDS` seeds (default 300); the same
//! file, run in another checkout, writes the same lists. Without the
//! variable the lists are only rendered (they must not panic).

use std::sync::Arc;

use ferrite_compositor::FrameParams;
use ferrite_compositor::software::render;
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{Color, CornerRadii, GlyphId, Point, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, DisplayItem, DisplayList, ExtendMode, Filter, Glyph, GlyphRun, GradientStop,
    LinearGradient, StackingContext,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn unit(&mut self) -> f32 {
        (self.next() % 10_000) as f32 / 10_000.0
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
    fn color(&mut self) -> Color {
        Color::from_rgba8(
            self.below(256) as u8,
            self.below(256) as u8,
            self.below(256) as u8,
            if self.below(3) == 0 {
                self.below(256) as u8
            } else {
                255
            },
        )
    }
}

const W: f32 = 96.0;
const H: f32 = 72.0;

fn rect_in(rng: &mut Rng, outer: Rect) -> Rect {
    let w = rng.range(4.0, outer.width().max(5.0));
    let h = rng.range(4.0, outer.height().max(5.0));
    Rect::new(
        outer.x() + rng.range(0.0, (outer.width() - w).max(0.0)),
        outer.y() + rng.range(0.0, (outer.height() - h).max(0.0)),
        w,
        h,
    )
}

fn radii(rng: &mut Rng, r: Rect) -> CornerRadii {
    match rng.below(4) {
        0 => CornerRadii::ZERO,
        1 => CornerRadii::uniform(rng.range(1.0, r.width().min(r.height()) / 2.0)),
        _ => CornerRadii::uniform(rng.range(1.0, 14.0)),
    }
}

fn leaf(rng: &mut Rng, list: &mut DisplayList, area: Rect) {
    let r = rect_in(rng, area);
    match rng.below(6) {
        0 => {
            let g = LinearGradient {
                rect: r,
                radii: radii(rng, r),
                start: Point::new(r.x(), r.y()),
                end: Point::new(r.max_x(), r.max_y()),
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: rng.color(),
                    },
                    GradientStop {
                        offset: 1.0,
                        color: rng.color(),
                    },
                ],
                extend: ExtendMode::Clamp,
            };
            list.push(DisplayItem::LinearGradient(g));
        }
        1 => {
            let glyphs = (0..3)
                .map(|i| Glyph {
                    id: GlyphId(u32::from(b'X')),
                    origin: Point::new(r.x() + i as f32 * 8.0, r.y() + 8.0),
                })
                .collect();
            list.push(DisplayItem::Text(GlyphRun {
                font: AHEM_FONT_ID,
                size: 8.0,
                color: rng.color(),
                glyphs,
                bounds: Rect::new(r.x(), r.y(), 24.0, 8.0),
                is_color: false,
            }));
        }
        _ => {
            let rd = radii(rng, r);
            let color = rng.color();
            list.push(DisplayItem::Rect {
                rect: r,
                radii: rd,
                color,
            });
        }
    }
}

fn nest(rng: &mut Rng, list: &mut DisplayList, area: Rect, depth: u32, id: &mut u64) {
    for _ in 0..1 + rng.below(3) {
        match if depth >= 4 { 0 } else { rng.below(7) } {
            0 | 1 => leaf(rng, list, area),
            2 | 3 => {
                let r = rect_in(rng, area);
                let rd = radii(rng, r);
                list.push(DisplayItem::PushClip { rect: r, radii: rd });
                nest(rng, list, r, depth + 1, id);
                list.push(DisplayItem::PopClip);
            }
            _ => {
                *id += 1;
                let r = rect_in(rng, area);
                let transform = match rng.below(4) {
                    0 => Transform2D::IDENTITY,
                    1 => Transform2D::translation(rng.range(-6.0, 6.0), rng.range(-6.0, 6.0)),
                    2 => Transform2D::translation(
                        -r.x() - r.width() / 2.0,
                        -r.y() - r.height() / 2.0,
                    )
                    .then(&Transform2D::rotation(rng.range(-0.6, 0.6)))
                    .then(&Transform2D::translation(
                        r.x() + r.width() / 2.0,
                        r.y() + r.height() / 2.0,
                    )),
                    _ => Transform2D::translation(-r.x(), -r.y())
                        .then(&Transform2D::scaling(
                            rng.range(0.6, 1.4),
                            rng.range(0.6, 1.4),
                        ))
                        .then(&Transform2D::translation(r.x(), r.y())),
                };
                let filters = match rng.below(5) {
                    0 => vec![Filter::Blur(rng.range(0.5, 3.0))],
                    1 => vec![Filter::Grayscale(rng.range(0.2, 1.0))],
                    _ => vec![],
                };
                list.push(DisplayItem::PushStackingContext(StackingContext {
                    bounds: r,
                    transform,
                    opacity: if rng.below(3) == 0 {
                        1.0
                    } else {
                        rng.range(0.1, 1.0)
                    },
                    blend_mode: if rng.below(8) == 0 {
                        BlendMode::Multiply
                    } else {
                        BlendMode::Normal
                    },
                    filters,
                    id: *id,
                    fixed: false,
                    isolate: false,
                }));
                nest(rng, list, r, depth + 1, id);
                list.push(DisplayItem::PopStackingContext);
            }
        }
    }
}

fn random_list(seed: u64) -> DisplayList {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut list = DisplayList::new(Size::new(W, H), Color::WHITE);
    let area = Rect::new(0.0, 0.0, W, H);
    let mut id = 0;
    for _ in 0..3 {
        nest(&mut rng, &mut list, area, 0, &mut id);
    }
    list
}

#[test]
fn random_nested_lists_render_the_same_in_every_version() {
    let seeds: u64 = std::env::var("FERRITE_DIFF_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let out = std::env::var_os("FERRITE_DIFF_OUT").map(std::path::PathBuf::from);
    for seed in 0..seeds {
        let list = random_list(seed);
        assert!(list.validate().is_ok(), "seed {seed}");
        let p = FrameParams {
            viewport: Rect::new(0.0, 0.0, W, H),
            scale: 1.5,
            clear_color: Color::WHITE,
        };
        let img = render(&list, &p, Arc::new(AhemFont));
        if let Some(dir) = &out {
            let name = dir.join(format!("seed-{seed}.rgba"));
            assert!(std::fs::write(&name, &img.data).is_ok(), "{name:?}");
        }
    }
}
