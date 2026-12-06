//! Width-independent preparation of an inline formatting context: one
//! string per IFC (white space processed, `text-transform` applied, U+FFFC
//! for atomic inlines, U+000A for forced breaks), the inline box list, the
//! items, bidi levels, shaping (per text item and bidi level run, through
//! the shared [`TextCache`](super::TextCache)), per-byte advances and
//! flags, tab stops and soft wrap opportunities.
//!
//! `::first-line` (CSS Pseudo 4 §2.2) is supported by preparing a second
//! variant of the content with first-line styles ([`Variant::FirstLine`]):
//! the line breaker uses it for the first formatted line only. Both variants
//! have the same items and boxes, only text positions may differ (when the
//! first-line style changes `text-transform`).
//!
//! `::first-letter` (CSS Pseudo 4 §2.3) becomes a synthetic inline box
//! around the first typographic letter unit of the first line (with the
//! punctuation that precedes or follows it).

use std::sync::Arc;

use ferrite_css::values::{
    Direction, Float, LengthPercentage, OverflowWrap, TextWrapMode, WhiteSpaceCollapse, WordBreak,
};
use ferrite_css::{ComputedStyle, PseudoElement};
use ferrite_dom::NodeId;
use ferrite_gfx::compat::{self, CompatArea};
use ferrite_gfx::{FontId, FontMetrics, ShapedText};

use super::breaks::{self, BreakInput};
use super::whitespace::{self, WsState};
use super::{
    F_BREAK_ALL, F_COLLAPSIBLE, F_HANG, F_KEEP_ALL, F_NOWRAP, F_OW_ANY, F_OW_BW, F_SEP, IBox, Item,
    PreparedIfc, Seg, Tab, TextItem, bidi,
};
use crate::box_tree::{BoxId, BoxKind, Outer};
use crate::flow::Layouter;
use crate::style::{border, clamp_len, margins_zero_auto, non_neg, padding};

/// Bound on the text of one IFC (longer content is truncated, reported).
pub(crate) const MAX_IFC_TEXT: usize = 16 << 20;

/// Shaping input chunks longer than this are split at a space (bounded
/// shaper input, finer cache granularity).
const MAX_SHAPE_CHUNK: usize = 16 << 10;

/// Which styles the content is prepared with.
#[derive(Clone)]
pub(crate) enum Variant {
    Normal,
    /// The `::first-line` style of the originating block container.
    FirstLine(Arc<ComputedStyle>),
}

/// Font, metrics and used line height of a style.
pub(crate) fn metrics_for(
    l: &mut Layouter<'_>,
    style: &ComputedStyle,
) -> (FontId, FontMetrics, f32, f32) {
    l.font_info(style)
}

pub(crate) fn font_size(style: &ComputedStyle) -> f32 {
    non_neg(style.font_size()).min(10_000.0)
}

fn len32(v: usize) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Word separator characters (CSS Text 3 §8.1 / §7.2.1): `word-spacing`
/// and justification apply to them.
pub(crate) fn is_word_separator(c: char) -> bool {
    matches!(
        c,
        ' ' | '\u{00A0}' | '\u{1361}' | '\u{10100}' | '\u{10101}' | '\u{1039F}' | '\u{1091F}'
    )
}

/// Characters that never get glyphs, advances or letter-spacing: forced
/// breaks, tabs (positioned separately), soft hyphens, zero-width spaces and
/// bidi/format controls.
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\n' | '\t'
            | '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

/// Extra advance after a cluster starting with `c` whose glyphs advance
/// `adv`: `letter-spacing` (CSS Text 3 §8.2) and, for word separators,
/// `word-spacing` (§8.1; percentages refer to the separator's advance).
#[inline]
pub(crate) fn spacing_after(c: char, adv: f32, t: &TextItem) -> f32 {
    if is_invisible(c) {
        return 0.0;
    }
    let mut e = t.letter_spacing;
    if is_word_separator(c) {
        e += t.word_spacing.0 + t.word_spacing.1 * adv / 100.0;
    }
    e
}

