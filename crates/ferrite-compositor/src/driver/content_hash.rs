//! A content hash of a run of display items, for the layer cache.
//!
//! Every field of every item goes in as its bits, so the cost is a few
//! nanoseconds an item and a nanosecond or two a gradient stop or glyph:
//! whatever a list holds, hashing it costs about as much as walking it. (It
//! was the items formatted with `Debug`, which costs a hundred nanoseconds a
//! float: a gradient with 65,536 stops took 3 ms to hash, and a list of a
//! million items most of a second, on every frame, cached or not.)
//!
//! Each item type is taken apart by name, with no `..`, so a field added to
//! one stops this from compiling until it is hashed too.

use ferrite_gfx::{Color, CornerRadii, Point, Rect, Transform2D};
use ferrite_paint::display_list::{
    Border, BorderSide, BoxShadow, ClipPath, ConicGradient, Glyph, GlyphRun, GradientStop,
    LinearGradient, PathVerb, RadialGradient, StickyFrame,
};
use ferrite_paint::{DisplayItem, Filter, StackingContext};

/// Mixes words into a 64-bit state (multiply and fold: not for anything
/// where an attacker picks the collision, only for telling frames apart).
struct Mix(u64);

impl Mix {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;

    fn new() -> Self {
        Mix(0xCBF2_9CE4_8422_2325)
    }

    fn word(&mut self, w: u64) {
        let x = (self.0 ^ w).wrapping_mul(Self::K);
        self.0 = x ^ (x >> 32);
    }

    fn tag(&mut self, t: u64) {
        self.word(t);
    }

    fn f(&mut self, v: f32) {
        self.word(u64::from(v.to_bits()));
    }

    /// Two floats in one word.
    fn f2(&mut self, a: f32, b: f32) {
        self.word(u64::from(a.to_bits()) | (u64::from(b.to_bits()) << 32));
    }

    fn point(&mut self, p: &Point) {
        self.f2(p.x, p.y);
    }

    fn rect(&mut self, r: &Rect) {
        self.f2(r.origin.x, r.origin.y);
        self.f2(r.size.width, r.size.height);
    }

    fn radii(&mut self, r: &CornerRadii) {
        let CornerRadii {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        } = r;
        for s in [top_left, top_right, bottom_right, bottom_left] {
            self.f2(s.width, s.height);
        }
    }

    fn color(&mut self, c: &Color) {
        let Color { r, g, b, a } = c;
        self.f2(*r, *g);
        self.f2(*b, *a);
    }

    fn transform(&mut self, t: &Transform2D) {
        let Transform2D { a, b, c, d, e, f } = t;
        self.f2(*a, *b);
        self.f2(*c, *d);
        self.f2(*e, *f);
    }

    fn stops(&mut self, stops: &[GradientStop]) {
        self.word(stops.len() as u64);
        for s in stops {
            let GradientStop { offset, color } = s;
            self.f2(*offset, color.r);
            self.f2(color.g, color.b);
            self.f(color.a);
        }
    }

    fn border_side(&mut self, s: &BorderSide) {
        let BorderSide {
            width,
            color,
            style,
        } = s;
        self.f(*width);
        self.color(color);
        self.word(*style as u64);
    }

    fn border(&mut self, b: &Border) {
        let Border {
            rect,
            radii,
            top,
            right,
            bottom,
            left,
        } = b;
        self.rect(rect);
        self.radii(radii);
        for s in [top, right, bottom, left] {
            self.border_side(s);
        }
    }

    fn linear(&mut self, g: &LinearGradient) {
        let LinearGradient {
            rect,
            radii,
            start,
            end,
            stops,
            extend,
        } = g;
        self.rect(rect);
        self.radii(radii);
        self.point(start);
        self.point(end);
        self.word(*extend as u64);
        self.stops(stops);
    }

    fn radial(&mut self, g: &RadialGradient) {
        let RadialGradient {
            rect,
            radii,
            center,
            radius_x,
            radius_y,
            stops,
            extend,
        } = g;
        self.rect(rect);
        self.radii(radii);
        self.point(center);
        self.f2(*radius_x, *radius_y);
        self.word(*extend as u64);
        self.stops(stops);
    }

    fn conic(&mut self, g: &ConicGradient) {
        let ConicGradient {
            rect,
            radii,
            center,
            angle,
            stops,
            extend,
        } = g;
        self.rect(rect);
        self.radii(radii);
        self.point(center);
        self.f(*angle);
        self.word(*extend as u64);
        self.stops(stops);
    }

