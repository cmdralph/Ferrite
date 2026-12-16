//! Resolved values (CSSOM 9 "resolved value") for `getComputedStyle`.
//!
//! The resolved value of a longhand is its computed value, except that
//! layout-dependent properties (`width`, `margin-*`, `top`, ...) give the
//! used value when the element is rendered. Lengths are px, colors are
//! `rgb()`/`rgba()` with `currentcolor` replaced by the used color,
//! `transform` is a `matrix()`/`matrix3d()`, and logical properties give the
//! value of the physical side they map to in the element's writing mode.
//! Properties the style system parses but does not keep (the `Unstored`
//! longhands: `transition-*`, `animation-*`, `column-*`, ...) have no
//! resolved value (`None`).

use std::fmt::Write as _;
use std::sync::LazyLock;

use ferrite_gfx::{Color, FamilyName, FontStyle};

use super::initial::initial_text;
use super::shorthands;
use super::specified::{push_f32, push_family, push_number, push_rgb, push_string, push_url};
use crate::computed::ComputedStyle;
use crate::properties::longhands::{L, to_physical};
use crate::properties::shorthands::Sh;
use crate::properties::{PropId, lookup};
use crate::values::*;

/// The used values layout supplies for the properties
/// [`needs_layout`] names. A `None` field means "not available" (the
/// element has no box, or layout has not run): the computed value is
/// returned instead.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsedValues {
    /// Used `width` / `height` (content box, or border box under
    /// `box-sizing: border-box`, as the properties report), px.
    pub width: Option<f32>,
    pub height: Option<f32>,
    /// Used margins, top/right/bottom/left, px.
    pub margin: [Option<f32>; 4],
    /// Used padding, top/right/bottom/left, px.
    pub padding: [Option<f32>; 4],
    /// Used insets (`top`/`right`/`bottom`/`left`), px.
    pub inset: [Option<f32>; 4],
    /// The border box, px: the basis of `transform-origin` and
    /// `perspective-origin` percentages and of `translate()` percentages.
    pub border_box_width: Option<f32>,
    pub border_box_height: Option<f32>,
    /// The used track lists of a grid container (Grid 2 §7.2.6).
    pub grid_template_rows: Option<UsedGridAxis>,
    pub grid_template_columns: Option<UsedGridAxis>,
    /// The element is a flex or grid item: its automatic minimum size
    /// resolves to `auto` instead of `0px` (CSS Sizing 3 §5.1).
    pub flex_or_grid_item: bool,
}

/// The used track list of one axis of a grid container (Grid 2 §7.2.6),
/// as layout made it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsedGridAxis {
    /// The used size of every track in grid order, the implicit ones
    /// included (collapsed `auto-fit` tracks are `0`), px.
    pub sizes: Vec<f32>,
    /// How many of `sizes` are implicit tracks before the explicit grid.
    pub leading_implicit: usize,
    /// The number of repetitions the template's `auto-fill` / `auto-fit`
    /// `repeat()` made (`None`: inferred from the number of tracks).
    pub auto_repeats: Option<usize>,
    /// For a subgridded axis: the line names of the subgrid's own
    /// `<line-name-list>`, one list for each of its lines (Grid 2 §9).
    pub subgrid_lines: Option<Vec<Vec<std::sync::Arc<str>>>>,
}

impl UsedGridAxis {
    /// An axis of `sizes` with the explicit grid starting at the first
    /// track.
    pub fn from_sizes(sizes: Vec<f32>) -> Self {
        UsedGridAxis {
            sizes,
            ..UsedGridAxis::default()
        }
    }
}

/// Longhands whose resolved value depends on layout.
fn longhand_needs_layout(l: L) -> bool {
    matches!(
        l,
        L::Width
            | L::Height
            | L::InlineSize
            | L::BlockSize
            | L::MarginTop
            | L::MarginRight
            | L::MarginBottom
            | L::MarginLeft
            | L::MarginBlockStart
            | L::MarginBlockEnd
            | L::MarginInlineStart
            | L::MarginInlineEnd
            | L::PaddingTop
            | L::PaddingRight
            | L::PaddingBottom
            | L::PaddingLeft
            | L::PaddingBlockStart
            | L::PaddingBlockEnd
            | L::PaddingInlineStart
            | L::PaddingInlineEnd
            | L::Top
            | L::Right
            | L::Bottom
            | L::Left
            | L::InsetBlockStart
            | L::InsetBlockEnd
            | L::InsetInlineStart
            | L::InsetInlineEnd
            | L::TransformOrigin
            | L::PerspectiveOrigin
            | L::Transform
            | L::Translate
            | L::GridTemplateRows
            | L::GridTemplateColumns
    )
}

/// Whether [`resolved_value`] of `property` uses [`UsedValues`] (so the
/// caller must run layout first and fill them in).
pub fn needs_layout(property: &str) -> bool {
    match lookup(property) {
        Some(PropId::Longhand(l)) => longhand_needs_layout(l),
        Some(PropId::Shorthand(sh)) => sh.longhands().iter().any(|l| longhand_needs_layout(*l)),
        _ => false,
    }
}

/// Every longhand `getComputedStyle` enumerates, sorted by name: the
/// longhands with a resolved value.
pub fn resolved_property_names() -> &'static [&'static str] {
    static NAMES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let style = ComputedStyle::initial();
        let used = UsedValues::default();
        let mut v: Vec<&'static str> = crate::properties::longhands::ALL
            .iter()
            .filter(|l| resolve_longhand(&style, **l, &used).is_some())
            .map(|l| l.name())
            .collect();
        v.sort_unstable();
        v
    });
    NAMES.as_slice()
}

/// CSSOM 9 "resolved value" of `property`: a longhand, a shorthand (made of
/// its longhands' resolved values) or a custom property (`""` when unset).
/// `used` replaces the computed value of the layout-dependent properties
/// ([`needs_layout`]). `None` for an unsupported property, and for
/// properties the style system does not keep a value for.
pub fn resolved_value(style: &ComputedStyle, property: &str, used: &UsedValues) -> Option<String> {
    if property.starts_with("--") {
        return Some(
            style
                .custom
                .get(property)
                .map(|v| v.to_string())
                .unwrap_or_default(),
        );
    }
    match lookup(property)? {
        PropId::Longhand(l) => resolve_longhand(style, l, used),
        PropId::Shorthand(sh) => resolve_shorthand(style, sh, used),
        PropId::All => None,
    }
}

