//! Replaced content (images, canvas, iframe and form-control
//! placeholders) and list-marker bullets drawn as shapes.

use ferrite_css::values::ListStyleType;
use ferrite_dom::{Atom, ElementState};
use ferrite_gfx::{Color, CornerRadii, Point, Rect};
use ferrite_layout::fragment::{BoxFragment, BoxFragmentKind, ReplacedContent};

use crate::background::image_rendering;
use crate::border::{BoxGeom, fill};
use crate::display_list::{Border, BorderSide, BorderStyle, DisplayItem, ImageKey};
use crate::paint::Painter;
use crate::stacking::is_rtl;
use crate::util::finite_or;

/// The kind of native-looking control drawn for an unstyled form control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    TextField,
    Button,
    Checkbox { checked: bool },
    Radio { checked: bool },
    Range,
    Hidden,
}

const CONTROL_BORDER: u32 = 0x76_7676;
const CONTROL_FACE: u32 = 0xef_efef;
const CONTROL_ACCENT: u32 = 0x00_75ff;

/// Does the URL string `src` parse to a URL that matches about:blank (URL
/// §4.1 / HTML "matches about:blank": scheme `about`, path `blank`, any
/// query or fragment)? The URL parser strips leading and trailing C0
/// controls and spaces and removes tabs and newlines; the scheme is
/// case-insensitive, the path is not.
pub(crate) fn matches_about_blank(src: &str) -> bool {
    let s: String = src
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let Some(rest) = s
        .get(..6)
        .filter(|scheme| scheme.eq_ignore_ascii_case("about:"))
        .and_then(|_| s.get(6..))
    else {
        return false;
    };
    rest.split(['?', '#']).next() == Some("blank")
}

fn ring(rect: Rect, radii: CornerRadii, width: f32, color: Color) -> DisplayItem {
    let side = BorderSide {
        width,
        color,
        style: BorderStyle::Solid,
    };
    DisplayItem::Border(Border {
        rect,
        radii,
        top: side,
        right: side,
        bottom: side,
        left: side,
    })
}

impl Painter<'_, '_> {
    pub(crate) fn paint_replaced(&mut self, b: &BoxFragment, origin: Point) {
        let BoxFragmentKind::Replaced(content) = &b.kind else {
            return;
        };
        if !Self::is_visible(&b.style) {
            return;
        }
        let g = BoxGeom::new(b, origin);
        let rendering = image_rendering(b.style.inherited.image_rendering);
        match content {
            // `dest` already has object-fit/object-position applied; the
            // image is clipped to the content box with the inner radii
            // (CSS Backgrounds 3 §5.3).
            ReplacedContent::Image { key, dest } => {
                let dest = dest.translate(origin.x, origin.y);
                self.image(*key, dest, &g, rendering);
            }
            ReplacedContent::BrokenImage => {}
            ReplacedContent::Canvas { key } => {
                if let Some(key) = key {
                    self.image(*key, g.content_box, &g, rendering);
                }
            }
            ReplacedContent::Iframe { .. } => {
                // An iframe showing `about:blank` (no `src`, an empty one,
                // or one naming about:blank, and no `srcdoc`) displays an
                // empty document, whose canvas is transparent: nothing to
                // paint (HTML §4.8.5 "process the iframe attributes").
                if self.iframe_is_blank(b) {
                    return;
                }
                self.rep.report(
                    "iframe",
                    "child documents are not composited yet; a placeholder is painted",
                );
                self.em.leaf(fill(
                    g.content_box,
                    g.content_radii,
                    Color::from_hex_rgb(0xf2_f2f2),
                ));
            }
            ReplacedContent::FormControl => self.form_control(b, &g),
        }
    }

    /// Does the `<iframe>` of `b` show the initial `about:blank` document?
    /// HTML §4.8.5 "process the iframe attributes" and "shared attribute
    /// processing steps": without `srcdoc`, the URL is `about:blank` unless
    /// `src` is present and not the empty string, and a URL that matches
    /// about:blank (scheme `about`, path `blank`, any query or fragment,
    /// URL §4.1) keeps it. Without the document nothing is known: `false`.
    fn iframe_is_blank(&self, b: &BoxFragment) -> bool {
        let Some(el) = b.node.and_then(|n| self.env.doc.and_then(|d| d.element(n))) else {
            return false;
        };
        if el.has_attr(&Atom::from("srcdoc")) {
            return false;
        }
        match el.get_attr(&Atom::from("src")) {
            None | Some("") => true,
            Some(src) => matches_about_blank(src),
        }
    }

