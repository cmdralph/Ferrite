//! Responsive image source selection (HTML §4.8.4.3 "Processing model"):
//! parsing `srcset` (§4.8.4.3.10) and `sizes` (§4.8.4.3.11), building the
//! source set from `<picture>`'s `<source>` elements or the `<img>`
//! ("update the source set"), normalizing densities (§4.8.4.3.12) and
//! selecting a source for the device pixel ratio (§4.8.4.3.7).

use ferrite_css::Device;
use ferrite_dom::{Document, NodeId, atoms};
use ferrite_gfx::compat::{CompatArea, report};

use crate::media::{length_px, media_condition_matches, media_list_matches};

/// Maximum candidates kept from one `srcset` (hostile pages).
const MAX_CANDIDATES: usize = 256;

/// One image candidate string (HTML §4.8.4.3.10).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ImageCandidate {
    pub url: String,
    pub width: Option<u32>,
    pub density: Option<f32>,
}

/// The selected source: the (unresolved) URL and its pixel density.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SelectedSource {
    pub url: String,
    pub density: f32,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')
}

/// HTML §4.8.4.3.10 "parse a srcset attribute".
pub(crate) fn parse_srcset(input: &str) -> Vec<ImageCandidate> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut pos = 0;
    let mut candidates = Vec::new();
    loop {
        // Splitting loop: skip ASCII whitespace and commas.
        while pos < len && bytes.get(pos).is_some_and(|&b| is_ws(b) || b == b',') {
            pos += 1;
        }
        if pos >= len || candidates.len() >= MAX_CANDIDATES {
            return candidates;
        }
        let start = pos;
        while pos < len && bytes.get(pos).is_some_and(|&b| !is_ws(b)) {
            pos += 1;
        }
        let mut url = input.get(start..pos).unwrap_or("");
        let mut descriptors: Vec<String> = Vec::new();
        if url.ends_with(',') {
            url = url.trim_end_matches(',');
        } else {
            // Descriptor tokenizer.
            while pos < len && bytes.get(pos).is_some_and(|&b| is_ws(b)) {
                pos += 1;
            }
            #[derive(PartialEq)]
            enum State {
                In,
                Parens,
                After,
            }
            let mut state = State::In;
            let mut current = String::new();
            let rest = input.get(pos..).unwrap_or("");
            let mut chars = rest.char_indices().peekable();
            let mut consumed = rest.len();
            while let Some(&(i, c)) = chars.peek() {
                match state {
                    State::In => {
                        if c.is_ascii() && is_ws(c as u8) {
                            if !current.is_empty() {
                                descriptors.push(std::mem::take(&mut current));
                            }
                            state = State::After;
                        } else if c == ',' {
                            if !current.is_empty() {
                                descriptors.push(std::mem::take(&mut current));
                            }
                            consumed = i + 1;
                            break;
                        } else if c == '(' {
                            current.push(c);
                            state = State::Parens;
                        } else {
                            current.push(c);
                        }
                        chars.next();
                    }
                    State::Parens => {
                        current.push(c);
                        if c == ')' {
                            state = State::In;
                        }
                        chars.next();
                    }
                    State::After => {
                        if c.is_ascii() && is_ws(c as u8) {
                            chars.next();
                        } else {
                            // Reconsume in the "in descriptor" state.
                            state = State::In;
                        }
                    }
                }
                if descriptors.len() > 16 {
                    break;
                }
            }
            if chars.peek().is_none() && !current.is_empty() {
                descriptors.push(current);
            }
            pos += consumed;
        }
        if let Some(candidate) = parse_descriptors(url, &descriptors) {
            candidates.push(candidate);
        }
    }
}