fn resolve_shorthand(style: &ComputedStyle, sh: Sh, used: &UsedValues) -> Option<String> {
    let mut texts: Vec<String> = Vec::with_capacity(sh.longhands().len());
    for l in sh.longhands() {
        match resolve_longhand(style, *l, used) {
            Some(t) => texts.push(t),
            // `font` resets longhands this engine does not keep, and
            // `white-space`, `font-variant` and `text-wrap` have a part
            // that is not kept (`white-space-trim`, ...): they are initial
            // as far as anything can tell.
            None if matches!(
                sh,
                Sh::Font | Sh::WhiteSpace | Sh::FontVariant | Sh::TextWrap
            ) =>
            {
                texts.push(initial_text(*l).to_string());
            }
            None => return None,
        }
    }
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    shorthands::compose(sh, &refs, false)
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

fn px(v: f32) -> String {
    let mut s = String::new();
    push_f32(&mut s, v);
    s.push_str("px");
    s
}

/// Radians to degrees, converted in `f64` so that `30deg` comes back as 30
/// and not `30.000002`.
fn degrees(radians: f32) -> f32 {
    f64::from(radians).to_degrees() as f32
}

fn num(v: f32) -> String {
    let mut s = String::new();
    push_f32(&mut s, v);
    s
}

fn rgb(c: Color) -> String {
    let mut s = String::new();
    push_rgb(&mut s, c);
    s
}

fn color(style: &ComputedStyle, c: ColorValue) -> String {
    rgb(c.resolve(style.inherited.color))
}

fn lp(l: &LengthPercentage) -> String {
    match l {
        LengthPercentage::Px(v) => px(*v),
        LengthPercentage::Percent(p) if !p.is_finite() => {
            format!("calc({} * 1%)", unbounded_keyword(*p))
        }
        LengthPercentage::Percent(p) => {
            let mut s = num(*p);
            s.push('%');
            s
        }
        LengthPercentage::Calc(e) => {
            let mut s = String::new();
            push_calc_expr(&mut s, e);
            s
        }
    }
}

/// A length-percentage with percentages resolved against `basis`.
fn lp_resolved(l: &LengthPercentage, basis: Option<f32>) -> String {
    match (l, basis) {
        (LengthPercentage::Px(_), _) | (_, None) => lp(l),
        (l, Some(b)) => px(l.resolve(b)),
    }
}

fn lp_or_auto(l: &LengthPercentageOrAuto) -> String {
    match l {
        LengthPercentageOrAuto::Auto => "auto".to_string(),
        LengthPercentageOrAuto::Length(l) => lp(l),
    }
}

fn size(s: &Size) -> String {
    match s {
        Size::Auto => "auto".to_string(),
        Size::Length(l) => lp(l),
        Size::MinContent => "min-content".to_string(),
        Size::MaxContent => "max-content".to_string(),
        Size::FitContent(None) => "fit-content".to_string(),
        Size::FitContent(Some(l)) => format!("fit-content({})", lp(l)),
        Size::Stretch => "stretch".to_string(),
    }
}

/// `min-width` and friends: for compatibility an `auto` that is not a
/// flex or grid item's automatic minimum size resolves to `0px` (CSS Sizing
/// 3 §5.1, CSSOM §9).
fn min_size(s: &Size, used: &UsedValues) -> String {
    match s {
        Size::Auto if !used.flex_or_grid_item => "0px".to_string(),
        s => size(s),
    }
}

fn max_size(s: &MaxSize) -> String {
    match s {
        MaxSize::None => "none".to_string(),
        MaxSize::Length(l) => lp(l),
        MaxSize::MinContent => "min-content".to_string(),
        MaxSize::MaxContent => "max-content".to_string(),
        MaxSize::FitContent(None) => "fit-content".to_string(),
        MaxSize::FitContent(Some(l)) => format!("fit-content({})", lp(l)),
        MaxSize::Stretch => "stretch".to_string(),
    }
}

fn pair_text(a: String, b: String) -> String {
    if a == b { a } else { format!("{a} {b}") }
}

fn join<T>(items: &[T], sep: &str, f: impl Fn(&T) -> String) -> String {
    items.iter().map(f).collect::<Vec<_>>().join(sep)
}

// ---------------------------------------------------------------------------
// calc() of computed values
// ---------------------------------------------------------------------------

/// Depth beyond which a computed expression is written as `0px`; the
/// expressions come from the parser, which bounds them far below this.
const MAX_EXPR_DEPTH: usize = 64;

fn push_calc_expr(out: &mut String, e: &CalcExpr) {
    match e {
        CalcExpr::Min(_) | CalcExpr::Max(_) | CalcExpr::Clamp(..) => push_expr(out, e, 0),
        CalcExpr::Math(f, _) if !matches!(f, MathFunction::Mul | MathFunction::Div) => {
            push_expr(out, e, 0)
        }
        _ => {
            out.push_str("calc(");
            push_expr(out, e, 0);
            out.push(')');
        }
    }
}

fn unbounded_keyword(v: f32) -> &'static str {
    if v.is_nan() {
        "NaN"
    } else if v > 0.0 {
        "infinity"
    } else {
        "-infinity"
    }
}

/// A non-finite number inside a `calc()`: the keyword, times one `unit`
/// for a dimension.
fn push_unbounded(out: &mut String, v: f32, unit: &str) {
    let keyword = unbounded_keyword(v);
    if unit.is_empty() {
        out.push_str(keyword);
    } else {
        out.push('(');
        out.push_str(keyword);
        out.push_str(" * 1");
        out.push_str(unit);
        out.push(')');
    }
}

fn push_expr(out: &mut String, e: &CalcExpr, depth: usize) {
    if depth > MAX_EXPR_DEPTH {
        out.push_str("0px");
        return;
    }
    let d = depth + 1;
    let args = |out: &mut String, name: &str, items: &[CalcExpr]| {
        out.push_str(name);
        out.push('(');
        for (k, a) in items.iter().enumerate() {
            if k > 0 {
                out.push_str(", ");
            }
            push_expr(out, a, d);
        }
        out.push(')');
    };
    match e {
        CalcExpr::Px(v) => out.push_str(&px(*v)),
        CalcExpr::Percent(p) if !p.is_finite() => push_unbounded(out, *p, "%"),
        CalcExpr::Percent(p) => {
            push_f32(out, *p);
            out.push('%');
        }
        CalcExpr::Sum(items) => {
            for (k, it) in items.iter().enumerate() {
                match (k, it) {
                    (0, _) => push_expr(out, it, d),
                    (_, CalcExpr::Px(v)) if *v < 0.0 => {
                        out.push_str(" - ");
                        out.push_str(&px(-v));
                    }
                    (_, CalcExpr::Percent(p)) if *p < 0.0 => {
                        out.push_str(" - ");
                        push_f32(out, -p);
                        out.push('%');
                    }
                    _ => {
                        out.push_str(" + ");
                        push_expr(out, it, d);
                    }
                }
            }
        }
        CalcExpr::Product(inner, k) => {
            let paren = matches!(**inner, CalcExpr::Sum(_));
            if paren {
                out.push('(');
            }
            push_expr(out, inner, d);
            if paren {
                out.push(')');
            }
            out.push_str(" * ");
            if k.is_finite() {
                push_f32(out, *k);
            } else {
                push_unbounded(out, *k, "");
            }
        }
        CalcExpr::Min(items) => args(out, "min", items),
        CalcExpr::Max(items) => args(out, "max", items),
        CalcExpr::Clamp(lo, v, hi) => {
            out.push_str("clamp(");
            push_expr(out, lo, d);
            out.push_str(", ");
            push_expr(out, v, d);
            out.push_str(", ");
            push_expr(out, hi, d);
            out.push(')');
        }
        CalcExpr::Math(f, items) => {
            let name = match f {
                MathFunction::Mul => {
                    for (k, a) in items.iter().enumerate() {
                        if k > 0 {
                            out.push_str(" * ");
                        }
                        let paren = matches!(a, CalcExpr::Sum(_));
                        if paren {
                            out.push('(');
                        }
                        push_expr(out, a, d);
                        if paren {
                            out.push(')');
                        }
                    }
                    return;
                }
                MathFunction::Div => {
                    for (k, a) in items.iter().enumerate() {
                        if k > 0 {
                            out.push_str(" / ");
                        }
                        let paren = matches!(a, CalcExpr::Sum(_));
                        if paren {
                            out.push('(');
                        }
                        push_expr(out, a, d);
                        if paren {
                            out.push(')');
                        }
                    }
                    return;
                }
                MathFunction::Round(s) => {
                    out.push_str("round(");
                    out.push_str(match s {
                        RoundingStrategy::Nearest => "",
                        RoundingStrategy::Up => "up, ",
                        RoundingStrategy::Down => "down, ",
                        RoundingStrategy::ToZero => "to-zero, ",
                    });
                    for (k, a) in items.iter().enumerate() {
                        if k > 0 {
                            out.push_str(", ");
                        }
                        push_expr(out, a, d);
                    }
                    out.push(')');
                    return;
                }
                MathFunction::Mod => "mod",
                MathFunction::Rem => "rem",
                MathFunction::Abs => "abs",
                MathFunction::Sign => "sign",
                MathFunction::Hypot => "hypot",
                MathFunction::Sin => "sin",
                MathFunction::Cos => "cos",
                MathFunction::Tan => "tan",
                MathFunction::Asin => "asin",
                MathFunction::Acos => "acos",
                MathFunction::Atan => "atan",
                MathFunction::Atan2 => "atan2",
                MathFunction::Pow => "pow",
                MathFunction::Sqrt => "sqrt",
                MathFunction::Log => "log",
                MathFunction::Exp => "exp",
            };
            args(out, name, items);
        }
    }
}

