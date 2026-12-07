//! Parsing and computation of the Milestone 3 paint properties: `clip`,
//! `clip-path`, `border-image-*`, `text-underline-offset/-position`,
//! `text-decoration-skip-ink`, `box-decoration-break` and the individual
//! transform properties.

use std::sync::Arc;

use ferrite_css::computed::ComputedStyle;
use ferrite_css::parse_declaration_list;
use ferrite_css::properties::{
    ApplicableDeclaration, ComputeContext, Origin, ParserContext, PropertyDeclaration,
    compute_style, parse_declaration,
};
use ferrite_css::values::*;
use ferrite_gfx::Size as GfxSize;
use ferrite_gfx::test_font::AhemFont;

fn decls(css: &str) -> Vec<PropertyDeclaration> {
    let ctx = ParserContext {
        base_url: Some(Arc::from("https://example.org/a/b.css")),
        ..ParserContext::default()
    };
    parse_declaration_list(css)
        .iter()
        .flat_map(|d| parse_declaration(d, &ctx).unwrap_or_default())
        .collect()
}

fn valid(css: &str) -> bool {
    let ctx = ParserContext::default();
    let raw = parse_declaration_list(css);
    !raw.is_empty() && raw.iter().all(|d| parse_declaration(d, &ctx).is_ok())
}

fn style_with(parent: Option<&ComputedStyle>, css: &str) -> ComputedStyle {
    let d = decls(css);
    let applicable: Vec<ApplicableDeclaration<'_>> = d
        .iter()
        .map(|decl| ApplicableDeclaration {
            decl,
            origin: Origin::Author,
            layer: u32::MAX,
            important: false,
        })
        .collect();
    let ctx = ComputeContext {
        viewport: GfxSize::new(1000.0, 500.0),
        root_font_size: 16.0,
        fonts: &AhemFont,
        quirks: false,
        is_root: parent.is_none(),
        element: None,
        prefers_dark: false,
        device_pixel_ratio: 1.0,
    };
    compute_style(&applicable, parent, false, &ctx)
}

fn child(css: &str) -> ComputedStyle {
    let root = style_with(None, "");
    style_with(Some(&root), css)
}

#[test]
fn initial_values() {
    let s = child("");
    assert_eq!(s.box_.clip, None);
    assert_eq!(s.box_.clip_path, ClipPathValue::None);
    assert_eq!(s.box_.box_decoration_break, BoxDecorationBreak::Slice);
    assert_eq!(s.border.border_image, BorderImage::default());
    assert_eq!(s.inherited.text_underline_offset, None);
    assert_eq!(
        s.inherited.text_underline_position,
        TextUnderlinePosition::default()
    );
    assert_eq!(
        s.inherited.text_decoration_skip_ink,
        TextDecorationSkipInk::Auto
    );
    // Spelling out the initial values changes nothing.
    let spelled = child(
        "clip: auto; clip-path: none; box-decoration-break: slice; border-image: none 100% / 1 / 0 stretch; \
         text-underline-offset: auto; text-underline-position: auto; text-decoration-skip-ink: auto",
    );
    assert_eq!(spelled, s);
}

#[test]
fn clip_rect() {
    let s = child("clip: rect(1px, auto, 2em, -3px)");
    assert_eq!(
        s.box_.clip,
        Some(ClipRect {
            top: Some(1.0),
            right: None,
            bottom: Some(32.0),
            left: Some(-3.0),
        })
    );
    assert_eq!(
        s.box_.clip.unwrap().resolve(50.0, 60.0),
        (-3.0, 1.0, 50.0, 32.0)
    );
    // Commas are optional for compatibility; percentages are invalid.
    assert!(valid("clip: rect(0 10px 10px 0)"));
    assert!(!valid("clip: rect(0, 10%, 10px, 0)"));
    assert!(!valid("clip: rect(0, 10px, 10px)"));
    assert!(!valid("clip: inset(1px)"));
    // `auto` stays symbolic when inherited (CSS 2.1 §11.1.2).
    let parent = child("clip: rect(auto, auto, 5px, auto)");
    let inherited = style_with(Some(&parent), "clip: inherit");
    assert_eq!(inherited.box_.clip, parent.box_.clip);
}

