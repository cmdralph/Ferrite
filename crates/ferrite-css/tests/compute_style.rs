//! `compute_style` (CSS Cascade 5 §4 value processing) through the public
//! contract: parse declarations, cascade them, check computed values.

use std::sync::Arc;

use ferrite_css::computed::ComputedStyle;
use ferrite_css::parse_declaration_list;
use ferrite_css::properties::{
    ApplicableDeclaration, ComputeContext, Origin, ParserContext, PropertyDeclaration,
    compute_style, parse_declaration,
};
use ferrite_css::values::*;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, FamilyName, FontWeight, GenericFamily, Size as GfxSize};

/// Declarations with their cascade metadata.
struct Block {
    decls: Vec<(PropertyDeclaration, Origin, u32, bool)>,
}

impl Block {
    fn new() -> Self {
        Block { decls: Vec::new() }
    }

    fn add(mut self, css: &str, origin: Origin, layer: u32) -> Self {
        let ctx = ParserContext {
            base_url: Some(Arc::from("https://example.org/a/b.css")),
            quirks: false,
            ..ParserContext::default()
        };
        for raw in parse_declaration_list(css) {
            if let Ok(list) = parse_declaration(&raw, &ctx) {
                for d in list {
                    self.decls.push((d, origin, layer, raw.important));
                }
            }
        }
        self
    }

    fn author(self, css: &str) -> Self {
        self.add(css, Origin::Author, u32::MAX)
    }

    fn applicable(&self) -> Vec<ApplicableDeclaration<'_>> {
        // Ascending cascade order: normal before important; origins in
        // order within each.
        let mut v: Vec<ApplicableDeclaration<'_>> = self
            .decls
            .iter()
            .map(|(d, o, l, imp)| ApplicableDeclaration {
                decl: d,
                origin: *o,
                layer: *l,
                important: *imp,
            })
            .collect();
        v.sort_by_key(|a| {
            let rank = if a.important {
                3 + (2 - a.origin as u32)
            } else {
                a.origin as u32
            };
            (
                rank,
                if a.important {
                    u32::MAX - a.layer
                } else {
                    a.layer
                },
            )
        });
        v
    }
}

fn ctx(is_root: bool) -> ComputeContext<'static> {
    ComputeContext {
        viewport: GfxSize::new(1000.0, 500.0),
        root_font_size: 16.0,
        fonts: &AhemFont,
        quirks: false,
        is_root,
        element: None,
        prefers_dark: false,
        device_pixel_ratio: 1.0,
    }
}

fn style_with(parent: Option<&ComputedStyle>, css: &str) -> ComputedStyle {
    let b = Block::new().author(css);
    compute_style(&b.applicable(), parent, false, &ctx(parent.is_none()))
}

fn child(css: &str) -> ComputedStyle {
    let root = style_with(None, "");
    style_with(Some(&root), css)
}

