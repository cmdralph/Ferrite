//! `background-clip: text` (CSS Backgrounds 4 §2.1): "The background is
//! painted within (clipped to) the intersection of the border box and the
//! geometry of the text in the element and its in-flow and floated
//! descendants." "The text color has no effect on the painting of the
//! background."
//!
//! The background layers whose clip is `text` (and the background color,
//! when the bottom-most layer's is) are emitted inside a
//! [`DisplayItem::PushTextClip`](crate::display_list::DisplayItem::PushTextClip)
//! holding the glyph runs of that text; the compositor clips to their glyph
//! coverage. The painting area itself is the border box
//! ([`BoxGeom::area`](crate::border::BoxGeom)).
//!
//! Approximations (reported): text decorations and emphasis marks, which
//! the spec includes in the text geometry, are not part of the clip; text
//! inside transformed descendants is taken at its untransformed position,
//! and text inside descendant scroll containers at scroll offset zero.

use ferrite_css::values::BoxArea;
use ferrite_gfx::{Color, Point, Rect};
use ferrite_layout::fragment::{BoxFragment, Fragment};

use crate::border::BoxGeom;
use crate::display_list::GlyphRun;
use crate::paint::Painter;
use crate::text::positioned_run;
use crate::util::{add, finite_or, point_finite};

/// Most glyphs one text clip collects (further text is left out of the
/// clip, reported).
pub(crate) const MAX_TEXT_CLIP_GLYPHS: usize = 1 << 16;

/// Most fragments one text clip visits (hostile trees).
const MAX_TEXT_CLIP_FRAGMENTS: usize = 1 << 20;

/// The glyph runs of a box's text, cached for the background color and
/// each text-clipped layer of one box.
pub(crate) struct TextClipCache {
    /// Fragment address and absolute origin the runs were collected for.
    key: (usize, Point),
    runs: Vec<GlyphRun>,
    bounds: Rect,
}

/// What [`collect`] found besides the runs.
#[derive(Default)]
struct Notes {
    truncated: bool,
    decorated: bool,
    transformed: bool,
    scrolled: bool,
}

/// The glyph runs of the text of `b` (border box at `origin`) and its
/// in-flow and floated descendants, at most [`MAX_TEXT_CLIP_GLYPHS`]
/// glyphs.
fn collect(b: &BoxFragment, origin: Point, notes: &mut Notes) -> Vec<GlyphRun> {
    let mut runs = Vec::new();
    let mut glyphs = 0usize;
    let mut visited = 0usize;
    notes.decorated |= !b.style.text_reset.text_decoration_line.is_none();
    let mut stack: Vec<(&Fragment, Point)> = b.children.iter().rev().map(|c| (c, origin)).collect();
    while let Some((f, parent)) = stack.pop() {
        visited += 1;
        if visited > MAX_TEXT_CLIP_FRAGMENTS {
            notes.truncated = true;
            break;
        }
        match f {
            Fragment::Box(c) => {
                let style = &*c.style;
                // Out-of-flow (absolutely positioned) descendants' text is
                // not part of the element's text geometry.
                if style.display().is_none() || style.box_.position.is_absolutely_positioned() {
                    continue;
                }
                notes.decorated |= !style.text_reset.text_decoration_line.is_none();
                notes.transformed |= !style.box_.transform.is_empty();
                notes.scrolled |= c.scroll_id.is_some();
                let at = add(parent, c.border_box.origin);
                if !point_finite(at) {
                    continue;
                }
                stack.extend(c.children.iter().rev().map(|k| (k, at)));
            }
            Fragment::Line(l) => {
                let at = add(parent, l.rect.origin);
                if !point_finite(at) {
                    continue;
                }
                stack.extend(l.children.iter().rev().map(|k| (k, at)));
            }
            Fragment::Text(t) => {
                if !Painter::is_visible(&t.style) {
                    continue;
                }
                let at = add(parent, t.rect.origin);
                let baseline = at.y + finite_or(t.baseline, 0.0);
                if !point_finite(at) || !baseline.is_finite() {
                    continue;
                }
                let frag = Rect::new(
                    at.x,
                    at.y,
                    finite_or(t.rect.width(), 0.0).max(0.0),
                    finite_or(t.rect.height(), 0.0).max(0.0),
                );
                for run in &t.runs {
                    if glyphs.saturating_add(run.glyphs.len()) > MAX_TEXT_CLIP_GLYPHS {
                        notes.truncated = true;
                        return runs;
                    }
                    if let Some(r) = positioned_run(run, at.x, baseline, frag, Color::BLACK) {
                        glyphs += r.glyphs.len();
                        runs.push(r);
                    }
                }
            }
        }
    }
    runs
}

impl Painter<'_, '_> {
    /// Run `paint` (a background layer or color with clip `clip`) clipped
    /// to the text of `b` when `clip` is `text`; without text, nothing is
    /// painted.
    pub(crate) fn clipped_to(
        &mut self,
        b: &BoxFragment,
        g: &BoxGeom,
        clip: BoxArea,
        paint: impl FnOnce(&mut Self),
    ) {
        if clip != BoxArea::Text {
            paint(self);
            return;
        }
        if self.push_text_clip(b, g.border_box) {
            paint(self);
            self.em.pop_clip();
        }
    }

    /// Open a text clip with the glyphs of `b` within its border box
    /// `border_box` (absolute); `false` (nothing opened) when no text is
    /// inside it.
    fn push_text_clip(&mut self, b: &BoxFragment, border_box: Rect) -> bool {
        let origin = border_box.origin;
        let key = (std::ptr::from_ref::<BoxFragment>(b) as usize, origin);
        let cached = self.text_clip.as_ref().is_some_and(|c| c.key == key);
        if !cached {
            let mut notes = Notes::default();
            let runs = collect(b, origin, &mut notes);
            if notes.truncated {
                self.rep.report(
                    "background-clip: text (very long text)",
                    "text beyond 65536 glyphs is left out of the clip",
                );
            }
            if notes.decorated {
                self.rep.report(
                    "background-clip: text with text decorations",
                    "decoration lines are not part of the clip (only glyphs)",
                );
            }
            if notes.transformed || notes.scrolled {
                self.rep.report(
                    "background-clip: text in transformed or scrolled descendants",
                    "their text clips at its untransformed, unscrolled position",
                );
            }
            let bounds = runs
                .iter()
                .map(|r| r.bounds)
                .reduce(|a, r| a.union(&r))
                .unwrap_or(Rect::ZERO);
            self.text_clip = Some(TextClipCache { key, runs, bounds });
        }
        let Some(c) = &self.text_clip else {
            return false;
        };
        // The clip is the intersection of the border box and the glyphs.
        let bounds = match c.bounds.intersection(&border_box) {
            Some(r) if !c.runs.is_empty() && r.is_finite() && !r.is_empty() => r,
            _ => return false,
        };
        self.em.push_text_clip(c.runs.clone(), bounds);
        true
    }
}
