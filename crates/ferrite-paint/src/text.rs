//! Text: glyph runs, text decorations (CSS Text Decoration 4 §2) and text
//! shadows (§4), painted per CSS 2.1 §E.2 step 7.2.1.4.1.1 / Text
//! Decoration 4 §5.1: shadows, underlines, overlines, the text, then
//! line-throughs (decorations of outer decorating boxes below inner ones).

use ferrite_css::values::{TextDecorationLine, TextDecorationStyle};
use ferrite_gfx::{Color, CornerRadii, Point, Rect, Transform2D};
use ferrite_layout::fragment::TextFragment;

use crate::display_list::{BlendMode, DisplayItem, Filter, Glyph, GlyphRun, StackingContext};
use crate::paint::Painter;
use crate::stacking::{Deco, DecoId};
use crate::util::finite_or;

/// Most rectangles one patterned decoration line may emit before it falls
/// back to a solid line (reported).
const MAX_SEGMENTS: f32 = 1024.0;

/// A decoration line resolved for one text fragment.
#[derive(Clone, Copy, Debug)]
struct Line {
    kind: TextDecorationLine,
    style: TextDecorationStyle,
    color: Color,
    /// Top edge of the (first) line.
    top: f32,
    thickness: f32,
    /// Second line of `double` goes upward (overlines).
    upward: bool,
    /// `text-decoration-skip-ink` asks for gaps around glyph ink.
    skip_ink: bool,
}

/// Resolve the decorations of `deco` (outermost decorating box first) for
/// one text fragment. §2.9: "for underlines and overlines the UA must use a
/// single thickness and position on each line" — so offsets come from the
/// decorating box's font size and baseline (the line's baseline for block
/// containers), not from each text run.
fn resolve_lines(
    decos: &[Deco],
    t: &TextFragment,
    text_baseline: f32,
    line_baseline: f32,
    out: &mut Vec<Line>,
) {
    let m = &t.metrics;
    let text_size = t
        .runs
        .first()
        .map_or(t.style.font.size, |r| r.size)
        .max(0.0);
    for d in decos {
        let lines = d.lines;
        if lines.is_none() || d.color.is_transparent() {
            continue;
        }
        let scale = if text_size > 0.0 && d.font_size > 0.0 {
            (d.font_size / text_size).clamp(0.01, 100.0)
        } else {
            1.0
        };
        let em = if d.font_size > 0.0 {
            d.font_size
        } else {
            text_size
        };
        // §2.4.1: auto thickness from the font (at least one CSS px).
        let auto = if m.underline_thickness > 0.0 {
            m.underline_thickness * scale
        } else {
            em / 16.0
        };
        let thickness = d.thickness.unwrap_or(auto.max(1.0));
        if !(thickness.is_finite() && thickness > 0.0) {
            continue;
        }
        let base = d.baseline.unwrap_or(if line_baseline.is_finite() {
            line_baseline
        } else {
            text_baseline
        });
        let push = |out: &mut Vec<Line>, kind, top: f32, upward| {
            if top.is_finite() {
                out.push(Line {
                    kind,
                    style: d.style,
                    color: d.color,
                    top,
                    thickness,
                    upward,
                    skip_ink: d.skip_ink,
                });
            }
        };
        if lines.contains(TextDecorationLine::UNDERLINE) {
            // §2.7/§2.8: the offset is measured from the alphabetic baseline
            // (`auto`, `from-font`) or from the text-under edge (`under`);
            // `text-underline-offset: auto` uses the font's position (the
            // font's descent edge itself for `under`).
            let zero = if d.underline_under {
                base + if m.descent > 0.0 {
                    m.descent * scale
                } else {
                    em * 0.2
                }
            } else {
                base
            };
            let off = match d.underline_offset {
                Some(o) => o,
                None if d.underline_under => 0.0,
                None if m.underline_offset > 0.0 => m.underline_offset * scale,
                None => em * 0.1,
            };
            push(out, TextDecorationLine::UNDERLINE, zero + off, false);
        }
        if lines.contains(TextDecorationLine::OVERLINE) {
            let ascent = if m.ascent > 0.0 {
                m.ascent * scale
            } else {
                em * 0.8
            };
            push(out, TextDecorationLine::OVERLINE, base - ascent, true);
        }
        if lines.contains(TextDecorationLine::LINE_THROUGH) {
            let mid = if m.x_height > 0.0 {
                m.x_height * scale / 2.0
            } else {
                em * 0.25
            };
            push(
                out,
                TextDecorationLine::LINE_THROUGH,
                base - mid - thickness / 2.0,
                false,
            );
        }
    }
}

