//! Name adjustment tables for foreign content (WHATWG HTML §13.2.6.1
//! "adjust MathML attributes", "adjust SVG attributes", "adjust foreign
//! attributes", and §13.2.6.5's SVG tag-name table).

use ferrite_dom::{Atom, Attribute, Namespace, QualName};

use crate::tokenizer::Tag;

/// SVG element names that are not all lowercase (§13.2.6.5, "Any other start
/// tag" table). Input is the tokenizer's lowercased tag name.
pub(crate) fn adjust_svg_tag_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "altglyph" => "altGlyph",
        "altglyphdef" => "altGlyphDef",
        "altglyphitem" => "altGlyphItem",
        "animatecolor" => "animateColor",
        "animatemotion" => "animateMotion",
        "animatetransform" => "animateTransform",
        "clippath" => "clipPath",
        "feblend" => "feBlend",
        "fecolormatrix" => "feColorMatrix",
        "fecomponenttransfer" => "feComponentTransfer",
        "fecomposite" => "feComposite",
        "feconvolvematrix" => "feConvolveMatrix",
        "fediffuselighting" => "feDiffuseLighting",
        "fedisplacementmap" => "feDisplacementMap",
        "fedistantlight" => "feDistantLight",
        "fedropshadow" => "feDropShadow",
        "feflood" => "feFlood",
        "fefunca" => "feFuncA",
        "fefuncb" => "feFuncB",
        "fefuncg" => "feFuncG",
        "fefuncr" => "feFuncR",
        "fegaussianblur" => "feGaussianBlur",
        "feimage" => "feImage",
        "femerge" => "feMerge",
        "femergenode" => "feMergeNode",
        "femorphology" => "feMorphology",
        "feoffset" => "feOffset",
        "fepointlight" => "fePointLight",
        "fespecularlighting" => "feSpecularLighting",
        "fespotlight" => "feSpotLight",
        "fetile" => "feTile",
        "feturbulence" => "feTurbulence",
        "foreignobject" => "foreignObject",
        "glyphref" => "glyphRef",
        "lineargradient" => "linearGradient",
        "radialgradient" => "radialGradient",
        "textpath" => "textPath",
        _ => return None,
    })
}

/// SVG attribute names that are not all lowercase (§13.2.6.1 "adjust SVG
/// attributes").
pub(crate) fn adjust_svg_attr_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "attributename" => "attributeName",
        "attributetype" => "attributeType",
        "basefrequency" => "baseFrequency",
        "baseprofile" => "baseProfile",
        "calcmode" => "calcMode",
        "clippathunits" => "clipPathUnits",
        "diffuseconstant" => "diffuseConstant",
        "edgemode" => "edgeMode",
        "filterunits" => "filterUnits",
        "glyphref" => "glyphRef",
        "gradienttransform" => "gradientTransform",
        "gradientunits" => "gradientUnits",
        "kernelmatrix" => "kernelMatrix",
        "kernelunitlength" => "kernelUnitLength",
        "keypoints" => "keyPoints",
        "keysplines" => "keySplines",
        "keytimes" => "keyTimes",
        "lengthadjust" => "lengthAdjust",
        "limitingconeangle" => "limitingConeAngle",
        "markerheight" => "markerHeight",
        "markerunits" => "markerUnits",
        "markerwidth" => "markerWidth",
        "maskcontentunits" => "maskContentUnits",
        "maskunits" => "maskUnits",
        "numoctaves" => "numOctaves",
        "pathlength" => "pathLength",
        "patterncontentunits" => "patternContentUnits",
        "patterntransform" => "patternTransform",
        "patternunits" => "patternUnits",
        "pointsatx" => "pointsAtX",
        "pointsaty" => "pointsAtY",
        "pointsatz" => "pointsAtZ",
        "preservealpha" => "preserveAlpha",
        "preserveaspectratio" => "preserveAspectRatio",
        "primitiveunits" => "primitiveUnits",
        "refx" => "refX",
        "refy" => "refY",
        "repeatcount" => "repeatCount",
        "repeatdur" => "repeatDur",
        "requiredextensions" => "requiredExtensions",
        "requiredfeatures" => "requiredFeatures",
        "specularconstant" => "specularConstant",
        "specularexponent" => "specularExponent",
        "spreadmethod" => "spreadMethod",
        "startoffset" => "startOffset",
        "stddeviation" => "stdDeviation",
        "stitchtiles" => "stitchTiles",
        "surfacescale" => "surfaceScale",
        "systemlanguage" => "systemLanguage",
        "tablevalues" => "tableValues",
        "targetx" => "targetX",
        "targety" => "targetY",
        "textlength" => "textLength",
        "viewbox" => "viewBox",
        "viewtarget" => "viewTarget",
        "xchannelselector" => "xChannelSelector",
        "ychannelselector" => "yChannelSelector",
        "zoomandpan" => "zoomAndPan",
        _ => return None,
    })
}