#[test]
fn initial_style_matches_spec_initial_values() {
    // Each property's initial value as written in its spec, applied to a
    // child of an initial-styled root, must leave the style unchanged.
    let initials: &[(&str, &str)] = &[
        ("color", "canvastext"),
        ("font-family", "serif"),
        ("font-size", "medium"),
        ("font-weight", "normal"),
        ("font-style", "normal"),
        ("font-stretch", "normal"),
        ("font-variant-caps", "normal"),
        ("line-height", "normal"),
        ("white-space-collapse", "collapse"),
        ("text-wrap-mode", "wrap"),
        ("text-align", "start"),
        ("text-align-last", "auto"),
        ("text-indent", "0"),
        ("text-transform", "none"),
        ("letter-spacing", "normal"),
        ("word-spacing", "normal"),
        ("tab-size", "8"),
        ("direction", "ltr"),
        ("writing-mode", "horizontal-tb"),
        ("word-break", "normal"),
        ("overflow-wrap", "normal"),
        ("text-shadow", "none"),
        ("visibility", "visible"),
        ("cursor", "auto"),
        ("pointer-events", "auto"),
        ("list-style-type", "disc"),
        ("list-style-position", "outside"),
        ("list-style-image", "none"),
        ("quotes", "auto"),
        ("border-collapse", "separate"),
        ("border-spacing", "0"),
        ("caption-side", "top"),
        ("empty-cells", "show"),
        ("image-rendering", "auto"),
        ("caret-color", "auto"),
        ("accent-color", "auto"),
        ("color-scheme", "normal"),
        ("display", "inline"),
        ("position", "static"),
        ("float", "none"),
        ("clear", "none"),
        ("top", "auto"),
        ("right", "auto"),
        ("bottom", "auto"),
        ("left", "auto"),
        ("z-index", "auto"),
        ("width", "auto"),
        ("height", "auto"),
        ("min-width", "auto"),
        ("min-height", "auto"),
        ("max-width", "none"),
        ("max-height", "none"),
        ("box-sizing", "content-box"),
        ("aspect-ratio", "auto"),
        ("overflow-x", "visible"),
        ("overflow-y", "visible"),
        ("vertical-align", "baseline"),
        ("opacity", "1"),
        ("transform", "none"),
        ("transform-origin", "50% 50%"),
        ("translate", "none"),
        ("rotate", "none"),
        ("scale", "none"),
        ("mix-blend-mode", "normal"),
        ("isolation", "auto"),
        ("filter", "none"),
        ("object-fit", "fill"),
        ("object-position", "50% 50%"),
        ("user-select", "auto"),
        ("contain", "none"),
        ("appearance", "auto"),
        ("mask-image", "none"),
        ("table-layout", "auto"),
        ("content", "normal"),
        ("counter-reset", "none"),
        ("counter-increment", "none"),
        ("counter-set", "none"),
        ("outline-width", "medium"),
        ("outline-style", "none"),
        ("outline-color", "currentcolor"),
        ("outline-offset", "0"),
        ("border-top-width", "medium"),
        ("border-right-width", "medium"),
        ("border-bottom-width", "medium"),
        ("border-left-width", "medium"),
        ("border-top-style", "none"),
        ("border-right-style", "none"),
        ("border-bottom-style", "none"),
        ("border-left-style", "none"),
        ("border-top-color", "currentcolor"),
        ("border-right-color", "currentcolor"),
        ("border-bottom-color", "currentcolor"),
        ("border-left-color", "currentcolor"),
        ("border-top-left-radius", "0"),
        ("border-top-right-radius", "0"),
        ("border-bottom-right-radius", "0"),
        ("border-bottom-left-radius", "0"),
        ("box-shadow", "none"),
        ("background-color", "transparent"),
        ("background-image", "none"),
        ("background-position-x", "0%"),
        ("background-position-y", "0%"),
        ("background-size", "auto"),
        ("background-repeat", "repeat"),
        ("background-attachment", "scroll"),
        ("background-origin", "padding-box"),
        ("background-clip", "border-box"),
        ("text-decoration-line", "none"),
        ("text-decoration-style", "solid"),
        ("text-decoration-color", "currentcolor"),
        ("text-decoration-thickness", "auto"),
        ("unicode-bidi", "normal"),
        ("text-overflow", "clip"),
        ("flex-direction", "row"),
        ("flex-wrap", "nowrap"),
        ("flex-grow", "0"),
        ("flex-shrink", "1"),
        ("flex-basis", "auto"),
        ("order", "0"),
        ("justify-content", "normal"),
        ("align-content", "normal"),
        ("align-items", "normal"),
        ("align-self", "auto"),
        ("justify-items", "legacy"),
        ("justify-self", "auto"),
        ("row-gap", "normal"),
        ("column-gap", "normal"),
        ("grid-template-rows", "none"),
        ("grid-template-columns", "none"),
        ("grid-template-areas", "none"),
        ("grid-auto-rows", "auto"),
        ("grid-auto-columns", "auto"),
        ("grid-auto-flow", "row"),
        ("grid-row-start", "auto"),
        ("grid-row-end", "auto"),
        ("grid-column-start", "auto"),
        ("grid-column-end", "auto"),
        ("margin-top", "0"),
        ("margin-right", "0"),
        ("margin-bottom", "0"),
        ("margin-left", "0"),
        ("padding-top", "0"),
        ("padding-right", "0"),
        ("padding-bottom", "0"),
        ("padding-left", "0"),
    ];
    let root = style_with(None, "");
    let initial_child = style_with(Some(&root), "");
    assert_eq!(
        initial_child,
        ComputedStyle::initial(),
        "a child with no declarations is all initial"
    );
    for (name, value) in initials {
        let explicit = style_with(Some(&root), &format!("{name}: {value}"));
        assert_eq!(explicit, initial_child, "{name}: {value}");
        let keyword = style_with(Some(&root), &format!("{name}: initial"));
        assert_eq!(keyword, initial_child, "{name}: initial");
    }
    // Spot checks of the contract's initial values.
    let i = ComputedStyle::initial();
    assert_eq!(i.font.size, 16.0);
    assert_eq!(
        i.font.family.to_vec(),
        vec![FamilyName::Generic(GenericFamily::Serif)]
    );
    assert_eq!(i.inherited.color, Color::BLACK);
    assert_eq!(i.display(), Display::INLINE);
    assert_eq!(
        i.border.sides[0].width, 0.0,
        "border-style none computes width to 0"
    );
    assert_eq!(i.inherited.text_align_last, TextAlign::Auto);
}

#[test]
fn css_wide_keywords() {
    let root = style_with(
        None,
        "color: red; padding-left: 5px; border-top: 2px solid blue",
    );
    let c = style_with(Some(&root), "padding-left: inherit; color: initial");
    assert_eq!(c.spacing.padding[3], LengthPercentage::Px(5.0));
    assert_eq!(c.color(), Color::BLACK);
    let c = style_with(
        Some(&root),
        "border-top-width: inherit; border-top-style: solid",
    );
    assert_eq!(c.border.sides[0].width, 2.0);
    let c = style_with(Some(&root), "color: unset; padding-left: unset");
    assert_eq!(c.color(), Color::from_rgba8(255, 0, 0, 255));
    assert_eq!(c.spacing.padding[3], LengthPercentage::ZERO);
    let c = style_with(Some(&root), "all: initial");
    assert_eq!(c.color(), Color::BLACK);
    let c = style_with(Some(&root), "all: inherit");
    assert_eq!(c.spacing.padding[3], LengthPercentage::Px(5.0));
}