impl Painter<'_, '_> {
    pub(crate) fn paint_text(
        &mut self,
        t: &TextFragment,
        origin: Point,
        deco: DecoId,
        line_baseline: f32,
    ) {
        let style = &*t.style;
        if !Self::is_visible(style) {
            return;
        }
        let baseline = origin.y + finite_or(t.baseline, 0.0);
        if !baseline.is_finite() {
            return;
        }
        // Decorating boxes, outermost first.
        let mut decos: Vec<Deco> = Vec::new();
        let mut cur = deco;
        while let Some(d) = self.tree.deco(cur) {
            decos.push(*d);
            cur = d.parent;
        }
        decos.reverse();
        let mut lines = Vec::new();
        resolve_lines(&decos, t, baseline, line_baseline, &mut lines);
        let x0 = origin.x;
        let x1 = origin.x + finite_or(t.rect.width(), 0.0).max(0.0);
        let color = style.color().sanitized();

        // §4 text-shadow: painted below the text and its decorations, the
        // first shadow on top.
        for s in style.inherited.text_shadow.iter().rev() {
            let c = s.color.resolve(color).sanitized();
            if c.is_transparent() || !(s.offset_x.is_finite() && s.offset_y.is_finite()) {
                continue;
            }
            let blur = finite_or(s.blur, 0.0).clamp(0.0, 1.0e4);
            let (dx, dy) = (s.offset_x, s.offset_y);
            if blur > 0.0 {
                // Blur radius → standard deviation of half of it
                // (CSS Backgrounds 3 §7.1.1, applied by Text Decoration 4 §4).
                self.effect_ids += 1;
                let id = (0x5u64 << 60)
                    | (u64::from(t.node.to_u32()) << 24)
                    | (self.effect_ids & 0xFF_FFFF);
                self.em.push_context(
                    StackingContext {
                        bounds: Rect::ZERO,
                        transform: Transform2D::IDENTITY,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        filters: vec![Filter::Blur(blur / 2.0)],
                        id,
                        fixed: false,
                        isolate: false,
                    },
                    None,
                );
                self.text_layer(t, &lines, origin, baseline, x0, x1, (dx, dy), Some(c));
                self.em.pop_context();
            } else {
                self.text_layer(t, &lines, origin, baseline, x0, x1, (dx, dy), Some(c));
            }
        }
        self.text_layer(t, &lines, origin, baseline, x0, x1, (0.0, 0.0), None);
    }

    /// Underlines, overlines, glyphs, line-throughs, offset by `d`, all in
    /// `shadow` color when painting a shadow.
    #[allow(clippy::too_many_arguments)]
    fn text_layer(
        &mut self,
        t: &TextFragment,
        lines: &[Line],
        origin: Point,
        baseline: f32,
        x0: f32,
        x1: f32,
        d: (f32, f32),
        shadow: Option<Color>,
    ) {
        if shadow.is_none()
            && lines
                .iter()
                .any(|l| l.skip_ink && l.kind != TextDecorationLine::LINE_THROUGH)
        {
            self.rep.report(
                "text-decoration-skip-ink",
                "underlines and overlines are not interrupted around glyph ink (glyph outlines are not available to paint)",
            );
        }
        for kind in [TextDecorationLine::UNDERLINE, TextDecorationLine::OVERLINE] {
            for l in lines.iter().filter(|l| l.kind == kind) {
                self.decoration(l, x0 + d.0, x1 + d.0, d.1, shadow);
            }
        }
        let color = shadow.unwrap_or_else(|| t.style.color().sanitized());
        if !color.is_transparent() {
            for run in &t.runs {
                if run.glyphs.is_empty() || !(run.size > 0.0 && run.size.is_finite()) {
                    continue;
                }
                let gx = origin.x + d.0;
                let gy = baseline + d.1;
                // Offsets (x and y) bound the run's ink; checking them
                // first keeps the common all-finite case a straight copy.
                let (mut lo_x, mut hi_x, mut lo_y, mut hi_y) = (
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                );
                for g in &run.glyphs {
                    lo_x = lo_x.min(g.x);
                    hi_x = hi_x.max(g.x);
                    lo_y = lo_y.min(g.y);
                    hi_y = hi_y.max(g.y);
                }
                let finite = |v: f32| v.is_finite() && v.abs() < 1.0e9;
                let glyphs: Vec<Glyph> = if [lo_x, hi_x, lo_y, hi_y].iter().all(|&v| finite(v))
                    && run
                        .glyphs
                        .iter()
                        .all(|g| g.x.is_finite() && g.y.is_finite())
                {
                    run.glyphs
                        .iter()
                        .map(|g| Glyph {
                            id: g.id,
                            origin: Point::new(gx + g.x, gy + g.y),
                        })
                        .collect()
                } else {
                    // Hostile offsets: keep only the finite glyphs.
                    (lo_x, hi_x, lo_y, hi_y) = (
                        f32::INFINITY,
                        f32::NEG_INFINITY,
                        f32::INFINITY,
                        f32::NEG_INFINITY,
                    );
                    let mut v = Vec::with_capacity(run.glyphs.len());
                    for g in run.glyphs.iter().filter(|g| finite(g.x) && finite(g.y)) {
                        lo_x = lo_x.min(g.x);
                        hi_x = hi_x.max(g.x);
                        lo_y = lo_y.min(g.y);
                        hi_y = hi_y.max(g.y);
                        v.push(Glyph {
                            id: g.id,
                            origin: Point::new(gx + g.x, gy + g.y),
                        });
                    }
                    v
                };
                let (lo_x, hi_x, lo_y, hi_y) = (gx + lo_x, gx + hi_x, gy + lo_y, gy + hi_y);
                if glyphs.is_empty() {
                    continue;
                }
                let s = run.size;
                // Generous ink bounds: glyphs may overhang their advance
                // and the line box (italics, tall scripts, tight line-height).
                let ink = Rect::from_points(
                    Point::new(lo_x - 0.5 * s, lo_y - 1.25 * s),
                    Point::new(hi_x + 1.5 * s, hi_y + 0.75 * s),
                );
                let frag = Rect::new(x0 + d.0, origin.y + d.1, x1 - x0, t.rect.height());
                let bounds = if frag.is_finite() {
                    ink.union(&frag)
                } else {
                    ink
                };
                self.em.leaf(DisplayItem::Text(GlyphRun {
                    font: run.font,
                    size: s,
                    color,
                    glyphs,
                    bounds,
                    is_color: run.is_color,
                }));
            }
        }
        for l in lines
            .iter()
            .filter(|l| l.kind == TextDecorationLine::LINE_THROUGH)
        {
            self.decoration(l, x0 + d.0, x1 + d.0, d.1, shadow);
        }
    }

