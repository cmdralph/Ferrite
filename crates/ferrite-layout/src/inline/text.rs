//! Text shaping cache and white-space processing (CSS Text 3 §4).

use std::collections::HashMap;

use crate::fxhash::FxHashMap;
use std::sync::Arc;

use ferrite_css::ComputedStyle;
use ferrite_css::values::{TextTransform, WhiteSpaceCollapse};
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{FontId, FontMetrics, ShapedText, TextMeasurer};

/// Shaping results per (font, size, text), kept across layouts so a
/// relayout (resize, incremental change) does not reshape unchanged text.
#[derive(Debug, Default)]
pub(crate) struct TextCache {
    shaped: FxHashMap<(FontId, u32), HashMap<Box<str>, Arc<ShapedText>>>,
    metrics: FxHashMap<(FontId, u32), FontMetrics>,
    entries: usize,
}

/// Bound on cached shaping results (cleared wholesale when exceeded).
const MAX_ENTRIES: usize = 200_000;

impl TextCache {
    pub(crate) fn shape(
        &mut self,
        measurer: &dyn TextMeasurer,
        text: &str,
        font: FontId,
        size: f32,
        shaped_count: &mut u32,
    ) -> Arc<ShapedText> {
        let k = (font, size.to_bits());
        if let Some(s) = self.shaped.get(&k).and_then(|m| m.get(text)) {
            return s.clone();
        }
        if self.entries >= MAX_ENTRIES {
            self.shaped.clear();
            self.entries = 0;
        }
        *shaped_count = shaped_count.saturating_add(1);
        let mut s = measurer.shape(text, font, size);
        // Hostile fonts/backends: keep every advance finite.
        for g in &mut s.glyphs {
            if !g.advance.is_finite() {
                g.advance = 0.0;
            }
            if !g.x.is_finite() {
                g.x = 0.0;
            }
            if !g.y.is_finite() {
                g.y = 0.0;
            }
        }
        if !s.width.is_finite() {
            s.width = 0.0;
        }
        let s = Arc::new(s);
        self.shaped
            .entry(k)
            .or_default()
            .insert(Box::from(text), s.clone());
        self.entries += 1;
        s
    }

    pub(crate) fn metrics(
        &mut self,
        measurer: &dyn TextMeasurer,
        font: FontId,
        size: f32,
    ) -> FontMetrics {
        *self
            .metrics
            .entry((font, size.to_bits()))
            .or_insert_with(|| {
                let mut m = measurer.metrics(font, size);
                for v in [
                    &mut m.ascent,
                    &mut m.descent,
                    &mut m.line_gap,
                    &mut m.x_height,
                    &mut m.cap_height,
                    &mut m.underline_offset,
                    &mut m.underline_thickness,
                    &mut m.zero_advance,
                ] {
                    if !v.is_finite() {
                        *v = 0.0;
                    }
                }
                m
            })
    }
}

/// Collapse white space in `src` per the style (CSS Text 3 §4.1.1 phase I)
/// and apply `text-transform` (§2.1). Appends to `out`, returns the
/// mapping segments `(offset in out, offset in src)` (within a segment the
/// mapping is 1:1 in bytes). `prev_space` carries "the previous character
/// was a collapsible space" across inline boundaries.
pub(crate) fn collapse_into(
    src: &str,
    style: &ComputedStyle,
    out: &mut String,
    prev_space: &mut bool,
    map: &mut Vec<(u32, u32)>,
) {
    let mode = style.inherited.white_space_collapse;
    let transform = style.inherited.text_transform;
    if transform == TextTransform::FullWidth {
        compat::report(
            CompatArea::Layout,
            "text-transform: full-width",
            "not implemented",
        );
    }
    let tab = style.inherited.tab_size.clamp(0.0, 64.0) as usize;
    let mut word_start = *prev_space || out.is_empty();
    let push_seg = |map: &mut Vec<(u32, u32)>, o: usize, s: usize| {
        let o = u32::try_from(o).unwrap_or(u32::MAX);
        let s = u32::try_from(s).unwrap_or(u32::MAX);
        if let Some(&(lo, ls)) = map.last()
            && o.wrapping_sub(lo) == s.wrapping_sub(ls)
        {
            return;
        }
        map.push((o, s));
    };
    let base = out.len();
    let mut chars = src.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let rel = out.len() - base;
        match mode {
            WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks => {
                let is_break = c == '\n';
                let is_space = matches!(c, ' ' | '\t' | '\r' | '\x0c');
                if is_break && mode == WhiteSpaceCollapse::PreserveBreaks {
                    // Spaces before a preserved break are removed.
                    while out.ends_with(' ') && out.len() > base {
                        out.pop();
                    }
                    push_seg(map, out.len() - base, i);
                    out.push('\n');
                    *prev_space = true;
                    word_start = true;
                    continue;
                }
                if is_space || is_break {
                    if c == '\r' && mode == WhiteSpaceCollapse::Collapse {
                        // CR is treated like a segment break (removed when
                        // followed by LF).
                        if chars.peek().is_some_and(|&(_, n)| n == '\n') {
                            continue;
                        }
                    }
                    if !*prev_space {
                        push_seg(map, rel, i);
                        out.push(' ');
                        *prev_space = true;
                    }
                    word_start = true;
                    continue;
                }
            }
            WhiteSpaceCollapse::Preserve | WhiteSpaceCollapse::BreakSpaces => {
                if c == '\r' {
                    continue;
                }
                if c == '\t' {
                    push_seg(map, rel, i);
                    for _ in 0..tab.max(1) {
                        out.push(' ');
                    }
                    *prev_space = false;
                    word_start = true;
                    continue;
                }
                if c == ' ' || c == '\n' {
                    push_seg(map, rel, i);
                    out.push(c);
                    *prev_space = false;
                    word_start = true;
                    continue;
                }
            }
        }
        *prev_space = false;
        push_seg(map, out.len() - base, i);
        match transform {
            TextTransform::Uppercase => out.extend(c.to_uppercase()),
            TextTransform::Lowercase => out.extend(c.to_lowercase()),
            TextTransform::Capitalize if word_start => out.extend(c.to_uppercase()),
            _ => out.push(c),
        }
        word_start = false;
    }
}
