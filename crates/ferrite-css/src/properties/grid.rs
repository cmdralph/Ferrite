//! CSS Grid 2 (§7 explicit grid, §8 placement properties) and CSS Box
//! Alignment 3 (§5–§6) value grammars. Grid layout itself arrives in
//! Milestone 3; these values are parsed and computed fully.

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_gfx::compat::{CompatArea, report};

use super::input::{Input, MAX_LIST_ITEMS, PResult, ParseError};
use super::numeric::{Range, SpecLength, parse_flex, parse_integer, parse_length_percentage};
use super::{CompCx, ParseCx};
use crate::computed::GridTemplateAreas;
use crate::syntax::{BlockKind, ComponentValue};
use crate::values::{
    Align, GridAutoFlow, GridLine, GridTemplate, RepeatCount, SubgridLineNames, TrackBreadth,
    TrackListItem, TrackSize,
};

/// Upper bound on explicit repetition counts and line numbers, so hostile
/// values cannot make layout allocate unbounded grids.
pub(crate) const MAX_GRID_REPEAT: u32 = 10_000;
pub(crate) const MAX_GRID_LINE: i32 = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecBreadth {
    Length(SpecLength),
    Fr(f32),
    MinContent,
    MaxContent,
    Auto,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecTrackSize {
    Breadth(SpecBreadth),
    MinMax(SpecBreadth, SpecBreadth),
    FitContent(SpecLength),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecTrackItem {
    LineNames(Vec<Arc<str>>),
    Track(SpecTrackSize),
    Repeat(RepeatCount, Vec<SpecTrackItem>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecGridTemplate {
    None,
    Tracks(Vec<SpecTrackItem>),
    /// `subgrid <line-name-list>?` (names are already computed values).
    Subgrid(Vec<SubgridLineNames>),
}

impl SpecBreadth {
    fn compute(&self, cx: &CompCx<'_>) -> TrackBreadth {
        match self {
            SpecBreadth::Length(l) => TrackBreadth::Length(l.compute(cx.units)),
            SpecBreadth::Fr(f) => TrackBreadth::Fr(*f),
            SpecBreadth::MinContent => TrackBreadth::MinContent,
            SpecBreadth::MaxContent => TrackBreadth::MaxContent,
            SpecBreadth::Auto => TrackBreadth::Auto,
        }
    }

    fn is_fixed(&self) -> bool {
        matches!(self, SpecBreadth::Length(_))
    }
}

impl SpecTrackSize {
    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> TrackSize {
        match self {
            SpecTrackSize::Breadth(b) => TrackSize::Breadth(b.compute(cx)),
            SpecTrackSize::MinMax(a, b) => TrackSize::MinMax(a.compute(cx), b.compute(cx)),
            SpecTrackSize::FitContent(l) => TrackSize::FitContent(l.compute(cx.units)),
        }
    }

    /// `<fixed-size>` (Grid §7.2.2).
    fn is_fixed(&self) -> bool {
        match self {
            SpecTrackSize::Breadth(b) => b.is_fixed(),
            SpecTrackSize::MinMax(a, b) => a.is_fixed() || b.is_fixed(),
            SpecTrackSize::FitContent(_) => false,
        }
    }
}

fn compute_items(items: &[SpecTrackItem], cx: &CompCx<'_>) -> Vec<TrackListItem> {
    items
        .iter()
        .map(|it| match it {
            SpecTrackItem::LineNames(n) => TrackListItem::LineNames(n.clone()),
            SpecTrackItem::Track(t) => TrackListItem::Track(t.compute(cx)),
            SpecTrackItem::Repeat(c, inner) => {
                TrackListItem::Repeat(c.clone(), compute_items(inner, cx))
            }
        })
        .collect()
}

impl SpecGridTemplate {
    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> GridTemplate {
        match self {
            SpecGridTemplate::None => GridTemplate::None,
            SpecGridTemplate::Subgrid(names) => GridTemplate::Subgrid(names.clone()),
            SpecGridTemplate::Tracks(items) => GridTemplate::Tracks(compute_items(items, cx)),
        }
    }
}

/// `<track-breadth> = <length-percentage [0,∞]> | <flex [0,∞]> |
/// min-content | max-content | auto`.
fn parse_breadth(i: &mut Input<'_>, cx: &ParseCx<'_>, allow_flex: bool) -> PResult<SpecBreadth> {
    if let Some(k) = i.try_keyword(&[
        ("min-content", SpecBreadth::MinContent),
        ("max-content", SpecBreadth::MaxContent),
        ("auto", SpecBreadth::Auto),
    ]) {
        return Ok(k);
    }
    if allow_flex && let Ok(f) = parse_flex(i) {
        return Ok(SpecBreadth::Fr(f));
    }
    parse_length_percentage(i, cx, Range::NonNegative).map(SpecBreadth::Length)
}

/// `<track-size> = <track-breadth> | minmax( <inflexible-breadth> ,
/// <track-breadth> ) | fit-content( <length-percentage [0,∞]> )`.
pub(crate) fn parse_track_size(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecTrackSize> {
    if let Some(name) = i.peek_function_name() {
        if name.eq_ignore_ascii_case("minmax") {
            let (_, args) = i.expect_function()?;
            return Input::parse_nested(args, |a| {
                let min = parse_breadth(a, cx, false)?;
                a.expect_comma()?;
                let max = parse_breadth(a, cx, true)?;
                Ok(SpecTrackSize::MinMax(min, max))
            });
        }
        if name.eq_ignore_ascii_case("fit-content") {
            let (_, args) = i.expect_function()?;
            return Input::parse_nested(args, |a| {
                parse_length_percentage(a, cx, Range::NonNegative).map(SpecTrackSize::FitContent)
            });
        }
    }
    parse_breadth(i, cx, true).map(SpecTrackSize::Breadth)
}

/// `<line-names> = '[' <custom-ident>* ']'`.
fn parse_line_names(i: &mut Input<'_>) -> PResult<Vec<Arc<str>>> {
    let Some(ComponentValue::Block {
        kind: BlockKind::Square,
        contents,
    }) = i.peek()
    else {
        return Err(ParseError);
    };
    let names = Input::parse_nested(contents, |a| {
        let mut names = Vec::new();
        while !a.is_exhausted() {
            names.push(parse_custom_ident(a, &["span", "auto"])?);
            if names.len() > MAX_LIST_ITEMS {
                return Err(ParseError);
            }
        }
        Ok(names)
    })?;
    i.next();
    Ok(names)
}

/// `<custom-ident>` (Values 4 §4.2): not a CSS-wide keyword, `default`, or
/// one of `excluded`.
pub(crate) fn parse_custom_ident(i: &mut Input<'_>, excluded: &[&str]) -> PResult<Arc<str>> {
    i.try_parse(|i| {
        let s = i.expect_ident()?;
        if [
            "initial",
            "inherit",
            "unset",
            "revert",
            "revert-layer",
            "default",
        ]
        .iter()
        .chain(excluded)
        .any(|k| s.eq_ignore_ascii_case(k))
        {
            return Err(ParseError);
        }
        Ok(Arc::from(s))
    })
}

/// Parse `[ <line-names>? <track-size or repeat> ]+ <line-names>?`.
/// `allow_repeat`: 0 = no repeat(), 1 = repeat() allowed.
fn parse_track_list_items(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    allow_repeat: bool,
    in_repeat: bool,
) -> PResult<Vec<SpecTrackItem>> {
    let mut items = Vec::new();
    let mut tracks = 0;
    loop {
        if let Ok(names) = parse_line_names(i) {
            // Adjacent line-name lists merge.
            if let Some(SpecTrackItem::LineNames(prev)) = items.last_mut() {
                prev.extend(names);
            } else {
                items.push(SpecTrackItem::LineNames(names));
            }
            continue;
        }
        if allow_repeat
            && !in_repeat
            && i.peek_function_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("repeat"))
        {
            let (_, args) = i.expect_function()?;
            let (count, inner) = Input::parse_nested(args, |a| {
                let count = if a.try_ident("auto-fill") {
                    RepeatCount::AutoFill
                } else if a.try_ident("auto-fit") {
                    RepeatCount::AutoFit
                } else {
                    let n = parse_integer(a, cx, Some(1))?
                        .constant()
                        .ok_or(ParseError)?;
                    RepeatCount::Count((n as u32).min(MAX_GRID_REPEAT))
                };
                a.expect_comma()?;
                let inner = parse_track_list_items(a, cx, false, true)?;
                Ok((count, inner))
            })?;
            items.push(SpecTrackItem::Repeat(count, inner));
            tracks += 1;
        } else if let Ok(t) = i.try_parse(|i| parse_track_size(i, cx)) {
            items.push(SpecTrackItem::Track(t));
            tracks += 1;
        } else {
            break;
        }
        if items.len() > MAX_LIST_ITEMS {
            return Err(ParseError);
        }
    }
    if tracks == 0 {
        return Err(ParseError);
    }
    Ok(items)
}

fn all_fixed(items: &[SpecTrackItem]) -> bool {
    items.iter().all(|it| match it {
        SpecTrackItem::LineNames(_) => true,
        SpecTrackItem::Track(t) => t.is_fixed(),
        SpecTrackItem::Repeat(_, inner) => all_fixed(inner),
    })
}

/// `grid-template-rows`/`-columns: none | <track-list> | <auto-track-list>
/// | subgrid <line-name-list>?` (Grid 2 §7.2).
pub(crate) fn parse_grid_template(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<SpecGridTemplate> {
    if i.try_ident("none") {
        return Ok(SpecGridTemplate::None);
    }
    if i.try_ident("subgrid") {
        return Ok(SpecGridTemplate::Subgrid(parse_line_name_list(i, cx)?));
    }
    if i.try_ident("masonry") {
        report(CompatArea::Css, "masonry layout", "grid-template: masonry");
        return Err(ParseError);
    }
    let items = parse_track_list_items(i, cx, true, false)?;
    validate_track_list(&items)?;
    Ok(SpecGridTemplate::Tracks(items))
}

/// Upper bound on the expanded entries of a subgrid's `<line-name-list>`:
/// a subgrid has at most `MAX_GRID_LINE` tracks, so later names would be
/// ignored anyway (Grid 2 §7.2 "excess `<line-names>` are ignored").
const MAX_SUBGRID_NAMES: usize = MAX_GRID_LINE as usize + 1;

/// `<line-name-list> = [ <line-names> | <name-repeat> ]+` with
/// `<name-repeat> = repeat( [ <integer [1,∞]> | auto-fill ], <line-names>+ )`
/// (Grid 2 §7.2), optional after `subgrid`. Integer repetitions are
/// expanded; `auto-fill` is valid once per list (§7.2.3.2).
fn parse_line_name_list(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<Vec<SubgridLineNames>> {
    let mut out = Vec::new();
    let mut expanded = 0usize;
    let mut auto_fill = false;
    loop {
        if let Ok(names) = parse_line_names(i) {
            if expanded < MAX_SUBGRID_NAMES {
                out.push(SubgridLineNames::Names(names));
                expanded += 1;
            }
            continue;
        }
        if !i
            .peek_function_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("repeat"))
        {
            break;
        }
        let (_, args) = i.expect_function()?;
        let (count, inner) = Input::parse_nested(args, |a| {
            let count = if a.try_ident("auto-fill") {
                None
            } else {
                let n = parse_integer(a, cx, Some(1))?
                    .constant()
                    .ok_or(ParseError)?;
                Some((n as u32).min(MAX_GRID_REPEAT))
            };
            a.expect_comma()?;
            let mut inner = Vec::new();
            while let Ok(names) = parse_line_names(a) {
                inner.push(names);
                if inner.len() > MAX_LIST_ITEMS {
                    return Err(ParseError);
                }
            }
            if inner.is_empty() {
                return Err(ParseError);
            }
            Ok((count, inner))
        })?;
        match count {
            None if auto_fill => return Err(ParseError),
            None => {
                auto_fill = true;
                out.push(SubgridLineNames::AutoFill(inner));
            }
            Some(n) => {
                for _ in 0..n {
                    for names in &inner {
                        if expanded >= MAX_SUBGRID_NAMES {
                            break;
                        }
                        out.push(SubgridLineNames::Names(names.clone()));
                        expanded += 1;
                    }
                }
            }
        }
    }
    Ok(out)
}

fn validate_track_list(items: &[SpecTrackItem]) -> PResult<()> {
    let auto_repeats = items
        .iter()
        .filter(|it| {
            matches!(
                it,
                SpecTrackItem::Repeat(RepeatCount::AutoFill | RepeatCount::AutoFit, _)
            )
        })
        .count();
    if auto_repeats > 1 || (auto_repeats == 1 && !all_fixed(items)) {
        return Err(ParseError);
    }
    Ok(())
}

/// `grid-auto-rows`/`-columns: <track-size>+`.
pub(crate) fn parse_track_sizes(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
) -> PResult<Vec<SpecTrackSize>> {
    let mut out = Vec::new();
    while let Ok(t) = i.try_parse(|i| parse_track_size(i, cx)) {
        out.push(t);
        if out.len() > MAX_LIST_ITEMS {
            return Err(ParseError);
        }
    }
    if out.is_empty() {
        Err(ParseError)
    } else {
        Ok(out)
    }
}

/// Validate `grid-template-areas` strings (Grid 2 §7.3): every row has the
/// same number of cells and every named area is a filled rectangle.
pub(crate) fn areas_from_strings(rows: &[&str]) -> PResult<GridTemplateAreas> {
    let mut out: Vec<Vec<Option<Arc<str>>>> = Vec::with_capacity(rows.len());
    let mut cells_total = 0usize;
    for row in rows {
        let mut cells = Vec::new();
        let mut chars = row.chars().peekable();
        while let Some(&c) = chars.peek() {
            if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}') {
                chars.next();
            } else if c == '.' {
                while chars.peek() == Some(&'.') {
                    chars.next();
                }
                cells.push(None);
            } else if crate::tokenizer::is_ident_code_point(c) {
                let mut name = String::new();
                while let Some(&c) = chars.peek() {
                    if crate::tokenizer::is_ident_code_point(c) {
                        name.push(c);
                        chars.next();
                    } else {
                        break;
                    }
                }
                cells.push(Some(Arc::from(name)));
            } else {
                // A trash token makes the declaration invalid.
                return Err(ParseError);
            }
        }
        if cells.is_empty() {
            return Err(ParseError);
        }
        if let Some(first) = out.first()
            && first.len() != cells.len()
        {
            return Err(ParseError);
        }
        cells_total += cells.len();
        if cells_total > 100_000 {
            return Err(ParseError);
        }
        out.push(cells);
    }
    if out.is_empty() {
        return Err(ParseError);
    }
    let mut boxes: HashMap<&str, (usize, usize, usize, usize, usize)> = HashMap::new();
    for (r, row) in out.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if let Some(name) = cell {
                let e = boxes.entry(name).or_insert((r, r, c, c, 0));
                e.0 = e.0.min(r);
                e.1 = e.1.max(r);
                e.2 = e.2.min(c);
                e.3 = e.3.max(c);
                e.4 += 1;
            }
        }
    }
    for (r0, r1, c0, c1, n) in boxes.values() {
        if (r1 - r0 + 1) * (c1 - c0 + 1) != *n {
            return Err(ParseError);
        }
    }
    Ok(Arc::from(out))
}

/// `grid-template-areas: none | <string>+`.
pub(crate) fn parse_grid_template_areas(i: &mut Input<'_>) -> PResult<Option<GridTemplateAreas>> {
    if i.try_ident("none") {
        return Ok(None);
    }
    let mut rows = Vec::new();
    while let Ok(s) = i.try_parse(|i| i.expect_string()) {
        rows.push(s);
    }
    areas_from_strings(&rows).map(Some)
}

/// `grid-auto-flow: [ row | column ] || dense`.
pub(crate) fn parse_grid_auto_flow(i: &mut Input<'_>) -> PResult<GridAutoFlow> {
    let mut flow = GridAutoFlow::default();
    let mut dir = false;
    let mut dense = false;
    for _ in 0..2 {
        if !dir && i.try_ident("row") {
            dir = true;
        } else if !dir && i.try_ident("column") {
            dir = true;
            flow.column = true;
        } else if !dense && i.try_ident("dense") {
            dense = true;
            flow.dense = true;
        }
    }
    if !dir && !dense {
        return Err(ParseError);
    }
    Ok(flow)
}

/// `<grid-line> = auto | <custom-ident> | [ <integer> && <custom-ident>? ]
/// | [ span && [ <integer [1,∞]> || <custom-ident> ] ]` (Grid 2 §8.3).
pub(crate) fn parse_grid_line(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<GridLine> {
    if i.try_ident("auto") {
        return Ok(GridLine::Auto);
    }
    let mut span = false;
    let mut int: Option<i32> = None;
    let mut ident: Option<Arc<str>> = None;
    for _ in 0..3 {
        if !span && i.try_ident("span") {
            span = true;
            continue;
        }
        if int.is_none()
            && let Ok(n) = parse_integer(i, cx, None)
        {
            let v = n.constant().ok_or(ParseError)?;
            int = Some((v as i32).clamp(-MAX_GRID_LINE, MAX_GRID_LINE));
            continue;
        }
        if ident.is_none()
            && let Ok(s) = parse_custom_ident(i, &["span", "auto"])
        {
            ident = Some(s);
            continue;
        }
        break;
    }
    if span {
        // `span` must be first or last, not between the integer and name;
        // the order-free grammar above accepts both orders of the parts.
        let n = int.unwrap_or(1);
        if n < 1 || (int.is_none() && ident.is_none()) {
            return Err(ParseError);
        }
        return Ok(GridLine::Span(n as u32, ident));
    }
    match (int, ident) {
        (Some(0), _) => Err(ParseError),
        (Some(n), name) => Ok(GridLine::Line(n, name)),
        (None, Some(name)) => Ok(GridLine::Line(0, Some(name))),
        (None, None) => Err(ParseError),
    }
}

// ---------------------------------------------------------------------------
// Box Alignment 3
// ---------------------------------------------------------------------------

/// Which alignment property is being parsed (they accept different
/// keyword sets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AlignProp {
    JustifyContent,
    AlignContent,
    JustifySelf,
    AlignSelf,
    JustifyItems,
    AlignItems,
}

/// `<overflow-position>`: `Some(true)` for `safe`, `Some(false)` for
/// `unsafe`.
fn overflow_position(i: &mut Input<'_>) -> Option<bool> {
    if i.try_ident("safe") {
        report(
            CompatArea::Css,
            "safe alignment",
            "honoured by flex and grid layout; treated as the plain alignment elsewhere",
        );
        Some(true)
    } else if i.try_ident("unsafe") {
        Some(false)
    } else {
        None
    }
}

/// Parse one of the alignment properties (Box Alignment 3 §5.1, §6.1,
/// §6.2, plus the `legacy` form of `justify-items`), dropping `safe`.
#[cfg(test)]
pub(crate) fn parse_align(i: &mut Input<'_>, prop: AlignProp) -> PResult<Align> {
    parse_align_safe(i, prop).map(|(a, _)| a)
}

/// [`parse_align`], also returning whether the `safe` overflow position
/// was given.
pub(crate) fn parse_align_safe(i: &mut Input<'_>, prop: AlignProp) -> PResult<(Align, bool)> {
    use AlignProp::*;
    let is_content = matches!(prop, JustifyContent | AlignContent);
    let is_self = matches!(prop, JustifySelf | AlignSelf);
    let justify = matches!(prop, JustifyContent | JustifySelf | JustifyItems);
    if is_self && i.try_ident("auto") {
        return Ok((Align::Auto, false));
    }
    if i.try_ident("normal") {
        return Ok((Align::Normal, false));
    }
    if prop == JustifyItems
        && let Ok(a) = i.try_parse(|i| {
            // `legacy && [ left | right | center ]?`
            let mut legacy = false;
            let mut dir = None;
            for _ in 0..2 {
                if !legacy && i.try_ident("legacy") {
                    legacy = true;
                } else if dir.is_none() {
                    dir = i.try_keyword(&[
                        ("left", Align::Left),
                        ("right", Align::Right),
                        ("center", Align::Center),
                    ]);
                }
            }
            if !legacy {
                return Err(ParseError);
            }
            Ok(dir.unwrap_or(Align::Normal))
        })
    {
        return Ok((a, false));
    }
    if !is_content || prop == AlignContent {
        // <baseline-position> (justify-content does not take it).
        if let Ok(a) = i.try_parse(|i| {
            if i.try_ident("first") {
                i.expect_ident_matching("baseline")?;
                return Ok(Align::Baseline);
            }
            if i.try_ident("last") {
                i.expect_ident_matching("baseline")?;
                return Ok(Align::LastBaseline);
            }
            i.expect_ident_matching("baseline")?;
            Ok(Align::Baseline)
        }) {
            return Ok((a, false));
        }
    }
    if i.try_ident("stretch") {
        return Ok((Align::Stretch, false));
    }
    if is_content
        && let Some(a) = i.try_keyword(&[
            ("space-between", Align::SpaceBetween),
            ("space-around", Align::SpaceAround),
            ("space-evenly", Align::SpaceEvenly),
        ])
    {
        return Ok((a, false));
    }
    let safe = overflow_position(i) == Some(true);
    let mut table: Vec<(&str, Align)> = vec![
        ("center", Align::Center),
        ("start", Align::Start),
        ("end", Align::End),
        ("flex-start", Align::FlexStart),
        ("flex-end", Align::FlexEnd),
        // Box Alignment 3 §4.1: the start/end of placement; in flex
        // layout the main-/cross-start and -end sides (as `flex-start` /
        // `flex-end`), elsewhere `start` / `end` (as `flex-start` /
        // `flex-end` behave outside flex layout).
        ("flow-start", Align::FlexStart),
        ("flow-end", Align::FlexEnd),
    ];
    if !is_content {
        table.push(("self-start", Align::SelfStart));
        table.push(("self-end", Align::SelfEnd));
    }
    if justify {
        table.push(("left", Align::Left));
        table.push(("right", Align::Right));
    }
    if !is_content && i.try_ident("anchor-center") {
        report(
            CompatArea::Css,
            "anchor-center alignment",
            "treated as center",
        );
        return Ok((Align::Center, safe));
    }
    i.try_keyword(&table).map(|a| (a, safe)).ok_or(ParseError)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn with<T>(s: &str, f: impl FnOnce(&mut Input<'_>, &ParseCx<'_>) -> PResult<T>) -> Option<T> {
        let ctx = ParserContext::default();
        let cx = ParseCx::new(&ctx);
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = f(&mut i, &cx).ok()?;
        i.is_exhausted().then_some(r)
    }

    #[test]
    fn track_lists() {
        // CSS Grid 2 §7.2 examples.
        assert!(
            with(
                "100px 1fr max-content minmax(min-content, 1fr)",
                parse_grid_template
            )
            .is_some()
        );
        assert!(
            with(
                "[first nav-start] 150px [main-start] 1fr [last]",
                parse_grid_template
            )
            .is_some()
        );
        assert!(
            with(
                "repeat(4, 10px [col-start] 250px [col-end]) 10px",
                parse_grid_template
            )
            .is_some()
        );
        assert!(with("repeat(auto-fill, minmax(25ch, 1fr))", parse_grid_template).is_some());
        assert!(
            with(
                "repeat(auto-fill, 10px) repeat(auto-fit, 10px)",
                parse_grid_template
            )
            .is_none(),
            "only one auto repeat"
        );
        assert!(
            with("repeat(auto-fill, 10px) 1fr", parse_grid_template).is_none(),
            "auto repeat needs fixed sizes"
        );
        assert!(
            with("minmax(1fr, 10px)", parse_grid_template).is_none(),
            "flex min"
        );
        assert!(with("repeat(0, 10px)", parse_grid_template).is_none());
        assert!(with("[a] [b] 10px", parse_grid_template).is_some());
        assert!(with("[span] 10px", parse_grid_template).is_none());
        assert!(with("fit-content(100px) 1fr", parse_grid_template).is_some());
    }

    #[test]
    fn subgrid_line_name_lists() {
        use SubgridLineNames::{AutoFill, Names};
        let n = |v: &[&str]| v.iter().map(|s| Arc::from(*s)).collect::<Vec<Arc<str>>>();
        let sub = |s: &str| match with(s, parse_grid_template) {
            Some(SpecGridTemplate::Subgrid(v)) => Some(v),
            _ => None,
        };
        assert_eq!(sub("subgrid"), Some(vec![]));
        assert_eq!(
            sub("subgrid [a] [] [b c]"),
            Some(vec![Names(n(&["a"])), Names(n(&[])), Names(n(&["b", "c"]))])
        );
        // Integer repetitions are expanded (Grid 2 §7.2 `<name-repeat>`).
        assert_eq!(
            sub("subgrid repeat(2, [x] [y]) [z]"),
            Some(vec![
                Names(n(&["x"])),
                Names(n(&["y"])),
                Names(n(&["x"])),
                Names(n(&["y"])),
                Names(n(&["z"])),
            ])
        );
        assert_eq!(
            sub("subgrid [a] repeat(auto-fill, [b] [c])"),
            Some(vec![Names(n(&["a"])), AutoFill(vec![n(&["b"]), n(&["c"])])])
        );
        // auto-fill only once; no track sizes; no empty repeat().
        assert_eq!(
            sub("subgrid repeat(auto-fill, [a]) repeat(auto-fill, [b])"),
            None
        );
        assert_eq!(sub("subgrid [a] [a] 30px"), None);
        assert_eq!(sub("subgrid repeat(2, 10px)"), None);
        assert_eq!(sub("subgrid repeat(0, [a])"), None);
        // Huge repetitions stay bounded.
        let big = sub("subgrid repeat(10000, [a] [b] [c])").unwrap_or_default();
        assert_eq!(big.len(), MAX_SUBGRID_NAMES);
    }

    #[test]
    fn areas() {
        assert!(areas_from_strings(&["head head", "nav  main", "foot ...."]).is_ok());
        assert!(
            areas_from_strings(&["a b", "b a"]).is_err(),
            "not rectangles"
        );
        assert!(areas_from_strings(&["a b", "c"]).is_err(), "ragged rows");
        assert!(areas_from_strings(&["a $"]).is_err(), "trash token");
        let a = areas_from_strings(&["a . b"]).unwrap();
        assert_eq!(a[0].len(), 3);
        assert_eq!(a[0][1], None);
    }

    #[test]
    fn lines_and_flow() {
        assert_eq!(with("auto", parse_grid_line), Some(GridLine::Auto));
        assert_eq!(with("2", parse_grid_line), Some(GridLine::Line(2, None)));
        assert_eq!(
            with("-1 foo", parse_grid_line),
            Some(GridLine::Line(-1, Some(Arc::from("foo"))))
        );
        assert_eq!(
            with("span 2", parse_grid_line),
            Some(GridLine::Span(2, None))
        );
        assert_eq!(
            with("foo span", parse_grid_line),
            Some(GridLine::Span(1, Some(Arc::from("foo"))))
        );
        assert!(with("0", parse_grid_line).is_none());
        assert!(with("span 0", parse_grid_line).is_none());
        assert!(with("span", parse_grid_line).is_none());
        assert_eq!(
            with("column dense", |i, _| parse_grid_auto_flow(i)),
            Some(GridAutoFlow {
                column: true,
                dense: true
            })
        );
    }

    #[test]
    fn alignment() {
        let p = |s: &str, prop| with(s, |i, _| parse_align(i, prop));
        assert_eq!(
            p("space-between", AlignProp::JustifyContent),
            Some(Align::SpaceBetween)
        );
        assert_eq!(p("baseline", AlignProp::JustifyContent), None);
        assert_eq!(
            p("last baseline", AlignProp::AlignItems),
            Some(Align::LastBaseline)
        );
        assert_eq!(p("safe center", AlignProp::AlignItems), Some(Align::Center));
        assert_eq!(p("left", AlignProp::AlignItems), None);
        assert_eq!(p("left", AlignProp::JustifyItems), Some(Align::Left));
        assert_eq!(
            p("legacy center", AlignProp::JustifyItems),
            Some(Align::Center)
        );
        assert_eq!(p("auto", AlignProp::AlignSelf), Some(Align::Auto));
        assert_eq!(p("auto", AlignProp::AlignItems), None);
        assert_eq!(p("self-start", AlignProp::JustifyContent), None);
    }
}