    /// One decoration line from `x0` to `x1` (§2.2 `text-decoration-style`).
    fn decoration(&mut self, l: &Line, x0: f32, x1: f32, dy: f32, shadow: Option<Color>) {
        let w = x1 - x0;
        if !(w.is_finite() && w > 0.0) {
            return;
        }
        let color = shadow.unwrap_or(l.color);
        let t = l.thickness;
        let top = l.top + dy;
        let rect = |x: f32, y: f32, w: f32, h: f32, r: f32| DisplayItem::Rect {
            rect: Rect::new(x, y, w, h),
            radii: if r > 0.0 {
                CornerRadii::uniform(r)
            } else {
                CornerRadii::ZERO
            },
            color,
        };
        let mut style = l.style;
        let segments = |len: f32| w / len;
        match style {
            TextDecorationStyle::Dotted if segments(2.0 * t) > MAX_SEGMENTS => {
                style = TextDecorationStyle::Solid;
            }
            TextDecorationStyle::Dashed if segments(5.0 * t) > MAX_SEGMENTS => {
                style = TextDecorationStyle::Solid;
            }
            _ => {}
        }
        if style != l.style {
            self.rep.report(
                "text-decoration-style: dotted/dashed (long line)",
                "lines with more than 1024 dots or dashes are drawn solid",
            );
        }
        match style {
            TextDecorationStyle::Solid => self.em.leaf(rect(x0, top, w, t, 0.0)),
            TextDecorationStyle::Double => {
                self.em.leaf(rect(x0, top, w, t, 0.0));
                let second = if l.upward {
                    top - 2.0 * t
                } else {
                    top + 2.0 * t
                };
                self.em.leaf(rect(x0, second, w, t, 0.0));
            }
            TextDecorationStyle::Dotted => {
                let step = 2.0 * t;
                let mut x = x0;
                while x < x1 {
                    let dw = t.min(x1 - x);
                    self.em
                        .leaf(rect(x, top, dw, t, if dw >= t { t / 2.0 } else { 0.0 }));
                    x += step;
                }
            }
            TextDecorationStyle::Dashed => {
                let (dash, gap) = (3.0 * t, 2.0 * t);
                let mut x = x0;
                while x < x1 {
                    self.em.leaf(rect(x, top, dash.min(x1 - x), t, 0.0));
                    x += dash + gap;
                }
            }
            TextDecorationStyle::Wavy => {
                self.rep.report(
                    "text-decoration-style: wavy",
                    "approximated with small rectangles along a sine wave",
                );
                // Amplitude and wavelength scale with the thickness.
                let amp = t.max(1.0);
                let wavelength = (4.0 * amp).max(4.0);
                let step = (t.max(1.0)).max(w / MAX_SEGMENTS);
                let mid = if l.upward { top - amp } else { top + amp };
                let mut x = x0;
                while x < x1 {
                    let phase = (x - x0) / wavelength * std::f32::consts::TAU;
                    let y = mid + amp * phase.sin() - t / 2.0;
                    self.em.leaf(rect(x, y, step.min(x1 - x), t, 0.0));
                    x += step;
                }
            }
        }
    }
}