/// Steps 13-15 of "parse a srcset attribute": interpret the descriptors.
fn parse_descriptors(url: &str, descriptors: &[String]) -> Option<ImageCandidate> {
    if url.is_empty() {
        return None;
    }
    let mut width = None;
    let mut density = None;
    let mut height = None;
    for d in descriptors {
        let (value, kind) = d.split_at(d.len().checked_sub(1)?);
        match kind {
            "w" => {
                if width.is_some() || density.is_some() {
                    return None;
                }
                let n = parse_non_negative_integer(value)?;
                if n == 0 {
                    return None;
                }
                width = Some(n);
            }
            "x" => {
                if width.is_some() || density.is_some() || height.is_some() {
                    return None;
                }
                let n = parse_float(value)?;
                if n < 0.0 {
                    return None;
                }
                density = Some(n);
            }
            "h" => {
                if height.is_some() || density.is_some() {
                    return None;
                }
                let n = parse_non_negative_integer(value)?;
                if n == 0 {
                    return None;
                }
                height = Some(n);
            }
            _ => return None,
        }
    }
    if height.is_some() && width.is_none() {
        return None;
    }
    Some(ImageCandidate {
        url: url.to_string(),
        width,
        density,
    })
}

/// HTML §2.3.4.1 "valid non-negative integer".
fn parse_non_negative_integer(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Saturate absurd widths instead of rejecting them.
    Some(
        s.parse::<u64>()
            .map_or(u32::MAX, |v| v.min(u64::from(u32::MAX)) as u32),
    )
}

/// HTML §2.3.4.3 "valid floating-point number".
fn parse_float(s: &str) -> Option<f32> {
    let b = s.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let int_start = i;
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    let has_int = i > int_start;
    let mut has_frac = false;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let frac_start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        has_frac = i > frac_start;
        if !has_frac {
            return None;
        }
    }
    if !has_int && !has_frac {
        return None;
    }
    if matches!(b.get(i), Some(b'e') | Some(b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'-') | Some(b'+')) {
            i += 1;
        }
        let exp_start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// HTML §4.8.4.3.11 "parse a sizes attribute": the source size in CSS px.
pub(crate) fn parse_sizes(sizes: Option<&str>, device: &Device) -> f32 {
    let vw = device.viewport.width.max(0.0);
    let Some(sizes) = sizes else {
        return vw;
    };
    for entry in split_commas(sizes).into_iter().take(64) {
        let entry = entry.trim_matches(|c: char| c.is_ascii_whitespace());
        if entry.is_empty() || entry.eq_ignore_ascii_case("auto") {
            // `auto` needs lazy-loading layout integration (not in M2).
            continue;
        }
        let (rest, last) = match entry.rfind(|c: char| c.is_ascii_whitespace()) {
            Some(i) if !entry.ends_with(')') => (
                entry.get(..i).unwrap_or(""),
                entry.get(i + 1..).unwrap_or(""),
            ),
            _ => ("", entry),
        };
        if last.ends_with(')') {
            // A math function or a bare media condition: not supported here.
            if last.contains("calc(")
                || last.contains("min(")
                || last.contains("max(")
                || last.contains("clamp(")
            {
                report(
                    CompatArea::Html,
                    "sizes with math functions (entry skipped)",
                    entry,
                );
            }
            continue;
        }
        let Some(size) = sizes_length(last, device) else {
            continue;
        };
        let condition = rest.trim();
        if condition.is_empty() {
            return size;
        }
        if media_condition_matches(condition, device) == Some(true) {
            return size;
        }
    }
    vw
}

fn split_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(s.get(start..i).unwrap_or(""));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(s.get(start..).unwrap_or(""));
    out
}

/// A non-negative `<length>` for `sizes` (viewport units allowed).
fn sizes_length(s: &str, device: &Device) -> Option<f32> {
    let split = s
        .find(|c: char| c.is_ascii_alphabetic() || c == '%')
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n = parse_float(num)?;
    if n < 0.0 {
        return None;
    }
    let unit = unit.to_ascii_lowercase();
    let vw = device.viewport.width / 100.0;
    let vh = device.viewport.height / 100.0;
    let px = match unit.as_str() {
        "vw" | "svw" | "lvw" | "dvw" => n * vw,
        "vh" | "svh" | "lvh" | "dvh" => n * vh,
        "vmin" => n * vw.min(vh),
        "vmax" => n * vw.max(vh),
        _ => length_px(n, &unit)?,
    };
    px.is_finite().then_some(px)
}

/// Whether `<source type>` names an image format we decode.
pub(crate) fn is_supported_image_type(mime: &str) -> bool {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "image/png"
            | "image/apng"
            | "image/jpeg"
            | "image/jpg"
            | "image/pjpeg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
    )
}

