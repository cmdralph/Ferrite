//! Stacking-context effects: transforms (CSS Transforms 1 §6–7), opacity
//! (CSS Color 4 §11.2), filters (Filter Effects 1 §5), blend modes
//! (Compositing and Blending 1 §4) and the masks Ferrite cannot render yet
//! (CSS Masking 1 §7).

use ferrite_css::values::{BlendModeValue, FilterFunction, ImageValue, TransformFunction};
use ferrite_gfx::{Point, Transform2D};
use ferrite_layout::ImageResources;
use ferrite_layout::fragment::BoxFragment;

use crate::display_list::{BlendMode, Filter};
use crate::util::{Reporter, finite_or};

/// Parameters of a real stacking context.
#[derive(Clone, Debug)]
pub(crate) struct ContextParams {
    pub transform: Transform2D,
    pub opacity: f32,
    pub blend: BlendMode,
    pub filters: Vec<Filter>,
}

impl ContextParams {
    pub(crate) fn is_passthrough(&self) -> bool {
        self.opacity >= 1.0
            && self.blend == BlendMode::Normal
            && self.filters.is_empty()
            && self.transform.is_identity()
    }
}

fn finite_transform(t: &Transform2D) -> bool {
    [t.a, t.b, t.c, t.d, t.e, t.f].iter().all(|v| v.is_finite())
}

/// The transformation matrix of a box (CSS Transforms 1 §6.1): translate by
/// the transform origin, multiply the transform functions left to right,
/// translate back. The reference box is the border box (`transform-box`
/// is `view-box`/`border-box` for CSS layout boxes). Coordinates stay in
/// page space, so the origin includes the box's absolute position.
/// `None` when the matrix is not invertible (the element is not rendered).
pub(crate) fn transform_matrix(
    b: &BoxFragment,
    origin: Point,
    rep: &mut Reporter,
) -> Option<Transform2D> {
    let bx = &b.style.box_;
    if bx.transform.is_empty() {
        return Some(Transform2D::IDENTITY);
    }
    let (w, h) = (b.border_box.width(), b.border_box.height());
    let ox = origin.x + finite_or(bx.transform_origin.0.resolve(w), 0.0);
    let oy = origin.y + finite_or(bx.transform_origin.1.resolve(h), 0.0);
    let mut m = Transform2D::IDENTITY;
    for f in bx.transform.iter() {
        let fm = match f {
            TransformFunction::Matrix([a, b, c, d, e, f]) => {
                Transform2D::new(*a, *b, *c, *d, *e, *f)
            }
            TransformFunction::Translate(x, y) => {
                Transform2D::translation(x.resolve(w), y.resolve(h))
            }
            TransformFunction::Scale(sx, sy) => Transform2D::scaling(*sx, *sy),
            TransformFunction::Rotate(a) => Transform2D::rotation(*a),
            TransformFunction::Skew(ax, ay) => Transform2D::skew(*ax, *ay),
            TransformFunction::Matrix3d(m3) => {
                rep.report(
                    "transform: matrix3d()",
                    "flattened to its 2D components (CSS Transforms 2 §4)",
                );
                // Column-major 4x4: the 2D part is m11 m12 m21 m22 m41 m42.
                Transform2D::new(m3[0], m3[1], m3[4], m3[5], m3[12], m3[13])
            }
            TransformFunction::Perspective(_) => {
                rep.report(
                    "transform: perspective()",
                    "ignored: 3D rendering is not supported",
                );
                Transform2D::IDENTITY
            }
        };
        // Later functions apply first: m = m × fm.
        m = fm.then(&m);
    }
    let full = Transform2D::translation(-ox, -oy)
        .then(&m)
        .then(&Transform2D::translation(ox, oy));
    let det = full.determinant();
    if !finite_transform(&full) || !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    Some(full)
}

pub(crate) fn blend_mode(v: BlendModeValue) -> BlendMode {
    match v {
        BlendModeValue::Normal => BlendMode::Normal,
        BlendModeValue::Multiply => BlendMode::Multiply,
        BlendModeValue::Screen => BlendMode::Screen,
        BlendModeValue::Overlay => BlendMode::Overlay,
        BlendModeValue::Darken => BlendMode::Darken,
        BlendModeValue::Lighten => BlendMode::Lighten,
        BlendModeValue::ColorDodge => BlendMode::ColorDodge,
        BlendModeValue::ColorBurn => BlendMode::ColorBurn,
        BlendModeValue::HardLight => BlendMode::HardLight,
        BlendModeValue::SoftLight => BlendMode::SoftLight,
        BlendModeValue::Difference => BlendMode::Difference,
        BlendModeValue::Exclusion => BlendMode::Exclusion,
        BlendModeValue::Hue => BlendMode::Hue,
        BlendModeValue::Saturation => BlendMode::Saturation,
        BlendModeValue::Color => BlendMode::Color,
        BlendModeValue::Luminosity => BlendMode::Luminosity,
    }
}