#[test]
fn clip_path_shapes() {
    let shape = |css: &str| -> (BasicShape, GeometryBox) {
        match child(&format!("clip-path: {css}")).box_.clip_path.clone() {
            ClipPathValue::Shape {
                shape: Some(s),
                reference,
            } => ((*s).clone(), reference),
            other => panic!("{css}: {other:?}"),
        }
    };
    let (s, r) = shape("inset(10px 20% round 5px) padding-box");
    assert_eq!(r, GeometryBox::PaddingBox);
    let BasicShape::Inset { offsets, radii } = s else {
        panic!()
    };
    assert_eq!(offsets[0], LengthPercentage::Px(10.0));
    assert_eq!(offsets[1], LengthPercentage::Percent(20.0));
    assert_eq!(offsets[3], LengthPercentage::Percent(20.0));
    assert_eq!(radii[2].horizontal, LengthPercentage::Px(5.0));
    // rect() and xywh() compute to inset().
    let (s, _) = shape("rect(10px auto 50% 5px)");
    let BasicShape::Inset { offsets, .. } = s else {
        panic!()
    };
    assert_eq!(offsets[1].resolve(200.0), 0.0, "right: auto");
    assert_eq!(offsets[2].resolve(200.0), 100.0, "bottom: 100% - 50%");
    let (s, _) = shape("xywh(10px 20px 30% 40px)");
    let BasicShape::Inset { offsets, .. } = s else {
        panic!()
    };
    let [t, r, b, l] = offsets.map(|o| o.resolve(100.0));
    assert_eq!((t, r, b, l), (20.0, 60.0, 40.0, 10.0));
    let (s, r) = shape("circle(closest-side at 10px top)");
    assert_eq!(r, GeometryBox::BorderBox);
    assert_eq!(
        s,
        BasicShape::Circle {
            radius: ShapeRadius::ClosestSide,
            position: PositionValue {
                x: LengthPercentage::Px(10.0),
                y: LengthPercentage::Px(0.0),
            },
        }
    );
    let (s, _) = shape("ellipse()");
    assert!(matches!(
        s,
        BasicShape::Ellipse {
            rx: ShapeRadius::ClosestSide,
            ry: ShapeRadius::ClosestSide,
            ..
        }
    ));
    let (s, r) = shape("content-box polygon(evenodd, 0 0, 100% 0, 50% 100%)");
    assert_eq!(r, GeometryBox::ContentBox);
    let BasicShape::Polygon { fill_rule, points } = s else {
        panic!()
    };
    assert_eq!(fill_rule, FillRule::EvenOdd);
    assert_eq!(points.len(), 3);
    let (s, _) = shape("path('M0 0 h10 v10 Z')");
    let BasicShape::Path { commands, .. } = s else {
        panic!()
    };
    assert_eq!(
        &commands[..],
        &[
            PathCommand::MoveTo(0.0, 0.0),
            PathCommand::LineTo(10.0, 0.0),
            PathCommand::LineTo(10.0, 10.0),
            PathCommand::Close
        ]
    );
    // A box alone, and url() references.
    assert_eq!(
        child("clip-path: margin-box").box_.clip_path,
        ClipPathValue::Shape {
            shape: None,
            reference: GeometryBox::MarginBox
        }
    );
    assert!(matches!(
        child("clip-path: url(#c)").box_.clip_path,
        ClipPathValue::Url(_)
    ));
    assert!(child("clip-path: circle()").creates_stacking_context());
    for bad in [
        "clip-path: circle(-1px)",
        "clip-path: inset()",
        "clip-path: polygon()",
        "clip-path: path('L 1 2')",
        "clip-path: border-box border-box",
        "clip-path: circle() circle()",
    ] {
        assert!(!valid(bad), "{bad}");
    }
    assert!(valid("-webkit-clip-path: polygon(0 0, 1px 1px)"));
}

/// `polygon()` holds at most 65,536 vertices (a resource limit; CSS Shapes 1
/// sets none). A longer one invalidates the declaration, and the drop is
/// reported to the compat log rather than silent.
#[test]
fn oversized_polygons_are_dropped_and_reported() {
    let polygon = |n: usize| {
        let points: Vec<String> = (0..n).map(|i| format!("{i}px {}px", i % 7)).collect();
        format!("clip-path: polygon({})", points.join(","))
    };
    let log = ferrite_gfx::compat::CompatLog::new();
    let (at_limit, over) = log.scope(None, || (valid(&polygon(65_536)), valid(&polygon(65_537))));
    assert!(at_limit);
    assert!(!over);
    let entries = log.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].feature.contains("polygon()"), "{entries:?}");
}