/// §4.8.4.3.12 + §4.8.4.3.7: normalize densities, then pick the first
/// candidate (by ascending density, duplicates dropped) whose density is
/// at least the device pixel ratio, else the densest.
pub(crate) fn select_from_set(
    candidates: &[ImageCandidate],
    source_size: f32,
    dpr: f32,
) -> Option<SelectedSource> {
    let mut normalized: Vec<(f32, &str)> = Vec::with_capacity(candidates.len());
    for c in candidates {
        let density = match (c.density, c.width) {
            (Some(d), _) => d,
            (None, Some(w)) if source_size > 0.0 => w as f32 / source_size,
            (None, Some(_)) => f32::INFINITY,
            (None, None) => 1.0,
        };
        if normalized.iter().any(|(d, _)| *d == density) {
            continue;
        }
        normalized.push((density, &c.url));
    }
    normalized.sort_by(|a, b| a.0.total_cmp(&b.0));
    let dpr = if dpr.is_finite() && dpr > 0.0 {
        dpr
    } else {
        1.0
    };
    let (density, url) = normalized
        .iter()
        .find(|(d, _)| *d >= dpr)
        .or_else(|| normalized.last())?;
    Some(SelectedSource {
        url: (*url).to_string(),
        density: *density,
    })
}

/// "Create a source set" (§4.8.4.3.? within "update the source set").
fn source_set(srcset: Option<&str>, default_source: Option<&str>) -> Vec<ImageCandidate> {
    let mut set = srcset.map(parse_srcset).unwrap_or_default();
    if let Some(src) = default_source.filter(|s| !s.is_empty())
        && !set.iter().any(|c| c.density == Some(1.0))
        && !set.iter().any(|c| c.width.is_some())
    {
        set.push(ImageCandidate {
            url: src.to_string(),
            width: None,
            density: None,
        });
    }
    set
}