/// Derive the style a box gets on the first line from the `::first-line`
/// style (CSS Pseudo 4 §2.2.2: first-line properties are inherited by the
/// content of the first line). Groups the box inherited unchanged from the
/// block container are replaced by the first-line style's; groups the box
/// sets itself are kept (an approximation of re-cascading).
fn derive_first_line(
    orig: &Arc<ComputedStyle>,
    container: &Arc<ComputedStyle>,
    fl: &Arc<ComputedStyle>,
) -> Arc<ComputedStyle> {
    if Arc::ptr_eq(orig, container) {
        return fl.clone();
    }
    let font_same = Arc::ptr_eq(&orig.font, &container.font);
    let inh_same = Arc::ptr_eq(&orig.inherited, &container.inherited);
    if !font_same && !inh_same {
        return orig.clone();
    }
    let mut s = (**orig).clone();
    if font_same {
        s.font = fl.font.clone();
    }
    if inh_same {
        s.inherited = fl.inherited.clone();
    }
    Arc::new(s)
}

/// The `::first-letter` style for a letter inside a box styled `inner`:
/// inherited groups that the pseudo-element changed relative to its
/// originating element come from the pseudo style, the others from the box
/// containing the letter; non-inherited groups are the pseudo-element's.
fn derive_first_letter(
    inner: &Arc<ComputedStyle>,
    origin: &ComputedStyle,
    pseudo: &Arc<ComputedStyle>,
) -> Arc<ComputedStyle> {
    let mut s = (**pseudo).clone();
    if Arc::ptr_eq(&pseudo.font, &origin.font) {
        s.font = inner.font.clone();
    }
    if Arc::ptr_eq(&pseudo.inherited, &origin.inherited) {
        s.inherited = inner.inherited.clone();
    }
    Arc::new(s)
}

/// Punctuation that `::first-letter` includes around the letter (Unicode
/// Ps, Pe, Pi, Pf, Po; approximated).
fn is_fl_punct(c: char) -> bool {
    c.is_ascii_punctuation()
        && !matches!(
            c,
            '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~' | '-' | '_'
        )
        || matches!(
            c,
            '\u{00A1}' | '\u{00A7}' | '\u{00AB}' | '\u{00B6}' | '\u{00B7}' | '\u{00BB}' | '\u{00BF}'
                | '\u{2010}'..='\u{2027}'
                | '\u{2030}'..='\u{205E}'
                | '\u{3001}'..='\u{3003}'
                | '\u{3008}'..='\u{3011}'
                | '\u{3014}'..='\u{301F}'
                | '\u{FF01}'..='\u{FF0F}'
        )
}

