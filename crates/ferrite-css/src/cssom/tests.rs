//! Tests of the declaration block, serialization and resolved values.

use std::sync::Arc;

use ferrite_gfx::Color;

use super::*;
use crate::computed::ComputedStyle;
use crate::properties::longhands::ALL;
use crate::values::*;

fn cx() -> ParserContext {
    ParserContext::default()
}

fn block(css: &str) -> StyleDeclaration {
    StyleDeclaration::parse(css, &cx())
}

fn value(css: &str, property: &str) -> String {
    block(css).property_value(property)
}

/// One value per family of longhands, covering every longhand.
const FAMILIES: &[(&[&str], &[&str])] = &[
    (
        &[
            "color",
            "text-decoration-color",
            "border-top-color",
            "border-right-color",
            "border-bottom-color",
            "border-left-color",
            "background-color",
            "outline-color",
            "border-block-start-color",
            "border-block-end-color",
            "border-inline-start-color",
            "border-inline-end-color",
            "caret-color",
            "accent-color",
            "-webkit-text-fill-color",
            "-webkit-text-stroke-color",
            "text-emphasis-color",
            "column-rule-color",
            "-webkit-tap-highlight-color",
        ],
        &[
            "red",
            "#00f",
            "#ff000080",
            "rgb(1, 2, 3)",
            "rgba(10, 20, 30, 0.5)",
            "currentcolor",
            "transparent",
            "hsl(120, 100%, 25%)",
            "ButtonFace",
            "light-dark(white, black)",
            "color-mix(in srgb, red 30%, blue)",
            "color-mix(in oklch longer hue, currentcolor, blue)",
        ],
    ),
    (
        &["font-family"],
        &[
            "serif",
            "Arial, sans-serif",
            "\"Times New Roman\", serif",
            "Helvetica Neue, monospace",
            "\"serif\"",
            "'a,b', fantasy",
        ],
    ),
    (
        &["font-size"],
        &[
            "medium",
            "xx-small",
            "larger",
            "12px",
            "1.5em",
            "50%",
            "calc(1em + 2px)",
        ],
    ),
    (
        &["font-weight"],
        &["normal", "bold", "bolder", "lighter", "100", "850.5"],
    ),
    (&["font-style"], &["normal", "italic", "oblique"]),
    (
        &["font-stretch"],
        &["normal", "condensed", "ultra-expanded", "80%"],
    ),
    (&["font-variant-caps"], &["normal", "small-caps"]),
    (
        &["font-variant-ligatures"],
        &["normal", "none", "no-common-ligatures contextual"],
    ),
    (
        &["font-variant-numeric"],
        &["normal", "oldstyle-nums tabular-nums"],
    ),
    (
        &["font-variant-east-asian"],
        &["normal", "jis78 full-width"],
    ),
    (&["font-variant-position"], &["normal", "sub"]),
    (
        &["font-variant-alternates"],
        &["normal", "historical-forms"],
    ),
    (&["font-variant-emoji"], &["normal", "emoji"]),
    (
        &["font-feature-settings", "font-variation-settings"],
        &["normal", "\"liga\" 0", "\"wght\" 300, \"wdth\" 80"],
    ),
    (&["font-kerning"], &["auto", "none"]),
    (
        &[
            "font-optical-sizing",
            "font-synthesis-weight",
            "font-synthesis-style",
            "font-synthesis-small-caps",
            "font-synthesis-position",
        ],
        &["auto", "none"],
    ),
    (&["font-size-adjust"], &["none", "0.5"]),
    (&["font-language-override"], &["normal", "\"TRK\""]),
    (&["font-palette"], &["normal", "light", "--custom"]),
    (&["line-height"], &["normal", "1.5", "20px", "120%"]),
    (
        &["white-space-collapse"],
        &["collapse", "preserve", "preserve-breaks", "break-spaces"],
    ),
    (&["text-wrap-mode"], &["wrap", "nowrap"]),
    (&["text-wrap-style"], &["auto", "balance", "pretty"]),
    (
        &["text-align", "text-align-last"],
        &["start", "end", "left", "center", "justify", "match-parent"],
    ),
    (&["text-justify"], &["auto", "inter-word"]),
    (
        &[
            "text-indent",
            "letter-spacing",
            "word-spacing",
            "text-underline-offset",
            "text-decoration-thickness",
            "outline-offset",
            "overflow-clip-margin",
            "-webkit-text-stroke-width",
        ],
        &["0", "10px", "-2px", "2em", "5%", "calc(10px + 1em)"],
    ),
    (
        &["text-transform"],
        &["none", "capitalize", "uppercase", "lowercase", "full-width"],
    ),
    (&["tab-size"], &["8", "4", "20px"]),
    (&["direction"], &["ltr", "rtl"]),
    (
        &["writing-mode"],
        &["horizontal-tb", "vertical-rl", "vertical-lr"],
    ),
    (&["text-orientation"], &["mixed", "upright"]),
    (
        &["word-break"],
        &["normal", "break-all", "keep-all", "break-word"],
    ),
    (&["overflow-wrap"], &["normal", "break-word", "anywhere"]),
    (&["line-break"], &["auto", "strict"]),
    (&["hyphens"], &["none", "manual", "auto"]),
    (&["hyphenate-character"], &["auto", "\"-\""]),
    (
        &["text-shadow"],
        &[
            "none",
            "1px 2px",
            "red 1px 2px 3px",
            "1px 2px 3px blue, 4px 5px rgb(0, 0, 0)",
        ],
    ),
    (
        &["box-shadow"],
        &[
            "none",
            "1px 2px 3px 4px red",
            "inset 0 0 5px black",
            "1px 1px, 2px 2px 2px 2px blue inset",
        ],
    ),
    (&["visibility"], &["visible", "hidden", "collapse"]),
    (
        &["cursor"],
        &[
            "auto",
            "pointer",
            "not-allowed",
            "zoom-in",
            "url(a.png), pointer",
        ],
    ),
    (&["pointer-events"], &["auto", "none"]),
    (
        &["list-style-type"],
        &["disc", "none", "decimal", "\"-\"", "upper-roman", "myStyle"],
    ),
    (&["list-style-position"], &["outside", "inside"]),
    (
        &["list-style-image", "border-image-source"],
        &["none", "url(a.png)", "linear-gradient(red, blue)"],
    ),
    (
        &["quotes"],
        &[
            "auto",
            "none",
            "\"\u{ab}\" \"\u{bb}\"",
            "\"<\" \">\" \"'\" \"'\"",
        ],
    ),
    (&["border-collapse"], &["separate", "collapse"]),
    (&["border-spacing"], &["0", "2px", "2px 4px"]),
    (&["caption-side"], &["top", "bottom"]),
    (&["empty-cells"], &["show", "hide"]),
    (&["image-rendering"], &["auto", "pixelated", "crisp-edges"]),
    (
        &["image-orientation"],
        &["from-image", "none", "90deg flip"],
    ),
    (
        &["color-scheme"],
        &["normal", "light dark", "only dark", "dark"],
    ),
    (
        &["text-underline-position"],
        &["auto", "under", "from-font right", "left"],
    ),
    (&["text-decoration-skip-ink"], &["auto", "none", "all"]),
    (
        &["text-emphasis-style"],
        &["none", "filled circle", "\"x\"", "open sesame"],
    ),
    (&["text-emphasis-position"], &["over right", "under left"]),
    (&["text-rendering"], &["auto", "optimizeLegibility"]),
    (&["-webkit-font-smoothing"], &["auto", "antialiased"]),
    (&["text-size-adjust"], &["auto", "none", "120%"]),
    (&["print-color-adjust"], &["economy", "exact"]),
    (&["forced-color-adjust"], &["auto", "none"]),
    (&["orphans", "widows"], &["2", "4"]),
    (&["paint-order"], &["normal", "stroke fill", "markers"]),
    (&["scrollbar-color"], &["auto", "red blue"]),
    (&["ruby-position"], &["alternate", "over"]),
    (&["hanging-punctuation"], &["none", "first allow-end last"]),
    (
        &["display"],
        &[
            "none",
            "block",
            "inline",
            "inline-block",
            "flex",
            "inline-flex",
            "grid",
            "inline-grid",
            "table",
            "table-cell",
            "list-item",
            "contents",
            "flow-root",
            "ruby",
            "block flex",
            "inline list-item",
            "block flow list-item",
            "run-in",
        ],
    ),
    (
        &["position"],
        &["static", "relative", "absolute", "fixed", "sticky"],
    ),
    (
        &["float", "clear"],
        &["none", "left", "right", "inline-start"],
    ),
    (
        &[
            "top",
            "right",
            "bottom",
            "left",
            "inset-block-start",
            "inset-block-end",
            "inset-inline-start",
            "inset-inline-end",
            "margin-top",
            "margin-right",
            "margin-bottom",
            "margin-left",
            "margin-block-start",
            "margin-block-end",
            "margin-inline-start",
            "margin-inline-end",
        ],
        &[
            "auto",
            "0",
            "10px",
            "-5px",
            "50%",
            "calc(100% - 10px)",
            "min(1px, 2em)",
        ],
    ),
    (
        &[
            "padding-top",
            "padding-right",
            "padding-bottom",
            "padding-left",
            "padding-block-start",
            "padding-block-end",
            "padding-inline-start",
            "padding-inline-end",
            "row-gap",
            "column-gap",
        ],
        &["0", "10px", "5%", "calc(1px + 2%)"],
    ),
    (&["z-index"], &["auto", "0", "-3", "100"]),
    (
        &[
            "width",
            "height",
            "min-width",
            "min-height",
            "inline-size",
            "block-size",
            "min-inline-size",
            "min-block-size",
            "flex-basis",
        ],
        &[
            "auto",
            "10px",
            "50%",
            "min-content",
            "max-content",
            "fit-content",
            "fit-content(20px)",
            "calc(100% - 2em)",
            "clamp(1px, 50%, 3em)",
        ],
    ),
    (
        &[
            "max-width",
            "max-height",
            "max-inline-size",
            "max-block-size",
        ],
        &["none", "10px", "50%", "min-content", "fit-content(10%)"],
    ),
    (&["box-sizing"], &["content-box", "border-box"]),
    (&["aspect-ratio"], &["auto", "16 / 9", "2", "auto 4 / 3"]),
    (
        &[
            "overflow-x",
            "overflow-y",
            "overflow-inline",
            "overflow-block",
        ],
        &["visible", "hidden", "clip", "scroll", "auto"],
    ),
    (
        &["vertical-align"],
        &[
            "baseline", "sub", "super", "text-top", "middle", "top", "10px", "-20%",
        ],
    ),
    (&["opacity"], &["0", "0.5", "1", "50%"]),
    (
        &["transform"],
        &[
            "none",
            "translate(10px, 20px)",
            "translateX(5px)",
            "rotate(45deg)",
            "scale(2)",
            "scale(1.5, 0.5)",
            "skew(10deg, 20deg)",
            "matrix(1, 0, 0, 1, 10, 20)",
            "translate(1px, 50%) rotate(0.5turn) scale(2)",
            "perspective(100px)",
            "translate3d(1px, 2px, 3px)",
            "rotate3d(1, 1, 0, 30deg)",
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 5, 6, 7, 1)",
            "rotateX(10deg)",
        ],
    ),
    (
        &["transform-origin", "perspective-origin", "object-position"],
        &[
            "50% 50%",
            "left top",
            "10px 20%",
            "right",
            "bottom 10px right 5px",
            "center",
        ],
    ),
    (
        &["translate"],
        &["none", "10px", "10px 20px", "10% 5px 3px"],
    ),
    (&["rotate"], &["none", "45deg", "1 0 0 30deg", "0.25turn"]),
    (&["scale"], &["none", "2", "2 3", "1 2 3", "50%"]),
    (&["transform-box"], &["view-box", "border-box"]),
    (&["transform-style"], &["flat", "preserve-3d"]),
    (&["perspective"], &["none", "100px"]),
    (&["backface-visibility"], &["visible", "hidden"]),
    (
        &["mix-blend-mode", "background-blend-mode"],
        &["normal", "multiply", "color-dodge", "luminosity"],
    ),
    (&["isolation"], &["auto", "isolate"]),
    (
        &["filter", "backdrop-filter"],
        &[
            "none",
            "blur(2px)",
            "brightness(1.5) contrast(50%)",
            "drop-shadow(1px 2px 3px red)",
            "hue-rotate(90deg)",
            "grayscale(1) sepia(0.5) invert(20%)",
            "saturate(2) opacity(0.5)",
            "url(#f)",
        ],
    ),
    (
        &["object-fit"],
        &["fill", "contain", "cover", "none", "scale-down"],
    ),
    (&["user-select"], &["auto", "text", "none", "all"]),
    (
        &["contain"],
        &[
            "none",
            "paint",
            "layout",
            "layout paint",
            "strict",
            "content",
        ],
    ),
    (&["content-visibility"], &["visible", "auto", "hidden"]),
    (
        &["contain-intrinsic-width", "contain-intrinsic-height"],
        &["none", "100px", "auto 100px", "auto none"],
    ),
    (&["container-type"], &["normal", "size", "inline-size"]),
    (&["container-name"], &["none", "Sidebar main"]),
    (
        &["clip"],
        &[
            "auto",
            "rect(1px, 2px, 3px, 4px)",
            "rect(auto, 10px, auto, 0)",
        ],
    ),
    (
        &["clip-path"],
        &[
            "none",
            "url(#c)",
            "circle(50%)",
            "circle(10px at 10% 20%)",
            "ellipse(closest-side farthest-side at left top)",
            "inset(10px 20px 30px 40px)",
            "inset(5px round 10px 20px / 30px)",
            "polygon(0 0, 100% 0, 50% 100%)",
            "polygon(evenodd, 0 0, 10px 10px, 0 10px)",
            "margin-box",
            "circle(40%) fill-box",
            "path(\"M 0 0 L 10 10 L 0 10 Z\")",
            "path(evenodd, \"M0 0H10V10Z\")",
        ],
    ),
    (
        &["mask-image", "background-image"],
        &[
            "none",
            "url(a.png)",
            "url(a.png), none",
            "linear-gradient(to right, red 10%, blue)",
            "linear-gradient(45deg, red, 30%, blue)",
            "repeating-linear-gradient(red 0, blue 10px)",
            "radial-gradient(circle at 10px 20px, red, blue)",
            "radial-gradient(ellipse closest-side, red, blue)",
            "radial-gradient(10px 20px at left, red, blue)",
            "conic-gradient(from 90deg at 25% 75%, red, blue 50%, green)",
            "linear-gradient(to bottom, red, blue)",
            "linear-gradient(to top left, red, blue)",
            "image-set(url(a.png) 1x, url(b.png) 2x)",
            "linear-gradient(red, rgba(0,0,0,0.5) 50%, blue)",
        ],
    ),
    (&["mask-mode"], &["match-source", "alpha, luminance"]),
    (
        &["mask-repeat"],
        &["repeat", "no-repeat", "repeat-x", "space round"],
    ),
    (
        &["mask-position"],
        &["0% 0%", "center", "left 10px top 20px"],
    ),
    (
        &["mask-clip", "mask-origin"],
        &["border-box", "padding-box", "content-box"],
    ),
    (
        &["mask-size", "background-size"],
        &[
            "auto",
            "cover",
            "contain",
            "10px",
            "10px 20px",
            "50% auto",
            "auto auto",
        ],
    ),
    (&["mask-composite"], &["add", "subtract, intersect"]),
    (&["mask-type", "mask-border-mode"], &["luminance", "alpha"]),
    (&["mask-border-source"], &["none", "url(a.png)"]),
    (
        &["mask-border-slice", "border-image-slice"],
        &["100%", "10", "10 20% 30", "5 fill", "fill 10"],
    ),
    (
        &["mask-border-width", "border-image-width"],
        &["1", "10px", "auto", "1 2px auto 20%"],
    ),
    (
        &["mask-border-outset", "border-image-outset"],
        &["0", "1", "10px 2", "1 2 3 4px"],
    ),
    (
        &["mask-border-repeat", "border-image-repeat"],
        &["stretch", "repeat", "round space", "space"],
    ),
    (&["will-change"], &["auto", "transform", "opacity, left"]),
    (&["resize"], &["none", "both", "horizontal", "vertical"]),
    (&["appearance"], &["auto", "none", "textfield", "base"]),
    (
        &["touch-action"],
        &["auto", "none", "manipulation", "pan-x pan-y", "pinch-zoom"],
    ),
    (&["scroll-behavior"], &["auto", "smooth"]),
    (
        &["overscroll-behavior-x", "overscroll-behavior-y"],
        &["auto", "contain", "none"],
    ),
    (
        &["scroll-snap-type"],
        &["none", "x mandatory", "both proximity", "y"],
    ),
    (&["scroll-snap-align"], &["none", "start", "center end"]),
    (&["scroll-snap-stop"], &["normal", "always"]),
    (
        &[
            "scroll-margin-top",
            "scroll-margin-right",
            "scroll-margin-bottom",
            "scroll-margin-left",
        ],
        &["0", "10px", "-5px"],
    ),
    (
        &[
            "scroll-padding-top",
            "scroll-padding-right",
            "scroll-padding-bottom",
            "scroll-padding-left",
        ],
        &["auto", "10px", "5%"],
    ),
    (
        &["scrollbar-gutter"],
        &["auto", "stable", "stable both-edges"],
    ),
    (&["scrollbar-width"], &["auto", "thin", "none"]),
    (&["overflow-anchor"], &["auto", "none"]),
    (&["zoom"], &["1", "normal", "150%", "0.5"]),
    (&["box-decoration-break"], &["slice", "clone"]),
    (
        &["break-before", "break-after"],
        &["auto", "avoid", "always", "page", "avoid-column"],
    ),
    (&["break-inside"], &["auto", "avoid", "avoid-page"]),
    (&["column-count"], &["auto", "3"]),
    (&["column-width"], &["auto", "100px"]),
    (
        &[
            "column-rule-width",
            "outline-width",
            "border-top-width",
            "border-right-width",
            "border-bottom-width",
            "border-left-width",
            "border-block-start-width",
            "border-block-end-width",
            "border-inline-start-width",
            "border-inline-end-width",
        ],
        &["thin", "medium", "thick", "0", "2px", "calc(1px + 1em)"],
    ),
    (
        &[
            "column-rule-style",
            "border-top-style",
            "border-right-style",
            "border-bottom-style",
            "border-left-style",
            "border-block-start-style",
            "border-block-end-style",
            "border-inline-start-style",
            "border-inline-end-style",
        ],
        &[
            "none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset",
            "outset",
        ],
    ),
    (&["column-span"], &["none", "all"]),
    (&["column-fill"], &["auto", "balance"]),
    (&["-webkit-line-clamp"], &["none", "3"]),
    (&["-webkit-box-direction"], &["normal", "reverse"]),
    (
        &["white-space-trim"],
        &["none", "discard-before discard-after"],
    ),
    (&["field-sizing"], &["fixed", "content"]),
    (&["table-layout"], &["auto", "fixed"]),
    (
        &["content"],
        &[
            "normal",
            "none",
            "\"x\"",
            "\"a\" counter(c) \" \" counters(c, \".\", upper-roman)",
            "open-quote attr(title) close-quote",
            "url(a.png) \"x\"",
            "counter(n, decimal-leading-zero)",
            "no-open-quote no-close-quote",
            "\"a\\\"b\"",
            "\"line\\a break\"",
        ],
    ),
    (
        &["counter-reset", "counter-increment", "counter-set"],
        &["none", "a", "a 5 b", "c -2"],
    ),
    (
        &["outline-style"],
        &["none", "auto", "solid", "dotted", "double"],
    ),
    (
        &[
            "border-top-left-radius",
            "border-top-right-radius",
            "border-bottom-right-radius",
            "border-bottom-left-radius",
            "border-start-start-radius",
            "border-start-end-radius",
            "border-end-start-radius",
            "border-end-end-radius",
        ],
        &[
            "0",
            "10px",
            "10px 20px",
            "50%",
            "10% 20px",
            "calc(1px + 5%) 3px",
        ],
    ),
    (&["border-image-source-x"], &[]),
    (
        &["background-position-x", "background-position-y"],
        &[
            "0%",
            "left",
            "10px",
            "50%",
            "right",
            "calc(100% - 10px)",
            "0%, 10px, 50%",
        ],
    ),
    (
        &["background-repeat"],
        &[
            "repeat",
            "no-repeat",
            "repeat-x",
            "repeat-y",
            "space round",
            "repeat no-repeat, round",
        ],
    ),
    (
        &["background-attachment"],
        &["scroll", "fixed", "local", "scroll, fixed"],
    ),
    (
        &["background-origin", "background-clip"],
        &[
            "border-box",
            "padding-box",
            "content-box",
            "padding-box, content-box",
        ],
    ),
    (
        &["text-decoration-line"],
        &[
            "none",
            "underline",
            "overline underline",
            "line-through",
            "underline overline line-through",
        ],
    ),
    (
        &["text-decoration-style"],
        &["solid", "double", "dotted", "dashed", "wavy"],
    ),
    (
        &["unicode-bidi"],
        &[
            "normal",
            "embed",
            "isolate",
            "bidi-override",
            "isolate-override",
            "plaintext",
        ],
    ),
    (&["text-overflow"], &["clip", "ellipsis"]),
    (
        &["flex-direction"],
        &["row", "row-reverse", "column", "column-reverse"],
    ),
    (&["flex-wrap"], &["nowrap", "wrap", "wrap-reverse"]),
    (&["flex-grow", "flex-shrink"], &["0", "1", "2.5"]),
    (&["order"], &["0", "-1", "5"]),
    (
        &[
            "justify-content",
            "align-content",
            "align-items",
            "align-self",
            "justify-items",
            "justify-self",
        ],
        &[
            "normal",
            "stretch",
            "center",
            "start",
            "end",
            "flex-start",
            "space-between",
            "space-around",
            "space-evenly",
            "safe center",
            "baseline",
            "self-start",
            "left",
        ],
    ),
    (
        &["grid-template-rows", "grid-template-columns"],
        &[
            "none",
            "100px 1fr",
            "[a] 1fr [b c] 2fr [d]",
            "repeat(3, 1fr)",
            "repeat(auto-fill, minmax(100px, 1fr))",
            "minmax(auto, 10%) fit-content(20px) min-content max-content",
            "repeat(2, [x] 10px 20px) auto",
            "subgrid",
            "subgrid [a] [b c]",
            "repeat(auto-fit, 50px)",
            "calc(10px + 5%) 1.5fr",
        ],
    ),
    (
        &["grid-template-areas"],
        &["none", "\"a b\" \"c d\"", "\"a . b\"", "\"header\""],
    ),
    (
        &["grid-auto-rows", "grid-auto-columns"],
        &[
            "auto",
            "100px",
            "1fr 2fr",
            "minmax(10px, auto)",
            "min-content",
        ],
    ),
    (
        &["grid-auto-flow"],
        &["row", "column", "row dense", "dense column", "dense"],
    ),
    (
        &[
            "grid-row-start",
            "grid-row-end",
            "grid-column-start",
            "grid-column-end",
        ],
        &[
            "auto",
            "3",
            "-1",
            "span 2",
            "name",
            "2 name",
            "span name",
            "span 3 name",
        ],
    ),
    (
        &["transition-property"],
        &["all", "none", "opacity, transform", "Foo-Bar"],
    ),
    (
        &[
            "transition-duration",
            "transition-delay",
            "animation-duration",
            "animation-delay",
        ],
        &["0s", "1s", "200ms", "1s, 2s", ".5s"],
    ),
    (
        &["transition-timing-function", "animation-timing-function"],
        &[
            "ease",
            "linear",
            "ease-in-out",
            "cubic-bezier(0.1, 0.7, 1, 0.1)",
            "steps(4, jump-end)",
            "step-start",
            "ease, linear",
        ],
    ),
    (&["transition-behavior"], &["normal", "allow-discrete"]),
    (&["animation-name"], &["none", "fade", "SlideIn, Fade"]),
    (
        &["animation-iteration-count"],
        &["1", "infinite", "2.5", "1, infinite"],
    ),
    (
        &["animation-direction"],
        &["normal", "reverse", "alternate", "alternate-reverse"],
    ),
    (
        &["animation-fill-mode"],
        &["none", "forwards", "backwards", "both"],
    ),
    (&["animation-play-state"], &["running", "paused"]),
];

