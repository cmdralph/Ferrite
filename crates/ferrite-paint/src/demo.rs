//! A showcase page built directly from display items, independent of GPUI
//! and of the (not yet written) layout engine. It exercises every compositor
//! path: GPUI-native items (solid and rounded rects, uniform borders,
//! 2-stop gradients, box shadows, an axis-aligned scaled stacking context,
//! text in three generic families) and items that need the software
//! fallback (per-side colored and dashed borders, a multi-stop gradient, a
//! rotated stacking context).
//!
//! Text is shaped through a [`TextMeasurer`], so the same page renders with
//! the real platform fonts in the app and with the deterministic Ahem font
//! in tests.

use ferrite_gfx::{
    Color, CornerRadii, FamilyName, FontDescriptor, FontId, FontMetrics, FontStretch, FontStyle,
    FontWeight, GenericFamily, Point, Rect, Size, TextMeasurer, Transform2D,
};

use crate::display_list::{
    BlendMode, Border, BorderSide, BorderStyle, BoxShadow, DisplayItem, DisplayList, ExtendMode,
    Glyph, GlyphRun, GradientStop, LinearGradient, StackingContext,
};

/// Narrowest and widest page widths the demo lays out for. Other widths
/// (including non-finite ones) are clamped into this range.
pub const MIN_WIDTH: f32 = 360.0;
pub const MAX_WIDTH: f32 = 4096.0;
/// Width the demo assumes when given a non-finite width.
pub const DEFAULT_WIDTH: f32 = 1024.0;
/// Widest content column.
const MAX_CONTENT_WIDTH: f32 = 960.0;

const PAGE_BG: u32 = 0xf5f6f8;
const INK: u32 = 0x1b2330;
const MUTED: u32 = 0x5b6472;

/// The paragraph wrapped in the typography section.
pub const PARAGRAPH: &str = "Ferrite paints pages from a flat display list. Each item is drawn \
    natively by the GPUI backend when it can be, and the rest is rasterized by the software \
    backend into cached layers. Resize the window to see this paragraph re-wrap: the demo is \
    laid out again for every new viewport width.";

fn rgb(hex: u32) -> Color {
    Color::from_hex_rgb(hex)
}

fn rgba(hex: u32, alpha: f32) -> Color {
    rgb(hex).with_alpha(alpha)
}

fn font(generic: GenericFamily, weight: FontWeight, style: FontStyle) -> FontDescriptor {
    FontDescriptor {
        families: vec![FamilyName::Generic(generic)],
        weight,
        style,
        stretch: FontStretch::NORMAL,
    }
}

fn sans() -> FontDescriptor {
    font(
        GenericFamily::SansSerif,
        FontWeight::NORMAL,
        FontStyle::Normal,
    )
}

fn sans_bold() -> FontDescriptor {
    font(
        GenericFamily::SansSerif,
        FontWeight::BOLD,
        FontStyle::Normal,
    )
}

fn mono() -> FontDescriptor {
    font(
        GenericFamily::Monospace,
        FontWeight::NORMAL,
        FontStyle::Normal,
    )
}

/// A shaped single line, positioned relative to its own start and baseline.
struct Line {
    /// Runs of glyphs sharing a face (fallback faces get their own run).
    runs: Vec<(FontId, bool, Vec<Glyph>)>,
    width: f32,
    size: f32,
    metrics: FontMetrics,
    /// `line-height` as a multiple of the font size; `None` is `normal`.
    line_height: Option<f32>,
}

impl Line {
    /// Line box height (CSS 2.1 §10.8.1). A number `line-height` is that
    /// multiple of the font size. `normal` is the content area
    /// (ascent + descent) plus the font's line gap, never less than the size.
    fn height(&self) -> f32 {
        match self.line_height {
            Some(k) => k * self.size,
            None => {
                (self.metrics.ascent + self.metrics.descent + self.metrics.line_gap).max(self.size)
            }
        }
    }