    fn shadow(&mut self, s: &BoxShadow) {
        let BoxShadow {
            rect,
            radii,
            offset,
            blur_radius,
            spread,
            color,
            inset,
        } = s;
        self.rect(rect);
        self.radii(radii);
        self.point(offset);
        self.f2(*blur_radius, *spread);
        self.color(color);
        self.word(u64::from(*inset));
    }

    fn run(&mut self, r: &GlyphRun) {
        let GlyphRun {
            font,
            size,
            color,
            glyphs,
            bounds,
            is_color,
        } = r;
        self.word(u64::from(font.0));
        self.f(*size);
        self.color(color);
        self.rect(bounds);
        self.word(u64::from(*is_color));
        self.word(glyphs.len() as u64);
        for g in glyphs {
            let Glyph { id, origin } = g;
            self.word(u64::from(id.0));
            self.point(origin);
        }
    }

    fn path(&mut self, p: &ClipPath) {
        let ClipPath {
            verbs,
            fill_rule,
            bounds,
        } = p;
        self.word(*fill_rule as u64);
        self.rect(bounds);
        self.word(verbs.len() as u64);
        for v in verbs {
            match v {
                PathVerb::MoveTo(a) => {
                    self.tag(1);
                    self.point(a);
                }
                PathVerb::LineTo(a) => {
                    self.tag(2);
                    self.point(a);
                }
                PathVerb::QuadTo(a, b) => {
                    self.tag(3);
                    self.point(a);
                    self.point(b);
                }
                PathVerb::CubicTo(a, b, c) => {
                    self.tag(4);
                    self.point(a);
                    self.point(b);
                    self.point(c);
                }
                PathVerb::Close => self.tag(5),
            }
        }
    }

    fn filter(&mut self, f: &Filter) {
        match f {
            Filter::Blur(v) => {
                self.tag(1);
                self.f(*v);
            }
            Filter::Brightness(v) => {
                self.tag(2);
                self.f(*v);
            }
            Filter::Contrast(v) => {
                self.tag(3);
                self.f(*v);
            }
            Filter::Grayscale(v) => {
                self.tag(4);
                self.f(*v);
            }
            Filter::HueRotate(v) => {
                self.tag(5);
                self.f(*v);
            }
            Filter::Invert(v) => {
                self.tag(6);
                self.f(*v);
            }
            Filter::Opacity(v) => {
                self.tag(7);
                self.f(*v);
            }
            Filter::Saturate(v) => {
                self.tag(8);
                self.f(*v);
            }
            Filter::Sepia(v) => {
                self.tag(9);
                self.f(*v);
            }
            Filter::DropShadow {
                offset,
                blur,
                color,
            } => {
                self.tag(10);
                self.point(offset);
                self.f(*blur);
                self.color(color);
            }
        }
    }

    fn context(&mut self, c: &StackingContext) {
        let StackingContext {
            bounds,
            transform,
            opacity,
            blend_mode,
            filters,
            id,
            isolate,
            fixed,
        } = c;
        self.rect(bounds);
        self.transform(transform);
        self.f(*opacity);
        self.word(*blend_mode as u64);
        self.word(filters.len() as u64);
        for f in filters {
            self.filter(f);
        }
        self.word(*id);
        self.word(u64::from(*isolate) | (u64::from(*fixed) << 1));
    }

    fn sticky(&mut self, s: &StickyFrame) {
        let StickyFrame {
            id,
            scroll,
            scrollport,
            sticky_rect,
            containing_rect,
            insets,
        } = s;
        self.word(*id);
        self.word(scroll.map_or(0, |s| s.0.wrapping_add(1)));
        match scrollport {
            Some(r) => {
                self.tag(1);
                self.rect(r);
            }
            None => self.tag(0),
        }
        self.rect(sticky_rect);
        self.rect(containing_rect);
        for i in insets {
            match i {
                Some(v) => {
                    self.tag(1);
                    self.f(*v);
                }
                None => self.tag(0),
            }
        }
    }