#[test]
fn revert_and_revert_layer() {
    let root = style_with(None, "");
    // revert in the author origin rolls back to the user agent's value.
    let b = Block::new()
        .add("display: block; color: green", Origin::UserAgent, u32::MAX)
        .author("display: flex")
        .author("display: revert; color: revert");
    let s = compute_style(&b.applicable(), Some(&root), false, &ctx(false));
    assert_eq!(s.display(), Display::BLOCK);
    assert_eq!(s.color(), Color::from_rgba8(0, 128, 0, 255));
    // revert-layer rolls back to the previous layer.
    let b = Block::new()
        .add("margin-top: 1px", Origin::Author, 0)
        .add("margin-top: 2px", Origin::Author, 1)
        .add("margin-top: revert-layer", Origin::Author, 1);
    let s = compute_style(&b.applicable(), Some(&root), false, &ctx(false));
    assert_eq!(
        s.spacing.margin[0],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(1.0))
    );
    // revert with nothing to roll back to behaves as unset.
    let s = style_with(Some(&root), "margin-top: 3px; margin-top: revert");
    assert_eq!(s.spacing.margin[0], LengthPercentageOrAuto::zero());
}

#[test]
fn important_and_order() {
    let root = style_with(None, "");
    let b = Block::new().author("color: red !important; color: blue");
    let s = compute_style(&b.applicable(), Some(&root), false, &ctx(false));
    assert_eq!(s.color(), Color::from_rgba8(255, 0, 0, 255));
}

#[test]
fn fonts() {
    let root = style_with(None, "font-size: 20px");
    assert_eq!(root.font.size, 20.0);
    let c = style_with(Some(&root), "font-size: 1.5em; line-height: 1.2");
    assert_eq!(c.font.size, 30.0);
    assert_eq!(c.font.line_height, LineHeight::Number(1.2));
    let c = style_with(Some(&root), "font-size: 2rem; line-height: 150%");
    assert_eq!(c.font.size, 32.0);
    assert_eq!(c.font.line_height, LineHeight::Px(48.0));
    let c = style_with(Some(&root), "font: bold italic 12px/2 sans-serif");
    assert_eq!(c.font.weight, FontWeight::BOLD);
    assert_eq!(c.font.line_height, LineHeight::Number(2.0));
    let c = style_with(Some(&root), "font-weight: bolder");
    assert_eq!(c.font.weight.0, 700);
    let initial_root = style_with(None, "");
    // CSS Fonts 4 §2.5 keywords for a 16px medium.
    for (kw, px) in [
        ("xx-small", 9.0),
        ("small", 13.0),
        ("large", 18.0),
        ("xxx-large", 48.0),
    ] {
        assert_eq!(
            style_with(Some(&initial_root), &format!("font-size: {kw}"))
                .font
                .size,
            px,
            "{kw}"
        );
    }
    let c = style_with(Some(&initial_root), "font-size: larger");
    assert_eq!(c.font.size, 18.0);
    let c = style_with(Some(&root), "font-size: smaller");
    assert!((c.font.size - 20.0 / 1.2).abs() < 1e-3);
    // The monospace default size: medium is 13px for `monospace` alone.
    let pre = style_with(Some(&initial_root), "font-family: monospace");
    assert_eq!(pre.font.size, 13.0);
    let code = style_with(Some(&pre), "font-family: monospace, monospace");
    assert_eq!(
        code.font.size, 16.0,
        "the `monospace, monospace` idiom keeps 16px"
    );
    let explicit = style_with(Some(&root), "font-family: monospace");
    assert_eq!(
        explicit.font.size, 20.0,
        "explicit px sizes are not rescaled"
    );
    let small_mono = style_with(
        Some(&initial_root),
        "font-family: monospace; font-size: 80%",
    );
    assert!((small_mono.font.size - 10.4).abs() < 1e-3);
    // ex/ch from font metrics (Ahem: x-height 0.8em, ch 1em).
    let c = style_with(Some(&root), "padding-left: 1ex; padding-right: 2ch");
    assert_eq!(c.spacing.padding[3], LengthPercentage::Px(16.0));
    assert_eq!(c.spacing.padding[1], LengthPercentage::Px(40.0));
}