/// Every longhand of the table appears in [`FAMILIES`].
#[test]
fn families_cover_every_longhand() {
    let mut covered: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (names, _) in FAMILIES {
        covered.extend(names.iter().copied());
    }
    let missing: Vec<&str> = ALL
        .iter()
        .map(|l| l.name())
        .filter(|n| !covered.contains(n))
        .collect();
    assert!(missing.is_empty(), "longhands without samples: {missing:?}");
}

fn entry_of<'a>(d: &'a StyleDeclaration, name: &str) -> Option<&'a Entry> {
    let l = crate::properties::LonghandId::from_name(name)?;
    d.get(&Name::Longhand(L::from_index(l.0)?))
}

/// For every longhand the parser accepts, parse(serialize(parse(v))) equals
/// parse(v) (same specified value, or same normalised tokens), and every
/// accepted value is stored typed or as tokens, never opaque.
#[test]
fn round_trip_every_longhand() {
    let mut failures = Vec::new();
    let mut typed = 0;
    let mut token = 0;
    for (names, values) in FAMILIES {
        for name in *names {
            for v in *values {
                let d = block(&format!("{name}: {v}"));
                let Some(e) = entry_of(&d, name) else {
                    // The sample is not valid for this property; the
                    // families are shared by properties with different
                    // grammars, so only the valid ones are checked.
                    continue;
                };
                let text = e.text.to_string();
                let again = block(&format!("{name}: {text}"));
                let Some(e2) = entry_of(&again, name) else {
                    failures.push(format!("{name}: {v} -> {text:?} does not re-parse"));
                    continue;
                };
                let same = match (&e.stored, &e2.stored) {
                    (Stored::Typed(a), Stored::Typed(b)) => {
                        typed += 1;
                        // Colors are stored as f32 sRGB, so a color that
                        // was not exactly an 8-bit channel value moves to
                        // one on the first round; the text is then stable.
                        a.value == b.value || e.text == e2.text
                    }
                    (Stored::Tokens, Stored::Tokens) => {
                        token += 1;
                        e.text == e2.text
                    }
                    _ => false,
                };
                if !same {
                    failures.push(format!(
                        "{name}: {v} -> {text:?} -> {:?} (stored differently)",
                        e2.text
                    ));
                }
                if matches!(e.stored, Stored::Opaque | Stored::Pending) {
                    failures.push(format!("{name}: {v} stored opaque"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(typed > 500 && token > 100, "typed {typed}, token {token}");
}

/// Each longhand accepts at least one sample (so the families above are
/// not silently skipped).
#[test]
fn every_longhand_accepts_a_sample() {
    let mut bad = Vec::new();
    for l in ALL {
        let name = l.name();
        let ok = FAMILIES
            .iter()
            .filter(|(n, _)| n.contains(&name))
            .flat_map(|(_, v)| v.iter())
            .any(|v| entry_of(&block(&format!("{name}: {v}")), name).is_some());
        if !ok {
            bad.push(name);
        }
    }
    assert!(bad.is_empty(), "no accepted sample for {bad:?}");
}

/// Every longhand has an initial value that parses and serializes to
/// itself (the token path keeps its text).
#[test]
fn initial_values_are_canonical() {
    let mut bad = Vec::new();
    for l in ALL {
        let text = initial::initial_text(*l);
        let d = block(&format!("{}: {text}", l.name()));
        match entry_of(&d, l.name()) {
            Some(e) if &*e.text == text => {}
            Some(e) => bad.push(format!("{}: {text:?} serializes as {:?}", l.name(), e.text)),
            None => bad.push(format!("{}: {text:?} does not parse", l.name())),
        }
        if INITIALS.get(*l as usize).and_then(Option::as_ref).is_none() {
            bad.push(format!("{}: no stored initial value", l.name()));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn numbers_are_canonical() {
    let n = |v: f64| {
        let mut s = String::new();
        specified::push_number(&mut s, v);
        s
    };
    assert_eq!(n(1.0), "1");
    assert_eq!(n(-0.0), "0");
    assert_eq!(n(0.1 + 0.2), "0.3");
    assert_eq!(n(1.5), "1.5");
    assert_eq!(n(1e-9), "0");
    assert_eq!(n(-1e-9), "0");
    assert_eq!(n(123456.7890123), "123456.789012");
    assert_eq!(n(1e10), "10000000000");
    assert_eq!(n(f64::NAN), "0");
    assert_eq!(value("width: 100.0px", "width"), "100px");
    assert_eq!(value("width: +.5em", "width"), "0.5em");
    assert_eq!(value("opacity: 0.0000001", "opacity"), "0");
}

#[test]
fn colors_serialize_as_rgb() {
    assert_eq!(value("color: red", "color"), "red");
    assert_eq!(value("color: #00f", "color"), "rgb(0, 0, 255)");
    assert_eq!(
        value("color: RGB(1 2 3 / 50%)", "color"),
        "rgba(1, 2, 3, 0.5)"
    );
    assert_eq!(value("color: transparent", "color"), "transparent");
    assert_eq!(value("color: CurrentColor", "color"), "currentcolor");
    assert_eq!(value("color: ButtonFace", "color"), "buttonface");
    assert_eq!(
        value("color: light-dark(red, blue)", "color"),
        "light-dark(red, blue)"
    );
    assert!(
        value("color: color-mix(in srgb, currentcolor 25%, blue)", "color")
            .starts_with("color-mix(in srgb, currentcolor 25%, blue 75%)")
    );
    assert_eq!(value("color: color(srgb 1 0 0)", "color"), "rgb(255, 0, 0)");
    // Wide-gamut colors are stored mapped into sRGB.
    assert!(value("color: color(display-p3 1 0 0)", "color").starts_with("rgb("));
}

#[test]
fn lengths_and_calc() {
    assert_eq!(value("width: 1in", "width"), "96px");
    assert_eq!(value("width: calc(10px + 5px)", "width"), "15px");
    assert_eq!(
        value("width: calc(100% - 10px)", "width"),
        "calc(100% - 10px)"
    );
    assert_eq!(
        value("width: calc(1em + 100%)", "width"),
        "calc(1em + 100%)"
    );
    assert_eq!(
        value("width: calc(50% * 2 + 1px)", "width"),
        "calc(50% * 2 + 1px)"
    );
    assert_eq!(value("width: min(10%, 5em)", "width"), "min(10%, 5em)");
    assert_eq!(
        value("width: calc(1em - (10% + 2px))", "width"),
        "calc(1em - (10% + 2px))"
    );
    assert_eq!(value("width: calc(10% / 2)", "width"), "calc(10% / 2)");
    assert_eq!(
        value("width: clamp(1px, 5%, 2em)", "width"),
        "clamp(1px, 5%, 2em)"
    );
    assert_eq!(
        value("width: -webkit-calc(1% + 1px)", "width"),
        "calc(1% + 1px)"
    );
    for v in [
        "calc(1em - (10% + 2px))",
        "calc(10% / 2 + 3em * 2)",
        "max(1px, 50% - 3em)",
        "round(up, 50%, 10px)",
        "calc(1em + abs(5% - 1px))",
    ] {
        let t = value(&format!("width: {v}"), "width");
        assert!(!t.is_empty(), "{v}");
        assert_eq!(value(&format!("width: {t}"), "width"), t, "{v}");
    }
}

#[test]
fn strings_and_urls_are_escaped() {
    assert_eq!(value("content: 'a\"b'", "content"), "\"a\\\"b\"");
    assert_eq!(value("content: \"a\\a b\"", "content"), "\"a\\a b\"");
    assert_eq!(
        value("background-image: url(  a.png )", "background-image"),
        "url(\"a.png\")"
    );
    assert_eq!(
        value("font-family: \"a\\\\b\"", "font-family"),
        "\"a\\\\b\""
    );
    // Names that would read as keywords stay quoted.
    assert_eq!(value("font-family: \"serif\"", "font-family"), "\"serif\"");
    assert_eq!(
        value("font-family: Times  New   Roman", "font-family"),
        "Times New Roman"
    );
}

#[test]
fn keywords_are_lowercase() {
    assert_eq!(value("DISPLAY: BLOCK", "display"), "block");
    assert_eq!(value("text-align: CENTER", "text-align"), "center");
    assert_eq!(
        value(
            "transition-timing-function: EASE-IN",
            "transition-timing-function"
        ),
        "ease-in"
    );
    assert_eq!(
        value("transition-property: Foo-Bar", "transition-property"),
        "Foo-Bar"
    );
    assert_eq!(
        value("display: inline flow-root", "display"),
        "inline-block"
    );
    assert_eq!(value("display: block flex", "display"), "flex");
}

#[test]
fn token_path_normalises() {
    assert_eq!(
        value(
            "transition-timing-function:  CUBIC-BEZIER(0.1,0.7 ,1,  0.1)  ,  LINEAR",
            "transition-timing-function"
        ),
        "cubic-bezier(0.1, 0.7, 1, 0.1), linear"
    );
    assert_eq!(
        value("will-change: Transform ,Opacity", "will-change"),
        "Transform, Opacity"
    );
    assert_eq!(
        value(
            "font-feature-settings: \"liga\"   0",
            "font-feature-settings"
        ),
        "\"liga\" 0"
    );
    assert_eq!(value("column-count: 3", "column-count"), "3");
    assert_eq!(
        value("transition-delay: 1S, 200MS", "transition-delay"),
        "1s, 200ms"
    );
}

#[test]
fn var_values_keep_their_tokens() {
    let d = block("color: var(--c);  width: calc( var(--w)  + 1px ) ; margin: var(--m) 0");
    assert_eq!(d.property_value("color"), "var(--c)");
    assert_eq!(d.property_value("width"), "calc( var(--w) + 1px )");
    // Longhands of a shorthand with var() are pending-substitution values.
    assert_eq!(d.property_value("margin-top"), "");
    assert_eq!(d.property_value("margin"), "var(--m) 0");
    assert_eq!(d.len(), 6);
    assert!(
        d.css_text().contains("margin: var(--m) 0;"),
        "{}",
        d.css_text()
    );
    assert!(!d.css_text().contains("margin-top"));
}

#[test]
fn custom_properties() {
    // A custom property keeps the author's text, trimmed (CSS Variables 1 §2).
    let mut d = block("--A:  1px   2px ; --b: {a: b}; --empty:;");
    assert_eq!(d.property_value("--A"), "1px   2px");
    assert_eq!(d.property_value("--a"), "");
    assert_eq!(d.property_value("--b"), "{a: b}");
    assert_eq!(d.property_value("--empty"), "");
    assert_eq!(d.len(), 3);
    assert!(d.set_property("--x", "Foo  Bar", false, &cx()));
    assert_eq!(d.property_value("--x"), "Foo  Bar");
    assert!(
        !d.set_property("--x", "Foo  Bar", false, &cx()),
        "unchanged"
    );
    assert!(
        !d.set_property("--y", "a; b", false, &cx()),
        "semicolon is invalid"
    );
    assert!(!d.set_property("--y", "1 !important", false, &cx()));
    assert!(d.remove_property("--x"));
    assert!(!d.remove_property("--x"));
    assert_eq!(d.css_text(), "--A: 1px   2px; --b: {a: b}; --empty: ;");
}

#[test]
fn cssom_core_12_custom_property_values_keep_the_authors_text() {
    assert_eq!(value("--j: '{\"a\":1}'", "--j"), "'{\"a\":1}'");
    assert_eq!(value("--bp: 'md'", "--bp"), "'md'");
    assert_eq!(value("--n: 1.50", "--n"), "1.50");
    assert_eq!(value("--n: 1e3", "--n"), "1e3");
    assert_eq!(value("--a: a  b", "--a"), "a  b");
    assert_eq!(value("--c: a /* c */ b", "--c"), "a /* c */ b");
    assert_eq!(value("--i:   x y  !important ", "--i"), "x y");
    assert_eq!(
        block("--i: x !important").property_priority("--i"),
        "important"
    );
    assert_eq!(value("--u: url(a.png)", "--u"), "url(a.png)");
    assert_eq!(value("--s:\n\t{ a : b }\n", "--s"), "{ a : b }");
    let mut d = StyleDeclaration::default();
    assert!(d.set_property("--bp", "'md'", false, &cx()));
    assert_eq!(d.property_value("--bp"), "'md'");
    assert!(d.set_property("--sp", "  1.50  ", false, &cx()));
    assert_eq!(d.property_value("--sp"), "1.50");
    assert_eq!(d.css_text(), "--bp: 'md'; --sp: 1.50;");
}

#[test]
fn cssom_core_12_text_that_needs_the_end_of_input_is_closed() {
    // Written verbatim these would swallow the declarations after them.
    for css in [
        "--x: \"abc",
        "--x: (a",
        "--x: url(a",
        "--x: a\\",
        "--x: a /* c",
        "--x: {a: b",
        "--x: f(1, 2",
    ] {
        let mut d = block(css);
        assert_eq!(d.len(), 1, "{css}");
        d.set_property("color", "red", false, &cx());
        let text = d.css_text();
        let b = block(&text);
        assert_eq!(b.property_value("color"), "red", "{css}: {text}");
        assert_eq!(b.len(), 2, "{css}: {text}");
    }
}

#[test]
fn css_wide_keywords() {
    let d = block("margin: inherit; color: INITIAL; width: unset; --x: revert");
    assert_eq!(d.property_value("margin"), "inherit");
    assert_eq!(d.property_value("margin-left"), "inherit");
    assert_eq!(d.property_value("color"), "initial");
    assert_eq!(d.property_value("width"), "unset");
    assert_eq!(d.property_value("--x"), "revert");
    assert_eq!(
        d.css_text(),
        "margin: inherit; color: initial; width: unset; --x: revert;"
    );
    let mixed = block("margin: 1px; margin-top: inherit");
    assert_eq!(mixed.property_value("margin"), "");
    assert_eq!(mixed.property_value("margin-top"), "inherit");
    assert_eq!(
        mixed.css_text(),
        "margin-top: inherit; margin-right: 1px; margin-bottom: 1px; margin-left: 1px;"
    );
}

#[test]
fn box_shorthands() {
    assert_eq!(value("margin: 1px", "margin"), "1px");
    assert_eq!(value("margin: 1px 2px", "margin"), "1px 2px");
    assert_eq!(value("margin: 1px 2px 3px", "margin"), "1px 2px 3px");
    assert_eq!(value("margin: 1px 2px 3px 2px", "margin"), "1px 2px 3px");
    assert_eq!(
        value("margin: 1px 2px 1px 3px", "margin"),
        "1px 2px 1px 3px"
    );
    assert_eq!(
        value("margin: 1px 1px 1px 3px", "margin"),
        "1px 1px 1px 3px"
    );
    assert_eq!(value("margin: 1px 2px 1px 2px", "margin"), "1px 2px");
    assert_eq!(value("margin: 0 auto", "margin"), "0px auto");
    assert_eq!(value("margin: 1px 2px 3px 4px", "margin-left"), "4px");
    assert_eq!(value("padding: 5%", "padding"), "5%");
    assert_eq!(value("inset: 0", "inset"), "0px");
    assert_eq!(value("margin-block: 1px 2px", "margin-block"), "1px 2px");
    assert_eq!(value("margin-block: 1px", "margin-block"), "1px");
    assert_eq!(value("margin-inline: 1px 2px", "margin-inline-end"), "2px");
    assert_eq!(value("margin-top: 1px; margin-left: 2px", "margin"), "");
    assert_eq!(
        value(
            "margin-top: 1px; margin-right: 1px; margin-bottom: 1px; margin-left: 1px",
            "margin"
        ),
        "1px"
    );
    assert_eq!(value("overflow: hidden auto", "overflow"), "hidden auto");
    assert_eq!(value("overflow: hidden", "overflow"), "hidden");
    assert_eq!(value("gap: 1px 2px", "gap"), "1px 2px");
    assert_eq!(value("gap: 1px", "gap"), "1px");
    assert_eq!(value("grid-gap: 5px", "gap"), "5px");
    assert_eq!(value("scroll-margin: 1px 2px", "scroll-margin"), "1px 2px");
    assert_eq!(
        value("scroll-padding: auto 4px", "scroll-padding-left"),
        "4px"
    );
    assert_eq!(
        value("overscroll-behavior: contain none", "overscroll-behavior"),
        "contain none"
    );
}

#[test]
fn border_shorthands() {
    assert_eq!(value("border: 1px solid red", "border"), "1px solid red");
    assert_eq!(value("border: solid", "border"), "solid");
    assert_eq!(value("border: none", "border"), "none");
    assert_eq!(value("border: 2px", "border"), "2px");
    assert_eq!(value("border: red", "border-top"), "red");
    assert_eq!(value("border: 1px solid red", "border-width"), "1px");
    assert_eq!(value("border: 1px solid red", "border-style"), "solid");
    assert_eq!(value("border: 1px solid red", "border-left-width"), "1px");
    assert_eq!(
        value("border-top: 3px dotted blue", "border-top"),
        "3px dotted blue"
    );
    assert_eq!(value("border-width: 1px 2px", "border-width"), "1px 2px");
    assert_eq!(
        value("border-style: solid dotted", "border-style"),
        "solid dotted"
    );
    assert_eq!(value("border-color: red blue", "border-color"), "red blue");
    assert_eq!(
        value("border: 1px solid red; border-top-color: blue", "border"),
        ""
    );
    assert_eq!(
        value(
            "border: 1px solid red; border-top-color: blue",
            "border-top"
        ),
        "1px solid blue"
    );
    assert_eq!(
        value(
            "border: 1px solid red; border-image-source: url(a.png)",
            "border"
        ),
        ""
    );
    assert_eq!(
        value("border-block: 2px dashed", "border-block"),
        "2px dashed"
    );
    assert_eq!(
        value("border-inline-start: 1px solid", "border-inline-start"),
        "1px solid"
    );
    assert_eq!(value("border-radius: 5px", "border-radius"), "5px");
    assert_eq!(
        value("border-radius: 1px 2px 3px 4px", "border-radius"),
        "1px 2px 3px 4px"
    );
    assert_eq!(
        value("border-radius: 1px 2px / 3px 4px", "border-radius"),
        "1px 2px / 3px 4px"
    );
    assert_eq!(
        value("border-radius: 10px / 20px", "border-radius"),
        "10px / 20px"
    );
    assert_eq!(value("border-radius: 50%", "border-top-left-radius"), "50%");
    assert_eq!(
        value(
            "border-image: url(a.png) 10 / 5px / 2 round",
            "border-image"
        ),
        "url(\"a.png\") 10 / 5px / 2 round"
    );
    assert_eq!(
        value("border-image: url(a.png) 30% fill repeat", "border-image"),
        "url(\"a.png\") 30% fill repeat"
    );
    assert_eq!(value("border-image: none", "border-image"), "none");
    assert_eq!(
        value("outline: 2px dotted red", "outline"),
        "2px dotted red"
    );
    assert_eq!(value("outline: none", "outline"), "none");
    assert_eq!(value("outline: auto", "outline-style"), "auto");
}

#[test]
fn background_shorthand() {
    assert_eq!(value("background: red", "background"), "red");
    assert_eq!(value("background: none", "background"), "none");
    assert_eq!(
        value(
            "background: url(a.png) no-repeat center / cover red",
            "background"
        ),
        "url(\"a.png\") 50% 50% / cover no-repeat red"
    );
    assert_eq!(
        value(
            "background: url(a.png) 10px 20px, linear-gradient(red, blue) fixed",
            "background"
        ),
        "url(\"a.png\") 10px 20px, linear-gradient(red, blue) fixed"
    );
    assert_eq!(
        value("background: border-box content-box", "background"),
        "border-box content-box"
    );
    assert_eq!(
        value("background: padding-box", "background-clip"),
        "padding-box"
    );
    assert_eq!(
        value("background: content-box", "background"),
        "content-box"
    );
    assert_eq!(
        value("background: url(a.png) 0 0 / 10px", "background"),
        "url(\"a.png\") 0px 0px / 10px"
    );
    assert_eq!(
        value(
            "background-position: 10px 20px, center",
            "background-position"
        ),
        "10px 20px, 50% 50%"
    );
    assert_eq!(
        value(
            "background-position: right 10px bottom",
            "background-position-x"
        ),
        "calc(100% - 10px)"
    );
    assert_eq!(
        value("background: red; background-size: cover", "background"),
        "0% 0% / cover red"
    );
    assert_eq!(
        value("background: red; background-color: blue", "background"),
        "blue"
    );
}

#[test]
fn font_shorthand() {
    assert_eq!(value("font: 12px serif", "font"), "12px serif");
    assert_eq!(
        value("font: italic bold 12px/1.5 Arial, sans-serif", "font"),
        "italic 700 12px/1.5 Arial, sans-serif"
    );
    assert_eq!(value("font: 12px/normal serif", "font"), "12px serif");
    assert_eq!(
        value("font: small-caps condensed 14px serif", "font"),
        "small-caps condensed 14px serif"
    );
    assert_eq!(value("font: 12px serif", "font-weight"), "400");
    assert_eq!(
        value("font: 12px serif", "font-variant-ligatures"),
        "normal"
    );
    assert_eq!(
        value("font: 12px serif; font-variant-ligatures: none", "font"),
        ""
    );
    assert_eq!(value("font: 12px serif; font-stretch: 80%", "font"), "");
    assert_eq!(
        value("font-variant: small-caps", "font-variant"),
        "small-caps"
    );
    assert_eq!(value("font-variant: normal", "font-variant"), "normal");
    assert_eq!(
        value("font-variant: small-caps tabular-nums", "font-variant-caps"),
        "small-caps"
    );
    assert_eq!(
        value("font-variant: no-common-ligatures", "font-variant"),
        "no-common-ligatures"
    );
    assert_eq!(value("font-synthesis: none", "font-synthesis"), "none");
    assert_eq!(
        value("font-synthesis: weight style", "font-synthesis"),
        "weight style"
    );
}

#[test]
fn other_shorthands() {
    assert_eq!(
        value("list-style: square inside", "list-style"),
        "inside square"
    );
    assert_eq!(value("list-style: none", "list-style"), "none");
    assert_eq!(
        value("list-style: url(a.png)", "list-style"),
        "url(\"a.png\")"
    );
    assert_eq!(
        value("text-decoration: underline red wavy", "text-decoration"),
        "underline wavy red"
    );
    assert_eq!(value("text-decoration: none", "text-decoration"), "none");
    assert_eq!(
        value("text-decoration: underline 2px", "text-decoration"),
        "underline 2px"
    );
    assert_eq!(value("flex: 1", "flex"), "1 1 0px");
    assert_eq!(value("flex: none", "flex"), "0 0 auto");
    assert_eq!(value("flex: 2 3 10px", "flex"), "2 3 10px");
    assert_eq!(value("flex: auto", "flex"), "1 1 auto");
    assert_eq!(value("flex-flow: column wrap", "flex-flow"), "column wrap");
    assert_eq!(value("flex-flow: row", "flex-flow"), "row");
    assert_eq!(value("place-content: center", "place-content"), "center");
    assert_eq!(value("place-items: start end", "place-items"), "start end");
    assert_eq!(value("place-self: center", "align-self"), "center");
    assert_eq!(value("white-space: pre", "white-space"), "pre");
    assert_eq!(value("white-space: nowrap", "white-space"), "nowrap");
    assert_eq!(
        value("white-space: pre-wrap", "white-space-collapse"),
        "preserve"
    );
    assert_eq!(value("white-space: normal", "white-space"), "normal");
    assert_eq!(value("text-wrap: balance", "text-wrap"), "balance");
    assert_eq!(value("text-wrap: nowrap", "text-wrap"), "nowrap");
    assert_eq!(value("columns: 3", "columns"), "3");
    assert_eq!(value("columns: 100px 2", "columns"), "100px 2");
    assert_eq!(value("columns: 100px", "column-count"), "auto");
    assert_eq!(
        value("column-rule: 2px solid red", "column-rule"),
        "2px solid red"
    );
    assert_eq!(
        value("column-rule: 2px solid red", "column-rule-style"),
        "solid"
    );
    assert_eq!(
        value("container: sidebar / inline-size", "container"),
        "sidebar / inline-size"
    );
    assert_eq!(
        value("-webkit-text-stroke: 2px red", "-webkit-text-stroke"),
        "2px red"
    );
    assert_eq!(
        value("text-emphasis: filled circle red", "text-emphasis"),
        "filled circle red"
    );
    assert_eq!(value("page-break-before: always", "break-before"), "page");
    assert_eq!(
        value("mask: url(a.png) no-repeat", "mask"),
        "url(a.png) no-repeat"
    );
    assert_eq!(value("mask: url(a.png) no-repeat", "mask-repeat"), "");
    assert_eq!(value("mask: url(a.png)", "mask-image"), "");
    assert_eq!(
        value(
            "contain-intrinsic-size: 10px 20px",
            "contain-intrinsic-size"
        ),
        "10px 20px"
    );
}

#[test]
fn transition_and_animation() {
    assert_eq!(value("transition: opacity 1s", "transition"), "opacity 1s");
    assert_eq!(value("transition: opacity 1s", "transition-duration"), "1s");
    assert_eq!(
        value("transition: opacity 1s", "transition-property"),
        "opacity"
    );
    assert_eq!(value("transition: opacity 1s", "transition-delay"), "0s");
    assert_eq!(
        value("transition: opacity 1s ease-in 2s", "transition"),
        "opacity 1s ease-in 2s"
    );
    assert_eq!(
        value("transition: opacity 1s, transform 2s linear", "transition"),
        "opacity 1s, transform 2s linear"
    );
    assert_eq!(
        value(
            "transition: opacity 1s, transform 2s linear",
            "transition-timing-function"
        ),
        "ease, linear"
    );
    assert_eq!(value("transition: none", "transition"), "none");
    assert_eq!(value("transition: all 0s ease 0s", "transition"), "all");
    assert_eq!(value("transition: 1s", "transition-property"), "all");
    assert_eq!(
        value(
            "transition: opacity 1s allow-discrete",
            "transition-behavior"
        ),
        "allow-discrete"
    );
    assert_eq!(
        value("transition: opacity 0s 1s", "transition"),
        "opacity 0s 1s"
    );
    assert_eq!(
        value(
            "transition-duration: 1s; transition-property: opacity; transition-timing-function: ease; transition-delay: 0s; transition-behavior: normal",
            "transition"
        ),
        "opacity 1s"
    );
    assert_eq!(
        value("animation: spin 2s linear infinite", "animation"),
        "spin 2s linear infinite"
    );
    assert_eq!(
        value(
            "animation: spin 2s linear infinite",
            "animation-iteration-count"
        ),
        "infinite"
    );
    assert_eq!(value("animation: spin 2s", "animation-name"), "spin");
    assert_eq!(
        value("animation: 1s 2s both paused alternate 3 fade", "animation"),
        "fade 1s 2s 3 alternate both paused"
    );
    assert_eq!(value("animation: none", "animation"), "none");
    assert_eq!(
        value("-webkit-transition: color 1s", "transition-property"),
        "color"
    );
}

#[test]
fn grid_shorthands() {
    assert_eq!(value("grid-row: 1 / 3", "grid-row"), "1 / 3");
    assert_eq!(value("grid-row: 2", "grid-row"), "2");
    assert_eq!(value("grid-row: a", "grid-row"), "a");
    assert_eq!(value("grid-row: span 2 / auto", "grid-row"), "span 2");
    assert_eq!(value("grid-row: a / auto", "grid-row"), "a / auto");
    assert_eq!(
        value("grid-column: 1 / span 2", "grid-column-end"),
        "span 2"
    );
    assert_eq!(
        value("grid-area: 1 / 2 / 3 / 4", "grid-area"),
        "1 / 2 / 3 / 4"
    );
    assert_eq!(value("grid-area: a", "grid-area"), "a");
    assert_eq!(value("grid-area: 1 / 2", "grid-area"), "1 / 2");
    assert_eq!(value("grid-area: 1 / 2 / 3", "grid-area"), "1 / 2 / 3");
    assert_eq!(value("grid-area: a / b / a / b", "grid-area"), "a / b");
    assert_eq!(
        value("grid-area: a / b / c / d", "grid-area"),
        "a / b / c / d"
    );
    assert_eq!(value("grid-template: none", "grid-template"), "none");
    assert_eq!(
        value("grid-template: 100px 1fr / auto auto", "grid-template"),
        "100px 1fr / auto auto"
    );
    assert_eq!(
        value(
            "grid-template: \"a b\" 10px \"c d\" 20px / 1fr 2fr",
            "grid-template"
        ),
        "\"a b\" 10px \"c d\" 20px / 1fr 2fr"
    );
    assert_eq!(
        value(
            "grid-template: [x] \"a\" 10px [y] \"b\" 1fr [z]",
            "grid-template"
        ),
        "[x] \"a\" 10px [y] \"b\" 1fr [z]"
    );
    assert_eq!(
        value("grid-template: \"a b\" \"c d\"", "grid-template-areas"),
        "\"a b\" \"c d\""
    );
    assert_eq!(
        value("grid-template: \"a b\" \"c d\"", "grid-template-rows"),
        "auto auto"
    );
    assert_eq!(
        value(
            "grid-template-rows: 1fr; grid-template-areas: \"a\" \"b\"",
            "grid-template"
        ),
        ""
    );
    assert_eq!(
        value("grid: 100px / auto-flow 200px", "grid"),
        "100px / auto-flow 200px"
    );
    assert_eq!(
        value("grid: auto-flow dense 50px / 1fr 1fr", "grid"),
        "auto-flow dense 50px / 1fr 1fr"
    );
    assert_eq!(value("grid: auto-flow / 1fr", "grid-auto-flow"), "row");
    assert_eq!(value("grid: 1fr / 1fr", "grid"), "1fr / 1fr");
}

#[test]
fn shorthand_parts_are_reset() {
    let d = block("font-weight: bold; font: 12px serif");
    assert_eq!(d.property_value("font-weight"), "400");
    let d = block("border-top-color: red; border: 1px solid");
    assert_eq!(d.property_value("border-top-color"), "currentcolor");
    let d = block("background-image: url(a.png); background: red");
    assert_eq!(d.property_value("background-image"), "none");
    let d = block("margin: 1px");
    assert_eq!(d.len(), 4);
    assert_eq!(d.item(0), Some("margin-top"));
    assert_eq!(d.item(3), Some("margin-left"));
    assert_eq!(d.item(4), None);
}

#[test]
fn important_and_duplicates() {
    let d = block("color: red !important; color: blue; width: 1px; width: 2px");
    assert_eq!(d.property_value("color"), "red");
    assert_eq!(d.property_priority("color"), "important");
    assert_eq!(d.property_value("width"), "2px");
    assert_eq!(d.property_priority("width"), "");
    assert_eq!(d.len(), 2);
    let d = block("color: blue; color: red !important");
    assert_eq!(d.property_value("color"), "red");
    assert_eq!(d.css_text(), "color: red !important;");
    let d = block("margin: 1px !important");
    assert_eq!(d.property_priority("margin"), "important");
    assert_eq!(d.property_priority("margin-top"), "important");
    assert_eq!(d.css_text(), "margin: 1px !important;");
    let d = block("margin: 1px; margin-top: 2px !important");
    assert_eq!(d.property_priority("margin"), "");
    assert_eq!(d.property_value("margin"), "");
    assert_eq!(
        d.css_text(),
        "margin-top: 2px !important; margin-right: 1px; margin-bottom: 1px; margin-left: 1px;"
    );
}

#[test]
fn parse_drops_invalid_declarations() {
    let d = block(
        "colr: red; color: 12px; width: 1px; : x; height: ; margin: 1px 2px 3px 4px 5px; top: 1px",
    );
    assert_eq!(d.css_text(), "width: 1px; top: 1px;");
    assert!(block("").is_empty());
}

#[test]
fn set_property_semantics() {
    let c = cx();
    let mut d = StyleDeclaration::default();
    assert!(d.set_property("COLOR", "red", false, &c));
    assert_eq!(d.property_value("color"), "red");
    assert!(!d.set_property("color", "red", false, &c), "same value");
    assert!(d.set_property("color", "red", true, &c), "priority changed");
    assert_eq!(d.property_priority("color"), "important");
    assert!(!d.set_property("color", "bogus", false, &c));
    assert!(!d.set_property("nonsense", "1", false, &c));
    assert!(!d.set_property("color", "red !important", false, &c));
    assert!(!d.set_property("color", "red; blue", false, &c));
    assert_eq!(d.property_value("color"), "red");
    assert!(d.set_property("margin", "1px 2px", false, &c));
    assert_eq!(d.len(), 5);
    assert_eq!(d.property_value("margin"), "1px 2px");
    assert!(!d.set_property("margin", "1px 2px", false, &c));
    assert!(d.set_property("margin-top", "9px", false, &c));
    assert_eq!(d.property_value("margin"), "9px 2px 1px");
    assert_eq!(d.item(0), Some("color"));
    assert_eq!(
        d.item(1),
        Some("margin-top"),
        "an existing longhand keeps its place"
    );
    // Aliases write the standard property.
    assert!(d.set_property("-webkit-transform", "none", false, &c));
    assert_eq!(d.property_value("transform"), "none");
    assert!(d.set_property("word-wrap", "break-word", false, &c));
    assert_eq!(d.property_value("overflow-wrap"), "break-word");
    // An empty value removes.
    assert!(d.set_property("margin", "", false, &c));
    assert_eq!(d.property_value("margin-top"), "");
    assert!(d.set_property("width", "var(--w)", false, &c));
    assert_eq!(d.property_value("width"), "var(--w)");
}

#[test]
fn remove_property_semantics() {
    let c = cx();
    let mut d = block("margin: 1px; color: red; border: 1px solid");
    assert!(d.remove_property("margin"));
    assert_eq!(d.property_value("margin-left"), "");
    assert!(!d.remove_property("margin"));
    assert!(d.remove_property("COLOR"));
    assert!(!d.remove_property("nonsense"));
    assert!(d.remove_property("border-top-width"));
    assert_eq!(d.property_value("border"), "");
    assert!(d.remove_property("border"));
    assert!(d.is_empty());
    assert!(d.set_property("all", "initial", false, &c));
    assert!(d.len() > 200);
    assert_eq!(d.property_value("all"), "initial");
    assert_eq!(d.css_text(), "all: initial;");
    assert!(d.remove_property("color"));
    assert_eq!(d.property_value("all"), "");
    assert!(d.remove_property("all"));
    assert!(d.is_empty());
}

#[test]
fn css_text_collapses_to_shorthands() {
    let d = block(
        "margin-top: 1px; margin-right: 1px; margin-bottom: 1px; margin-left: 1px; color: red",
    );
    assert_eq!(d.css_text(), "margin: 1px; color: red;");
    let d = block("border: 1px solid red; margin: 0");
    assert_eq!(d.css_text(), "border: 1px solid red; margin: 0px;");
    let d = block("padding: 0 1px; padding-left: 2px");
    assert_eq!(d.css_text(), "padding: 0px 1px 0px 2px;");
    let d = block("background: url(a.png) red; color: blue");
    assert_eq!(d.css_text(), "background: url(\"a.png\") red; color: blue;");
    // A shorthand that cannot be written keeps its longhands.
    let d = block("font: 12px serif; font-stretch: 80%");
    assert!(
        d.css_text().contains("font-size: 12px;"),
        "{}",
        d.css_text()
    );
    assert!(!d.css_text().contains("font:"), "{}", d.css_text());
    let d = block("transition: opacity 1s");
    assert_eq!(d.css_text(), "transition: opacity 1s;");
    let d = block("mask: url(a.png) no-repeat");
    assert_eq!(d.css_text(), "mask: url(a.png) no-repeat;");
    // Legacy duplicate-order input.
    let d = block("overflow-x: hidden; overflow-y: hidden");
    assert_eq!(d.css_text(), "overflow: hidden;");
    let d = block("flex-grow: 1; flex-shrink: 1; flex-basis: 0%");
    assert_eq!(d.css_text(), "flex: 1 1 0%;");
}

#[test]
fn css_text_round_trips() {
    for css in [
        "margin: 1px 2px; border: 2px dashed blue; background: url(a.png) no-repeat red; font: bold 12px/1.4 serif",
        "grid-template: \"a b\" 1fr \"c d\" 2fr / 1fr 2fr; transition: opacity 1s, transform 2s ease-in 1s",
        "animation: a 1s, b 2s infinite; list-style: square; flex: 1; text-decoration: underline dotted",
        "color: red !important; --x: 1px; width: calc(100% - 2em); mask: url(a.png) no-repeat; columns: 2 100px",
    ] {
        let a = block(css);
        let text = a.css_text();
        let b = block(&text);
        assert_eq!(b.css_text(), text, "{css}");
        assert_eq!(a.len(), b.len(), "{css}");
    }
}

#[test]
fn property_names_are_complete() {
    let names = property_names();
    for n in [
        "color",
        "margin",
        "word-wrap",
        "-webkit-transform",
        "all",
        "grid-gap",
        "border-radius",
        "transition",
        "-webkit-box-orient",
    ] {
        assert!(names.contains(&n), "{n}");
    }
    assert!(names.windows(2).all(|w| w[0] < w[1]), "sorted and unique");
    for n in names {
        assert!(
            !block(&format!("{n}: initial")).is_empty(),
            "{n} is listed but not accepted"
        );
    }
}

#[test]
fn hostile_inputs_stay_linear() {
    // 30000 distinct custom properties parse in linear time (no quadratic
    // lookups) and serialize.
    let mut css = String::new();
    for i in 0..30000 {
        css.push_str(&format!("--p{i}: {i};"));
    }
    let d = block(&css);
    assert_eq!(d.len(), 30000);
    assert_eq!(d.property_value("--p29999"), "29999");
    assert!(d.css_text().len() > 100000);
    // Deep nesting is bounded by the parser.
    let deep = format!("width: {}1px{}", "calc(".repeat(2000), ")".repeat(2000));
    let _ = block(&deep).css_text();
    let deep_custom = format!("--x: {}1{}", "(".repeat(5000), ")".repeat(5000));
    let d = block(&deep_custom);
    let _ = d.property_value("--x");
    let _ = d.css_text();
    let long_list = format!("transition-property: {}", vec!["a"; 2000].join(","));
    let _ = block(&long_list);
}

// --- resolved values --------------------------------------------------------

fn style() -> ComputedStyle {
    ComputedStyle::initial()
}

fn resolved(style: &ComputedStyle, property: &str) -> Option<String> {
    resolved_value(style, property, &UsedValues::default())
}

#[test]
fn resolved_initial_style() {
    let s = style();
    assert_eq!(resolved(&s, "display").as_deref(), Some("inline"));
    assert_eq!(resolved(&s, "color").as_deref(), Some("rgb(0, 0, 0)"));
    assert_eq!(
        resolved(&s, "background-color").as_deref(),
        Some("rgba(0, 0, 0, 0)")
    );
    assert_eq!(resolved(&s, "font-size").as_deref(), Some("16px"));
    assert_eq!(resolved(&s, "font-weight").as_deref(), Some("400"));
    assert_eq!(resolved(&s, "font-family").as_deref(), Some("serif"));
    assert_eq!(resolved(&s, "line-height").as_deref(), Some("normal"));
    assert_eq!(resolved(&s, "margin-top").as_deref(), Some("0px"));
    assert_eq!(resolved(&s, "margin").as_deref(), Some("0px"));
    assert_eq!(resolved(&s, "width").as_deref(), Some("auto"));
    assert_eq!(resolved(&s, "transform").as_deref(), Some("none"));
    assert_eq!(resolved(&s, "opacity").as_deref(), Some("1"));
    assert_eq!(resolved(&s, "border-top-width").as_deref(), Some("0px"));
    assert_eq!(
        resolved(&s, "border-top-color").as_deref(),
        Some("rgb(0, 0, 0)")
    );
    assert_eq!(
        resolved(&s, "border").as_deref(),
        Some("0px none rgb(0, 0, 0)")
    );
    assert_eq!(resolved(&s, "border-radius").as_deref(), Some("0px"));
    assert_eq!(resolved(&s, "background-image").as_deref(), Some("none"));
    assert_eq!(resolved(&s, "background-position-x").as_deref(), Some("0%"));
    assert_eq!(resolved(&s, "flex-grow").as_deref(), Some("0"));
    assert_eq!(
        resolved(&s, "grid-template-columns").as_deref(),
        Some("none")
    );
    assert_eq!(resolved(&s, "z-index").as_deref(), Some("auto"));
    assert_eq!(
        resolved(&s, "text-decoration-line").as_deref(),
        Some("none")
    );
    assert_eq!(resolved(&s, "transform-origin").as_deref(), Some("50% 50%"));
    assert_eq!(resolved(&s, "overflow").as_deref(), Some("visible"));
    assert_eq!(resolved(&s, "--missing").as_deref(), Some(""));
    assert_eq!(resolved(&s, "nonsense"), None);
    // Unstored longhands have no resolved value.
    assert_eq!(resolved(&s, "transition-duration"), None);
    assert_eq!(resolved(&s, "column-count"), None);
    assert_eq!(resolved(&s, "transition"), None);
    for l in crate::properties::shorthands::Sh::Font.longhands() {
        assert!(
            resolved(&s, l.name()).is_some() || !initial::initial_text(*l).is_empty(),
            "{}",
            l.name()
        );
    }
    assert_eq!(resolved(&s, "font").as_deref(), Some("16px serif"));
}

#[test]
fn resolved_values_follow_the_computed_style() {
    let mut s = style();
    Arc::make_mut(&mut s.inherited).color = Color::new(1.0, 0.0, 0.0, 0.5);
    Arc::make_mut(&mut s.box_).display = Display::BLOCK;
    Arc::make_mut(&mut s.box_).width = Size::Length(LengthPercentage::Percent(50.0));
    Arc::make_mut(&mut s.box_).transform = Arc::from(vec![
        TransformFunction::Translate(LengthPercentage::Px(10.0), LengthPercentage::Px(20.0)),
        TransformFunction::Scale(2.0, 2.0),
    ]);
    Arc::make_mut(&mut s.border).sides[0] = BorderSide {
        width: 2.0,
        style: LineStyle::Solid,
        color: ColorValue::CurrentColor,
    };
    Arc::make_mut(&mut s.spacing).margin[3] =
        LengthPercentageOrAuto::Length(LengthPercentage::Calc(Arc::new(CalcExpr::Sum(vec![
            CalcExpr::Percent(50.0),
            CalcExpr::Px(-10.0),
        ]))));
    assert_eq!(
        resolved(&s, "color").as_deref(),
        Some("rgba(255, 0, 0, 0.5)")
    );
    assert_eq!(resolved(&s, "display").as_deref(), Some("block"));
    assert_eq!(resolved(&s, "width").as_deref(), Some("50%"));
    assert_eq!(
        resolved(&s, "transform").as_deref(),
        Some("matrix(2, 0, 0, 2, 10, 20)")
    );
    assert_eq!(
        resolved(&s, "border-top-color").as_deref(),
        Some("rgba(255, 0, 0, 0.5)")
    );
    assert_eq!(
        resolved(&s, "border-top").as_deref(),
        Some("2px solid rgba(255, 0, 0, 0.5)")
    );
    assert_eq!(
        resolved(&s, "margin-left").as_deref(),
        Some("calc(50% - 10px)")
    );
    assert_eq!(
        resolved(&s, "margin").as_deref(),
        Some("0px 0px 0px calc(50% - 10px)")
    );
    let used = UsedValues {
        width: Some(123.5),
        margin: [None, None, None, Some(7.0)],
        ..Default::default()
    };
    assert_eq!(
        resolved_value(&s, "width", &used).as_deref(),
        Some("123.5px")
    );
    assert_eq!(
        resolved_value(&s, "margin-left", &used).as_deref(),
        Some("7px")
    );
    assert_eq!(
        resolved_value(&s, "margin-top", &used).as_deref(),
        Some("0px")
    );
}

#[test]
fn resolved_logical_properties_map_to_physical() {
    let mut s = style();
    Arc::make_mut(&mut s.spacing).margin[0] =
        LengthPercentageOrAuto::Length(LengthPercentage::Px(1.0));
    Arc::make_mut(&mut s.spacing).margin[1] =
        LengthPercentageOrAuto::Length(LengthPercentage::Px(2.0));
    Arc::make_mut(&mut s.spacing).margin[3] =
        LengthPercentageOrAuto::Length(LengthPercentage::Px(4.0));
    assert_eq!(resolved(&s, "margin-block-start").as_deref(), Some("1px"));
    assert_eq!(resolved(&s, "margin-inline-start").as_deref(), Some("4px"));
    assert_eq!(resolved(&s, "margin-inline-end").as_deref(), Some("2px"));
    Arc::make_mut(&mut s.inherited).direction = Direction::Rtl;
    assert_eq!(resolved(&s, "margin-inline-start").as_deref(), Some("2px"));
    Arc::make_mut(&mut s.inherited).writing_mode = WritingMode::VerticalRl;
    assert_eq!(resolved(&s, "margin-block-start").as_deref(), Some("2px"));
}

#[test]
fn resolved_transform_matrices() {
    let mut s = style();
    let b = Arc::make_mut(&mut s.box_);
    b.transform = Arc::from(vec![TransformFunction::Rotate(std::f32::consts::FRAC_PI_2)]);
    assert_eq!(
        resolved(&s, "transform").as_deref(),
        Some("matrix(0, 1, -1, 0, 0, 0)")
    );
    let b = Arc::make_mut(&mut s.box_);
    b.transform = Arc::from(vec![TransformFunction::Translate(
        LengthPercentage::Percent(50.0),
        LengthPercentage::Px(0.0),
    )]);
    let used = UsedValues {
        border_box_width: Some(200.0),
        border_box_height: Some(100.0),
        ..Default::default()
    };
    assert_eq!(
        resolved_value(&s, "transform", &used).as_deref(),
        Some("matrix(1, 0, 0, 1, 100, 0)")
    );
    let b = Arc::make_mut(&mut s.box_);
    b.transform = Arc::from(vec![TransformFunction::Perspective(100.0)]);
    let m = resolved(&s, "transform").expect("matrix3d");
    assert!(
        m.starts_with("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.01, 0, 0, 0, 1)"),
        "{m}"
    );
    assert_eq!(
        resolved_value(&s, "transform-origin", &used).as_deref(),
        Some("100px 50px")
    );
}

#[test]
fn needs_layout_names_the_layout_properties() {
    for p in [
        "width",
        "height",
        "margin-top",
        "padding-left",
        "top",
        "inset-inline-start",
        "margin",
        "padding",
        "inset",
        "transform-origin",
        "grid-template-columns",
    ] {
        assert!(needs_layout(p), "{p}");
    }
    for p in [
        "color",
        "display",
        "min-width",
        "border-top-width",
        "font-size",
        "nonsense",
        "--x",
    ] {
        assert!(!needs_layout(p), "{p}");
    }
}

#[test]
fn resolved_names_are_sorted_and_resolve() {
    let names = resolved_property_names();
    assert!(names.len() > 150, "{}", names.len());
    assert!(names.windows(2).all(|w| w[0] < w[1]));
    let s = style();
    for n in names {
        assert!(resolved(&s, n).is_some(), "{n}");
    }
    for n in [
        "color",
        "display",
        "margin-top",
        "width",
        "transform",
        "margin-inline-start",
    ] {
        assert!(names.contains(&n), "{n}");
    }
    assert!(!names.contains(&"margin"));
    assert!(!names.contains(&"transition-duration"));
}

// --- review findings (cssom-core) --------------------------------------------

#[test]
fn cssom_core_2_grid_template_areas_with_repeat_is_not_composed() {
    let d = block(
        "grid-template-columns: repeat(2, 1fr); grid-template-rows: auto auto; grid-template-areas: \"a b\" \"c d\"",
    );
    assert_eq!(d.property_value("grid-template"), "");
    assert_eq!(d.property_value("grid"), "");
    assert_eq!(block(&d.css_text()).len(), 3, "{}", d.css_text());
    // Without repeat() the areas form is still composed.
    let d = block("grid-template: \"a b\" auto \"c d\" auto / 1fr 2fr");
    assert_eq!(
        d.property_value("grid-template"),
        "\"a b\" auto \"c d\" auto / 1fr 2fr"
    );
}

#[test]
fn cssom_core_3_white_space_resolves_from_its_stored_parts() {
    let mut s = style();
    assert_eq!(resolved(&s, "white-space").as_deref(), Some("normal"));
    Arc::make_mut(&mut s.inherited).white_space_collapse = WhiteSpaceCollapse::Preserve;
    assert_eq!(resolved(&s, "white-space").as_deref(), Some("pre-wrap"));
    Arc::make_mut(&mut s.inherited).text_wrap_mode = TextWrapMode::NoWrap;
    assert_eq!(resolved(&s, "white-space").as_deref(), Some("pre"));
    assert_eq!(resolved(&s, "text-wrap").as_deref(), Some("nowrap"));
    assert_eq!(style_resolved("font-variant"), Some("normal".to_string()));
}

fn style_resolved(property: &str) -> Option<String> {
    resolved(&style(), property)
}

#[test]
fn cssom_core_4_transform_leaves_out_the_individual_properties() {
    let mut s = style();
    let b = Arc::make_mut(&mut s.box_);
    let t = TransformFunction::Translate(LengthPercentage::Px(10.0), LengthPercentage::Px(0.0));
    b.individual_transforms[0] = Arc::from(vec![t.clone()]);
    b.transform = Arc::from(vec![t]);
    assert_eq!(resolved(&s, "transform").as_deref(), Some("none"));
    assert_eq!(resolved(&s, "translate").as_deref(), Some("10px"));
    // The property's own functions stay.
    let b = Arc::make_mut(&mut s.box_);
    b.individual_transforms[2] = Arc::from(vec![TransformFunction::Scale(2.0, 2.0)]);
    b.transform = Arc::from(vec![
        b.individual_transforms[0][0].clone(),
        TransformFunction::Scale(2.0, 2.0),
        TransformFunction::Rotate(0.0),
    ]);
    assert_eq!(
        resolved(&s, "transform").as_deref(),
        Some("matrix(1, 0, 0, 1, 0, 0)")
    );
}

#[test]
fn cssom_core_5_numbers_come_from_the_f32() {
    assert_eq!(value("width: 33.3%", "width"), "33.3%");
    assert_eq!(value("left: 100.1px", "left"), "100.1px");
    assert_eq!(value("top: 300.7px", "top"), "300.7px");
    assert_eq!(value("height: 16.8px", "height"), "16.8px");
    assert_eq!(value("opacity: 0.1", "opacity"), "0.1");
    // More than six decimals are cut to six.
    assert_eq!(value("opacity: 0.1234567", "opacity"), "0.123457");
    assert_eq!(value("width: 16777216px", "width"), "16777216px");
    // Computed values: a number line-height and an angle.
    let mut s = style();
    Arc::make_mut(&mut s.font).line_height = LineHeight::Number(1.2);
    assert_eq!(resolved(&s, "line-height").as_deref(), Some("19.2px"));
    let b = Arc::make_mut(&mut s.box_);
    b.individual_transforms[1] = Arc::from(vec![TransformFunction::Rotate(30f32.to_radians())]);
    assert_eq!(resolved(&s, "rotate").as_deref(), Some("30deg"));
}

#[test]
fn cssom_core_18_large_integers_read_back_exactly() {
    assert_eq!(value("z-index: 2147483647", "z-index"), "2147483647");
    assert_eq!(value("z-index: 999999999", "z-index"), "999999999");
    assert_eq!(value("z-index: -2147483648", "z-index"), "-2147483648");
    assert_eq!(value("z-index: 16777217", "z-index"), "16777217");
    assert_eq!(value("order: 123456789", "order"), "123456789");
    // Beyond i32 the value is clamped by the computed value, not rewritten.
    assert_eq!(value("z-index: 5", "z-index"), "5");
}

#[test]
fn cssom_core_1_override_of_a_pending_shorthand_keeps_the_shorthand_first() {
    let d = block("padding: var(--p); padding-top: 0");
    assert_eq!(d.css_text(), "padding: var(--p); padding-top: 0px;");
    assert_eq!(block(&d.css_text()).property_value("padding-top"), "0px");
    let d = block("border: var(--b); border-top: 1px solid red");
    assert_eq!(d.css_text(), "border: var(--b); border-top: 1px solid red;");
    let d = block("background: var(--bg); background-image: none");
    assert_eq!(
        d.css_text(),
        "background: var(--bg); background-image: none;"
    );
    // An override that replaces a part set before the shorthand.
    let mut d = block("margin-left: 1px; margin: var(--m)");
    assert!(d.set_property("margin-left", "5px", false, &cx()));
    assert_eq!(d.css_text(), "margin: var(--m); margin-left: 5px;");
    assert_eq!(block(&d.css_text()).property_value("margin-left"), "5px");
}

#[test]
fn cssom_core_1_overlapping_shorthands_keep_their_order() {
    let d = block("text-wrap: balance; white-space: nowrap");
    assert_eq!(d.css_text(), "text-wrap: balance; white-space: nowrap;");
    assert_eq!(
        block(&d.css_text()).property_value("text-wrap-mode"),
        "nowrap"
    );
    // `text-wrap` resets the mode, so `white-space` is written as `normal`
    // after it, which is what the block holds.
    let d = block("white-space: nowrap; text-wrap: balance");
    assert_eq!(d.css_text(), "text-wrap: balance; white-space: normal;");
    assert_eq!(
        block(&d.css_text()).property_value("text-wrap-mode"),
        "wrap"
    );
    let d = block("font-variant: small-caps; font-variant-caps: normal");
    assert_eq!(
        d.css_text(),
        "font-variant: small-caps; font-variant-caps: normal;"
    );
    assert_eq!(
        block(&d.css_text()).property_value("font-variant-caps"),
        "normal"
    );
    // A collapsed typed shorthand must not be undone by a later source text.
    let d = block(
        "border-right-color: blue; border-top: var(--x); border-top-color: red; border-bottom-color: green; border-left-color: black",
    );
    let text = d.css_text();
    assert!(
        text.find("border-top: var(--x)") < text.find("border-color: red"),
        "{text}"
    );
}

#[test]
fn cssom_core_1_a_removed_part_is_not_resurrected() {
    let mut d = block("margin: var(--m)");
    assert!(d.remove_property("margin-top"));
    // The shorthand stays for the parts that remain; the removed one is
    // rolled back to what the style attribute layer sits on.
    assert_eq!(d.css_text(), "margin: var(--m); margin-top: revert-layer;");
    assert_eq!(d.property_value("margin-top"), "");
    assert_eq!(
        block(&d.css_text()).property_value("margin-top"),
        "revert-layer"
    );
}

/// r2-dom-css-6: a `var()` shorthand that covers longhands without logical
/// counterparts (the `border-image-*` of `border`) is still written after
/// the logical longhand it has to override.
#[test]
fn r2_6_a_source_shorthand_goes_after_the_logical_longhand_it_overrides() {
    let text = block("border-image: none; border-inline-start: 1px solid red; border: var(--b)")
        .css_text();
    let shorthand = text.find("border: var(--b)").expect(&text);
    let logical = text.find("border-inline-start").expect(&text);
    assert!(logical < shorthand, "{text}");
    // Written in that order, the shorthand still wins when parsed back.
    assert_eq!(block(&text).css_text(), text);
}

#[test]
fn cssom_core_6_custom_property_names_are_escaped() {
    let mut d = StyleDeclaration::default();
    assert!(d.set_property("--size-1.5", "6px", false, &cx()));
    let text = d.css_text();
    assert_eq!(text, "--size-1\\.5: 6px;");
    assert_eq!(block(&text).property_value("--size-1.5"), "6px");
    assert!(d.set_property("--x: 1; color", "red", false, &cx()));
    let b = block(&d.css_text());
    assert_eq!(b.property_value("color"), "");
    assert_eq!(b.property_value("--x: 1; color"), "red");
    let d = block("--spacing-0\\.5: 2px; color: red");
    assert_eq!(block(&d.css_text()).property_value("--spacing-0.5"), "2px");
    assert_eq!(block(&d.css_text()).len(), 2);
}

#[test]
fn cssom_core_7_a_later_logical_declaration_moves_the_set_one_after_it() {
    let mut d = block("margin-left: 1px; margin-inline-start: 2px");
    assert!(d.set_property("margin-left", "3px", false, &cx()));
    assert_eq!(d.css_text(), "margin-inline-start: 2px; margin-left: 3px;");
    assert_eq!(d.item(1), Some("margin-left"));
    // Parsing a repeated declaration does the same.
    let d = block("margin-left: 1px; margin-inline-start: 2px; margin-left: 3px");
    assert_eq!(d.css_text(), "margin-inline-start: 2px; margin-left: 3px;");
    // Unrelated neighbours keep their place; the same group, same mapping stays.
    let d = block("margin-left: 1px; margin-top: 2px; margin-left: 3px");
    assert_eq!(d.css_text(), "margin-left: 3px; margin-top: 2px;");
    let d = block("width: 1px; inline-size: 2px; width: 3px");
    assert_eq!(d.css_text(), "inline-size: 2px; width: 3px;");
    let d = block(
        "border-top-left-radius: 1px; border-start-start-radius: 2px; border-top-left-radius: 3px",
    );
    assert_eq!(
        d.css_text(),
        "border-start-start-radius: 2px; border-top-left-radius: 3px;"
    );
}

#[test]
fn cssom_core_8_collapsing_keeps_the_winner_of_a_logical_pair() {
    let d = block(
        "margin-top:1px; margin-right:1px; margin-bottom:1px; margin-inline-start:9px; margin-left:1px",
    );
    let t = d.css_text();
    assert!(t.ends_with("margin-left: 1px;"), "{t}");
    assert!(!t.starts_with("margin: 1px"), "{t}");
    // Without the interleaved logical declaration the sides collapse.
    let d = block(
        "margin-inline-start:9px; margin-top:1px; margin-right:1px; margin-bottom:1px; margin-left:1px",
    );
    assert_eq!(d.css_text(), "margin-inline-start: 9px; margin: 1px;");
}

#[test]
fn cssom_core_9_only_the_empty_string_removes() {
    let c = cx();
    let mut d = block("color: red");
    assert!(!d.set_property("color", " ", false, &c));
    assert_eq!(d.property_value("color"), "red");
    assert!(d.set_property("--t", " ", false, &c));
    assert_eq!(d.css_text(), "color: red; --t: ;");
    assert!(d.set_property("color", "", false, &c));
    assert_eq!(d.property_value("color"), "");
}

#[test]
fn cssom_core_10_removing_keeps_the_hash_index() {
    let mut css = String::new();
    for i in 0..30000 {
        css.push_str(&format!("--p{i}: {i};"));
    }
    css.push_str("all: initial; color: red");
    let mut d = block(&css);
    assert!(d.remove_property("--p0"));
    assert!(d.index.is_some(), "the index survives a removal");
    assert_eq!(d.property_value("--p29999"), "29999");
    assert_eq!(d.property_value("--p0"), "");
    assert!(d.remove_property("--p5"));
    let t0 = std::time::Instant::now();
    let text = d.css_text();
    assert!(text.contains("--p29999: 29999;"));
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        t0.elapsed()
    );
}

#[test]
fn cssom_core_11_resetting_a_shorthand_updates_every_source() {
    let mut d = block("text-wrap: balance");
    assert_eq!(d.property_value("text-wrap"), "balance");
    assert!(d.set_property("text-wrap", "pretty", false, &cx()));
    assert_eq!(d.property_value("text-wrap"), "pretty");
    let mut d = block("font-variant: small-caps");
    assert!(d.set_property("font-variant", "small-caps tabular-nums", false, &cx()));
    assert_eq!(d.property_value("font-variant"), "small-caps tabular-nums");
    let d = block("font-variant: small-caps; font-variant: small-caps tabular-nums");
    assert_eq!(d.property_value("font-variant"), "small-caps tabular-nums");
}

#[test]
fn cssom_core_17_an_explicit_border_width_is_kept() {
    assert_eq!(value("border: 3px solid red", "border"), "3px solid red");
    assert_eq!(value("border: 3px", "border"), "3px");
    assert_eq!(value("outline: 3px dashed", "outline"), "3px dashed");
    assert_eq!(value("border-top: 3px solid", "border-top"), "3px solid");
    // An omitted width is still left out.
    assert_eq!(value("border: solid red", "border"), "solid red");
    assert_eq!(value("outline: dashed", "outline"), "dashed");
    assert_eq!(value("border: none", "border"), "none");
    // Setting the width explicitly to the initial value counts as explicit.
    let mut d = block("border: solid red");
    d.set_property("border-top-width", "3px", false, &cx());
    assert_eq!(d.property_value("border-top"), "3px solid red");
}

#[test]
fn initial_values_agree_with_the_computed_initial_style() {
    // `text-wrap: balance` leaves `text-wrap-mode` at its initial `wrap`.
    assert_eq!(value("text-wrap: balance", "text-wrap-mode"), "wrap");
    let s = style();
    for l in [
        "text-wrap-mode",
        "flex-wrap",
        "white-space-collapse",
        "visibility",
    ] {
        let longhand = ALL.iter().find(|x| x.name() == l).copied().unwrap();
        assert_eq!(
            resolved(&s, l).as_deref(),
            Some(initial::initial_text(longhand)),
            "{l}"
        );
    }
}

#[test]
fn cssom_core_7_many_moves_stay_fast() {
    // The conflicting pair sits before 30000 other declarations and is
    // declared over and over: each move shifts the later entries once.
    let mut css = String::from("margin-left: 1px; margin-inline-start: 2px;");
    for i in 0..30000 {
        css.push_str(&format!("--p{i}: {i};"));
    }
    for _ in 0..5000 {
        css.push_str("margin-left: 1px; margin-inline-start: 2px;");
    }
    let t0 = std::time::Instant::now();
    let d = block(&css);
    assert_eq!(d.len(), 30002);
    assert_eq!(d.item(30001), Some("margin-inline-start"));
    assert!(
        d.css_text()
            .ends_with("margin-left: 1px; margin-inline-start: 2px;")
    );
    eprintln!("{:?}", t0.elapsed());
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        t0.elapsed()
    );
}

#[test]
fn cssom_core_19_grid_line_names_that_look_like_keywords() {
    for css in [
        "grid-column: span-start / auto",
        "grid-column: --main / auto",
        "grid-row: spanner / auto",
        "grid-area: -x / auto / -y / auto",
    ] {
        let d = block(css);
        let b = block(&d.css_text());
        for p in [
            "grid-row-start",
            "grid-row-end",
            "grid-column-start",
            "grid-column-end",
        ] {
            assert_eq!(b.property_value(p), d.property_value(p), "{css}: {p}");
        }
    }
    assert_eq!(
        value("grid-column: span-start / auto", "grid-column"),
        "span-start / auto"
    );
    // Numbers, `span` and lone names keep their forms.
    assert_eq!(value("grid-column: 2 / auto", "grid-column"), "2");
    assert_eq!(value("grid-column: span 2 / auto", "grid-column"), "span 2");
    assert_eq!(value("grid-column: -1 / auto", "grid-column"), "-1");
    assert_eq!(value("grid-column: a / a", "grid-column"), "a");
    assert_eq!(value("grid-column: a 2 / auto", "grid-column"), "2 a");
}

#[test]
fn cssom_core_20_contain_intrinsic_size_groups_auto_with_its_length() {
    let d = block("contain-intrinsic-size: auto 300px");
    assert_eq!(d.property_value("contain-intrinsic-width"), "auto 300px");
    assert_eq!(d.property_value("contain-intrinsic-height"), "auto 300px");
    assert_eq!(d.property_value("contain-intrinsic-size"), "auto 300px");
    let d = block("contain-intrinsic-size: auto 300px none");
    assert_eq!(d.property_value("contain-intrinsic-width"), "auto 300px");
    assert_eq!(d.property_value("contain-intrinsic-height"), "none");
    let d = block("contain-intrinsic-size: 10px auto 20px");
    assert_eq!(d.property_value("contain-intrinsic-width"), "10px");
    assert_eq!(d.property_value("contain-intrinsic-height"), "auto 20px");
    assert_eq!(d.property_value("contain-intrinsic-size"), "10px auto 20px");
    let mut d = block("contain-intrinsic-size: auto 300px");
    assert!(d.set_property("contain-intrinsic-height", "5px", false, &cx()));
    assert_eq!(d.property_value("contain-intrinsic-size"), "auto 300px 5px");
    assert_eq!(
        value("contain-intrinsic-size: 3px 4px", "contain-intrinsic-size"),
        "3px 4px"
    );
}

#[test]
fn cssom_core_26_break_spaces_with_a_wrap_mode_parses() {
    let d = block("white-space: break-spaces; text-wrap-mode: nowrap");
    assert_eq!(d.css_text(), "white-space: break-spaces nowrap;");
    assert_eq!(block(&d.css_text()).len(), 3);
    assert_eq!(
        value("white-space: break-spaces nowrap", "white-space-collapse"),
        "break-spaces"
    );
    assert_eq!(
        value("white-space: break-spaces nowrap", "text-wrap-mode"),
        "nowrap"
    );
    assert_eq!(
        value("white-space: break-spaces", "white-space"),
        "break-spaces"
    );
    assert_eq!(value("white-space: pre-line", "white-space"), "pre-line");
}

#[test]
fn cssom_core_27_family_names_that_would_not_read_back() {
    let d = block("font-family: \"Default Sans\", serif");
    assert_eq!(d.property_value("font-family"), "\"Default Sans\", serif");
    assert_eq!(block(&d.css_text()).len(), 1);
    for name in [
        "BlinkMacSystemFont",
        "-apple-system",
        "initial thing",
        "inherit",
    ] {
        let css = format!("font-family: \"{name}\"");
        let v = value(&css, "font-family");
        assert_eq!(v, format!("\"{name}\""), "{name}");
        assert_eq!(value(&format!("font-family: {v}"), "font-family"), v);
    }
    // A name made of identifiers stays unquoted.
    assert_eq!(
        value("font-family: \"Helvetica Neue\"", "font-family"),
        "Helvetica Neue"
    );
}

#[test]
fn cssom_core_16_urls_read_back_as_written() {
    let c = ParserContext {
        base_url: Some(Arc::from("https://h/p/")),
        ..ParserContext::default()
    };
    let mut d = StyleDeclaration::parse(
        "background-image: url(a.png); clip-path: url(#c); list-style-image: url(\"\")",
        &c,
    );
    assert_eq!(d.property_value("background-image"), "url(\"a.png\")");
    assert_eq!(d.property_value("clip-path"), "url(\"#c\")");
    assert_eq!(d.property_value("list-style-image"), "url(\"\")");
    assert!(d.set_property(
        "background-image",
        "url(../b.png), url(\"HTTP://X.com/a b\")",
        false,
        &c
    ));
    assert_eq!(
        d.property_value("background-image"),
        "url(\"../b.png\"), url(\"HTTP://X.com/a b\")"
    );
    assert!(d.set_property("filter", "url(#f)", false, &c));
    assert_eq!(d.property_value("filter"), "url(\"#f\")");
    assert_eq!(d.css_text().matches("https://h/p/").count(), 0);
    // The rewritten text parses back to the same.
    let b = StyleDeclaration::parse(&d.css_text(), &c);
    assert_eq!(b.css_text(), d.css_text());
}

#[test]
fn cssom_core_13_inverse_trigonometry_round_trips() {
    let t = value("rotate: atan2(1em, 10px)", "rotate");
    assert_eq!(t, "atan2(1em, 10px)");
    assert_eq!(value(&format!("rotate: {t}"), "rotate"), t);
    for css in [
        "rotate: asin(0.5em / 10px)",
        "rotate: calc(atan2(1em, 10px) + 10deg)",
        "opacity: cos(atan2(1em, 2px))",
        "opacity: sin(atan2(1em, 2px) + 10deg)",
        "opacity: tan(atan(1em / 10px) / 2)",
    ] {
        let name = css.split(':').next().unwrap();
        let t = value(css, name);
        assert!(!t.contains("57.29") && !t.contains("0.0174"), "{css}: {t}");
        assert_eq!(value(&format!("{name}: {t}"), name), t, "{css}");
    }
    // A number that happens to be the factor stays a number.
    let t = value("opacity: sin(2 * 0.017453292)", "opacity");
    assert_eq!(value(&format!("opacity: {t}"), "opacity"), t);
}

#[test]
fn cssom_core_14_infinity_inside_a_calc_is_kept() {
    assert_eq!(
        value(
            "border-top-left-radius: calc(infinity * 1em)",
            "border-top-left-radius"
        ),
        "calc(infinity * 1em)"
    );
    assert_eq!(
        value(
            "width: clamp(0px, (100% - 500px) * infinity, 10px)",
            "width"
        ),
        "clamp(0px, (100% - 500px) * infinity, 10px)"
    );
    assert_eq!(
        value("left: calc(-infinity * 1em)", "left"),
        "calc(-infinity * 1em)"
    );
    // A computed percentage that overflowed.
    let mut s = style();
    Arc::make_mut(&mut s.box_).max_width =
        MaxSize::Length(LengthPercentage::Percent(f32::INFINITY));
    assert_eq!(
        resolved(&s, "max-width").as_deref(),
        Some("calc(infinity * 1%)")
    );
}

#[test]
fn cssom_core_15_automatic_minimum_size_resolves_to_zero() {
    // CSS Sizing 3 §5.1: `auto` resolves to 0px except on flex and grid items.
    let mut s = style();
    Arc::make_mut(&mut s.box_).display = Display::BLOCK;
    for p in [
        "min-width",
        "min-height",
        "min-inline-size",
        "min-block-size",
    ] {
        assert_eq!(resolved(&s, p).as_deref(), Some("0px"), "{p}");
    }
    let item = UsedValues {
        flex_or_grid_item: true,
        ..UsedValues::default()
    };
    for p in ["min-width", "min-height", "min-inline-size"] {
        assert_eq!(
            resolved_value(&s, p, &item).as_deref(),
            Some("auto"),
            "{p} of an item"
        );
    }
    Arc::make_mut(&mut s.box_).min_width = Size::Length(LengthPercentage::Px(5.0));
    assert_eq!(
        resolved_value(&s, "min-width", &item).as_deref(),
        Some("5px")
    );
    assert_eq!(resolved(&s, "min-width").as_deref(), Some("5px"));
}

#[test]
fn cssom_core_23_flex_basis_content_reads_back_as_content() {
    assert_eq!(value("flex-basis: content", "flex-basis"), "content");
    assert_eq!(
        value("flex-basis: max-content", "flex-basis"),
        "max-content"
    );
    assert_eq!(value("flex: 1 1 content", "flex-basis"), "content");
}

fn line_names(n: &[&str]) -> TrackListItem {
    TrackListItem::LineNames(n.iter().map(|s| Arc::from(*s)).collect())
}

fn fr(v: f32) -> TrackListItem {
    TrackListItem::Track(TrackSize::Breadth(TrackBreadth::Fr(v)))
}

fn px_track(v: f32) -> TrackListItem {
    TrackListItem::Track(TrackSize::Breadth(TrackBreadth::Length(
        LengthPercentage::Px(v),
    )))
}

#[test]
fn cssom_core_24_used_track_sizes_keep_the_line_names() {
    let mut s = style();
    Arc::make_mut(&mut s.flex_grid).grid_template_columns = GridTemplate::Tracks(vec![
        line_names(&["full"]),
        px_track(100.0),
        line_names(&["main", "x"]),
        fr(1.0),
        line_names(&["end"]),
    ]);
    let used = UsedValues {
        grid_template_columns: Some(UsedGridAxis::from_sizes(vec![100.0, 300.0])),
        ..UsedValues::default()
    };
    assert_eq!(
        resolved_value(&s, "grid-template-columns", &used).as_deref(),
        Some("[full] 100px [main x] 300px [end]")
    );
    // repeat() is expanded to the tracks that were made.
    Arc::make_mut(&mut s.flex_grid).grid_template_columns = GridTemplate::Tracks(vec![
        line_names(&["a"]),
        TrackListItem::Repeat(
            RepeatCount::AutoFill,
            vec![px_track(50.0), line_names(&["b"])],
        ),
        line_names(&["z"]),
    ]);
    let used = UsedValues {
        grid_template_columns: Some(UsedGridAxis::from_sizes(vec![50.0, 50.0, 50.0])),
        ..UsedValues::default()
    };
    assert_eq!(
        resolved_value(&s, "grid-template-columns", &used).as_deref(),
        Some("[a] 50px [b] 50px [b] 50px [b z]")
    );
    // Names with no tracks (an implicit end) and no names at all.
    Arc::make_mut(&mut s.flex_grid).grid_template_rows =
        GridTemplate::Tracks(vec![px_track(10.0), px_track(20.0)]);
    let used = UsedValues {
        grid_template_rows: Some(UsedGridAxis::from_sizes(vec![10.0, 20.0])),
        ..UsedValues::default()
    };
    assert_eq!(
        resolved_value(&s, "grid-template-rows", &used).as_deref(),
        Some("10px 20px")
    );
    // Sizes with a different count than the template: sizes only.
    let used = UsedValues {
        grid_template_rows: Some(UsedGridAxis::from_sizes(vec![10.0, 20.0, 30.0])),
        ..UsedValues::default()
    };
    assert_eq!(
        resolved_value(&s, "grid-template-rows", &used).as_deref(),
        Some("10px 20px 30px")
    );
}

/// Grid 2 §7.2.6: implicit tracks before the explicit grid come first, the
/// auto repeat makes as many repetitions as layout says (not as many as
/// there are tracks left), a `none` list on a grid container lists its
/// implicit tracks, and a subgrid axis is `subgrid` with its line names.
#[test]
fn used_grid_axes_with_implicit_tracks_and_subgrids() {
    let mut s = style();
    Arc::make_mut(&mut s.flex_grid).grid_template_columns = GridTemplate::Tracks(vec![
        line_names(&["a"]),
        TrackListItem::Repeat(
            RepeatCount::AutoFit,
            vec![line_names(&["b"]), px_track(10.0)],
        ),
        line_names(&["z"]),
    ]);
    // One implicit track before the explicit grid, two repetitions, and
    // one implicit track after it.
    let used = UsedValues {
        grid_template_columns: Some(UsedGridAxis {
            sizes: vec![7.0, 10.0, 0.0, 9.0],
            leading_implicit: 1,
            auto_repeats: Some(2),
            subgrid_lines: None,
        }),
        ..UsedValues::default()
    };
    assert_eq!(
        resolved_value(&s, "grid-template-columns", &used).as_deref(),
        Some("7px [a b] 10px [b] 0px [z] 9px")
    );
    Arc::make_mut(&mut s.flex_grid).grid_template_rows = GridTemplate::None;
    let used = UsedValues {
        grid_template_rows: Some(UsedGridAxis::from_sizes(vec![5.0, 6.0])),
        ..UsedValues::default()
    };
    assert_eq!(
        resolved_value(&s, "grid-template-rows", &used).as_deref(),
        Some("5px 6px")
    );
    Arc::make_mut(&mut s.flex_grid).grid_template_columns =
        GridTemplate::Subgrid(vec![SubgridLineNames::Names(vec![Arc::from("x")])]);
    let used = UsedValues {
        grid_template_columns: Some(UsedGridAxis {
            sizes: vec![1.0, 1.0],
            subgrid_lines: Some(vec![vec![Arc::from("x")], vec![], vec![]]),
            ..UsedGridAxis::default()
        }),
        ..UsedValues::default()
    };
    assert_eq!(
        resolved_value(&s, "grid-template-columns", &used).as_deref(),
        Some("subgrid [x] [] []")
    );
}

#[test]
fn cssom_core_25_identifiers_in_resolved_values_are_escaped() {
    let mut s = style();
    Arc::make_mut(&mut s.flex_grid).grid_template_columns =
        GridTemplate::Tracks(vec![line_names(&["a.b", "1x"]), fr(1.0)]);
    assert_eq!(
        resolved(&s, "grid-template-columns").as_deref(),
        Some("[a\\.b \\31 x] 1fr")
    );
    Arc::make_mut(&mut s.content).counter_reset = Arc::from(vec![CounterChange {
        name: Arc::from("a.b"),
        value: 0,
    }]);
    assert_eq!(resolved(&s, "counter-reset").as_deref(), Some("a\\.b 0"));
    Arc::make_mut(&mut s.content).content = Content::Items(vec![
        ContentItem::Attr(Arc::from("a.b")),
        ContentItem::Counter(Arc::from("c.d"), ListStyleType::Other(Arc::from("e.f"))),
        ContentItem::Counters(Arc::from("g.h"), Arc::from("."), ListStyleType::Decimal),
    ]);
    assert_eq!(
        resolved(&s, "content").as_deref(),
        Some("attr(a\\.b) counter(c\\.d, e\\.f) counters(g\\.h, \".\")")
    );
    Arc::make_mut(&mut s.inherited).list_style_type = ListStyleType::Other(Arc::from("a.b"));
    assert_eq!(resolved(&s, "list-style-type").as_deref(), Some("a\\.b"));
}

/// CSS Color 4 "serializing <color> values": a specified color given as a
/// keyword (named color, `transparent`, `currentcolor`, system color)
/// reads back as the keyword in ASCII lowercase; hex and functional forms
/// keep the `rgb()` serialization.
#[test]
fn keyword_colors_read_back_as_the_keyword() {
    assert_eq!(value("color: Red", "color"), "red");
    assert_eq!(value("color: ReBeccaPurple", "color"), "rebeccapurple");
    assert_eq!(value("color: TRANSPARENT", "color"), "transparent");
    assert_eq!(value("color: CurrentColor", "color"), "currentcolor");
    assert_eq!(value("color: ButtonFace", "color"), "buttonface");
    assert_eq!(value("color: CanvasText", "color"), "canvastext");
    assert_eq!(value("color: -WebKit-Link", "color"), "-webkit-link");
    assert_eq!(value("color: #F00", "color"), "rgb(255, 0, 0)");
    assert_eq!(value("color: rgb(255 0 0)", "color"), "rgb(255, 0, 0)");
    assert_eq!(value("color: rgba(0 0 0 / 0)", "color"), "rgba(0, 0, 0, 0)");
    assert_eq!(value("color: hsl(0 100% 50%)", "color"), "rgb(255, 0, 0)");
    // Longhands and shorthands that contain colors.
    assert_eq!(value("background-color: Blue", "background-color"), "blue");
    assert_eq!(value("border: 1px Solid RED", "border"), "1px solid red");
    assert_eq!(value("border: 1px solid RED", "border-top-color"), "red");
    assert_eq!(
        value("border-color: Red #00f GREEN", "border-color"),
        "red rgb(0, 0, 255) green"
    );
    assert_eq!(
        value("outline: 1px solid Teal", "outline"),
        "1px solid teal"
    );
    assert_eq!(value("background: Red", "background"), "red");
    assert_eq!(
        value("background: url(a.png) Red", "background"),
        "url(\"a.png\") red"
    );
    assert_eq!(
        value(
            "background: linear-gradient(Red, Transparent 50%, #00f)",
            "background"
        ),
        "linear-gradient(red, transparent 50%, rgb(0, 0, 255))"
    );
    assert_eq!(
        value(
            "box-shadow: 1px 2px 3px Blue, inset 0 0 1px Currentcolor",
            "box-shadow"
        ),
        "blue 1px 2px 3px, currentcolor 0px 0px 1px inset"
    );
    assert_eq!(
        value("text-shadow: 1px 1px Gray", "text-shadow"),
        "gray 1px 1px"
    );
    assert_eq!(
        value("text-decoration: Underline WAVY Red", "text-decoration"),
        "underline wavy red"
    );
    assert_eq!(value("caret-color: Red", "caret-color"), "red");
    assert_eq!(value("accent-color: Red", "accent-color"), "red");
    assert_eq!(
        value("color: light-dark(Red, #00f)", "color"),
        "light-dark(red, rgb(0, 0, 255))"
    );
    assert_eq!(
        value("color: color-mix(in srgb, Red 25%, currentcolor)", "color"),
        "color-mix(in srgb, red 25%, currentcolor 75%)"
    );
    // css_text keeps the keyword too.
    assert_eq!(
        block("color: RED; background-color: #fff").css_text(),
        "color: red; background-color: rgb(255, 255, 255);"
    );
}
