//! Harness for `ferrite-css`'s property layer: `properties::parse_declaration`
//! on fuzzed declaration lists (every longhand and shorthand grammar,
//! `var()`, CSS-wide keywords, quirks) and `properties::compute_style` on a
//! three-level chain of fuzzed styles (so the child inherits from a fuzzed
//! parent), with both author and user-agent origins and `!important`.

use ferrite_css::computed::ComputedStyle;
use ferrite_css::parse_declaration_list;
use ferrite_css::properties::{
    ApplicableDeclaration, ComputeContext, LonghandId, Origin, ParserContext, PropertyDeclaration,
    compute_style, parse_declaration, shorthand_longhands,
};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use std::sync::Arc;

use crate::reader::ByteReader;

const DPRS: [f32; 4] = [1.0, 2.0, 0.5, 3.0];

/// Declarations with their origin and importance.
type Decls = Vec<(PropertyDeclaration, Origin, bool)>;

fn parse(text: &str, origin: Origin, ctx: &ParserContext, out: &mut Decls) {
    for raw in parse_declaration_list(text) {
        let Ok(list) = parse_declaration(&raw, ctx) else {
            continue;
        };
        // A shorthand expands to its own longhands only; a longhand (or an
        // alias of one) to itself.
        let allowed = shorthand_longhands(&raw.name)
            .or_else(|| LonghandId::from_name(&raw.name).map(|l| vec![l]));
        for d in list {
            if let PropertyDeclaration::Longhand { id, .. } = &d {
                assert!(
                    usize::from(id.0) < LonghandId::count() && !id.name().is_empty(),
                    "bad longhand id {id:?}"
                );
                assert!(
                    allowed.as_ref().is_some_and(|a| a.contains(id)),
                    "{} expanded to {}",
                    raw.name,
                    id.name()
                );
            }
            out.push((d, origin, raw.important));
        }
    }
}

/// Ascending cascade order (CSS Cascade 5 §6.1): normal UA, normal author,
/// important author, important UA; source order within each.
fn applicable(decls: &Decls) -> Vec<ApplicableDeclaration<'_>> {
    let rank = |origin: Origin, important: bool| match (important, origin) {
        (false, Origin::UserAgent) => 0,
        (false, Origin::User) => 1,
        (false, Origin::Author) => 2,
        (true, Origin::Author) => 3,
        (true, Origin::User) => 4,
        (true, Origin::UserAgent) => 5,
    };
    let mut v: Vec<(u8, ApplicableDeclaration<'_>)> = decls
        .iter()
        .map(|(d, origin, important)| {
            (
                rank(*origin, *important),
                ApplicableDeclaration {
                    decl: d,
                    origin: *origin,
                    layer: u32::MAX,
                    important: *important,
                },
            )
        })
        .collect();
    v.sort_by_key(|(r, _)| *r);
    v.into_iter().map(|(_, a)| a).collect()
}

/// Input layout: byte 0 holds flags (bit 0 quirks mode, bit 1 the user
/// prefers dark, bit 2 the child's parent is a flex container, bits 3–4 the
/// device pixel ratio: 1, 2, 0.5 or 3); bytes 1–4 the viewport width and
/// height (`u16` LE each). The rest is text (lossy UTF-8) split at NUL into
/// up to four declaration lists: the root's, the parent's, the child's
/// author declarations and the child's user-agent declarations.
///
/// Checks, beyond "no panic, no hang":
/// - parsed longhand ids are in the table;
/// - computing the same declarations twice gives equal styles (so no
///   computed value is NaN: `NaN != NaN`);
/// - a child with no declarations inherits the inherited groups (font,
///   inherited properties, custom properties) unchanged.
pub fn properties(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let flags = r.u8();
    let quirks = flags & 1 != 0;
    let dark = flags & 2 != 0;
    let parent_flex = flags & 4 != 0;
    let dpr = DPRS
        .get(usize::from((flags >> 3) & 3))
        .copied()
        .unwrap_or(1.0);
    let viewport = Size::new(f32::from(r.u16().max(1)), f32::from(r.u16().max(1)));
    let text = String::from_utf8_lossy(r.rest()).into_owned();
    let mut parts = text.splitn(4, '\0');
    let ctx = ParserContext {
        base_url: Some(Arc::from("https://fuzz.test/dir/sheet.css")),
        quirks,
        ..ParserContext::default()
    };
    let mut lists: [Decls; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for list in lists.iter_mut() {
        if let Some(t) = parts.next() {
            parse(t, Origin::Author, &ctx, list);
        }
    }
    if let Some(t) = parts.next() {
        let [_, _, child] = &mut lists;
        parse(t, Origin::UserAgent, &ctx, child);
    }
    let [root_decls, parent_decls, child_decls] = &lists;

    let cx = |is_root: bool| ComputeContext {
        viewport,
        root_font_size: 16.0,
        fonts: &AhemFont,
        quirks,
        is_root,
        element: None,
        prefers_dark: dark,
        device_pixel_ratio: dpr,
    };
    let root = compute_style(&applicable(root_decls), None, false, &cx(true));
    let root_cx = ComputeContext {
        root_font_size: root.font_size(),
        ..cx(false)
    };
    let parent = compute_style(&applicable(parent_decls), Some(&root), false, &root_cx);
    let child_applicable = applicable(child_decls);
    let child = compute_style(&child_applicable, Some(&parent), parent_flex, &root_cx);
    let again = compute_style(&child_applicable, Some(&parent), parent_flex, &root_cx);
    assert!(
        child == again,
        "compute_style is not deterministic (or produced NaN):\n{child:?}\nvs\n{again:?}"
    );
    let heir = compute_style(&[], Some(&child), false, &root_cx);
    assert!(
        heir.font == child.font && heir.inherited == child.inherited,
        "an empty child does not inherit:\n{:?}\n{:?}\nvs\n{:?}\n{:?}",
        child.font,
        child.inherited,
        heir.font,
        heir.inherited
    );
    assert!(
        heir.custom == child.custom,
        "custom properties not inherited"
    );
    // The heir's reset groups are initial.
    let initial = ComputedStyle::initial();
    assert!(
        heir.spacing == initial.spacing && heir.border == initial.border,
        "reset properties inherited"
    );
}