#[test]
fn lengths_and_units() {
    let root = style_with(None, "font-size: 10px");
    let c = style_with(
        Some(&root),
        "margin: 1em 10vw 2vh auto; width: calc(50% - 2em); height: 3in; min-width: max(10px, 2em)",
    );
    assert_eq!(
        c.spacing.margin[0],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(10.0))
    );
    assert_eq!(
        c.spacing.margin[1],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(100.0))
    );
    assert_eq!(
        c.spacing.margin[2],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(10.0))
    );
    assert!(c.spacing.margin[3].is_auto());
    let Size::Length(w) = &c.box_.width else {
        panic!()
    };
    assert_eq!(w.resolve(200.0), 80.0);
    assert_eq!(c.box_.height, Size::Length(LengthPercentage::Px(288.0)));
    assert_eq!(c.box_.min_width, Size::Length(LengthPercentage::Px(20.0)));
    let c = style_with(
        Some(&root),
        "width: -webkit-fill-available; max-width: fit-content(10em)",
    );
    assert_eq!(c.box_.width, Size::Stretch);
    assert_eq!(
        c.box_.max_width,
        MaxSize::FitContent(Some(LengthPercentage::Px(100.0)))
    );
}

#[test]
fn borders_and_outline() {
    let s = child("border: thick solid red; border-left-style: none; outline: 2px dashed");
    assert_eq!(s.border.sides[0].width, 5.0);
    assert_eq!(
        s.border.sides[3].width, 0.0,
        "style none computes width to 0"
    );
    assert_eq!(s.border_color(0), Color::from_rgba8(255, 0, 0, 255));
    assert_eq!(s.border.outline_width, 2.0);
    let s = child("border-style: solid");
    assert_eq!(s.border.sides[1].width, 3.0, "medium");
    let s = child("border-width: 0.5px; border-style: solid");
    assert_eq!(s.border.sides[0].width, 1.0, "snapped to one device pixel");
    let s = child("border-width: 2.7px; border-style: solid");
    assert_eq!(s.border.sides[0].width, 2.0);
    let s = child("color: blue; border-top: 1px solid");
    assert_eq!(s.border.sides[0].color, ColorValue::CurrentColor);
    assert_eq!(s.border_color(0), Color::from_rgba8(0, 0, 255, 255));
    let s = child("border-radius: 10px 5% / 3px");
    assert_eq!(s.border.radii[1].horizontal, LengthPercentage::Percent(5.0));
    assert_eq!(s.border.radii[1].vertical, LengthPercentage::Px(3.0));
}

#[test]
fn logical_properties_follow_writing_mode_and_direction() {
    let s = child("margin-inline-start: 5px");
    assert_eq!(
        s.spacing.margin[3],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(5.0))
    );
    let s = child("direction: rtl; margin-inline-start: 5px");
    assert_eq!(
        s.spacing.margin[1],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(5.0))
    );
    // Logical and physical share a slot: the later declaration wins.
    let s = child("margin-left: 1px; margin-inline-start: 2px");
    assert_eq!(
        s.spacing.margin[3],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(2.0))
    );
    let s = child("margin-inline-start: 2px; margin-left: 1px");
    assert_eq!(
        s.spacing.margin[3],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(1.0))
    );
    let s = child("writing-mode: vertical-rl; inline-size: 10px; padding-block-start: 3px");
    assert_eq!(s.box_.height, Size::Length(LengthPercentage::Px(10.0)));
    assert_eq!(s.spacing.padding[1], LengthPercentage::Px(3.0));
    // var() in logical properties and their shorthands.
    let root = style_with(None, "--m: 7px");
    let s = style_with(
        Some(&root),
        "margin-inline: var(--m) 1px; padding-inline-start: var(--m)",
    );
    assert_eq!(
        s.spacing.margin[3],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(7.0))
    );
    assert_eq!(
        s.spacing.margin[1],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(1.0))
    );
    assert_eq!(s.spacing.padding[3], LengthPercentage::Px(7.0));
    let s = style_with(
        Some(&root),
        "direction: rtl; padding-inline-start: var(--m)",
    );
    assert_eq!(
        s.spacing.padding[1],
        LengthPercentage::Px(7.0),
        "same value, other direction"
    );
    // inherit on a logical property: the parent's logical value.
    let rtl_parent = style_with(None, "direction: rtl; margin-left: 3px; margin-right: 9px");
    let s = style_with(
        Some(&rtl_parent),
        "direction: ltr; margin-inline-start: inherit",
    );
    assert_eq!(
        s.spacing.margin[3],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(9.0))
    );
    let s = child("inset-inline: 1px 2px; border-block-end: 4px solid");
    assert_eq!(
        s.box_.inset[1],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(2.0))
    );
    assert_eq!(s.border.sides[2].width, 4.0);
}