/// Byte range of the `::first-letter` text in `s` (CSS Pseudo 4 §2.3):
/// preceding punctuation (with spaces between), the first letter or digit
/// with its combining marks, following punctuation. `None` when `s` has
/// other content first (no letter at all).
fn first_letter_span(s: &str) -> Option<(usize, usize)> {
    let mut it = s.char_indices().peekable();
    let mut start = None;
    // Leading collapsible spaces are not part of it.
    while let Some(&(i, c)) = it.peek() {
        if c == ' ' {
            it.next();
            continue;
        }
        start = Some(i);
        break;
    }
    let start = start?;
    let mut end = None;
    while let Some((i, c)) = it.next() {
        if c.is_alphanumeric() {
            let mut e = i + c.len_utf8();
            // Combining marks belong to the letter.
            while let Some(&(j, m)) = it.peek() {
                if matches!(m, '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
                {
                    e = j + m.len_utf8();
                    it.next();
                } else {
                    break;
                }
            }
            end = Some(e);
            break;
        }
        if !(is_fl_punct(c) || c == ' ') {
            return None;
        }
    }
    let mut end = end?;
    while let Some(&(j, c)) = it.peek() {
        if is_fl_punct(c) {
            end = j + c.len_utf8();
            it.next();
        } else {
            break;
        }
    }
    Some((start, end))
}

/// The block whose `::first-line` / `::first-letter` applies to the inline
/// content of `id`: `id` itself, or an ancestor whose first formatted line
/// is in `id` (`id` is its first in-flow child, recursively). Returns the
/// pseudo style found.
fn originating_pseudo(
    l: &Layouter<'_>,
    id: BoxId,
    pseudo: PseudoElement,
) -> Option<(NodeId, Arc<ComputedStyle>)> {
    let mut cur = id;
    for _ in 0..64 {
        let b = l.b(cur);
        if let Some(n) = b.node
            && b.pseudo.is_none()
            && let Some(s) = l.ctx.styles.pseudo(n, pseudo)
        {
            return Some((n, s.clone()));
        }
        // Atomic inlines, floats, abspos and table cells do not pass their
        // first line on to the ancestor.
        if b.outer != Outer::Block || !matches!(b.kind, BoxKind::Block { .. }) {
            return None;
        }
        let parent = b.parent?;
        let pb = l.b(parent);
        if !matches!(pb.kind, BoxKind::Block { .. }) {
            return None;
        }
        // Flex and grid containers have no first formatted line: their
        // ::first-line/::first-letter do not reach their items (CSS Grid 2
        // §5.1, CSS Flexbox 1 §3).
        if matches!(
            crate::flow::inner_display(&pb.style),
            Some(
                ferrite_css::values::DisplayInside::Grid | ferrite_css::values::DisplayInside::Flex
            )
        ) {
            return None;
        }
        let first_in_flow = pb.children.iter().copied().find(|&c| {
            !matches!(
                l.b(c).outer,
                Outer::Float | Outer::Abspos | Outer::OutsideMarker
            )
        });
        if first_in_flow != Some(cur) {
            return None;
        }
        cur = parent;
    }
    None
}

/// Prepare (or fetch the cached) inline content of container `id`.
pub(crate) fn prepared(l: &mut Layouter<'_>, id: BoxId) -> Arc<PreparedIfc> {
    if let Some(p) = &l.cache(id).ifc {
        return p.clone();
    }
    let mut p = prepare(l, id, &Variant::Normal);
    if let Some((_, fl)) = originating_pseudo(l, id, PseudoElement::FirstLine) {
        if fl.background_color().a > 0.0 || fl.background.layers.iter().any(|b| b.image.is_some()) {
            compat::report(
                CompatArea::Layout,
                "::first-line background",
                "first-line text is styled, but no box paints its background",
            );
        }
        let v = prepare(l, id, &Variant::FirstLine(fl));
        // The variants must agree on the item structure; otherwise (hostile
        // or unexpected content) first-line styles are not applied.
        if v.items.len() == p.items.len() && v.boxes.len() == p.boxes.len() {
            p.first_line = Some(Arc::new(v));
        }
    }
    let p = Arc::new(p);
    l.cache(id).ifc = Some(p.clone());
    p
}

/// Growable buffers in which a [`PreparedIfc`] is built, kept by the
/// [`Layouter`] across inline formatting contexts: the prepared data, which
/// is cached per box, is then allocated once at its final size instead of
/// growing (and copying) step by step.
#[derive(Default)]
pub(crate) struct PrepareBufs {
    text: String,
    items: Vec<Item>,
    boxes: Vec<IBox>,
    flags: Vec<u8>,
    src_maps: Vec<(u32, u32)>,
    runs: Vec<(u32, u32)>,
    wbr: Vec<u32>,
    atomics: Vec<u32>,
    map: Vec<(u32, u32)>,
}

impl PrepareBufs {
    /// A builder's [`PreparedIfc`] whose growable parts are these buffers.
    fn lend(&mut self, root: IBox) -> PreparedIfc {
        let mut boxes = std::mem::take(&mut self.boxes);
        boxes.clear();
        boxes.push(root);
        let mut p = PreparedIfc::empty(boxes);
        p.text = std::mem::take(&mut self.text);
        p.items = std::mem::take(&mut self.items);
        p.flags = std::mem::take(&mut self.flags);
        p.src_maps = std::mem::take(&mut self.src_maps);
        p.runs = std::mem::take(&mut self.runs);
        p
    }

    /// Replace the lent buffers of `p` by exact-size copies and take the
    /// buffers back (emptied, capacity kept).
    fn reclaim(&mut self, p: &mut PreparedIfc) {
        fn exact<T>(v: &mut Vec<T>, keep: &mut Vec<T>) {
            let mut out = Vec::with_capacity(v.len());
            out.append(v);
            *keep = std::mem::replace(v, out);
        }
        let text = p.text.as_str().to_owned();
        self.text = std::mem::replace(&mut p.text, text);
        self.text.clear();
        exact(&mut p.items, &mut self.items);
        exact(&mut p.boxes, &mut self.boxes);
        exact(&mut p.flags, &mut self.flags);
        exact(&mut p.src_maps, &mut self.src_maps);
        exact(&mut p.runs, &mut self.runs);
    }
}

struct Builder<'s> {
    p: PreparedIfc,
    ws: WsState,
    wbr: Vec<u32>,
    atomics: Vec<u32>,
    truncated: bool,
    container: Arc<ComputedStyle>,
    variant: &'s Variant,
    /// `::first-letter` style of the originating element, while the first
    /// letter has not been found yet.
    first_letter: Option<(Arc<ComputedStyle>, Arc<ComputedStyle>, NodeId)>,
    /// Text styles derived for the first-line variant, by original pointer.
    derived: Vec<(usize, Arc<ComputedStyle>)>,
    /// Source map of the text being processed (reused across texts).
    map: Vec<(u32, u32)>,
}