/// "Update the source set" for `img` and select a source: the `<source>`
/// siblings before it in a `<picture>` parent first (with `media` and
/// `type` checks), then the `img`'s own `srcset`/`src`.
pub(crate) fn select_image_source(
    doc: &Document,
    img: NodeId,
    device: &Device,
) -> Option<SelectedSource> {
    let el = doc.element(img)?;
    if let Some(parent) = doc.parent(img)
        && doc.is_html_element(parent, &atoms::PICTURE)
    {
        for child in doc.element_children(parent).take(256) {
            if child == img {
                break;
            }
            if !doc.is_html_element(child, &atoms::SOURCE) {
                continue;
            }
            let Some(source) = doc.element(child) else {
                continue;
            };
            let Some(srcset) = source.get_attr(&atoms::SRCSET) else {
                continue;
            };
            let set = parse_srcset(srcset);
            if set.is_empty() {
                continue;
            }
            if let Some(media) = source.get_attr(&atoms::MEDIA)
                && !media_list_matches(media, device)
            {
                continue;
            }
            if let Some(ty) = source.get_attr(&atoms::TYPE)
                && !ty.trim().is_empty()
                && !is_supported_image_type(ty)
            {
                continue;
            }
            let size = parse_sizes(source.get_attr(&atoms::SIZES), device);
            if let Some(selected) = select_from_set(&set, size, device.device_pixel_ratio) {
                return Some(selected);
            }
        }
    }
    let set = source_set(el.get_attr(&atoms::SRCSET), el.get_attr(&atoms::SRC));
    let size = parse_sizes(el.get_attr(&atoms::SIZES), device);
    select_from_set(&set, size, device.device_pixel_ratio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::Size;

    fn c(url: &str, width: Option<u32>, density: Option<f32>) -> ImageCandidate {
        ImageCandidate {
            url: url.to_string(),
            width,
            density,
        }
    }

    #[test]
    fn srcset_parsing() {
        assert_eq!(
            parse_srcset("a.png 1x, b.png 2x"),
            vec![c("a.png", None, Some(1.0)), c("b.png", None, Some(2.0))]
        );
        // A comma inside a URL (no whitespace) belongs to the URL.
        assert_eq!(
            parse_srcset("  a.png,b.png 100w ,, c.png 1.5x"),
            vec![
                c("a.png,b.png", Some(100), None),
                c("c.png", None, Some(1.5))
            ]
        );
        assert_eq!(
            parse_srcset("a.png, b.png 100w"),
            vec![c("a.png", None, None), c("b.png", Some(100), None)]
        );
        // Commas inside URLs and descriptors with parentheses.
        assert_eq!(
            parse_srcset("data:image/png;base64,AAAA 2x"),
            vec![c("data:image/png;base64,AAAA", None, Some(2.0))]
        );
        assert_eq!(parse_srcset("a.png 1x 2x, b.png 0w, c.png foo"), vec![]);
        assert_eq!(
            parse_srcset("a.png 10w 20h"),
            vec![c("a.png", Some(10), None)]
        );
        assert_eq!(parse_srcset("a.png 20h"), vec![]);
        assert_eq!(parse_srcset("a.png (x) 2x"), vec![]);
        assert_eq!(
            parse_srcset("a.png 1e1x"),
            vec![c("a.png", None, Some(10.0))]
        );
        assert_eq!(parse_srcset(""), vec![]);
        assert_eq!(parse_srcset(",,,"), vec![]);
        let hostile = "x 1x,".repeat(100_000);
        assert_eq!(parse_srcset(&hostile).len(), MAX_CANDIDATES);
    }

    #[test]
    fn sizes_parsing() {
        let d = Device {
            viewport: Size::new(800.0, 600.0),
            ..Device::default()
        };
        assert_eq!(parse_sizes(None, &d), 800.0);
        assert_eq!(parse_sizes(Some("50vw"), &d), 400.0);
        assert_eq!(
            parse_sizes(Some("(max-width: 600px) 100vw, 300px"), &d),
            300.0
        );
        assert_eq!(
            parse_sizes(Some("(min-width: 600px) 20em, 300px"), &d),
            320.0
        );
        assert_eq!(parse_sizes(Some("calc(100vw - 10px), 200px"), &d), 200.0);
        assert_eq!(parse_sizes(Some("-1px, bogus, "), &d), 800.0);
    }

    #[test]
    fn selection_by_density() {
        let set = vec![
            c("1.png", None, None),
            c("2.png", None, Some(2.0)),
            c("3.png", None, Some(3.0)),
        ];
        assert_eq!(
            select_from_set(&set, 100.0, 1.0).map(|s| s.url).as_deref(),
            Some("1.png")
        );
        assert_eq!(
            select_from_set(&set, 100.0, 1.5).map(|s| s.url).as_deref(),
            Some("2.png")
        );
        assert_eq!(
            select_from_set(&set, 100.0, 4.0).map(|s| s.url).as_deref(),
            Some("3.png")
        );
        let widths = vec![c("s.png", Some(400), None), c("l.png", Some(1600), None)];
        // 400/800 = 0.5x, 1600/800 = 2x.
        let s = select_from_set(&widths, 800.0, 1.0);
        assert_eq!(
            s,
            Some(SelectedSource {
                url: "l.png".into(),
                density: 2.0
            })
        );
        let s = select_from_set(&widths, 200.0, 1.0);
        assert_eq!(
            s,
            Some(SelectedSource {
                url: "s.png".into(),
                density: 2.0
            })
        );
        assert_eq!(select_from_set(&[], 1.0, 1.0), None);
    }

    #[test]
    fn picture_sources() {
        let html = "<picture><source srcset=a.avif type=image/avif>\
                    <source srcset=n.webp media='(max-width: 100px)'>\
                    <source srcset=w.webp type=image/webp><img src=f.png></picture>\
                    <img src=plain.png srcset='big.png 2x'>";
        let doc = ferrite_html::parse_document(html, &ferrite_html::ParseOptions::default());
        let imgs: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|&n| doc.is_html_element(n, &atoms::IMG))
            .collect();
        let d = Device::default();
        let first = select_image_source(&doc, imgs[0], &d).map(|s| s.url);
        assert_eq!(first.as_deref(), Some("w.webp"));
        let second = select_image_source(&doc, imgs[1], &d).map(|s| s.url);
        assert_eq!(second.as_deref(), Some("plain.png"));
        let hidpi = Device {
            device_pixel_ratio: 2.0,
            ..Device::default()
        };
        let second = select_image_source(&doc, imgs[1], &hidpi);
        assert_eq!(
            second,
            Some(SelectedSource {
                url: "big.png".into(),
                density: 2.0
            })
        );
    }
}