#[test]
fn display_fixups() {
    let root = style_with(None, "display: inline");
    assert_eq!(root.display(), Display::BLOCK, "the root is blockified");
    let root2 = style_with(None, "display: contents");
    assert_eq!(root2.display(), Display::BLOCK);
    let s = child("display: inline-block; float: left");
    assert_eq!(s.display(), Display::BLOCK);
    let s = child("display: inline; position: absolute; float: right");
    assert_eq!(s.display(), Display::BLOCK);
    assert_eq!(
        s.box_.float,
        Float::None,
        "float computes to none for abspos boxes"
    );
    assert_eq!(s.box_.original_display, Display::INLINE);
    let s = child("display: table-cell; float: left");
    assert_eq!(s.display(), Display::BLOCK);
    let parent = child("display: flex; align-items: center");
    let b = Block::new().author("display: inline-flex");
    let item = compute_style(&b.applicable(), Some(&parent), true, &ctx(false));
    assert_eq!(
        item.display(),
        Display::Normal {
            outside: DisplayOutside::Block,
            inside: DisplayInside::Flex,
            list_item: false
        }
    );
    assert_eq!(
        item.flex_grid.align_self,
        Align::Center,
        "align-self: auto takes the parent's align-items"
    );
    let s = child("display: inline list-item");
    assert_eq!(
        s.display(),
        Display::Normal {
            outside: DisplayOutside::Inline,
            inside: DisplayInside::Flow,
            list_item: true
        }
    );
    let s = child("display: -webkit-box");
    assert!(matches!(
        s.display(),
        Display::Normal {
            inside: DisplayInside::Flex,
            ..
        }
    ));
}

#[test]
fn custom_properties_and_var() {
    let root = style_with(
        None,
        "--main: #00ff00; --pad: 4px; --cycle-a: var(--cycle-b); --cycle-b: var(--cycle-a)",
    );
    assert_eq!(root.custom.get("--pad").map(|s| &**s), Some("4px"));
    assert!(!root.custom.contains_key("--cycle-a"));
    let c = style_with(
        Some(&root),
        "color: var(--main); padding: var(--pad) calc(var(--pad) * 2)",
    );
    assert_eq!(c.color(), Color::from_rgba8(0, 255, 0, 255));
    assert_eq!(c.spacing.padding[0], LengthPercentage::Px(4.0));
    assert_eq!(c.spacing.padding[1], LengthPercentage::Px(8.0));
    assert!(
        Arc::ptr_eq(&c.custom, &root.custom),
        "custom properties are shared when unchanged"
    );
    // Invalid at computed-value time: behaves as unset.
    let c = style_with(
        Some(&root),
        "color: red; color: var(--pad); margin-top: var(--missing)",
    );
    assert_eq!(c.color(), Color::BLACK);
    assert_eq!(c.spacing.margin[0], LengthPercentageOrAuto::zero());
    let c = style_with(Some(&root), "margin-top: var(--missing, 7px)");
    assert_eq!(
        c.spacing.margin[0],
        LengthPercentageOrAuto::Length(LengthPercentage::Px(7.0))
    );
    let c = style_with(Some(&root), "--k: inherit; display: var(--kw, inherit)");
    assert_eq!(
        c.display(),
        root.display(),
        "a substituted CSS-wide keyword applies"
    );
    let c = style_with(Some(&root), "--x: 2px; border-top: var(--x) solid red");
    assert_eq!(c.border.sides[0].width, 2.0);
    let c = style_with(Some(&root), "padding-top: env(safe-area-inset-top, 10px)");
    assert_eq!(c.spacing.padding[0], LengthPercentage::ZERO);
}

#[test]
fn colors_and_schemes() {
    let s = child("color: rgb(10 20 30 / 50%); background-color: currentcolor");
    assert_eq!(s.background_color(), s.color());
    let dark_ctx = ComputeContext {
        prefers_dark: true,
        ..ctx(false)
    };
    let root = style_with(None, "");
    let b = Block::new().author("color-scheme: light dark; color: light-dark(black, white)");
    let dark = compute_style(&b.applicable(), Some(&root), false, &dark_ctx);
    assert_eq!(dark.color(), Color::WHITE);
    let light = compute_style(&b.applicable(), Some(&root), false, &ctx(false));
    assert_eq!(light.color(), Color::BLACK);
    let b = Block::new().author("color: light-dark(black, white)");
    let normal = compute_style(&b.applicable(), Some(&root), false, &dark_ctx);
    assert_eq!(
        normal.color(),
        Color::BLACK,
        "color-scheme: normal uses the light branch"
    );
    let s = child("color: red; border-top-color: color-mix(in srgb, currentcolor 50%, blue)");
    assert_eq!(s.border_color(0).to_rgba8(), [128, 0, 128, 255]);
}