impl Builder<'_> {
    fn style_for(&mut self, orig: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
        let Variant::FirstLine(fl) = self.variant else {
            return orig.clone();
        };
        let key = Arc::as_ptr(orig) as usize;
        if let Some((_, s)) = self.derived.iter().find(|(k, _)| *k == key) {
            return s.clone();
        }
        let s = derive_first_line(orig, &self.container, fl);
        if self.derived.len() < 256 {
            self.derived.push((key, s.clone()));
        }
        s
    }
}

#[allow(clippy::too_many_arguments)]
fn ibox(
    l: &mut Layouter<'_>,
    node: Option<NodeId>,
    pseudo: Option<PseudoElement>,
    style: Arc<ComputedStyle>,
    first: bool,
    last: bool,
    parent: u32,
    depth: u32,
) -> IBox {
    let (_, metrics, line_height, _) = metrics_for(l, &style);
    let nowrap = style.inherited.text_wrap_mode == TextWrapMode::NoWrap;
    IBox {
        node,
        pseudo,
        nowrap,
        style,
        metrics,
        line_height,
        first,
        last,
        parent,
        depth,
    }
}

fn prepare(l: &mut Layouter<'_>, id: BoxId, variant: &Variant) -> PreparedIfc {
    let container_orig = l.b(id).style.clone();
    let container = match variant {
        Variant::Normal => container_orig.clone(),
        Variant::FirstLine(fl) => fl.clone(),
    };
    let root = ibox(
        l,
        l.b(id).node,
        match variant {
            Variant::Normal => None,
            Variant::FirstLine(_) => Some(PseudoElement::FirstLine),
        },
        container.clone(),
        true,
        true,
        0,
        0,
    );
    let first_letter = originating_pseudo(l, id, PseudoElement::FirstLetter).map(|(n, s)| {
        let origin = l
            .ctx
            .styles
            .get(n)
            .cloned()
            .unwrap_or_else(|| container_orig.clone());
        (s, origin, n)
    });
    let mut pool = l.prepare_bufs.take().unwrap_or_default();
    let mut wbr = std::mem::take(&mut pool.wbr);
    wbr.clear();
    let mut atomics = std::mem::take(&mut pool.atomics);
    atomics.clear();
    let mut map = std::mem::take(&mut pool.map);
    map.clear();
    let mut bld = Builder {
        p: pool.lend(root),
        ws: WsState::default(),
        wbr,
        atomics,
        truncated: false,
        container: container_orig.clone(),
        variant,
        first_letter,
        derived: Vec::new(),
        map,
    };
    // Iterative walk: (box, next child index, ibox index).
    let mut stack: Vec<(BoxId, usize, u32)> = vec![(id, 0, 0)];
    while let Some(top) = stack.last_mut() {
        let (bid, idx, ib) = *top;
        let b = l.b(bid);
        let Some(&c) = b.children.get(idx) else {
            stack.pop();
            if stack.is_empty() {
                break;
            }
            let pos = len32(bld.p.text.len());
            bld.p.items.push(Item::End { ibox: ib, pos });
            continue;
        };
        top.1 += 1;
        if bld.p.text.len() > MAX_IFC_TEXT {
            if !bld.truncated {
                bld.truncated = true;
                compat::report(
                    CompatArea::Layout,
                    "inline content length limit",
                    "inline formatting contexts are truncated beyond 16 MiB of text",
                );
            }
            continue;
        }
        let cb = l.b(c);
        let pos = len32(bld.p.text.len());
        match (&cb.kind, cb.outer) {
            (_, Outer::Float) => bld.p.items.push(Item::Float { id: c, pos }),
            (_, Outer::Abspos) => bld.p.items.push(Item::Abspos { id: c, pos }),
            (BoxKind::Inline { first, last }, _) => {
                let (first, last) = (*first, *last);
                let style = bld.style_for(&cb.style);
                let depth = bld.p.boxes.get(ib as usize).map_or(0, |x| x.depth) + 1;
                let nb = len32(bld.p.boxes.len());
                let x = ibox(l, cb.node, cb.pseudo, style, first, last, ib, depth);
                // CSS 2.1 §9.4.2: inline boxes with non-zero margins,
                // padding or borders make their line boxes non-empty.
                let edges = border(&x.style);
                let pd = padding(&x.style, 0.0);
                let ms = margins_zero_auto(&x.style, 0.0);
                let has_edges = edges.left + edges.right + pd.left + pd.right > 0.0
                    || ms.left != 0.0
                    || ms.right != 0.0
                    || !x.style.spacing.padding[1].is_zero()
                    || !x.style.spacing.padding[3].is_zero();
                if has_edges {
                    bld.p.has_content = true;
                }
                bld.p.boxes.push(x);
                bld.p.items.push(Item::Start { ibox: nb, pos });
                stack.push((c, 0, nb));
            }
            (BoxKind::Text { text, generated }, _) => {
                let style = bld.style_for(&cb.style);
                push_text(l, &mut bld, cb.node, text.clone(), *generated, style, ib);
            }
            (BoxKind::Marker(text), _) => {
                let style = bld.style_for(&cb.style);
                push_text(l, &mut bld, cb.node, text.clone(), true, style, ib);
            }
            (BoxKind::LineBreak, _) => {
                bld.p.has_content = true;
                bld.first_letter = None;
                // A forced break: U+000A (UAX #14 class LF gives the
                // mandatory break; it is excluded from rendering).
                bld.p.items.push(Item::Br { pos });
                bld.p.runs.push((pos, ib));
                bld.p.text.push('\n');
                bld.p.flags.push(0);
                bld.ws.prev_space = true;
                bld.ws.case.boundary();
            }
            (BoxKind::WordBreak, _) => {
                bld.p.items.push(Item::Wbr { pos });
                bld.wbr.push(pos);
            }
            _ => {
                // Atomic inline: U+FFFC placeholder.
                bld.p.has_content = true;
                bld.first_letter = None;
                bld.p.items.push(Item::Atomic { id: c, pos });
                bld.p.runs.push((pos, ib));
                bld.atomics.push(pos);
                bld.p.text.push('\u{fffc}');
                let f = bld
                    .p
                    .boxes
                    .get(ib as usize)
                    .map_or(0, |x| item_flags(&x.style));
                bld.p.flags.extend_from_slice(&[f; 3]);
                bld.ws.prev_space = false;
                bld.ws.case.boundary();
            }
        }
    }
    let p = finish(l, bld, &container, &mut pool);
    l.prepare_bufs = Some(pool);
    p
}