// ---------------------------------------------------------------------------
// Images, shadows, filters, shapes
// ---------------------------------------------------------------------------

fn image(style: &ComputedStyle, i: &ImageValue) -> String {
    match i {
        ImageValue::Url(u) => {
            let mut s = String::new();
            push_url(&mut s, u);
            s
        }
        ImageValue::Gradient(g) => gradient(style, g),
    }
}

fn image_or_none(style: &ComputedStyle, i: &Option<ImageValue>) -> String {
    i.as_ref()
        .map_or_else(|| "none".to_string(), |i| image(style, i))
}

fn position_text(p: &PositionValue) -> String {
    format!("{} {}", lp(&p.x), lp(&p.y))
}

fn gradient(style: &ComputedStyle, g: &Gradient) -> String {
    let items = |items: &[GradientItem]| {
        join(items, ", ", |it| match it {
            GradientItem::Stop { color: c, position } => match position {
                Some(p) => format!("{} {}", color(style, *c), lp(p)),
                None => color(style, *c),
            },
            GradientItem::Hint(p) => lp(p),
        })
    };
    let rep = |r: bool, n: &str| {
        if r {
            format!("repeating-{n}-gradient")
        } else {
            format!("{n}-gradient")
        }
    };
    match g {
        Gradient::Linear {
            direction,
            items: it,
            repeating,
        } => {
            let dir = match direction {
                LinearDirection::Angle(a) => {
                    let mut s = num(degrees(*a));
                    s.push_str("deg");
                    s
                }
                LinearDirection::Corner(h, v) => {
                    let mut s = String::from("to");
                    match v.signum() {
                        -1 => s.push_str(" top"),
                        1 => s.push_str(" bottom"),
                        _ => {}
                    }
                    match h.signum() {
                        -1 => s.push_str(" left"),
                        1 => s.push_str(" right"),
                        _ => {}
                    }
                    s
                }
            };
            format!("{}({dir}, {})", rep(*repeating, "linear"), items(it))
        }
        Gradient::Radial {
            shape,
            size,
            position,
            items: it,
            repeating,
        } => {
            let sz = match size {
                RadialSize::ClosestSide => "closest-side".to_string(),
                RadialSize::FarthestSide => "farthest-side".to_string(),
                RadialSize::ClosestCorner => "closest-corner".to_string(),
                RadialSize::FarthestCorner => "farthest-corner".to_string(),
                RadialSize::Explicit(a, b) => {
                    if *shape == RadialShape::Circle {
                        lp(a)
                    } else {
                        format!("{} {}", lp(a), lp(b))
                    }
                }
            };
            format!(
                "{}({} {sz} at {}, {})",
                rep(*repeating, "radial"),
                shape.as_css(),
                position_text(position),
                items(it)
            )
        }
        Gradient::Conic {
            from_angle,
            position,
            items: it,
            repeating,
        } => format!(
            "{}(from {}deg at {}, {})",
            rep(*repeating, "conic"),
            num(degrees(*from_angle)),
            position_text(position),
            items(it)
        ),
    }
}

fn shadow(style: &ComputedStyle, s: &Shadow, spread: bool) -> String {
    let mut out = color(style, s.color);
    let _ = write!(out, " {} {} {}", px(s.offset_x), px(s.offset_y), px(s.blur));
    if spread {
        let _ = write!(out, " {}", px(s.spread));
    }
    if s.inset {
        out.push_str(" inset");
    }
    out
}

fn filter(style: &ComputedStyle, f: &FilterFunction) -> String {
    match f {
        FilterFunction::Blur(v) => format!("blur({})", px(*v)),
        FilterFunction::Brightness(v) => format!("brightness({})", num(*v)),
        FilterFunction::Contrast(v) => format!("contrast({})", num(*v)),
        FilterFunction::DropShadow(s) => format!("drop-shadow({})", shadow(style, s, false)),
        FilterFunction::Grayscale(v) => format!("grayscale({})", num(*v)),
        FilterFunction::HueRotate(a) => format!("hue-rotate({}deg)", num(degrees(*a))),
        FilterFunction::Invert(v) => format!("invert({})", num(*v)),
        FilterFunction::Opacity(v) => format!("opacity({})", num(*v)),
        FilterFunction::Saturate(v) => format!("saturate({})", num(*v)),
        FilterFunction::Sepia(v) => format!("sepia({})", num(*v)),
        FilterFunction::Url(u) => {
            let mut s = String::new();
            push_url(&mut s, u);
            s
        }
    }
}

fn shape_radius(r: &ShapeRadius) -> String {
    match r {
        ShapeRadius::Length(l) => lp(l),
        ShapeRadius::ClosestSide => "closest-side".to_string(),
        ShapeRadius::FarthestSide => "farthest-side".to_string(),
    }
}