#[test]
fn backgrounds_and_images() {
    let s = child(
        "background: url(x.png) no-repeat right 5px top / 10px, linear-gradient(red, blue) white",
    );
    assert_eq!(s.background.layers.len(), 2);
    assert_eq!(
        s.background.layers[0].image,
        Some(ImageValue::Url(Arc::from("https://example.org/a/x.png")))
    );
    assert_eq!(
        s.background.layers[0].repeat_x,
        BackgroundRepeatKeyword::NoRepeat
    );
    assert!(matches!(
        s.background.layers[1].image,
        Some(ImageValue::Gradient(_))
    ));
    assert_eq!(s.background_color(), Color::WHITE);
    let s = child(
        "background-image: url(a.png), url(b.png), url(c.png); background-repeat: repeat-x, no-repeat",
    );
    assert_eq!(s.background.layers.len(), 3);
    assert_eq!(
        s.background.layers[2].repeat_y,
        BackgroundRepeatKeyword::NoRepeat,
        "lists repeat"
    );
    assert_eq!(
        s.background.layers[1].repeat_x,
        BackgroundRepeatKeyword::NoRepeat
    );
    let s = child("background-position: center bottom 10px");
    let p = &s.background.layers[0].position;
    assert_eq!(p.x, LengthPercentage::Percent(50.0));
    assert_eq!(p.y.resolve(100.0), 90.0);
}