/// Item-level flag bits of a text style.
fn item_flags(style: &ComputedStyle) -> u8 {
    let ih = &style.inherited;
    let mut f = 0;
    if ih.text_wrap_mode == TextWrapMode::NoWrap {
        f |= F_NOWRAP;
    }
    match ih.word_break {
        WordBreak::BreakAll => f |= F_BREAK_ALL,
        WordBreak::KeepAll => f |= F_KEEP_ALL,
        WordBreak::BreakWord => f |= F_OW_ANY,
        WordBreak::Normal => {}
    }
    match ih.overflow_wrap {
        OverflowWrap::Anywhere => f |= F_OW_ANY,
        OverflowWrap::BreakWord => f |= F_OW_BW,
        OverflowWrap::Normal => {}
    }
    f
}

#[allow(clippy::too_many_arguments)]
fn push_text(
    l: &mut Layouter<'_>,
    bld: &mut Builder<'_>,
    node: Option<NodeId>,
    src: Arc<str>,
    generated: bool,
    style: Arc<ComputedStyle>,
    ib: u32,
) {
    let Some(node) = node else {
        return;
    };
    let start = bld.p.text.len();
    bld.map.clear();
    let res = whitespace::process(&src, &style, &mut bld.p.text, &mut bld.ws, &mut bld.map);
    let end = bld.p.text.len();
    if end == start {
        return;
    }
    let map_start = len32(bld.p.src_maps.len());
    bld.p.src_maps.extend_from_slice(&bld.map);
    let map_end = len32(bld.p.src_maps.len());
    // `::first-letter`: split off the first letter as a synthetic box.
    let mut split: Option<(usize, usize, Arc<ComputedStyle>)> = None;
    let mut fl_node = None;
    if let Some((pseudo, origin, origin_node)) = bld.first_letter.clone() {
        fl_node = Some(origin_node);
        let sub = bld.p.text.get(start..end).unwrap_or("");
        if let Some((a, b)) = first_letter_span(sub) {
            // The letter's box is the innermost box containing it, whose
            // style the text carries.
            let fls = derive_first_letter(&style, &origin, &pseudo);
            if fls.box_.float != Float::None {
                compat::report(
                    CompatArea::Layout,
                    "floating ::first-letter (laid out inline)",
                    "drop caps are laid out as inline first letters",
                );
            }
            split = Some((start + a, start + b, fls));
            bld.first_letter = None;
        } else if sub.chars().any(|ch| ch != ' ') {
            // Other content comes first: no first letter.
            bld.first_letter = None;
        }
    }
    let mk = |l: &mut Layouter<'_>,
              bld: &mut Builder<'_>,
              a: usize,
              b: usize,
              style: Arc<ComputedStyle>,
              ib: u32| {
        let (font, metrics, _, size) = metrics_for(l, &style);
        let ws = &style.inherited.word_spacing;
        let word_spacing = match ws {
            LengthPercentage::Px(v) => (clamp_len(*v), 0.0),
            LengthPercentage::Percent(p) => (0.0, clamp_len(*p)),
            LengthPercentage::Calc(c) => (clamp_len(c.eval(0.0)), 0.0),
        };
        let letter_spacing = style.inherited.letter_spacing.map(clamp_len).unwrap_or(0.0);
        let item = TextItem {
            node,
            generated,
            src: src.clone(),
            style,
            font,
            size,
            metrics,
            range: len32(a)..len32(b),
            src_map: map_start..map_end,
            map_base: len32(start),
            segs: 0..0,
            exact: !res.inexact,
            letter_spacing,
            word_spacing,
            hyphen: None,
        };
        bld.p.runs.push((len32(a), ib));
        bld.p.items.push(Item::Text(item));
    };
    match split {
        Some((a, b, fls)) => {
            if a > start {
                mk(l, bld, start, a, style.clone(), ib);
            }
            let depth = bld.p.boxes.get(ib as usize).map_or(0, |x| x.depth) + 1;
            let nb = len32(bld.p.boxes.len());
            let x = ibox(
                l,
                fl_node,
                Some(PseudoElement::FirstLetter),
                fls.clone(),
                true,
                true,
                ib,
                depth,
            );
            bld.p.boxes.push(x);
            bld.p.items.push(Item::Start {
                ibox: nb,
                pos: len32(a),
            });
            mk(l, bld, a, b, fls, nb);
            bld.p.items.push(Item::End {
                ibox: nb,
                pos: len32(b),
            });
            if end > b {
                mk(l, bld, b, end, style.clone(), ib);
            }
        }
        None => mk(l, bld, start, end, style.clone(), ib),
    }
    // Per-byte flags.
    let base_flags = item_flags(&style);
    let collapsible = matches!(
        style.inherited.white_space_collapse,
        WhiteSpaceCollapse::Collapse | WhiteSpaceCollapse::PreserveBreaks
    );
    let hangs = !collapsible
        && style.inherited.white_space_collapse == WhiteSpaceCollapse::Preserve
        && style.inherited.text_wrap_mode == TextWrapMode::Wrap;
    let sub = bld.p.text.get(start..end).unwrap_or("");
    let mut content = false;
    // Every byte starts with the item's flags; spaces, tabs and other word
    // separators are then marked (continuation bytes keep the item's).
    let flags = &mut bld.p.flags;
    let base = flags.len();
    flags.resize(base + sub.len(), base_flags);
    let out = flags.get_mut(base..).unwrap_or(&mut []);
    let bytes = sub.as_bytes();
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b < 0x80 {
            // ASCII fast path.
            let f = match b {
                b' ' if collapsible => base_flags | F_COLLAPSIBLE | F_SEP,
                b' ' if hangs => {
                    content = true;
                    base_flags | F_HANG | F_SEP
                }
                b'\t' if hangs => {
                    content = true;
                    base_flags | F_HANG
                }
                b' ' => {
                    content = true;
                    base_flags | F_SEP
                }
                _ => {
                    content = true;
                    i += 1;
                    continue;
                }
            };
            if let Some(slot) = out.get_mut(i) {
                *slot = f;
            }
            i += 1;
            continue;
        }
        let Some(ch) = sub.get(i..).and_then(|s| s.chars().next()) else {
            i += 1;
            continue;
        };
        let mut f = base_flags;
        if ch == '\u{3000}' && hangs {
            f |= F_HANG;
        } else if is_word_separator(ch) {
            f |= F_SEP;
        }
        content = true;
        if let Some(slot) = out.get_mut(i) {
            *slot = f;
        }
        i += ch.len_utf8();
    }
    if content {
        bld.p.has_content = true;
    }
}