/// "Adjust foreign attributes" (§13.2.6.1): returns the namespaced name for
/// the attribute, if it is one of the eleven listed.
pub(crate) fn adjust_foreign_attr_name(name: &str) -> Option<QualName> {
    let (prefix, local, ns) = match name {
        "xlink:actuate" => (Some("xlink"), "actuate", Namespace::XLink),
        "xlink:arcrole" => (Some("xlink"), "arcrole", Namespace::XLink),
        "xlink:href" => (Some("xlink"), "href", Namespace::XLink),
        "xlink:role" => (Some("xlink"), "role", Namespace::XLink),
        "xlink:show" => (Some("xlink"), "show", Namespace::XLink),
        "xlink:title" => (Some("xlink"), "title", Namespace::XLink),
        "xlink:type" => (Some("xlink"), "type", Namespace::XLink),
        "xml:lang" => (Some("xml"), "lang", Namespace::Xml),
        "xml:space" => (Some("xml"), "space", Namespace::Xml),
        "xmlns" => (None, "xmlns", Namespace::Xmlns),
        "xmlns:xlink" => (Some("xmlns"), "xlink", Namespace::Xmlns),
        _ => return None,
    };
    Some(QualName::new(prefix.map(Atom::from), ns, Atom::from(local)))
}

/// Build the element attributes for `tag` when creating an element in `ns`,
/// applying the attribute adjustments the parsing rules require for that
/// namespace: none for HTML; "adjust MathML attributes" + "adjust foreign
/// attributes" for MathML; "adjust SVG attributes" + "adjust foreign
/// attributes" for SVG (§13.2.6.4.7 "math"/"svg" start tags, §13.2.6.5 "Any
/// other start tag").
pub(crate) fn element_attributes(tag: &Tag, ns: &Namespace) -> Vec<Attribute> {
    tag.attrs
        .iter()
        .map(|a| {
            let raw = a.name.as_str();
            let name = match ns {
                Namespace::Svg => adjust_foreign_attr_name(raw).unwrap_or_else(|| {
                    match adjust_svg_attr_name(raw) {
                        Some(adjusted) => QualName::attr(Atom::from(adjusted)),
                        None => QualName::attr(a.name.clone()),
                    }
                }),
                Namespace::MathMl => adjust_foreign_attr_name(raw).unwrap_or_else(|| {
                    if raw == "definitionurl" {
                        QualName::attr(Atom::from("definitionURL"))
                    } else {
                        QualName::attr(a.name.clone())
                    }
                }),
                _ => QualName::attr(a.name.clone()),
            };
            Attribute::new(name, a.value.clone())
        })
        .collect()
}

/// Start tags that break out of foreign content (§13.2.6.5). `font` only
/// breaks out when it has a `color`, `face` or `size` attribute.
pub(crate) fn is_breakout_start_tag(tag: &Tag) -> bool {
    match tag.name.as_str() {
        "b" | "big" | "blockquote" | "body" | "br" | "center" | "code" | "dd" | "div" | "dl"
        | "dt" | "em" | "embed" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "hr" | "i"
        | "img" | "li" | "listing" | "menu" | "meta" | "nobr" | "ol" | "p" | "pre" | "ruby"
        | "s" | "small" | "span" | "strong" | "strike" | "sub" | "sup" | "table" | "tt" | "u"
        | "ul" | "var" => true,
        "font" => tag
            .attrs
            .iter()
            .any(|a| matches!(a.name.as_str(), "color" | "face" | "size")),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenizer::TagAttribute;

    fn tag(name: &str, attrs: &[(&str, &str)]) -> Tag {
        Tag {
            name: Atom::from(name),
            self_closing: false,
            attrs: attrs
                .iter()
                .map(|(n, v)| TagAttribute {
                    name: Atom::from(*n),
                    value: (*v).to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn svg_adjustments() {
        assert_eq!(adjust_svg_tag_name("foreignobject"), Some("foreignObject"));
        assert_eq!(adjust_svg_tag_name("rect"), None);
        let attrs = element_attributes(
            &tag("svg", &[("viewbox", "0 0 1 1"), ("xlink:href", "#a")]),
            &Namespace::Svg,
        );
        assert_eq!(attrs[0].name.local.as_str(), "viewBox");
        assert_eq!(attrs[0].name.ns, Namespace::None);
        assert_eq!(attrs[1].name.ns, Namespace::XLink);
        assert_eq!(attrs[1].name.local.as_str(), "href");
        assert_eq!(
            attrs[1].name.prefix.as_ref().map(Atom::as_str),
            Some("xlink")
        );
    }

    #[test]
    fn mathml_and_html_adjustments() {
        let attrs = element_attributes(
            &tag("math", &[("definitionurl", "x"), ("xmlns", "y")]),
            &Namespace::MathMl,
        );
        assert_eq!(attrs[0].name.local.as_str(), "definitionURL");
        assert_eq!(attrs[1].name.ns, Namespace::Xmlns);
        // HTML elements get no adjustment at all.
        let attrs = element_attributes(&tag("div", &[("xlink:href", "x")]), &Namespace::Html);
        assert_eq!(attrs[0].name.ns, Namespace::None);
        assert_eq!(attrs[0].name.local.as_str(), "xlink:href");
    }

    #[test]
    fn breakout() {
        assert!(is_breakout_start_tag(&tag("p", &[])));
        assert!(!is_breakout_start_tag(&tag("font", &[])));
        assert!(is_breakout_start_tag(&tag("font", &[("color", "red")])));
        assert!(!is_breakout_start_tag(&tag("rect", &[])));
    }
}