fn clip_path(c: &ClipPathValue) -> String {
    match c {
        ClipPathValue::None => "none".to_string(),
        ClipPathValue::Url(u) => {
            let mut s = String::new();
            push_url(&mut s, u);
            s
        }
        ClipPathValue::Shape { shape, reference } => {
            let body = shape.as_ref().map(|s| match &**s {
                BasicShape::Inset { offsets, radii } => {
                    let mut t = format!(
                        "inset({} {} {} {}",
                        lp(&offsets[0]),
                        lp(&offsets[1]),
                        lp(&offsets[2]),
                        lp(&offsets[3])
                    );
                    if radii
                        .iter()
                        .any(|r| !r.horizontal.is_zero() || !r.vertical.is_zero())
                    {
                        let h: Vec<String> = radii.iter().map(|r| lp(&r.horizontal)).collect();
                        let v: Vec<String> = radii.iter().map(|r| lp(&r.vertical)).collect();
                        let _ = write!(t, " round {}", h.join(" "));
                        if h != v {
                            let _ = write!(t, " / {}", v.join(" "));
                        }
                    }
                    t.push(')');
                    t
                }
                BasicShape::Circle { radius, position } => format!(
                    "circle({} at {})",
                    shape_radius(radius),
                    position_text(position)
                ),
                BasicShape::Ellipse { rx, ry, position } => format!(
                    "ellipse({} {} at {})",
                    shape_radius(rx),
                    shape_radius(ry),
                    position_text(position)
                ),
                BasicShape::Polygon { fill_rule, points } => {
                    let pts = join(points, ", ", |(x, y)| format!("{} {}", lp(x), lp(y)));
                    if *fill_rule == FillRule::EvenOdd {
                        format!("polygon(evenodd, {pts})")
                    } else {
                        format!("polygon({pts})")
                    }
                }
                BasicShape::Path {
                    fill_rule,
                    commands,
                } => {
                    let mut d = String::new();
                    for (k, c) in commands.iter().enumerate() {
                        if k > 0 {
                            d.push(' ');
                        }
                        match c {
                            PathCommand::MoveTo(x, y) => {
                                let _ = write!(d, "M {} {}", num(*x), num(*y));
                            }
                            PathCommand::LineTo(x, y) => {
                                let _ = write!(d, "L {} {}", num(*x), num(*y));
                            }
                            PathCommand::QuadTo(a, b, c2, e) => {
                                let _ =
                                    write!(d, "Q {} {} {} {}", num(*a), num(*b), num(*c2), num(*e));
                            }
                            PathCommand::CubicTo(a, b, c2, e, f, g) => {
                                let _ = write!(
                                    d,
                                    "C {} {} {} {} {} {}",
                                    num(*a),
                                    num(*b),
                                    num(*c2),
                                    num(*e),
                                    num(*f),
                                    num(*g)
                                );
                            }
                            PathCommand::Close => d.push('Z'),
                        }
                    }
                    let mut q = String::new();
                    push_string(&mut q, &d);
                    if *fill_rule == FillRule::EvenOdd {
                        format!("path(evenodd, {q})")
                    } else {
                        format!("path({q})")
                    }
                }
            });
            match body {
                Some(b) if *reference == GeometryBox::BorderBox => b,
                Some(b) => format!("{b} {}", reference.as_css()),
                None => reference.as_css().to_string(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Transforms
// ---------------------------------------------------------------------------

type M4 = [f64; 16];

const IDENTITY: M4 = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

/// `a * b` for column-major 4x4 matrices (`a` applied after `b`).
fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut s = 0.0;
            for k in 0..4 {
                s += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = s;
        }
    }
    out
}

fn function_matrix(f: &TransformFunction, bw: f32, bh: f32) -> M4 {
    let mut m = IDENTITY;
    match f {
        TransformFunction::Matrix(a) => {
            m[0] = f64::from(a[0]);
            m[1] = f64::from(a[1]);
            m[4] = f64::from(a[2]);
            m[5] = f64::from(a[3]);
            m[12] = f64::from(a[4]);
            m[13] = f64::from(a[5]);
        }
        TransformFunction::Matrix3d(a) => {
            for (d, s) in m.iter_mut().zip(a.iter()) {
                *d = f64::from(*s);
            }
        }
        TransformFunction::Translate(x, y) => {
            m[12] = f64::from(x.resolve(bw));
            m[13] = f64::from(y.resolve(bh));
        }
        TransformFunction::Scale(x, y) => {
            m[0] = f64::from(*x);
            m[5] = f64::from(*y);
        }
        TransformFunction::Rotate(a) => {
            let (s, c) = f64::from(*a).sin_cos();
            m[0] = c;
            m[1] = s;
            m[4] = -s;
            m[5] = c;
        }
        TransformFunction::Skew(a, b) => {
            m[4] = f64::from(*a).tan();
            m[1] = f64::from(*b).tan();
        }
        TransformFunction::Perspective(d) => {
            if *d > 0.0 {
                m[11] = -1.0 / f64::from(*d);
            }
        }
    }
    m
}

fn matrix_text(m: &M4) -> String {
    let mut s = String::new();
    let n = |s: &mut String, v: f64| {
        // Round-off from trigonometry would print `0.999999` for 1.
        let r = (v * 1e6).round() / 1e6;
        push_number(s, r);
    };
    let is_2d = m[2] == 0.0
        && m[3] == 0.0
        && m[6] == 0.0
        && m[7] == 0.0
        && m[8] == 0.0
        && m[9] == 0.0
        && m[10] == 1.0
        && m[11] == 0.0
        && m[14] == 0.0
        && m[15] == 1.0;
    let items: Vec<f64> = if is_2d {
        s.push_str("matrix(");
        vec![m[0], m[1], m[4], m[5], m[12], m[13]]
    } else {
        s.push_str("matrix3d(");
        m.to_vec()
    };
    for (k, v) in items.iter().enumerate() {
        if k > 0 {
            s.push_str(", ");
        }
        n(&mut s, *v);
    }
    s.push(')');
    s
}

fn transform_text(list: &[TransformFunction], used: &UsedValues) -> String {
    if list.is_empty() {
        return "none".to_string();
    }
    let bw = used.border_box_width.unwrap_or(0.0);
    let bh = used.border_box_height.unwrap_or(0.0);
    let m = list
        .iter()
        .fold(IDENTITY, |acc, f| mul(&acc, &function_matrix(f, bw, bh)));
    matrix_text(&m)
}

/// `translate` / `rotate` / `scale` (CSS Transforms 2 §6) from their
/// computed functions.
fn individual_text(list: &[TransformFunction], which: usize) -> String {
    // 3D values are computed as a `matrix3d()` following (translate,
    // scale) or replacing (rotate) the 2D function (see
    // `compute_transform`): read the z component or the axis and angle
    // back out of it.
    let z_of = |m: &[f32; 16], at: usize, rest: &[usize]| {
        let others_are_identity = (0..16)
            .filter(|k| *k != at && !rest.contains(k))
            .all(|k| m[k] == if k % 5 == 0 { 1.0 } else { 0.0 });
        others_are_identity.then_some(m[at])
    };
    match (which, list.first(), list.get(1)) {
        (_, None, _) => "none".to_string(),
        (0, Some(TransformFunction::Translate(x, y)), rest) => {
            let z = match (rest, list.len()) {
                (Some(TransformFunction::Matrix3d(m)), 2) => z_of(m, 14, &[]),
                _ => None,
            };
            match z {
                Some(z) => format!("{} {} {}", lp(x), lp(y), px(z)),
                None if y.is_zero() && list.len() == 1 => lp(x),
                None => format!("{} {}", lp(x), lp(y)),
            }
        }
        (1, Some(TransformFunction::Rotate(a)), _) => format!("{}deg", num(degrees(*a))),
        (1, Some(TransformFunction::Matrix3d(m)), None) => rotation_text(m),
        (2, Some(TransformFunction::Scale(x, y)), rest) => {
            let z = match (rest, list.len()) {
                (Some(TransformFunction::Matrix3d(m)), 2) => z_of(m, 10, &[]),
                _ => None,
            };
            match z {
                Some(z) => format!("{} {} {}", num(*x), num(*y), num(z)),
                None if x == y => num(*x),
                None => format!("{} {}", num(*x), num(*y)),
            }
        }
        _ => "none".to_string(),
    }
}

/// `rotate` of a 3D rotation matrix (column-major, Transforms 2 §12):
/// `x | y | z | <number>{3}` and the angle (0 to 180 degrees about the
/// axis that makes it so; the sign of the specified angle and axis are
/// not kept by a matrix).
fn rotation_text(m: &[f32; 16]) -> String {
    let m = m.map(f64::from);
    // sin(a) times the axis, and cos(a), from the matrix.
    let v = [
        (m[6] - m[9]) / 2.0,
        (m[8] - m[2]) / 2.0,
        (m[1] - m[4]) / 2.0,
    ];
    let cos = ((m[0] + m[5] + m[10] - 1.0) / 2.0).clamp(-1.0, 1.0);
    let sin = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let angle = sin.atan2(cos).to_degrees();
    let axis = if sin > 1e-5 {
        [v[0] / sin, v[1] / sin, v[2] / sin]
    } else if cos > 0.0 {
        // No rotation: any axis will do.
        return "0deg".to_string();
    } else {
        // A half turn: the axis is in the diagonal, its signs in the
        // off-diagonal products.
        let d = [
            ((m[0] + 1.0) / 2.0).max(0.0).sqrt(),
            ((m[5] + 1.0) / 2.0).max(0.0).sqrt(),
            ((m[10] + 1.0) / 2.0).max(0.0).sqrt(),
        ];
        let big = if d[0] >= d[1] && d[0] >= d[2] {
            0
        } else if d[1] >= d[2] {
            1
        } else {
            2
        };
        // The square root magnifies the matrix's single precision noise.
        let mut a = d.map(|c| if c < 1e-3 { 0.0 } else { c });
        for (k, c) in a.iter_mut().enumerate() {
            if k != big && *c != 0.0 {
                let product = match (big.min(k), big.max(k)) {
                    (0, 1) => m[4] / 2.0,
                    (0, 2) => m[8] / 2.0,
                    _ => m[9] / 2.0,
                };
                if product < 0.0 {
                    *c = -*c;
                }
            }
        }
        a
    };
    let near = |a: f64, b: f64| (a - b).abs() < 1e-5;
    let keyword = [
        ([1.0, 0.0, 0.0], "x"),
        ([0.0, 1.0, 0.0], "y"),
        ([0.0, 0.0, 1.0], "z"),
    ]
    .iter()
    .find(|(k, _)| near(axis[0], k[0]) && near(axis[1], k[1]) && near(axis[2], k[2]))
    .map(|(_, name)| *name);
    let mut out = String::new();
    match keyword {
        Some(name) => out.push_str(name),
        None => {
            for (k, c) in axis.iter().enumerate() {
                if k > 0 {
                    out.push(' ');
                }
                out.push_str(&num(*c as f32));
            }
        }
    }
    out.push(' ');
    // The matrix is single precision: drop its noise.
    out.push_str(&num(((angle * 1e4).round() / 1e4) as f32));
    out.push_str("deg");
    out
}

// ---------------------------------------------------------------------------
// Grid
// ---------------------------------------------------------------------------

fn breadth(b: &TrackBreadth) -> String {
    match b {
        TrackBreadth::Length(l) => lp(l),
        TrackBreadth::Fr(v) => format!("{}fr", num(*v)),
        TrackBreadth::MinContent => "min-content".to_string(),
        TrackBreadth::MaxContent => "max-content".to_string(),
        TrackBreadth::Auto => "auto".to_string(),
    }
}

fn track_size(t: &TrackSize) -> String {
    match t {
        TrackSize::Breadth(b) => breadth(b),
        TrackSize::MinMax(a, b) => format!("minmax({}, {})", breadth(a), breadth(b)),
        TrackSize::FitContent(l) => format!("fit-content({})", lp(l)),
    }
}

/// An identifier as CSS text (CSSOM §2.1: escaped as needed).
fn ident(s: &str) -> String {
    let mut out = String::new();
    super::specified::push_ident(&mut out, s);
    out
}

fn names(n: &[std::sync::Arc<str>]) -> String {
    format!("[{}]", join(n, " ", |s| ident(s)))
}

fn track_items(items: &[TrackListItem], depth: usize) -> String {
    if depth > MAX_EXPR_DEPTH {
        return String::new();
    }
    join(items, " ", |it| match it {
        TrackListItem::LineNames(n) => names(n),
        TrackListItem::Track(t) => track_size(t),
        TrackListItem::Repeat(c, inner) => {
            let count = match c {
                RepeatCount::Count(n) => n.to_string(),
                RepeatCount::AutoFill => "auto-fill".to_string(),
                RepeatCount::AutoFit => "auto-fit".to_string(),
            };
            format!("repeat({count}, {})", track_items(inner, depth + 1))
        }
    })
}

/// The used track list (Grid 2 §7.2.6): the used `sizes` with the line
/// names of the template placed before the tracks they precede, `repeat()`
/// expanded to as many tracks as were made. Tracks beyond the template
/// (implicit ones) follow with no names.
fn used_track_list(items: &[TrackListItem], axis: &UsedGridAxis) -> String {
    let leading = axis.leading_implicit.min(axis.sizes.len());
    let (implicit, sizes) = axis.sizes.split_at(leading);
    /// One level of the walk: the items, how far we are, and the number
    /// of times the whole list still is to be run.
    struct Frame<'a> {
        items: &'a [TrackListItem],
        next: usize,
        runs_left: u64,
    }
    // Tracks the fixed part of the template makes, to know how many the
    // auto repeat is to make.
    fn track_count(items: &[TrackListItem], auto: bool) -> u64 {
        let mut n = 0u64;
        let mut stack = vec![(items, 1u64)];
        while let Some((list, times)) = stack.pop() {
            for it in list {
                match it {
                    TrackListItem::Track(_) => n = n.saturating_add(times),
                    TrackListItem::LineNames(_) => {}
                    TrackListItem::Repeat(RepeatCount::Count(c), inner) => {
                        stack.push((inner, times.saturating_mul(u64::from(*c))));
                    }
                    TrackListItem::Repeat(_, inner) if auto => stack.push((inner, times)),
                    TrackListItem::Repeat(..) => {}
                }
            }
        }
        n
    }
    let mut out = join(implicit, " ", |size| px(*size));
    let mut pending: Vec<std::sync::Arc<str>> = Vec::new();
    let mut made = 0usize;
    let fixed = track_count(items, false);
    let push_track =
        |out: &mut String, pending: &mut Vec<std::sync::Arc<str>>, made: &mut usize| {
            if let Some(size) = sizes.get(*made) {
                if !out.is_empty() {
                    out.push(' ');
                }
                if !pending.is_empty() {
                    out.push_str(&names(pending));
                    out.push(' ');
                    pending.clear();
                }
                out.push_str(&px(*size));
                *made += 1;
            }
        };
    let mut stack = vec![Frame {
        items,
        next: 0,
        runs_left: 1,
    }];
    while let Some(frame) = stack.last_mut() {
        let Some(item) = frame.items.get(frame.next) else {
            frame.runs_left -= 1;
            frame.next = 0;
            // Done with this list, or no more tracks to make by running
            // it again (the template then has more repeats than tracks).
            if frame.runs_left == 0 || made >= sizes.len() {
                stack.pop();
            }
            continue;
        };
        frame.next += 1;
        match item {
            TrackListItem::LineNames(n) => pending.extend(n.iter().cloned()),
            TrackListItem::Track(_) => push_track(&mut out, &mut pending, &mut made),
            TrackListItem::Repeat(count, inner) => {
                let per_run = track_count(inner, true);
                let runs = match count {
                    RepeatCount::Count(c) => u64::from(*c),
                    // As many runs as are needed for the tracks the
                    // fixed part leaves over.
                    RepeatCount::AutoFill | RepeatCount::AutoFit => match axis.auto_repeats {
                        Some(n) => n as u64,
                        None if per_run > 0 => {
                            let left = (sizes.len() as u64).saturating_sub(fixed);
                            left.div_ceil(per_run)
                        }
                        None => 0,
                    },
                };
                if per_run > 0 && runs > 0 && stack.len() <= MAX_EXPR_DEPTH {
                    stack.push(Frame {
                        items: inner,
                        next: 0,
                        runs_left: runs,
                    });
                }
            }
        }
    }
    if !pending.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&names(&pending));
    }
    for size in sizes.iter().skip(made) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&px(*size));
    }
    out
}

