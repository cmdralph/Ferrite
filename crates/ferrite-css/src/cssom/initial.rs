//! The initial value of every longhand, in the canonical serialization
//! (so `border-width: medium` reads as `3px`, the way the parser stores it).
//! Shorthands that leave a longhand out reset it to this value; shorthand
//! serialization omits parts that equal it.

use crate::properties::longhands::L;

/// The canonical text of the initial value of `l`.
pub(crate) fn initial_text(l: L) -> &'static str {
    initial_text_of(l.name())
}

fn initial_text_of(name: &str) -> &'static str {
    // Logical longhands share the initial value of their physical twin.
    if name.starts_with("margin-") {
        return "0px";
    }
    if name.starts_with("padding-") || name.starts_with("scroll-margin-") {
        return "0px";
    }
    if name.starts_with("scroll-padding-") {
        return "auto";
    }
    if name.starts_with("border-") && name.ends_with("-radius") {
        return "0px";
    }
    if name.starts_with("border-") && name.ends_with("-width") && !name.starts_with("border-image")
    {
        return "3px";
    }
    if name.starts_with("border-") && name.ends_with("-style") {
        return "none";
    }
    if name.starts_with("border-") && name.ends_with("-color") {
        return "currentcolor";
    }
    match name {
        "color" => "rgb(0, 0, 0)",
        "font-family" => "serif",
        "font-size" => "medium",
        "font-weight" => "400",
        "font-style"
        | "font-stretch"
        | "font-variant-caps"
        | "font-variant-ligatures"
        | "font-variant-numeric"
        | "font-variant-east-asian"
        | "font-variant-position"
        | "font-variant-alternates"
        | "font-variant-emoji"
        | "font-feature-settings"
        | "font-variation-settings"
        | "font-kerning"
        | "font-language-override"
        | "font-palette"
        | "line-height"
        | "letter-spacing"
        | "word-spacing"
        | "word-break"
        | "overflow-wrap"
        | "paint-order"
        | "content"
        | "unicode-bidi"
        | "justify-content"
        | "align-content"
        | "align-items"
        | "justify-items"
        | "row-gap"
        | "column-gap"
        | "transition-behavior"
        | "animation-direction"
        | "scroll-snap-stop"
        | "-webkit-box-direction"
        | "background-blend-mode"
        | "mix-blend-mode" => "normal",
        "font-size-adjust"
        | "text-transform"
        | "text-shadow"
        | "list-style-image"
        | "text-emphasis-style"
        | "hanging-punctuation"
        | "float"
        | "clear"
        | "max-width"
        | "max-height"
        | "max-inline-size"
        | "max-block-size"
        | "transform"
        | "translate"
        | "rotate"
        | "scale"
        | "perspective"
        | "filter"
        | "backdrop-filter"
        | "contain"
        | "contain-intrinsic-width"
        | "contain-intrinsic-height"
        | "container-name"
        | "clip-path"
        | "mask-image"
        | "mask-border-source"
        | "resize"
        | "scroll-snap-type"
        | "scroll-snap-align"
        | "column-span"
        | "-webkit-line-clamp"
        | "white-space-trim"
        | "counter-reset"
        | "counter-increment"
        | "counter-set"
        | "outline-style"
        | "border-image-source"
        | "box-shadow"
        | "background-image"
        | "text-decoration-line"
        | "grid-template-rows"
        | "grid-template-columns"
        | "grid-template-areas"
        | "animation-name"
        | "animation-fill-mode" => "none",
        "font-synthesis-weight"
        | "font-synthesis-style"
        | "font-synthesis-small-caps"
        | "font-synthesis-position"
        | "font-optical-sizing"
        | "text-align-last"
        | "text-justify"
        | "text-wrap-style"
        | "line-break"
        | "hyphenate-character"
        | "text-size-adjust"
        | "text-underline-position"
        | "text-underline-offset"
        | "text-decoration-skip-ink"
        | "text-decoration-thickness"
        | "cursor"
        | "pointer-events"
        | "quotes"
        | "image-rendering"
        | "caret-color"
        | "accent-color"
        | "scrollbar-color"
        | "forced-color-adjust"
        | "text-rendering"
        | "-webkit-font-smoothing"
        | "z-index"
        | "top"
        | "right"
        | "bottom"
        | "left"
        | "inset-block-start"
        | "inset-block-end"
        | "inset-inline-start"
        | "inset-inline-end"
        | "width"
        | "height"
        | "min-width"
        | "min-height"
        | "inline-size"
        | "block-size"
        | "min-inline-size"
        | "min-block-size"
        | "aspect-ratio"
        | "isolation"
        | "user-select"
        | "appearance"
        | "touch-action"
        | "scroll-behavior"
        | "overscroll-behavior-x"
        | "overscroll-behavior-y"
        | "scrollbar-gutter"
        | "scrollbar-width"
        | "overflow-anchor"
        | "break-before"
        | "break-after"
        | "break-inside"
        | "column-count"
        | "column-width"
        | "will-change"
        | "clip"
        | "mask-size"
        | "mask-border-width"
        | "background-size"
        | "flex-basis"
        | "align-self"
        | "justify-self"
        | "grid-auto-rows"
        | "grid-auto-columns"
        | "grid-row-start"
        | "grid-row-end"
        | "grid-column-start"
        | "grid-column-end"
        | "table-layout" => "auto",
        "print-color-adjust" => "economy",
        "color-scheme" => "normal",
        "image-orientation" => "from-image",
        "text-align" => "start",
        "text-indent"
        | "border-spacing"
        | "outline-offset"
        | "overflow-clip-margin"
        | "-webkit-text-stroke-width" => "0px",
        "tab-size" => "8",
        "direction" => "ltr",
        "writing-mode" => "horizontal-tb",
        "text-orientation" => "mixed",
        "visibility" | "backface-visibility" | "content-visibility" => "visible",
        "white-space-collapse" => "collapse",
        "text-wrap-mode" => "wrap",
        "flex-wrap" => "nowrap",
        "list-style-type" => "disc",
        "list-style-position" => "outside",
        "border-collapse" => "separate",
        "caption-side" => "top",
        "empty-cells" => "show",
        "-webkit-text-fill-color"
        | "-webkit-text-stroke-color"
        | "text-emphasis-color"
        | "outline-color"
        | "text-decoration-color"
        | "column-rule-color" => "currentcolor",
        "text-emphasis-position" => "over right",
        "orphans" | "widows" => "2",
        "ruby-position" => "alternate",
        "-webkit-tap-highlight-color" => "rgba(0, 0, 0, 0.4)",
        "display" => "inline",
        "position" => "static",
        "box-sizing" => "content-box",
        "overflow-x" | "overflow-y" | "overflow-inline" | "overflow-block" => "visible",
        "vertical-align" => "baseline",
        "opacity" | "zoom" | "flex-shrink" | "animation-iteration-count" | "border-image-width" => {
            "1"
        }
        "transform-origin" | "perspective-origin" | "object-position" => "50% 50%",
        "transform-box" => "view-box",
        "transform-style" => "flat",
        "object-fit" => "fill",
        "container-type" => "normal",
        "mask-mode" => "match-source",
        "mask-repeat" | "background-repeat" => "repeat",
        "mask-position" | "background-position-x" | "background-position-y" => "0%",
        "mask-clip" | "mask-origin" | "background-clip" => "border-box",
        "mask-composite" => "add",
        "mask-type" => "luminance",
        "mask-border-slice"
        | "mask-border-outset"
        | "border-image-outset"
        | "flex-grow"
        | "order" => "0",
        "mask-border-repeat" | "border-image-repeat" => "stretch",
        "mask-border-mode" => "alpha",
        "box-decoration-break" => "slice",
        "column-fill" => "balance",
        "field-sizing" => "fixed",
        "column-rule-width" => "medium",
        "column-rule-style" => "none",
        "outline-width" => "3px",
        "border-image-slice" => "100%",
        "background-color" => "rgba(0, 0, 0, 0)",
        "background-attachment" => "scroll",
        "background-origin" => "padding-box",
        "text-decoration-style" => "solid",
        "text-overflow" => "clip",
        "flex-direction" => "row",
        "grid-auto-flow" => "row",
        "transition-property" => "all",
        "transition-duration" | "transition-delay" | "animation-duration" | "animation-delay" => {
            "0s"
        }
        "transition-timing-function" | "animation-timing-function" => "ease",
        "animation-play-state" => "running",
        _ => "none",
    }
}