    /// Baseline offset from the top of the line box (half-leading above).
    fn baseline(&self) -> f32 {
        let content = self.metrics.ascent + self.metrics.descent;
        (self.height() - content) / 2.0 + self.metrics.ascent
    }
}

struct Page<'a> {
    measurer: &'a dyn TextMeasurer,
    list: DisplayList,
}

impl Page<'_> {
    fn push(&mut self, item: DisplayItem) {
        self.list.push(item);
    }

    fn shape(&self, text: &str, desc: &FontDescriptor, size: f32) -> Line {
        let font = self.measurer.resolve_font(desc);
        let metrics = self.measurer.metrics(font, size);
        let shaped = self.measurer.shape(text, font, size);
        let mut runs: Vec<(FontId, bool, Vec<Glyph>)> = Vec::new();
        for g in &shaped.glyphs {
            let glyph = Glyph {
                id: g.id,
                origin: Point::new(g.x, g.y),
            };
            match runs.last_mut() {
                Some((f, color, glyphs)) if *f == g.font && *color == g.is_color => {
                    glyphs.push(glyph)
                }
                _ => runs.push((g.font, g.is_color, vec![glyph])),
            }
        }
        Line {
            runs,
            width: shaped.width,
            size,
            metrics,
            line_height: None,
        }
    }

    /// Emit `line` with its line box's top-left at (`x`, `top`).
    fn emit(&mut self, line: &Line, x: f32, top: f32, color: Color) {
        let baseline = top + line.baseline();
        let ascent = line.metrics.ascent;
        let content = line.metrics.ascent + line.metrics.descent;
        for (i, (font, is_color, glyphs)) in line.runs.iter().enumerate() {
            let start = glyphs.first().map_or(0.0, |g| g.origin.x);
            // The run extends to the next run's first glyph (or the line end).
            let end = line
                .runs
                .get(i + 1)
                .and_then(|(_, _, next)| next.first())
                .map_or(line.width, |g| g.origin.x);
            let positioned = glyphs
                .iter()
                .map(|g| Glyph {
                    id: g.id,
                    origin: Point::new(x + g.origin.x, baseline + g.origin.y),
                })
                .collect();
            self.push(DisplayItem::Text(GlyphRun {
                font: *font,
                size: line.size,
                color,
                glyphs: positioned,
                bounds: Rect::new(
                    x + start.min(end),
                    baseline - ascent,
                    (end - start).abs(),
                    content,
                ),
                is_color: *is_color,
            }));
        }
    }

    /// Shape and emit one line with a number `line-height`; returns the
    /// line box height.
    #[allow(clippy::too_many_arguments)]
    fn text_spaced(
        &mut self,
        text: &str,
        desc: &FontDescriptor,
        size: f32,
        line_height: f32,
        color: Color,
        x: f32,
        top: f32,
    ) -> f32 {
        let mut line = self.shape(text, desc, size);
        line.line_height = Some(line_height);
        self.emit(&line, x, top, color);
        line.height()
    }

    /// Shape and emit one line; returns the line box height.
    fn text(
        &mut self,
        text: &str,
        desc: &FontDescriptor,
        size: f32,
        color: Color,
        x: f32,
        top: f32,
    ) -> f32 {
        let line = self.shape(text, desc, size);
        self.emit(&line, x, top, color);
        line.height()
    }

    /// Shape and emit one line centered horizontally in `rect`, with its line
    /// box centered vertically.
    fn text_centered(
        &mut self,
        text: &str,
        desc: &FontDescriptor,
        size: f32,
        color: Color,
        rect: Rect,
    ) {
        let line = self.shape(text, desc, size);
        let x = rect.x() + (rect.width() - line.width) / 2.0;
        let top = rect.y() + (rect.height() - line.height()) / 2.0;
        self.emit(&line, x, top, color);
    }

    fn rect(&mut self, rect: Rect, radius: f32, color: Color) {
        self.push(DisplayItem::Rect {
            rect,
            radii: CornerRadii::uniform(radius),
            color,
        });
    }

    fn border(&mut self, rect: Rect, radius: f32, sides: [BorderSide; 4]) {
        let [top, right, bottom, left] = sides;
        self.push(DisplayItem::Border(Border {
            rect,
            radii: CornerRadii::uniform(radius),
            top,
            right,
            bottom,
            left,
        }));
    }

    /// Section heading; returns the y below it.
    fn heading(&mut self, title: &str, x: f32, top: f32) -> f32 {
        let h = self.text(title, &sans_bold(), 19.0, rgb(INK), x, top);
        top + h + 12.0
    }

    /// A small caption line under a sample.
    fn caption(&mut self, text: &str, x: f32, top: f32) -> f32 {
        self.text(text, &mono(), 12.0, rgb(MUTED), x, top)
    }
}