/// Map the `filter` list (Filter Effects 1 §5.1). `url()` references to SVG
/// filters are not supported and skipped.
pub(crate) fn filters(style: &ferrite_css::ComputedStyle, rep: &mut Reporter) -> Vec<Filter> {
    use crate::display_list::MAX_FILTERS;
    let mut out = Vec::with_capacity(style.box_.filter.len().min(MAX_FILTERS));
    let amount = |v: f32| finite_or(v, 0.0).clamp(0.0, 1.0e4);
    // Every function is a pass over the layer; a display list from another
    // process may hold at most `MAX_FILTERS` of them.
    if style.box_.filter.len() > MAX_FILTERS {
        rep.report("filter: more than 64 functions", "the rest are ignored");
    }
    for f in style.box_.filter.iter().take(MAX_FILTERS) {
        out.push(match f {
            FilterFunction::Blur(r) => Filter::Blur(amount(*r)),
            FilterFunction::Brightness(v) => Filter::Brightness(amount(*v)),
            FilterFunction::Contrast(v) => Filter::Contrast(amount(*v)),
            FilterFunction::Grayscale(v) => Filter::Grayscale(amount(*v).min(1.0)),
            FilterFunction::HueRotate(a) => Filter::HueRotate(finite_or(*a, 0.0)),
            FilterFunction::Invert(v) => Filter::Invert(amount(*v).min(1.0)),
            FilterFunction::Opacity(v) => Filter::Opacity(amount(*v).min(1.0)),
            FilterFunction::Saturate(v) => Filter::Saturate(amount(*v)),
            FilterFunction::Sepia(v) => Filter::Sepia(amount(*v).min(1.0)),
            // §5.1: the third length of drop-shadow() is a standard
            // deviation, which is what `Filter::DropShadow::blur` holds.
            FilterFunction::DropShadow(s) => {
                if !(s.offset_x.is_finite() && s.offset_y.is_finite()) {
                    continue;
                }
                Filter::DropShadow {
                    offset: Point::new(s.offset_x, s.offset_y),
                    blur: amount(s.blur),
                    color: s.color.resolve(style.color()).sanitized(),
                }
            }
            FilterFunction::Url(u) => {
                rep.report("filter: url()", u);
                continue;
            }
        });
    }
    out
}

/// Effects of a real stacking context, or `None` when it renders nothing.
/// `effects` replaces the box's own style for the effects of an inline
/// ancestor applied to a block inside it (block-in-inline): its opacity,
/// filters and blending apply, its transform (relative to the inline's
/// own boxes) does not and is reported.
pub(crate) fn context_params(
    b: &BoxFragment,
    origin: Point,
    effects: Option<&ferrite_css::ComputedStyle>,
    rep: &mut Reporter,
) -> Option<ContextParams> {
    let style = effects.unwrap_or(&b.style);
    let bx = &style.box_;
    let opacity = if bx.opacity.is_nan() {
        1.0
    } else {
        bx.opacity.clamp(0.0, 1.0)
    };
    if opacity <= 0.0 {
        return None;
    }
    let transform = match effects {
        None => transform_matrix(b, origin, rep)?,
        Some(s) => {
            if !s.box_.transform.is_empty() {
                rep.report(
                    "transform on an inline box containing blocks",
                    "the blocks inside are painted untransformed",
                );
            }
            Transform2D::IDENTITY
        }
    };
    Some(ContextParams {
        transform,
        opacity,
        blend: blend_mode(bx.mix_blend_mode),
        filters: filters(style, rep),
    })
}

/// Does `mask-image` mask the whole box out?
///
/// Masks are not rendered yet. CSS Masking 1 §7.1: a mask layer whose image
/// fails to load or cannot be displayed (for example an unsupported format)
/// is a transparent black layer. Mask images are not fetched by the engine
/// (and SVG, the usual mask format, is unsupported), so a `url()` layer
/// whose image is not among the loaded CSS images is transparent black; when
/// every layer is (`mask-composite: add`, the initial value, unites the
/// layers), nothing of the element or its descendants is rendered. This is
/// how icon masks (`background-color: currentcolor` through an SVG mask)
/// disappear instead of painting solid squares. Any other mask (gradients,
/// loaded images) is reported and not applied: the element paints unmasked.
pub(crate) fn masked_out(b: &BoxFragment, resources: &ImageResources, rep: &mut Reporter) -> bool {
    let layers = &b.style.box_.mask_image;
    if layers.is_empty() {
        return false;
    }
    let unavailable = |l: &ImageValue| match l {
        ImageValue::Url(u) => !resources.by_url.contains_key(u),
        ImageValue::Gradient(_) => false,
    };
    if layers.iter().all(unavailable) {
        rep.report(
            "mask-image with images that are not loaded",
            "transparent black mask layers (CSS Masking 1 §7.1): the element is not rendered",
        );
        true
    } else {
        rep.report(
            "mask-image",
            "masks are not applied: the element is painted unmasked",
        );
        false
    }
}