fn finish(
    l: &mut Layouter<'_>,
    bld: Builder<'_>,
    container: &ComputedStyle,
    pool: &mut PrepareBufs,
) -> PreparedIfc {
    let Builder {
        mut p,
        wbr,
        atomics,
        map,
        ..
    } = bld;
    let n = p.text.len();
    debug_assert_eq!(p.flags.len(), n);
    p.flags.resize(n, 0);
    // Bidi levels (only when right-to-left content or controls exist).
    p.base_level = u8::from(container.inherited.direction == Direction::Rtl);
    if bidi::needed(l, &p, container) {
        let lv = bidi::resolve(l, &p, container);
        p.levels = lv.levels;
        p.paras = lv.paras;
    }
    // (Thai, Lao, Myanmar and Khmer are 3-byte UTF-8: lead byte 0xE0/0xE1.)
    if p.text.bytes().any(|b| b == 0xE0 || b == 0xE1)
        && p.text.chars().any(|c| {
            matches!(c, '\u{0E00}'..='\u{0EFF}' | '\u{1780}'..='\u{17FF}' | '\u{1000}'..='\u{109F}')
        })
    {
        compat::report(
            CompatArea::Layout,
            "dictionary line breaking (Thai, Lao, Khmer, Myanmar)",
            "words in scripts without spaces only break at spaces and punctuation",
        );
    }
    // Shaping: per text item, per bidi level run, split at forced breaks and
    // tabs (which are not shaped) and at MAX_SHAPE_CHUNK.
    let mut cum = vec![0.0f32; n + 1];
    // Usually one shaped segment per text item.
    let mut segs: Vec<Seg> = Vec::with_capacity(
        p.items
            .iter()
            .filter(|it| matches!(it, Item::Text(_)))
            .count(),
    );
    let mut tabs: Vec<Tab> = Vec::new();
    let mut shaped_count = 0u32;
    let text = std::mem::take(&mut p.text);
    let any_shy = text.contains('\u{00AD}');
    for ii in 0..p.items.len() {
        let Some(Item::Text(t)) = p.items.get(ii) else {
            continue;
        };
        let (rs, re) = (t.range.start as usize, t.range.end as usize);
        let (font, size, style) = (t.font, t.size, t.style.clone());
        let seg_start = len32(segs.len());
        let mut a = rs;
        while a < re {
            let Some(c) = text.get(a..).and_then(|s| s.chars().next()) else {
                break;
            };
            if c == '\n' {
                a += 1;
                continue;
            }
            if c == '\t' {
                // Tab stops (CSS Text 3 §4.2): multiples of tab-size spaces
                // (including spacing), measured from the block's content edge.
                let mut cnt = 0;
                let sp = l.text.shape(l.ctx.text, " ", font, size, false, &mut cnt);
                shaped_count += cnt;
                let space_w = sp.width;
                let item_ref = match p.items.get(ii) {
                    Some(Item::Text(t)) => t,
                    _ => break,
                };
                let ts = style.inherited.tab_size;
                let ts = if ts.is_finite() {
                    ts.clamp(0.0, 1000.0)
                } else {
                    8.0
                };
                let interval = ts * (space_w + spacing_after(' ', space_w, item_ref));
                tabs.push(Tab {
                    pos: len32(a),
                    interval: non_neg(interval),
                    min_gap: 0.5 * item_ref.metrics.zero_advance.max(0.0),
                });
                a += 1;
                continue;
            }
            // A run of shapeable text with one level.
            let lvl = p.levels.get(a).copied().unwrap_or(p.base_level);
            // Byte scan: '\n' and '\t' are ASCII, and levels only change
            // at character boundaries.
            let bytes = text.as_bytes();
            let limit = re.min(a + MAX_SHAPE_CHUNK + 4096);
            let mut b = a;
            while b < limit {
                let ch = bytes.get(b).copied().unwrap_or(b'\n');
                if ch == b'\n' || ch == b'\t' {
                    break;
                }
                if !p.levels.is_empty() && p.levels.get(b).copied() != Some(lvl) {
                    break;
                }
                b += 1;
                if b - a >= MAX_SHAPE_CHUNK && ch == b' ' {
                    break;
                }
            }
            while b < re && !text.is_char_boundary(b) {
                b += 1;
            }
            if b == a {
                // Defensive: always progress.
                b = a + c.len_utf8();
            }
            let sub = text.get(a..b).unwrap_or("");
            let rtl = lvl % 2 == 1;
            let mut cnt = 0;
            let shaped = l.text.shape(l.ctx.text, sub, font, size, rtl, &mut cnt);
            shaped_count += cnt;
            if let Some(Item::Text(t)) = p.items.get(ii) {
                add_advances(&mut cum, &text, a, &shaped, t);
            }
            segs.push(Seg {
                start: len32(a),
                end: len32(b),
                level: lvl,
                shaped,
            });
            a = b;
        }
        let seg_end = len32(segs.len());
        let has_shy = any_shy && text.get(rs..re).is_some_and(|s| s.contains('\u{00AD}'));
        let hyphen = if has_shy {
            let mut cnt = 0;
            let h = l
                .text
                .shape(l.ctx.text, "\u{2010}", font, size, false, &mut cnt);
            shaped_count += cnt;
            Some(h)
        } else {
            None
        };
        if let Some(Item::Text(t)) = p.items.get_mut(ii) {
            t.segs = seg_start..seg_end;
            t.hyphen = hyphen;
        }
    }
    l.stats.text_runs_shaped = l.stats.text_runs_shaped.saturating_add(shaped_count);
    p.text = text;
    // Exclusive prefix sums: cum[i] = advances of the bytes before i.
    let mut acc = 0.0f32;
    for v in cum.iter_mut() {
        let d = *v;
        *v = acc;
        acc += d;
    }
    p.cum = cum;
    p.segs = segs;
    p.tabs = tabs;
    p.runs.sort_by_key(|r| r.0);
    p.breaks = breaks::compute(&BreakInput {
        text: &p.text,
        flags: &p.flags,
        runs: &p.runs,
        boxes: &p.boxes,
        wbr: &wbr,
        atomics: &atomics,
    });
    pool.reclaim(&mut p);
    pool.wbr = wbr;
    pool.atomics = atomics;
    pool.map = map;
    p
}