    fn item(&mut self, item: &DisplayItem) {
        match item {
            DisplayItem::Rect { rect, radii, color } => {
                self.tag(1);
                self.rect(rect);
                self.radii(radii);
                self.color(color);
            }
            DisplayItem::Border(b) => {
                self.tag(2);
                self.border(b);
            }
            DisplayItem::LinearGradient(g) => {
                self.tag(3);
                self.linear(g);
            }
            DisplayItem::RadialGradient(g) => {
                self.tag(4);
                self.radial(g);
            }
            DisplayItem::ConicGradient(g) => {
                self.tag(5);
                self.conic(g);
            }
            DisplayItem::BoxShadow(s) => {
                self.tag(6);
                self.shadow(s);
            }
            DisplayItem::Text(r) => {
                self.tag(7);
                self.run(r);
            }
            DisplayItem::Image {
                rect,
                clip,
                radii,
                image,
                rendering,
            } => {
                self.tag(8);
                self.rect(rect);
                self.rect(clip);
                self.radii(radii);
                self.word(image.0);
                self.word(*rendering as u64);
            }
            DisplayItem::PushClip { rect, radii } => {
                self.tag(9);
                self.rect(rect);
                self.radii(radii);
            }
            DisplayItem::PushClipPath(p) => {
                self.tag(10);
                self.path(p);
            }
            DisplayItem::PushTextClip { runs, bounds } => {
                self.tag(11);
                self.rect(bounds);
                self.word(runs.len() as u64);
                for r in runs {
                    self.run(r);
                }
            }
            DisplayItem::PopClip => self.tag(12),
            DisplayItem::PushStackingContext(c) => {
                self.tag(13);
                self.context(c);
            }
            DisplayItem::PopStackingContext => self.tag(14),
            DisplayItem::PushScrollFrame {
                id,
                clip,
                content_size,
                offset,
            } => {
                self.tag(15);
                self.word(id.0);
                self.rect(clip);
                self.f2(content_size.width, content_size.height);
                self.point(offset);
            }
            DisplayItem::PopScrollFrame => self.tag(16),
            DisplayItem::PushStickyFrame(s) => {
                self.tag(17);
                self.sticky(s);
            }
            DisplayItem::PopStickyFrame => self.tag(18),
        }
    }
}

/// Content hash of a run of items and the extra words that go with them.
pub(super) fn hash_items(items: &[DisplayItem], extra: &[u64]) -> u64 {
    let mut m = Mix::new();
    m.word(items.len() as u64);
    for item in items {
        m.item(item);
    }
    for &e in extra {
        m.word(e);
    }
    m.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::{FontId, GlyphId};
    use ferrite_paint::display_list::{ExtendMode, FillRule};

    fn gradient(last: f32) -> DisplayItem {
        let stop = |offset, a: f32| GradientStop {
            offset,
            color: Color::new(0.1, 0.2, 0.3, a),
        };
        DisplayItem::RadialGradient(RadialGradient {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
            center: Point::new(5.0, 5.0),
            radius_x: 5.0,
            radius_y: 5.0,
            stops: vec![stop(0.0, 1.0), stop(1.0, last)],
            extend: ExtendMode::Clamp,
        })
    }

    fn text(x: f32) -> DisplayItem {
        DisplayItem::Text(GlyphRun {
            font: FontId(1),
            size: 12.0,
            color: Color::BLACK,
            glyphs: vec![Glyph {
                id: GlyphId(7),
                origin: Point::new(x, 3.0),
            }],
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
            is_color: false,
        })
    }

    fn path(x: f32) -> DisplayItem {
        DisplayItem::PushClipPath(ClipPath {
            verbs: vec![
                PathVerb::MoveTo(Point::new(0.0, 0.0)),
                PathVerb::QuadTo(Point::new(x, 1.0), Point::new(2.0, 2.0)),
                PathVerb::Close,
            ],
            fill_rule: FillRule::NonZero,
            bounds: Rect::new(0.0, 0.0, 2.0, 2.0),
        })
    }

    #[test]
    fn the_hash_follows_every_field_of_what_it_hashes() {
        let h = |items: &[DisplayItem]| hash_items(items, &[1, 2]);
        // Equal content, equal hash (separate allocations).
        assert_eq!(
            h(&[gradient(0.5), text(1.0), path(1.0)]),
            h(&[gradient(0.5), text(1.0), path(1.0)])
        );
        // One stop, one glyph, one verb: each changes it.
        let base = h(&[gradient(0.5), text(1.0), path(1.0)]);
        assert_ne!(base, h(&[gradient(0.6), text(1.0), path(1.0)]));
        assert_ne!(base, h(&[gradient(0.5), text(2.0), path(1.0)]));
        assert_ne!(base, h(&[gradient(0.5), text(1.0), path(1.5)]));
        // The words that come with the items, their order and their number.
        assert_ne!(
            base,
            hash_items(&[gradient(0.5), text(1.0), path(1.0)], &[1, 3])
        );
        assert_ne!(
            h(&[text(1.0), gradient(0.5)]),
            h(&[gradient(0.5), text(1.0)])
        );
        assert_ne!(
            h(&[DisplayItem::PopClip]),
            h(&[DisplayItem::PopClip, DisplayItem::PopClip])
        );
        // Different kinds of items with the same numbers.
        let frame = |c| DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            radii: c,
        };
        assert_ne!(
            h(&[frame(CornerRadii::ZERO)]),
            h(&[frame(CornerRadii::uniform(1.0))])
        );
    }
}