#[test]
fn border_image_longhands_and_shorthand() {
    let s = child(
        "border-image: linear-gradient(red, blue) 10 20% fill / 2 auto 3px / 1px 2 round space",
    );
    let bi = &s.border.border_image;
    assert!(matches!(bi.source, Some(ImageValue::Gradient(_))));
    assert_eq!(
        bi.slice,
        [
            NumberOrPercentage::Number(10.0),
            NumberOrPercentage::Percent(20.0),
            NumberOrPercentage::Number(10.0),
            NumberOrPercentage::Percent(20.0),
        ]
    );
    assert!(bi.fill);
    assert_eq!(bi.width[0], BorderImageWidth::Number(2.0));
    assert_eq!(bi.width[1], BorderImageWidth::Auto);
    assert_eq!(
        bi.width[2],
        BorderImageWidth::Length(LengthPercentage::Px(3.0))
    );
    assert_eq!(bi.width[3], BorderImageWidth::Auto);
    assert_eq!(bi.outset[0], BorderImageOutset::Px(1.0));
    assert_eq!(bi.outset[1], BorderImageOutset::Number(2.0));
    assert_eq!(
        bi.repeat,
        (BorderImageRepeat::Round, BorderImageRepeat::Space)
    );
    // The shorthand resets what it omits; `border` resets border-image.
    let s = child("border-image: url(a.png) 30; border-image-repeat: repeat");
    let bi = &s.border.border_image;
    assert_eq!(
        bi.source,
        Some(ImageValue::Url(Arc::from("https://example.org/a/a.png")))
    );
    assert_eq!(bi.width, BorderImage::default().width);
    assert_eq!(
        bi.repeat,
        (BorderImageRepeat::Repeat, BorderImageRepeat::Repeat)
    );
    let s = child("border-image: url(a.png) 30; border: 1px solid");
    assert_eq!(s.border.border_image, BorderImage::default());
    assert!(!valid("border-image: url(a.png) 30 / / "));
    assert!(!valid("border-image-slice: -1"));
    assert!(!valid("border-image-repeat: stretch round space"));
    // mask-border shares the grammar and is not stored.
    assert!(valid("mask-border: url(m.png) 30 round"));
    assert_eq!(
        child("mask-border: url(m.png) 30").border.border_image,
        BorderImage::default()
    );
}

#[test]
fn text_decoration_placement() {
    let parent = child(
        "text-underline-offset: 25%; text-underline-position: right under; text-decoration-skip-ink: none",
    );
    assert_eq!(
        parent.inherited.text_underline_offset,
        Some(LengthPercentage::Percent(25.0))
    );
    assert_eq!(
        parent.inherited.text_underline_position,
        TextUnderlinePosition {
            from_font: false,
            under: true,
            side: Some(true),
        }
    );
    assert_eq!(
        parent.inherited.text_decoration_skip_ink,
        TextDecorationSkipInk::None
    );
    // Inherited; percentages stay percentages, ems compute to px.
    let c = style_with(Some(&parent), "font-size: 10px");
    assert_eq!(
        c.inherited.text_underline_offset,
        Some(LengthPercentage::Percent(25.0))
    );
    let c = style_with(
        Some(&parent),
        "font-size: 10px; text-underline-offset: 0.5em",
    );
    assert_eq!(
        c.inherited.text_underline_offset,
        Some(LengthPercentage::Px(5.0))
    );
    assert!(
        child("text-underline-position: from-font")
            .inherited
            .text_underline_position
            .from_font
    );
    assert!(!valid("text-underline-position: under from-font"));
    assert!(!valid("text-underline-position: left right"));
}

#[test]
fn box_decoration_break() {
    assert_eq!(
        child("-webkit-box-decoration-break: clone")
            .box_
            .box_decoration_break,
        BoxDecorationBreak::Clone
    );
    assert!(!valid("box-decoration-break: none"));
}

/// Transforms 2 §6: individual transforms compose before `transform`, and
/// `transform: inherit` inherits only the `transform` property.
#[test]
fn individual_transforms_inherit_separately() {
    let parent = child("translate: 10px; rotate: 90deg; transform: scale(2)");
    assert_eq!(parent.box_.transform.len(), 3);
    assert_eq!(
        parent.box_.transform_property(),
        &[TransformFunction::Scale(2.0, 2.0)]
    );
    let c = style_with(Some(&parent), "transform: inherit");
    assert_eq!(&*c.box_.transform, &[TransformFunction::Scale(2.0, 2.0)]);
    let c = style_with(Some(&parent), "translate: inherit");
    assert_eq!(
        &*c.box_.transform,
        &[TransformFunction::Translate(
            LengthPercentage::Px(10.0),
            LengthPercentage::ZERO
        )]
    );
    let c = style_with(Some(&parent), "rotate: initial; scale: none");
    assert!(c.box_.transform.is_empty());
    assert!(!c.creates_stacking_context());
}

/// CSS Backgrounds 3 §3.3: `border-style: none` makes the *used* width 0;
/// the computed width stays, and `inherit` takes it (also for outlines and
/// logical properties).
#[test]
fn border_width_inherits_the_computed_width() {
    let parent = child("border-width: 2em; outline: none 20px black");
    assert_eq!(parent.border.sides[0].width, 0.0);
    assert_eq!(parent.border.computed_widths, [32.0; 4]);
    assert_eq!(parent.border.outline_width, 0.0);
    let c = style_with(
        Some(&parent),
        "border-width: inherit; border-style: solid; outline-width: inherit; outline-style: solid",
    );
    assert_eq!(c.border.sides[1].width, 32.0);
    assert_eq!(c.border.outline_width, 20.0);
    let c = style_with(
        Some(&parent),
        "border-inline-start-width: inherit; border-left-style: solid",
    );
    assert_eq!(c.border.sides[3].width, 32.0);
    // The initial computed width is `medium`.
    let c = style_with(
        Some(&child("")),
        "border-width: inherit; border-style: solid",
    );
    assert_eq!(c.border.sides[0].width, 3.0);
}