fn solid(width: f32, color: Color) -> BorderSide {
    BorderSide {
        width,
        color,
        style: BorderStyle::Solid,
    }
}

/// Greedy line breaking at spaces (a stand-in for the real line breaker,
/// which arrives with inline layout): returns the lines of `text` that fit in
/// `max_width` when shaped in `desc` at `size`. A word wider than the line is
/// put on a line of its own.
pub fn wrap_lines(
    measurer: &dyn TextMeasurer,
    text: &str,
    desc: &FontDescriptor,
    size: f32,
    max_width: f32,
) -> Vec<String> {
    let font = measurer.resolve_font(desc);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_owned()
        } else {
            format!("{current} {word}")
        };
        if !current.is_empty() && measurer.shape(&candidate, font, size).width > max_width {
            lines.push(std::mem::replace(&mut current, word.to_owned()));
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Lays out `n` equal columns with `gap` between them across `width`.
fn columns(x: f32, width: f32, n: usize, gap: f32) -> impl Iterator<Item = (f32, f32)> {
    let n_f = n.max(1) as f32;
    let col = ((width - gap * (n_f - 1.0)) / n_f).max(1.0);
    (0..n).map(move |i| (x + i as f32 * (col + gap), col))
}

/// The demo page laid out for a viewport `width` CSS px wide (clamped to
/// [`MIN_WIDTH`]..=[`MAX_WIDTH`]). See the module docs for what it contains.
pub fn demo_display_list(measurer: &dyn TextMeasurer, width: f32) -> DisplayList {
    let width = if width.is_finite() {
        width.clamp(MIN_WIDTH, MAX_WIDTH)
    } else {
        DEFAULT_WIDTH
    };
    let margin = if width < 640.0 { 20.0 } else { 32.0 };
    let content_w = (width - 2.0 * margin).min(MAX_CONTENT_WIDTH);
    let left = (width - content_w) / 2.0;
    let mut page = Page {
        measurer,
        list: DisplayList::new(Size::new(width, 0.0), rgb(PAGE_BG)),
    };

    // Page background (the canvas color covers the rest of the viewport).
    page.rect(Rect::new(0.0, 0.0, width, 0.0), 0.0, rgb(PAGE_BG));
    let background_index = page.list.items.len() - 1;

    // Header bar.
    let header = Rect::new(0.0, 0.0, width, 96.0);
    page.rect(header, 0.0, rgb(0x1d2b44));
    page.rect(
        Rect::new(0.0, header.max_y() - 4.0, width, 4.0),
        0.0,
        rgb(0x3b82f6),
    );
    let title_h = page.text("Ferrite", &sans_bold(), 30.0, rgb(0xffffff), left, 18.0);
    page.text(
        "Milestone 1 · a display list painted by the GPUI compositor",
        &sans(),
        15.0,
        rgb(0xb9c6dd),
        left,
        18.0 + title_h + 2.0,
    );

    let mut y = header.max_y() + 32.0;

    // Rectangles and radii (native).
    y = page.heading("Rectangles and corner radii", left, y);
    let swatches = [
        (0.0, 0xe5484d, "radius 0"),
        (6.0, 0xf76b15, "radius 6"),
        (16.0, 0xffc53d, "radius 16"),
        (28.0, 0x46a758, "radius 28"),
        (36.0, 0x0090ff, "pill"),
    ];
    let row_h = 72.0;
    let mut caption_h: f32 = 0.0;
    for ((x, w), (radius, color, label)) in
        columns(left, content_w, swatches.len(), 16.0).zip(swatches)
    {
        page.rect(Rect::new(x, y, w, row_h), radius, rgb(color));
        caption_h = caption_h.max(page.caption(label, x, y + row_h + 6.0));
    }
    y += row_h + 6.0 + caption_h + 28.0;

    // Borders: uniform (native) and per-side / dashed (software fallback).
    y = page.heading("Borders", left, y);
    let box_h = 84.0;
    let mut cols = columns(left, content_w, 4, 16.0);
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, box_h);
        page.rect(r, 0.0, rgb(0xffffff));
        page.border(r, 0.0, [solid(2.0, rgb(INK)); 4]);
        page.text_centered("uniform 2px", &sans(), 14.0, rgb(INK), r);
        page.caption("native", x, y + box_h + 6.0);
    }
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, box_h);
        page.rect(r, 14.0, rgb(0xeef6ff));
        page.border(r, 14.0, [solid(4.0, rgb(0x0090ff)); 4]);
        page.text_centered("rounded 4px", &sans(), 14.0, rgb(0x0b4f8a), r);
        page.caption("native", x, y + box_h + 6.0);
    }
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, box_h);
        page.rect(r, 0.0, rgb(0xffffff));
        page.border(
            r,
            0.0,
            [
                solid(6.0, rgb(0xe5484d)),
                solid(6.0, rgb(0x46a758)),
                solid(6.0, rgb(0x0090ff)),
                solid(6.0, rgb(0xf76b15)),
            ],
        );
        page.text_centered("per-side colors", &sans(), 14.0, rgb(INK), r);
        page.caption("software fallback", x, y + box_h + 6.0);
    }
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, box_h);
        page.rect(r, 10.0, rgb(0xf7f0ff));
        let dashed = BorderSide {
            width: 3.0,
            color: rgb(0x8e4ec6),
            style: BorderStyle::Dashed,
        };
        page.border(r, 10.0, [dashed; 4]);
        page.text_centered("dashed", &sans(), 14.0, rgb(0x5b2a86), r);
        page.caption("software fallback", x, y + box_h + 6.0);
    }
    y += box_h + 6.0 + caption_h + 28.0;

    // Gradients: 2-stop (native) and multi-stop (software fallback).
    y = page.heading("Gradients", left, y);
    let grad_h = 80.0;
    let mut cols = columns(left, content_w, 2, 16.0);
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, grad_h);
        page.push(DisplayItem::LinearGradient(LinearGradient {
            rect: r,
            radii: CornerRadii::uniform(12.0),
            start: Point::new(r.x(), r.center().y),
            end: Point::new(r.max_x(), r.center().y),
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: rgb(0x0090ff),
                },
                GradientStop {
                    offset: 1.0,
                    color: rgb(0x8e4ec6),
                },
            ],
            extend: ExtendMode::Clamp,
        }));
        page.text_centered("2-stop linear", &sans_bold(), 15.0, rgb(0xffffff), r);
        page.caption("native", x, y + grad_h + 6.0);
    }
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, grad_h);
        let colors = [0xe5484d, 0xffc53d, 0x46a758, 0x0090ff, 0x8e4ec6];
        page.push(DisplayItem::LinearGradient(LinearGradient {
            rect: r,
            radii: CornerRadii::uniform(12.0),
            start: Point::new(r.x(), r.y()),
            end: Point::new(r.max_x(), r.max_y()),
            stops: colors
                .iter()
                .enumerate()
                .map(|(i, c)| GradientStop {
                    offset: i as f32 / (colors.len() - 1) as f32,
                    color: rgb(*c),
                })
                .collect(),
            extend: ExtendMode::Clamp,
        }));
        page.text_centered("5-stop linear", &sans_bold(), 15.0, rgb(0xffffff), r);
        page.caption("software fallback", x, y + grad_h + 6.0);
    }
    y += grad_h + 6.0 + caption_h + 28.0;

    // Shadows (native): blurred outer, hard spread, inset.
    y = page.heading("Box shadows", left, y);
    let card_h = 96.0;
    let mut cols = columns(left, content_w, 3, 28.0);
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, card_h);
        page.push(DisplayItem::BoxShadow(BoxShadow {
            rect: r,
            radii: CornerRadii::uniform(12.0),
            offset: Point::new(0.0, 8.0),
            blur_radius: 24.0,
            spread: 0.0,
            color: rgba(0x101828, 0.22),
            inset: false,
        }));
        page.rect(r, 12.0, rgb(0xffffff));
        page.text_centered("blur 24px", &sans(), 14.0, rgb(INK), r);
    }
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, card_h);
        page.push(DisplayItem::BoxShadow(BoxShadow {
            rect: r,
            radii: CornerRadii::uniform(8.0),
            offset: Point::new(6.0, 6.0),
            blur_radius: 0.0,
            spread: 2.0,
            color: rgb(0xffc53d),
            inset: false,
        }));
        page.rect(r, 8.0, rgb(0x1d2b44));
        page.text_centered("offset + spread", &sans(), 14.0, rgb(0xffffff), r);
    }
    if let Some((x, w)) = cols.next() {
        let r = Rect::new(x, y, w, card_h);
        page.rect(r, 12.0, rgb(0xe9edf2));
        page.push(DisplayItem::BoxShadow(BoxShadow {
            rect: r,
            radii: CornerRadii::uniform(12.0),
            offset: Point::new(0.0, 3.0),
            blur_radius: 10.0,
            spread: 0.0,
            color: rgba(0x000000, 0.30),
            inset: true,
        }));
        page.text_centered("inset", &sans(), 14.0, rgb(INK), r);
    }
    y += card_h + 18.0;
    page.caption("all native", left, y);
    y += caption_h + 28.0;

    // Transforms: axis-aligned scale (native) and rotation (software fallback).
    y = page.heading("Stacking contexts", left, y);
    let tile = Size::new(160.0, 72.0);
    let scale = 1.25;
    let scaled_origin = Point::new(left, y);
    let scaled = Transform2D::translation(-scaled_origin.x, -scaled_origin.y)
        .then(&Transform2D::scaling(scale, scale))
        .then(&Transform2D::translation(scaled_origin.x, scaled_origin.y));
    let scaled_box = Rect {
        origin: scaled_origin,
        size: tile,
    };
    page.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: scaled_box,
        transform: scaled,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: Vec::new(),
        id: 0xdead_0001,
    }));
    page.rect(scaled_box, 10.0, rgb(0x46a758));
    page.text_centered("scale(1.25)", &sans_bold(), 14.0, rgb(0xffffff), scaled_box);
    page.push(DisplayItem::PopStackingContext);

    // Beside the scaled tile when the column is wide enough, else below it.
    let beside = left + tile.width * scale + 80.0;
    let rotated_box = if beside + tile.width <= left + content_w {
        Rect::new(beside, y + 8.0, tile.width, tile.height)
    } else {
        Rect::new(
            left + 24.0,
            y + tile.height * scale + 40.0,
            tile.width,
            tile.height,
        )
    };
    let c = rotated_box.center();
    let rotated = Transform2D::translation(-c.x, -c.y)
        .then(&Transform2D::rotation(8f32.to_radians()))
        .then(&Transform2D::translation(c.x, c.y));
    page.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: rotated_box,
        transform: rotated,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: Vec::new(),
        id: 0xdead_0002,
    }));
    page.rect(rotated_box, 10.0, rgb(0xe5484d));
    page.text_centered(
        "rotate(8deg)",
        &sans_bold(),
        14.0,
        rgb(0xffffff),
        rotated_box,
    );
    page.push(DisplayItem::PopStackingContext);
    y = y.max(rotated_box.max_y() - tile.height * scale) + tile.height * scale + 6.0;
    page.caption("scale: native · rotation: software fallback", left, y);
    y += caption_h + 28.0;

    // Typography: three generic families, sizes, weights, styles, colors.
    y = page.heading("Text", left, y);
    let samples: [(&str, FontDescriptor, f32, u32); 5] = [
        (
            "Serif — The quick brown fox jumps over the lazy dog",
            font(GenericFamily::Serif, FontWeight::NORMAL, FontStyle::Normal),
            32.0,
            INK,
        ),
        (
            "Sans-serif — shaped by the platform text system",
            sans(),
            22.0,
            0x0b6bcb,
        ),
        (
            "fn main() { println!(\"monospace, 15px\"); }",
            mono(),
            15.0,
            0x6e3fb0,
        ),
        (
            "Serif italic at 18px, in a muted gray",
            font(GenericFamily::Serif, FontWeight::NORMAL, FontStyle::Italic),
            18.0,
            MUTED,
        ),
        ("Bold sans-serif at 16px", sans_bold(), 16.0, 0xc2410c),
    ];
    for (text, desc, size, color) in &samples {
        y += page.text_spaced(text, desc, *size, 1.3, rgb(*color), left, y);
    }
    y += 10.0;
    let para = sans();
    for line in wrap_lines(measurer, PARAGRAPH, &para, 15.0, content_w) {
        y += page.text_spaced(&line, &para, 15.0, 1.6, rgb(0x3b4350), left, y);
    }
    y += 28.0;

    // Footer.
    page.rect(Rect::new(left, y, content_w, 1.0), 0.0, rgb(0xd5d9e0));
    y += 12.0;
    y += page.text(
        "ferrite://demo · built from display items, no HTML involved",
        &mono(),
        12.0,
        rgb(MUTED),
        left,
        y,
    );
    let height = y + 40.0;

    page.list.canvas_size = Size::new(width, height);
    if let Some(DisplayItem::Rect { rect, .. }) = page.list.items.get_mut(background_index) {
        rect.size.height = height;
    }
    page.list
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::test_font::AhemFont;

    #[derive(Default, Debug, PartialEq)]
    struct Counts {
        rects: usize,
        borders: usize,
        linear: usize,
        shadows: usize,
        inset_shadows: usize,
        text: usize,
        stacking: usize,
        dashed: usize,
        per_side: usize,
        multi_stop: usize,
    }

    fn count(list: &DisplayList) -> Counts {
        let mut c = Counts::default();
        for item in &list.items {
            match item {
                DisplayItem::Rect { .. } => c.rects += 1,
                DisplayItem::Border(b) => {
                    c.borders += 1;
                    if b.top.style == BorderStyle::Dashed {
                        c.dashed += 1;
                    } else if !b.is_uniform_solid() {
                        c.per_side += 1;
                    }
                }
                DisplayItem::LinearGradient(g) => {
                    c.linear += 1;
                    if g.stops.len() > 2 {
                        c.multi_stop += 1;
                    }
                }
                DisplayItem::BoxShadow(s) => {
                    c.shadows += 1;
                    if s.inset {
                        c.inset_shadows += 1;
                    }
                }
                DisplayItem::Text(_) => c.text += 1,
                DisplayItem::PushStackingContext(_) => c.stacking += 1,
                _ => {}
            }
        }
        c
    }

    /// Text lines the demo emits besides the wrapped paragraph: header (2),
    /// 6 headings, 5 swatch captions, 4 border labels + 4 captions,
    /// 2 gradient labels + 2 captions, 3 shadow labels + 1 caption,
    /// 2 stacking-context labels + 1 caption, 5 samples, 1 footer.
    const FIXED_TEXT_LINES: usize = 2 + 6 + 5 + 8 + 4 + 4 + 3 + 5 + 1;

    #[test]
    fn demo_is_valid_with_expected_items() {
        let list = demo_display_list(&AhemFont, 1024.0);
        assert_eq!(list.validate(), Ok(()));
        let paragraph = wrap_lines(&AhemFont, PARAGRAPH, &sans(), 15.0, 960.0).len();
        assert!(paragraph >= 3, "paragraph wraps: {paragraph}");
        assert_eq!(
            count(&list),
            Counts {
                // background, header, header accent, 5 swatches, 4 border
                // fills, 3 shadow cards, 2 transformed tiles, footer rule.
                rects: 1 + 2 + 5 + 4 + 3 + 2 + 1,
                borders: 4,
                linear: 2,
                shadows: 3,
                inset_shadows: 1,
                // Ahem shapes every line into exactly one run.
                text: FIXED_TEXT_LINES + paragraph,
                stacking: 2,
                dashed: 1,
                per_side: 1,
                multi_stop: 1,
            }
        );
    }

    #[test]
    fn glyphs_sit_on_baselines_inside_their_bounds() {
        let list = demo_display_list(&AhemFont, 800.0);
        for item in &list.items {
            let DisplayItem::Text(run) = item else {
                continue;
            };
            assert!(!run.glyphs.is_empty());
            // Ahem: ascent 0.8em, descent 0.2em, 1em advance.
            assert!((run.bounds.height() - run.size).abs() < 1e-3);
            let baseline = run.bounds.y() + 0.8 * run.size;
            for g in &run.glyphs {
                assert!((g.origin.y - baseline).abs() < 1e-3);
                assert!(g.origin.x >= run.bounds.x() - 1e-3);
                assert!(g.origin.x + run.size <= run.bounds.max_x() + 1e-3);
            }
            assert!(
                (run.bounds.width() - run.size * run.glyphs.len() as f32).abs() < 1e-3,
                "{:?}",
                run.bounds
            );
        }
    }

    #[test]
    fn content_stays_inside_the_canvas() {
        for width in [MIN_WIDTH, 640.0, 1024.0, 1920.0] {
            let list = demo_display_list(&AhemFont, width);
            let canvas = Rect {
                origin: Point::ZERO,
                size: list.canvas_size,
            };
            assert_eq!(list.canvas_size.width, width);
            for item in &list.items {
                if let (Some(b), DisplayItem::Rect { .. } | DisplayItem::Border(_)) =
                    (item.paint_bounds(), item)
                {
                    assert!(
                        b.min_x() >= 0.0 && b.max_x() <= canvas.max_x() + 1e-3,
                        "{width}: {b:?} outside {canvas:?}"
                    );
                    assert!(b.max_y() <= canvas.max_y() + 1e-3);
                }
            }
        }
    }

    #[test]
    fn hostile_widths_still_produce_valid_lists() {
        for width in [f32::NAN, f32::INFINITY, -5.0, 0.0, 1e12] {
            let list = demo_display_list(&AhemFont, width);
            assert_eq!(list.validate(), Ok(()), "{width}");
            assert!(list.canvas_size.width.is_finite() && list.canvas_size.height > 0.0);
        }
    }

    #[test]
    fn layout_is_deterministic() {
        assert_eq!(
            demo_display_list(&AhemFont, 1200.0),
            demo_display_list(&AhemFont, 1200.0)
        );
    }

    #[test]
    fn wrapping_is_greedy() {
        // Ahem at 10px: 10px per character, so 50px fits 5 characters.
        let lines = wrap_lines(&AhemFont, "ab cd efghijk l", &sans(), 10.0, 50.0);
        assert_eq!(lines, vec!["ab cd", "efghijk", "l"]);
        assert!(wrap_lines(&AhemFont, "   ", &sans(), 10.0, 50.0).is_empty());
    }
}