/// The resolved value of `grid-template-rows` / `-columns` (Grid 2
/// §7.2.6): on a grid container the used track list, with every track
/// listed in px (the implicit ones too) and, for a subgrid axis, the names
/// of its lines; otherwise the computed value.
fn grid_template(t: &GridTemplate, used: &Option<UsedGridAxis>) -> String {
    if let Some(axis) = used {
        if let Some(lines) = &axis.subgrid_lines {
            let mut s = String::from("subgrid");
            for l in lines {
                s.push(' ');
                s.push_str(&names(l));
            }
            return s;
        }
        // A `subgrid` list on a box that is no subgrid (its parent is no
        // grid container) stays as specified.
        if !axis.sizes.is_empty() && !matches!(t, GridTemplate::Subgrid(_)) {
            return match t {
                GridTemplate::Tracks(items) => used_track_list(items, axis),
                _ => join(&axis.sizes, " ", |size| px(*size)),
            };
        }
    }
    match t {
        GridTemplate::None => "none".to_string(),
        GridTemplate::Subgrid(n) => {
            let mut s = String::from("subgrid");
            for item in n {
                s.push(' ');
                match item {
                    SubgridLineNames::Names(n) => s.push_str(&names(n)),
                    SubgridLineNames::AutoFill(lists) => {
                        let _ = write!(s, "repeat(auto-fill, {})", join(lists, " ", |l| names(l)));
                    }
                }
            }
            s
        }
        GridTemplate::Tracks(items) => track_items(items, 0),
    }
}