    fn image(
        &mut self,
        key: ImageKey,
        dest: Rect,
        g: &BoxGeom,
        rendering: crate::display_list::ImageRendering,
    ) {
        if !dest.is_finite() || dest.is_empty() || !self.use_image(key) {
            return;
        }
        self.em.leaf(DisplayItem::Image {
            rect: dest,
            clip: g.content_box,
            radii: g.content_radii,
            image: key,
            rendering,
        });
    }

    fn control_kind(&self, b: &BoxFragment) -> Control {
        let Some(el) = b.node.and_then(|n| self.env.doc.and_then(|d| d.element(n))) else {
            return Control::TextField;
        };
        let name = el.local_name().as_str();
        let checked =
            || el.has_attr(&Atom::from("checked")) != el.state.contains(ElementState::CHECKED);
        match name {
            "button" => Control::Button,
            "select" | "textarea" => Control::TextField,
            "input" => {
                let ty = el
                    .get_attr(&Atom::from("type"))
                    .map(|t| t.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                match ty.as_str() {
                    "checkbox" => Control::Checkbox { checked: checked() },
                    "radio" => Control::Radio { checked: checked() },
                    "hidden" => Control::Hidden,
                    "range" => Control::Range,
                    "button" | "submit" | "reset" | "file" | "color" | "image" => Control::Button,
                    _ => Control::TextField,
                }
            }
            _ => Control::Button,
        }
    }

    /// A simple native-like look for form controls the page and UA sheet
    /// leave unstyled (no border, no background); real controls arrive in
    /// Milestone 5.
    fn form_control(&mut self, b: &BoxFragment, g: &BoxGeom) {
        let style = &*b.style;
        let styled_border = style.border.sides.iter().any(|s| {
            s.width > 0.0
                && !matches!(
                    s.style,
                    ferrite_css::values::LineStyle::None | ferrite_css::values::LineStyle::Hidden
                )
        });
        let styled_bg = !style.background_color().is_transparent()
            || style.background.layers.iter().any(|l| l.image.is_some());
        if styled_border || styled_bg {
            return;
        }
        let border = Color::from_hex_rgb(CONTROL_BORDER);
        let bb = g.border_box;
        if bb.is_empty() {
            return;
        }
        match self.control_kind(b) {
            Control::Hidden => {}
            Control::TextField => {
                let r = CornerRadii::uniform(2.0).normalized_for(bb.size);
                self.em.leaf(fill(bb, r, Color::WHITE));
                self.em.leaf(ring(bb, r, 1.0, border));
            }
            Control::Button => {
                let r = CornerRadii::uniform(3.0).normalized_for(bb.size);
                self.em.leaf(fill(bb, r, Color::from_hex_rgb(CONTROL_FACE)));
                self.em.leaf(ring(bb, r, 1.0, border));
            }
            Control::Range => {
                let cb = g.content_box;
                let track = Rect::new(cb.x(), cb.center().y - 2.0, cb.width(), 4.0);
                self.em.leaf(fill(
                    track,
                    CornerRadii::uniform(2.0).normalized_for(track.size),
                    Color::from_hex_rgb(CONTROL_BORDER),
                ));
                let d = finite_or(cb.height(), 0.0).clamp(4.0, 16.0);
                let thumb = Rect::new(cb.center().x - d / 2.0, cb.center().y - d / 2.0, d, d);
                self.em.leaf(fill(
                    thumb,
                    CornerRadii::uniform(d / 2.0),
                    Color::from_hex_rgb(CONTROL_ACCENT),
                ));
            }
            kind @ (Control::Checkbox { checked } | Control::Radio { checked }) => {
                let round = matches!(kind, Control::Radio { .. });
                let cb = g.content_box;
                let s = cb.width().min(cb.height()).max(0.0);
                if s <= 0.0 {
                    return;
                }
                let c = cb.center();
                let r = Rect::new(c.x - s / 2.0, c.y - s / 2.0, s, s);
                let radii = if round {
                    CornerRadii::uniform(s / 2.0)
                } else {
                    CornerRadii::uniform((s * 0.15).min(2.0))
                };
                if checked {
                    let accent = Color::from_hex_rgb(CONTROL_ACCENT);
                    if round {
                        self.em.leaf(fill(r, radii, Color::WHITE));
                        self.em.leaf(ring(r, radii, (s * 0.1).max(1.0), accent));
                        let dot = s * 0.5;
                        let d = Rect::new(c.x - dot / 2.0, c.y - dot / 2.0, dot, dot);
                        self.em
                            .leaf(fill(d, CornerRadii::uniform(dot / 2.0), accent));
                    } else {
                        self.em.leaf(fill(r, radii, accent));
                        // A check mark approximated by a short and a long bar.
                        let t = (s * 0.14).max(1.0);
                        self.em.leaf(fill(
                            Rect::new(r.x() + s * 0.22, r.y() + s * 0.48, s * 0.2, t),
                            CornerRadii::ZERO,
                            Color::WHITE,
                        ));
                        self.em.leaf(fill(
                            Rect::new(r.x() + s * 0.36, r.y() + s * 0.62 - t, s * 0.44, t),
                            CornerRadii::ZERO,
                            Color::WHITE,
                        ));
                    }
                } else {
                    self.em.leaf(fill(r, radii, Color::WHITE));
                    self.em.leaf(ring(r, radii, 1.0, border));
                }
            }
        }
    }

    /// `disc`, `circle`, `square` and disclosure markers without glyphs,
    /// drawn as shapes "sized to attractively fill a 1em by 1em square"
    /// (CSS Counter Styles 3 §6.3), centred on the x-height middle.
    pub(crate) fn paint_bullet(&mut self, b: &BoxFragment, origin: Point) {
        let style = &*b.style;
        if !Self::is_visible(style) {
            return;
        }
        let color = style.color().sanitized();
        if color.is_transparent() {
            return;
        }
        let em = finite_or(style.font.size, 16.0).clamp(0.0, 1.0e4);
        if em <= 0.0 {
            return;
        }
        let g = BoxGeom::new(b, origin);
        let cb = g.content_box;
        let baseline = b
            .baseline
            .filter(|v| v.is_finite())
            .map_or(cb.max_y() - 0.2 * em, |v| origin.y + v);
        let rtl = is_rtl(style);
        // The bullet's em square sits at the marker's start when it fits,
        // else against the end next to the list item's content.
        let x = if (cb.width() >= em) != rtl {
            cb.min_x()
        } else {
            cb.max_x() - em
        };
        let center = Point::new(x + em / 2.0, baseline - 0.3 * em);
        let d = (em * 0.35).max(1.0);
        let square = Rect::new(center.x - d / 2.0, center.y - d / 2.0, d, d);
        match &style.inherited.list_style_type {
            ListStyleType::Disc => {
                self.em
                    .leaf(fill(square, CornerRadii::uniform(d / 2.0), color));
            }
            ListStyleType::Circle => {
                self.em.leaf(ring(
                    square,
                    CornerRadii::uniform(d / 2.0),
                    (em / 16.0).max(1.0),
                    color,
                ));
            }
            ListStyleType::Square => {
                self.em.leaf(fill(square, CornerRadii::ZERO, color));
            }
            ListStyleType::DisclosureOpen | ListStyleType::DisclosureClosed => {
                self.rep.report(
                    "list-style-type: disclosure-open/closed",
                    "triangle approximated with rectangle slices",
                );
                let open = matches!(
                    style.inherited.list_style_type,
                    ListStyleType::DisclosureOpen
                );
                let s = em * 0.45;
                let h = s * 0.866;
                let n = s.round().clamp(2.0, 16.0) as u32;
                for i in 0..n {
                    let f = (i as f32 + 0.5) / n as f32;
                    let len = s * (1.0 - f);
                    let r = if open {
                        // Pointing down: wide at the top.
                        let y = center.y - h / 2.0 + i as f32 * h / n as f32;
                        Rect::new(center.x - len / 2.0, y, len, h / n as f32)
                    } else {
                        // Pointing towards the inline end.
                        let step = h / n as f32;
                        let x = if rtl {
                            center.x + h / 2.0 - (i as f32 + 1.0) * step
                        } else {
                            center.x - h / 2.0 + i as f32 * step
                        };
                        Rect::new(x, center.y - len / 2.0, step, len)
                    };
                    self.em.leaf(fill(r, CornerRadii::ZERO, color));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::matches_about_blank;

    #[test]
    fn about_blank_urls() {
        for yes in [
            "about:blank",
            "ABOUT:blank",
            "  about:blank\n",
            "about:bl\tank",
            "about:blank?x=1",
            "about:blank#top",
        ] {
            assert!(matches_about_blank(yes), "{yes:?}");
        }
        for no in [
            "about:BLANK",
            "about:srcdoc",
            "about:blankx",
            "blank",
            "https://example.com/",
            "about:",
            "",
        ] {
            assert!(!matches_about_blank(no), "{no:?}");
        }
    }
}