/// Add the advances of one shaped segment starting at byte `a` to the
/// per-byte advance array (each cluster's advance and spacing goes to its
/// first byte).
fn add_advances(adv: &mut [f32], text: &str, a: usize, s: &ShapedText, t: &TextItem) {
    let glyphs = &s.glyphs;
    let spacing = t.letter_spacing != 0.0 || t.word_spacing != (0.0, 0.0);
    let bytes = text.as_bytes();
    // Fast path: ASCII without spacing, one glyph per byte in order (no
    // ASCII character in a shaped segment is invisible).
    if !spacing
        && bytes
            .get(a..a + glyphs.len())
            .is_some_and(|seg| seg.is_ascii())
        && glyphs
            .iter()
            .enumerate()
            .all(|(k, g)| g.cluster as usize == k)
        && let Some(slots) = adv.get_mut(a..a + glyphs.len())
    {
        for (slot, g) in slots.iter_mut().zip(glyphs) {
            *slot += g.advance;
        }
        return;
    }
    let mut i = 0;
    while i < glyphs.len() {
        let cl = glyphs[i].cluster;
        let mut w = 0.0;
        let mut j = i;
        while j < glyphs.len() && glyphs[j].cluster == cl {
            w += glyphs[j].advance;
            j += 1;
        }
        let at = a + cl as usize;
        // ASCII fast path: no ASCII character in a shaped segment is
        // invisible ('\n' and '\t' are never shaped).
        let c = match bytes.get(at) {
            Some(&b) if b < 0x80 => b as char,
            _ => text.get(at..).and_then(|s| s.chars().next()).unwrap_or(' '),
        };
        let w = if !c.is_ascii() && is_invisible(c) {
            0.0
        } else {
            w
        };
        if let Some(slot) = adv.get_mut(at) {
            *slot += w;
            if spacing {
                *slot += spacing_after(c, w, t);
            }
        }
        i = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_letter_spans() {
        assert_eq!(first_letter_span("Hello"), Some((0, 1)));
        assert_eq!(first_letter_span("  \"Hi\""), Some((2, 4)));
        assert_eq!(first_letter_span("« A »"), Some((0, 4)));
        assert_eq!(first_letter_span("e\u{301}t"), Some((0, 3)));
        assert_eq!(first_letter_span("¿Qué?"), Some((0, 3)));
        assert_eq!(first_letter_span("  "), None);
        assert_eq!(first_letter_span("$5"), None);
    }
}