fn grid_line(l: &GridLine) -> String {
    let mut s = String::new();
    super::specified::push_grid_line(&mut s, l);
    s
}

fn align(a: Align, safe: bool) -> String {
    if safe {
        format!("safe {}", a.as_css())
    } else {
        a.as_css().to_string()
    }
}

fn gap(g: &Gap) -> String {
    match g {
        Gap::Normal => "normal".to_string(),
        Gap::Length(l) => lp(l),
    }
}

// ---------------------------------------------------------------------------
// Content, counters, border images
// ---------------------------------------------------------------------------

fn list_style_type(t: &ListStyleType) -> String {
    match t {
        ListStyleType::String(s) => {
            let mut o = String::new();
            push_string(&mut o, s);
            o
        }
        ListStyleType::Other(n) => ident(n),
        other => other.keyword().unwrap_or("disc").to_string(),
    }
}

fn content_item(style: &ComputedStyle, it: &ContentItem) -> String {
    match it {
        ContentItem::String(s) => {
            let mut o = String::new();
            push_string(&mut o, s);
            o
        }
        ContentItem::Attr(a) => format!("attr({})", ident(a)),
        ContentItem::Counter(n, st) => {
            let n = ident(n);
            if *st == ListStyleType::Decimal {
                format!("counter({n})")
            } else {
                format!("counter({n}, {})", list_style_type(st))
            }
        }
        ContentItem::Counters(n, sep, st) => {
            let n = ident(n);
            let mut q = String::new();
            push_string(&mut q, sep);
            if *st == ListStyleType::Decimal {
                format!("counters({n}, {q})")
            } else {
                format!("counters({n}, {q}, {})", list_style_type(st))
            }
        }
        ContentItem::OpenQuote => "open-quote".to_string(),
        ContentItem::CloseQuote => "close-quote".to_string(),
        ContentItem::NoOpenQuote => "no-open-quote".to_string(),
        ContentItem::NoCloseQuote => "no-close-quote".to_string(),
        ContentItem::Image(i) => image(style, i),
    }
}

fn counters(list: &[CounterChange], reversed: &[ReversedCounterReset]) -> String {
    if list.is_empty() {
        return "none".to_string();
    }
    join(list, " ", |c| {
        let rev = reversed.iter().any(|r| r.name == c.name);
        let name = ident(&c.name);
        if rev {
            format!("reversed({name}) {}", c.value)
        } else {
            format!("{name} {}", c.value)
        }
    })
}

fn four<T: PartialEq>(v: &[T; 4], f: impl Fn(&T) -> String) -> String {
    let [t, r, b, l] = v;
    let (t, r, b, l) = (f(t), f(r), f(b), f(l));
    let mut out = t.clone();
    if t == b && r == l {
        if t != r {
            out.push(' ');
            out.push_str(&r);
        }
        return out;
    }
    let _ = write!(out, " {r} {b}");
    if r != l {
        out.push(' ');
        out.push_str(&l);
    }
    out
}

fn number_or_percent(n: &NumberOrPercentage) -> String {
    match n {
        NumberOrPercentage::Number(v) => num(*v),
        NumberOrPercentage::Percent(p) => format!("{}%", num(*p)),
    }
}

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