#[test]
fn transforms_filters_shadows() {
    let s = child("transform: translateX(10px) rotate(90deg); translate: 5px; opacity: 50%");
    assert_eq!(
        s.box_.transform.len(),
        3,
        "individual transforms come first"
    );
    assert_eq!(
        s.box_.transform[0],
        TransformFunction::Translate(LengthPercentage::Px(5.0), LengthPercentage::ZERO)
    );
    let TransformFunction::Rotate(r) = s.box_.transform[2] else {
        panic!()
    };
    assert!((r - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
    assert_eq!(s.box_.opacity, 0.5);
    assert!(s.creates_stacking_context());
    let s = child("filter: blur(2px) grayscale(200%); box-shadow: 1px 2px 3px red inset");
    assert_eq!(s.box_.filter[1], FilterFunction::Grayscale(1.0));
    assert!(s.border.box_shadow[0].inset);
    let s = child("-webkit-mask-image: url(icon.svg); background-color: currentcolor");
    assert_eq!(s.box_.mask_image.len(), 1);
    assert!(
        s.creates_stacking_context(),
        "masks create stacking contexts"
    );
    let s = child("opacity: 7");
    assert_eq!(s.box_.opacity, 1.0, "clamped");
}

#[test]
fn text_properties() {
    let root = style_with(None, "text-align: center; direction: rtl");
    let c = style_with(Some(&root), "text-align: match-parent");
    assert_eq!(c.inherited.text_align, TextAlign::Center);
    let root = style_with(None, "text-align: start; direction: rtl");
    let c = style_with(Some(&root), "text-align: -webkit-match-parent");
    assert_eq!(c.inherited.text_align, TextAlign::Right);
    let c = style_with(Some(&root), "text-align: -webkit-center");
    assert_eq!(c.inherited.text_align, TextAlign::WebkitCenter);
    assert_eq!(c.inherited.text_align.inline_alignment(), TextAlign::Center);
    let c =
        child("white-space: pre-wrap; text-decoration: underline wavy red; letter-spacing: 10%");
    assert_eq!(
        c.inherited.white_space_collapse,
        WhiteSpaceCollapse::Preserve
    );
    assert_eq!(
        c.text_reset.text_decoration_style,
        TextDecorationStyle::Wavy
    );
    assert_eq!(c.inherited.letter_spacing, Some(1.6));
    let c = child("tab-size: 20px");
    assert_eq!(c.inherited.tab_size_length, Some(20.0));
}

#[test]
fn grid_and_flex() {
    let s = child("display: grid; grid-template: \"a b\" 10px \"c d\" / 1fr 2fr; gap: 1em 2px");
    assert!(matches!(
        s.flex_grid.grid_template_rows,
        GridTemplate::Tracks(_)
    ));
    assert!(s.flex_grid.grid_template_areas.is_some());
    assert_eq!(s.flex_grid.row_gap, Gap::Length(LengthPercentage::Px(16.0)));
    let s = child("flex: 1; order: -2; place-content: center space-between");
    assert_eq!(s.flex_grid.flex_grow, 1.0);
    assert_eq!(s.flex_grid.flex_basis, Size::Length(LengthPercentage::ZERO));
    assert_eq!(s.flex_grid.order, -2);
    assert_eq!(s.flex_grid.justify_content, Align::SpaceBetween);
    // The place-* shorthands keep `safe` (Box Alignment 3 §4.4, §5.3,
    // §6.3), and a single value sets both longhands, flag included.
    let s = child("place-content: safe center unsafe end");
    assert!(s.flex_grid.align_content_safe);
    assert!(!s.flex_grid.justify_content_safe);
    assert_eq!(s.flex_grid.justify_content, Align::End);
    let s = child("place-items: safe end");
    assert!(s.flex_grid.align_items_safe && s.flex_grid.justify_items_safe);
    let s = child("place-self: center safe start");
    assert!(!s.flex_grid.align_self_safe && s.flex_grid.justify_self_safe);
    assert_eq!(s.flex_grid.justify_self, Align::Start);
    let s = child("grid-area: 1 / 2 / span 3 / foo");
    assert_eq!(s.flex_grid.grid_row_end, GridLine::Span(3, None));
    assert_eq!(
        s.flex_grid.grid_column_end,
        GridLine::Line(0, Some(Arc::from("foo")))
    );
}

/// `counter-reset: reversed()` (CSS Lists 3 §4.1) keeps its reversed
/// entries, with whether an initial value was given (the HTML `<ol
/// reversed start>` hint gives one; without one layout computes it).
#[test]
fn reversed_counters() {
    let s = child("counter-reset: reversed(list-item) 4 chapter reversed(x)");
    let names: Vec<(&str, i32)> = s
        .content
        .counter_reset
        .iter()
        .map(|c| (&*c.name, c.value))
        .collect();
    assert_eq!(names, vec![("list-item", 4), ("chapter", 0), ("x", 0)]);
    assert_eq!(
        *s.content.counter_reset_reversed,
        [
            ReversedCounterReset {
                name: Arc::from("list-item"),
                has_value: true
            },
            ReversedCounterReset {
                name: Arc::from("x"),
                has_value: false
            },
        ]
    );
    // `counter-reset` is not inherited; `inherit` copies both parts.
    let c = style_with(Some(&s), "");
    assert!(c.content.counter_reset_reversed.is_empty());
    let c = style_with(Some(&s), "counter-reset: inherit");
    assert_eq!(c.content.counter_reset_reversed.len(), 2);
    let c = style_with(Some(&s), "counter-reset: list-item");
    assert!(c.content.counter_reset_reversed.is_empty());
}

#[test]
fn unchanged_groups_stay_shared() {
    let root = style_with(None, "color: red");
    let c = style_with(Some(&root), "margin-top: 1px");
    assert!(Arc::ptr_eq(&c.inherited, &root.inherited));
    assert!(Arc::ptr_eq(&c.font, &root.font));
    let init = ComputedStyle::initial();
    assert!(Arc::ptr_eq(&c.border, &init.border));
    assert!(Arc::ptr_eq(&c.background, &init.background));
    assert!(Arc::ptr_eq(&c.box_, &init.box_));
    assert!(!Arc::ptr_eq(&c.spacing, &init.spacing));
    // Setting a value equal to the current one does not copy the group.
    let c = style_with(
        Some(&root),
        "color: red; display: inline; border-top-style: none",
    );
    assert!(Arc::ptr_eq(&c.inherited, &root.inherited));
    assert!(Arc::ptr_eq(&c.box_, &init.box_));
    assert!(Arc::ptr_eq(&c.border, &init.border));
}

#[test]
fn hostile_values_do_not_panic() {
    let long = "a".repeat(100_000);
    let deep = format!("{}1px{}", "calc(".repeat(300), ")".repeat(300));
    let many_layers = vec!["url(x.png)"; 5000].join(",");
    for css in [
        format!("width: {deep}"),
        format!("font-family: {long}"),
        format!("background-image: {many_layers}"),
        "width: 1e308px; height: -1e308px; margin: calc(1px / 0)".to_string(),
        "font-size: calc(infinity * 1px); line-height: calc(NaN)".to_string(),
        "z-index: 99999999999999999999; order: -99999999999999999999".to_string(),
        "grid-template-columns: repeat(1000000000, 1px)".to_string(),
        format!("--a: {}", "x ".repeat(100_000)),
        "color: color(display-p3 1e30 -1e30 nan)".to_string(),
        "transform: matrix(1e39, 0, 0, 1e39, 0, 0)".to_string(),
    ] {
        let s = child(&css);
        assert!(s.font.size.is_finite());
    }
    let s = child("width: 1e308px");
    let Size::Length(LengthPercentage::Px(w)) = s.box_.width else {
        panic!()
    };
    assert!(w.is_finite() && w < 1e8);
}

#[test]
fn large_integers_compute_exactly() {
    // 2^24 + 1 and above do not fit an f32; z-index is an i32.
    for (css, want) in [
        ("z-index: 999999999", 999_999_999),
        ("z-index: 16777217", 16_777_217),
        ("z-index: 2147483647", i32::MAX),
        ("z-index: -2147483648", i32::MIN),
        ("z-index: 99999999999999999999", i32::MAX),
    ] {
        assert_eq!(child(css).box_.z_index, ZIndex::Integer(want), "{css}");
    }
}

/// r2-dom-css-7: `order` is an exact integer too.
#[test]
fn large_order_values_compute_exactly() {
    for (css, want) in [
        ("order: 16777217", 16_777_217),
        ("order: 123456789", 123_456_789),
        ("order: 2147483647", i32::MAX),
        ("order: -2147483648", i32::MIN),
        ("order: 99999999999999999999", i32::MAX),
        ("order: 5", 5),
    ] {
        assert_eq!(child(css).flex_grid.order, want, "{css}");
    }
}

/// CSSOM 9 / Box Alignment 3 6.1: the computed value of `align-self: auto`
/// is `auto`, although layout behaves as the parent's `align-items`.
#[test]
fn cssom_core_21_self_alignment_auto_is_reported_as_auto() {
    use ferrite_css::cssom::{UsedValues, resolved_value};
    let root = style_with(None, "");
    let container = style_with(
        Some(&root),
        "display: flex; align-items: center; justify-items: end",
    );
    let item = style_with(Some(&container), "");
    let read = |s: &ComputedStyle, p: &str| resolved_value(s, p, &UsedValues::default());
    assert_eq!(
        item.flex_grid.align_self,
        Align::Center,
        "layout still sees it"
    );
    assert_eq!(read(&item, "align-self").as_deref(), Some("auto"));
    assert_eq!(read(&item, "justify-self").as_deref(), Some("auto"));
    assert_eq!(read(&item, "place-self").as_deref(), Some("auto"));
    let explicit = style_with(Some(&container), "align-self: center");
    assert_eq!(read(&explicit, "align-self").as_deref(), Some("center"));
    let explicit = style_with(Some(&container), "align-self: auto; justify-self: start");
    assert_eq!(read(&explicit, "place-self").as_deref(), Some("auto start"));
}

/// 3D individual transforms are computed to a `matrix3d()`; their resolved
/// value must not be `none` and must keep z and the axis.
#[test]
fn cssom_core_22_three_dimensional_individual_transforms() {
    use ferrite_css::cssom::{UsedValues, resolved_value};
    let read = |css: &str, p: &str| {
        let s = child(css);
        resolved_value(&s, p, &UsedValues::default()).unwrap_or_default()
    };
    assert_eq!(read("rotate: x 45deg", "rotate"), "x 45deg");
    assert_eq!(read("rotate: y 90deg", "rotate"), "y 90deg");
    assert_eq!(read("rotate: 1 0 0 180deg", "rotate"), "x 180deg");
    assert_eq!(read("rotate: 0 1 0 180deg", "rotate"), "y 180deg");
    assert_eq!(
        read("rotate: 1 1 0 90deg", "rotate"),
        "0.707107 0.707107 0 90deg"
    );
    assert_eq!(
        read("rotate: 1 1 0 180deg", "rotate"),
        "0.707107 0.707107 0 180deg"
    );
    assert_eq!(
        read("rotate: 1 -1 0 180deg", "rotate"),
        "0.707107 -0.707107 0 180deg"
    );
    assert_eq!(read("rotate: 45deg", "rotate"), "45deg");
    assert_eq!(read("scale: 1 1 2", "scale"), "1 1 2");
    assert_eq!(read("scale: 2 3", "scale"), "2 3");
    assert_eq!(read("scale: 2", "scale"), "2");
    assert_eq!(read("translate: 10px 0 5px", "translate"), "10px 0px 5px");
    assert_eq!(read("translate: 10px", "translate"), "10px");
    // What is reported is what was set.
    for (p, css) in [
        ("rotate", "x 45deg"),
        ("rotate", "0.707107 0.707107 0 90deg"),
        ("scale", "1 1 2"),
        ("translate", "10px 0px 5px"),
    ] {
        let first = read(&format!("{p}: {css}"), p);
        assert_eq!(read(&format!("{p}: {first}"), p), first, "{p}: {css}");
    }
}

/// `flex-basis: content` and `max-content` both lay out as max-content but
/// are different keywords (Flexbox 1 §7.1.1).
#[test]
fn cssom_core_23_flex_basis_content_and_max_content_stay_apart() {
    use ferrite_css::cssom::{UsedValues, resolved_value};
    let read = |css: &str| {
        let s = child(css);
        (
            s.flex_grid.flex_basis.clone(),
            resolved_value(&s, "flex-basis", &UsedValues::default()).unwrap_or_default(),
        )
    };
    assert_eq!(
        read("flex-basis: content"),
        (Size::MaxContent, "content".into())
    );
    assert_eq!(
        read("flex-basis: max-content"),
        (Size::MaxContent, "max-content".into())
    );
    assert_eq!(read("flex: 1 content").1, "content");
    assert_eq!(read("flex-basis: auto").1, "auto");
    // The later declaration wins, flag included.
    assert_eq!(
        read("flex-basis: content; flex-basis: max-content").1,
        "max-content"
    );
}

/// Keyword colors read back as the keyword when specified, but computed
/// and resolved values are unchanged (CSS Color 4 "serializing <color>
/// values" only concerns specified values).
#[test]
fn keyword_colors_keep_their_computed_and_resolved_values() {
    use ferrite_css::cssom::{UsedValues, resolved_value};
    let s = style_with(
        None,
        "color: Red; background-color: Transparent; border-top-color: CanvasText",
    );
    assert_eq!(s.inherited.color, Color::from_rgba8(255, 0, 0, 255));
    let read = |p: &str| resolved_value(&s, p, &UsedValues::default());
    assert_eq!(read("color").as_deref(), Some("rgb(255, 0, 0)"));
    assert_eq!(
        read("background-color").as_deref(),
        Some("rgba(0, 0, 0, 0)")
    );
    assert_eq!(read("border-top-color").as_deref(), Some("rgb(0, 0, 0)"));
}