fn resolve_longhand(style: &ComputedStyle, l: L, used: &UsedValues) -> Option<String> {
    let inh = &*style.inherited;
    let font = &*style.font;
    let b = &*style.box_;
    let sp = &*style.spacing;
    let bd = &*style.border;
    let bg = &*style.background;
    let tr = &*style.text_reset;
    let fg = &*style.flex_grid;
    let ct = &*style.content;
    // Logical properties resolve as the physical longhand of the mode.
    let l = to_physical(l, inh.writing_mode, inh.direction);
    let side_used = |u: &[Option<f32>; 4], i: usize| u.get(i).copied().flatten();
    let side = |l: L| match l {
        L::Top | L::MarginTop | L::PaddingTop | L::BorderTopWidth => 0,
        L::Right | L::MarginRight | L::PaddingRight | L::BorderRightWidth => 1,
        L::Bottom | L::MarginBottom | L::PaddingBottom | L::BorderBottomWidth => 2,
        _ => 3,
    };
    Some(match l {
        // --- inherited: fonts and text ---
        L::Color => rgb(inh.color),
        L::FontFamily => font
            .family
            .iter()
            .map(|f: &FamilyName| {
                let mut s = String::new();
                push_family(&mut s, f);
                s
            })
            .collect::<Vec<_>>()
            .join(", "),
        L::FontSize => px(font.size),
        L::FontWeight => font.weight.0.to_string(),
        L::FontStyle => match font.style {
            FontStyle::Normal => "normal",
            FontStyle::Italic => "italic",
            FontStyle::Oblique => "oblique",
        }
        .to_string(),
        L::FontStretch => format!("{}%", num(f32::from(font.stretch.0) / 10.0)),
        L::FontVariantCaps => match font.variant_caps {
            crate::computed::FontVariantCaps::Normal => "normal",
            crate::computed::FontVariantCaps::SmallCaps => "small-caps",
        }
        .to_string(),
        L::LineHeight => match font.line_height {
            LineHeight::Normal => "normal".to_string(),
            LineHeight::Number(n) => px(n * font.size),
            LineHeight::Px(p) => px(p),
        },
        L::WhiteSpaceCollapse => inh.white_space_collapse.as_css().to_string(),
        L::TextWrapMode => inh.text_wrap_mode.as_css().to_string(),
        L::TextAlign => inh.text_align.as_css().to_string(),
        L::TextAlignLast => inh.text_align_last.as_css().to_string(),
        L::TextIndent => lp(&inh.text_indent),
        L::TextTransform => inh.text_transform.as_css().to_string(),
        L::LetterSpacing => inh.letter_spacing.map_or_else(|| "normal".to_string(), px),
        L::WordSpacing => lp(&inh.word_spacing),
        L::TabSize => match inh.tab_size_length {
            Some(v) => px(v),
            None => num(inh.tab_size),
        },
        L::Direction => inh.direction.as_css().to_string(),
        L::WritingMode => inh.writing_mode.as_css().to_string(),
        L::WordBreak => inh.word_break.as_css().to_string(),
        L::OverflowWrap => inh.overflow_wrap.as_css().to_string(),
        L::TextShadow => {
            if inh.text_shadow.is_empty() {
                "none".to_string()
            } else {
                join(&inh.text_shadow, ", ", |s| shadow(style, s, false))
            }
        }
        L::Visibility => inh.visibility.as_css().to_string(),
        L::Cursor => inh.cursor.as_css().to_string(),
        L::PointerEvents => inh.pointer_events.as_css().to_string(),
        L::ListStyleType => list_style_type(&inh.list_style_type),
        L::ListStylePosition => inh.list_style_position.as_css().to_string(),
        L::ListStyleImage => image_or_none(style, &inh.list_style_image),
        L::Quotes => match &inh.quotes {
            None => "auto".to_string(),
            Some(q) if q.is_empty() => "none".to_string(),
            Some(q) => join(q, " ", |(a, b)| {
                let mut s = String::new();
                push_string(&mut s, a);
                s.push(' ');
                push_string(&mut s, b);
                s
            }),
        },
        L::BorderCollapse => inh.border_collapse.as_css().to_string(),
        L::BorderSpacing => format!("{} {}", px(inh.border_spacing.0), px(inh.border_spacing.1)),
        L::CaptionSide => inh.caption_side.as_css().to_string(),
        L::EmptyCells => inh.empty_cells.as_css().to_string(),
        L::ImageRendering => inh.image_rendering.as_css().to_string(),
        L::CaretColor => color(style, inh.caret_color.unwrap_or(ColorValue::CurrentColor)),
        L::AccentColor => inh
            .accent_color
            .map_or_else(|| "auto".to_string(), |c| color(style, c)),
        L::ColorScheme => {
            let c = inh.color_scheme;
            if !c.light && !c.dark {
                "normal".to_string()
            } else {
                let mut p = Vec::new();
                if c.light {
                    p.push("light");
                }
                if c.dark {
                    p.push("dark");
                }
                if c.only {
                    p.push("only");
                }
                p.join(" ")
            }
        }
        L::TextUnderlinePosition => {
            let p = inh.text_underline_position;
            let mut parts = Vec::new();
            if p.from_font {
                parts.push("from-font");
            }
            if p.under {
                parts.push("under");
            }
            match p.side {
                Some(false) => parts.push("left"),
                Some(true) => parts.push("right"),
                None => {}
            }
            if parts.is_empty() {
                "auto".to_string()
            } else {
                parts.join(" ")
            }
        }
        L::TextUnderlineOffset => inh
            .text_underline_offset
            .as_ref()
            .map_or_else(|| "auto".to_string(), lp),
        L::TextDecorationSkipInk => inh.text_decoration_skip_ink.as_css().to_string(),
        // --- box ---
        L::Display => {
            let mut s = String::new();
            super::specified::push_display(&mut s, &b.display);
            s
        }
        L::Position => b.position.as_css().to_string(),
        L::Float => b.float.as_css().to_string(),
        L::Clear => b.clear.as_css().to_string(),
        L::Top | L::Right | L::Bottom | L::Left => {
            let i = side(l);
            match side_used(&used.inset, i) {
                Some(v) => px(v),
                None => lp_or_auto(&b.inset[i]),
            }
        }
        L::ZIndex => match b.z_index {
            ZIndex::Auto => "auto".to_string(),
            ZIndex::Integer(n) => n.to_string(),
        },
        L::Width => used.width.map_or_else(|| size(&b.width), px),
        L::Height => used.height.map_or_else(|| size(&b.height), px),
        L::MinWidth => min_size(&b.min_width, used),
        L::MinHeight => min_size(&b.min_height, used),
        L::MaxWidth => max_size(&b.max_width),
        L::MaxHeight => max_size(&b.max_height),
        L::BoxSizing => b.box_sizing.as_css().to_string(),
        L::AspectRatio => match (b.aspect_ratio_auto, b.aspect_ratio) {
            (_, Some((x, y))) if b.aspect_ratio_auto => {
                format!("auto {} / {}", num(x), num(y))
            }
            (_, Some((x, y))) => format!("{} / {}", num(x), num(y)),
            _ => "auto".to_string(),
        },
        L::OverflowX => b.overflow_x.as_css().to_string(),
        L::OverflowY => b.overflow_y.as_css().to_string(),
        L::VerticalAlign => match &b.vertical_align {
            VerticalAlign::Length(l) => lp(l),
            other => other.keyword().unwrap_or("baseline").to_string(),
        },
        L::Opacity => num(b.opacity),
        L::Transform => transform_text(b.transform_property(), used),
        L::Translate => individual_text(&b.individual_transforms[0], 0),
        L::Rotate => individual_text(&b.individual_transforms[1], 1),
        L::Scale => individual_text(&b.individual_transforms[2], 2),
        L::TransformOrigin => format!(
            "{} {}",
            lp_resolved(&b.transform_origin.0, used.border_box_width),
            lp_resolved(&b.transform_origin.1, used.border_box_height)
        ),
        L::MixBlendMode => b.mix_blend_mode.as_css().to_string(),
        L::Isolation => if b.isolation_isolate {
            "isolate"
        } else {
            "auto"
        }
        .to_string(),
        L::Filter => {
            if b.filter.is_empty() {
                "none".to_string()
            } else {
                join(&b.filter, " ", |f| filter(style, f))
            }
        }
        L::ObjectFit => b.object_fit.as_css().to_string(),
        L::ObjectPosition => position_text(&b.object_position),
        L::UserSelect => b.user_select.as_css().to_string(),
        L::Contain => match (b.contain_layout, b.contain_paint) {
            (false, false) => "none",
            (true, false) => "layout",
            (false, true) => "paint",
            (true, true) => "layout paint",
        }
        .to_string(),
        L::Appearance => b.appearance.as_css().to_string(),
        L::MaskImage => {
            if b.mask_image.is_empty() {
                "none".to_string()
            } else {
                join(&b.mask_image, ", ", |i| image(style, i))
            }
        }
        L::Clip => match &b.clip {
            None => "auto".to_string(),
            Some(c) => {
                let s = |v: Option<f32>| v.map_or_else(|| "auto".to_string(), px);
                format!(
                    "rect({}, {}, {}, {})",
                    s(c.top),
                    s(c.right),
                    s(c.bottom),
                    s(c.left)
                )
            }
        },
        L::ClipPath => clip_path(&b.clip_path),
        L::BoxDecorationBreak => b.box_decoration_break.as_css().to_string(),
        // --- spacing ---
        L::MarginTop | L::MarginRight | L::MarginBottom | L::MarginLeft => {
            let i = side(l);
            match side_used(&used.margin, i) {
                Some(v) => px(v),
                None => lp_or_auto(&sp.margin[i]),
            }
        }
        L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft => {
            let i = side(l);
            match side_used(&used.padding, i) {
                Some(v) => px(v),
                None => lp(&sp.padding[i]),
            }
        }
        // --- borders and outline ---
        L::BorderTopWidth | L::BorderRightWidth | L::BorderBottomWidth | L::BorderLeftWidth => {
            px(bd.sides[side(l)].width)
        }
        L::BorderTopStyle => bd.sides[0].style.as_css().to_string(),
        L::BorderRightStyle => bd.sides[1].style.as_css().to_string(),
        L::BorderBottomStyle => bd.sides[2].style.as_css().to_string(),
        L::BorderLeftStyle => bd.sides[3].style.as_css().to_string(),
        L::BorderTopColor => color(style, bd.sides[0].color),
        L::BorderRightColor => color(style, bd.sides[1].color),
        L::BorderBottomColor => color(style, bd.sides[2].color),
        L::BorderLeftColor => color(style, bd.sides[3].color),
        L::BorderTopLeftRadius
        | L::BorderTopRightRadius
        | L::BorderBottomRightRadius
        | L::BorderBottomLeftRadius => {
            let i = match l {
                L::BorderTopLeftRadius => 0,
                L::BorderTopRightRadius => 1,
                L::BorderBottomRightRadius => 2,
                _ => 3,
            };
            pair_text(lp(&bd.radii[i].horizontal), lp(&bd.radii[i].vertical))
        }
        L::OutlineWidth => px(bd.outline_width),
        L::OutlineStyle => bd.outline_style.as_css().to_string(),
        L::OutlineColor => color(style, bd.outline_color),
        L::OutlineOffset => px(bd.outline_offset),
        L::BoxShadow => {
            if bd.box_shadow.is_empty() {
                "none".to_string()
            } else {
                join(&bd.box_shadow, ", ", |s| shadow(style, s, true))
            }
        }
        L::BorderImageSource => image_or_none(style, &bd.border_image.source),
        L::BorderImageSlice => {
            let mut s = four(&bd.border_image.slice, number_or_percent);
            if bd.border_image.fill {
                s.push_str(" fill");
            }
            s
        }
        L::BorderImageWidth => four(&bd.border_image.width, |w| match w {
            BorderImageWidth::Number(n) => num(*n),
            BorderImageWidth::Length(l) => lp(l),
            BorderImageWidth::Auto => "auto".to_string(),
        }),
        L::BorderImageOutset => four(&bd.border_image.outset, |o| match o {
            BorderImageOutset::Number(n) => num(*n),
            BorderImageOutset::Px(p) => px(*p),
        }),
        L::BorderImageRepeat => pair_text(
            bd.border_image.repeat.0.as_css().to_string(),
            bd.border_image.repeat.1.as_css().to_string(),
        ),
        // --- backgrounds ---
        L::BackgroundColor => color(style, bg.color),
        L::BackgroundImage => join(&bg.layers, ", ", |l| image_or_none(style, &l.image)),
        L::BackgroundPositionX => join(&bg.layers, ", ", |l| lp(&l.position.x)),
        L::BackgroundPositionY => join(&bg.layers, ", ", |l| lp(&l.position.y)),
        L::BackgroundSize => join(&bg.layers, ", ", |l| match &l.size {
            BackgroundSize::Auto => "auto".to_string(),
            BackgroundSize::Cover => "cover".to_string(),
            BackgroundSize::Contain => "contain".to_string(),
            BackgroundSize::Explicit(w, h) => {
                let f = |v: &Option<LengthPercentage>| {
                    v.as_ref().map_or_else(|| "auto".to_string(), lp)
                };
                format!("{} {}", f(w), f(h))
            }
        }),
        L::BackgroundRepeat => join(&bg.layers, ", ", |l| match (l.repeat_x, l.repeat_y) {
            (BackgroundRepeatKeyword::Repeat, BackgroundRepeatKeyword::NoRepeat) => {
                "repeat-x".to_string()
            }
            (BackgroundRepeatKeyword::NoRepeat, BackgroundRepeatKeyword::Repeat) => {
                "repeat-y".to_string()
            }
            (x, y) => pair_text(x.as_css().to_string(), y.as_css().to_string()),
        }),
        L::BackgroundAttachment => join(&bg.layers, ", ", |l| l.attachment.as_css().to_string()),
        L::BackgroundOrigin => join(&bg.layers, ", ", |l| l.origin.as_css().to_string()),
        L::BackgroundClip => join(&bg.layers, ", ", |l| l.clip.as_css().to_string()),
        // --- text reset ---
        L::TextDecorationLine => {
            let mut s = String::new();
            let line = tr.text_decoration_line;
            if line.0 == 0 {
                s.push_str("none");
            }
            for (bit, name) in [
                (TextDecorationLine::UNDERLINE, "underline"),
                (TextDecorationLine::OVERLINE, "overline"),
                (TextDecorationLine::LINE_THROUGH, "line-through"),
                (TextDecorationLine::BLINK, "blink"),
            ] {
                if line.contains(bit) {
                    if !s.is_empty() {
                        s.push(' ');
                    }
                    s.push_str(name);
                }
            }
            s
        }
        L::TextDecorationStyle => tr.text_decoration_style.as_css().to_string(),
        L::TextDecorationColor => color(style, tr.text_decoration_color),
        L::TextDecorationThickness => tr
            .text_decoration_thickness
            .as_ref()
            .map_or_else(|| "auto".to_string(), lp),
        L::UnicodeBidi => tr.unicode_bidi.as_css().to_string(),
        L::TextOverflow => tr.text_overflow.as_css().to_string(),
        // --- flex and grid ---
        L::FlexDirection => fg.flex_direction.as_css().to_string(),
        L::FlexWrap => fg.flex_wrap.as_css().to_string(),
        L::FlexGrow => num(fg.flex_grow),
        L::FlexShrink => num(fg.flex_shrink),
        L::FlexBasis => match &fg.flex_basis {
            Size::MaxContent if fg.flex_basis_content => "content".to_string(),
            other => size(other),
        },
        L::Order => fg.order.to_string(),
        L::JustifyContent => align(fg.justify_content, fg.justify_content_safe),
        L::AlignContent => align(fg.align_content, fg.align_content_safe),
        L::AlignItems => align(fg.align_items, fg.align_items_safe),
        L::AlignSelf if fg.align_self_auto => align(Align::Auto, false),
        L::AlignSelf => align(fg.align_self, fg.align_self_safe),
        L::JustifyItems => align(fg.justify_items, fg.justify_items_safe),
        L::JustifySelf if fg.justify_self_auto => align(Align::Auto, false),
        L::JustifySelf => align(fg.justify_self, fg.justify_self_safe),
        L::RowGap => gap(&fg.row_gap),
        L::ColumnGap => gap(&fg.column_gap),
        L::GridTemplateRows => grid_template(&fg.grid_template_rows, &used.grid_template_rows),
        L::GridTemplateColumns => {
            grid_template(&fg.grid_template_columns, &used.grid_template_columns)
        }
        L::GridTemplateAreas => {
            let mut s = String::new();
            super::specified::push_grid_areas(&mut s, &fg.grid_template_areas);
            s
        }
        L::GridAutoRows => join(&fg.grid_auto_rows, " ", track_size),
        L::GridAutoColumns => join(&fg.grid_auto_columns, " ", track_size),
        L::GridAutoFlow => {
            let mut s = if fg.grid_auto_flow.column {
                "column"
            } else {
                "row"
            }
            .to_string();
            if fg.grid_auto_flow.dense {
                s.push_str(" dense");
            }
            s
        }
        L::GridRowStart => grid_line(&fg.grid_row_start),
        L::GridRowEnd => grid_line(&fg.grid_row_end),
        L::GridColumnStart => grid_line(&fg.grid_column_start),
        L::GridColumnEnd => grid_line(&fg.grid_column_end),
        // --- generated content ---
        L::TableLayout => ct.table_layout.as_css().to_string(),
        L::Content => match &ct.content {
            Content::Normal => "normal".to_string(),
            Content::None => "none".to_string(),
            Content::Items(items) => join(items, " ", |i| content_item(style, i)),
        },
        L::CounterReset => counters(&ct.counter_reset, &ct.counter_reset_reversed),
        L::CounterIncrement => counters(&ct.counter_increment, &[]),
        L::CounterSet => counters(&ct.counter_set, &[]),
        // Everything else has no computed storage.
        _ => return None,
    })
}
