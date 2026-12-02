//! Generated content (CSS Generated Content 3 §1–§4: `content`, `quotes`),
//! counters and list markers (CSS Lists 3 §3–§4: `counter-*`,
//! `list-style-type`).

use std::sync::Arc;

use ferrite_gfx::compat::{CompatArea, report};

use super::grid::parse_custom_ident;
use super::image::{SpecImage, parse_image};
use super::input::{Input, MAX_LIST_ITEMS, PResult, ParseError};
use super::numeric::{SpecNumber, parse_integer};
use super::{CompCx, ParseCx};
use crate::computed::Quotes;
use crate::values::{Content, ContentItem, CounterChange, ListStyleType, ReversedCounterReset};

/// One specified `counter-*` entry.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpecCounter {
    pub name: Arc<str>,
    pub value: Option<SpecNumber>,
    /// Written `reversed(<counter-name>)` (`counter-reset` only).
    pub reversed: bool,
}

const COUNTER_STYLES: &[(&str, ListStyleType)] = &[
    ("disc", ListStyleType::Disc),
    ("circle", ListStyleType::Circle),
    ("square", ListStyleType::Square),
    ("decimal", ListStyleType::Decimal),
    ("decimal-leading-zero", ListStyleType::DecimalLeadingZero),
    ("lower-roman", ListStyleType::LowerRoman),
    ("upper-roman", ListStyleType::UpperRoman),
    ("lower-alpha", ListStyleType::LowerAlpha),
    ("upper-alpha", ListStyleType::UpperAlpha),
    ("lower-greek", ListStyleType::LowerGreek),
    ("lower-latin", ListStyleType::LowerLatin),
    ("upper-latin", ListStyleType::UpperLatin),
    ("disclosure-open", ListStyleType::DisclosureOpen),
    ("disclosure-closed", ListStyleType::DisclosureClosed),
];

/// `<counter-style> = <counter-style-name> | symbols()` (CSS Counter
/// Styles 3 §6). Predefined styles we do not implement become
/// [`ListStyleType::Other`] (rendered as decimal) and are reported.
pub(crate) fn parse_counter_style(i: &mut Input<'_>) -> PResult<ListStyleType> {
    if let Some(name) = i.peek_function_name()
        && name.eq_ignore_ascii_case("symbols")
    {
        report(CompatArea::Css, "symbols() counter style", "");
        return Err(ParseError);
    }
    if let Some(s) = i.peek_ident()
        && let Some((_, t)) = COUNTER_STYLES
            .iter()
            .find(|(k, _)| s.eq_ignore_ascii_case(k))
    {
        i.next();
        return Ok(t.clone());
    }
    let name = parse_custom_ident(i, &["none"])?;
    report(
        CompatArea::Css,
        "counter style",
        &format!("{name} rendered as decimal"),
    );
    Ok(ListStyleType::Other(name))
}

/// `list-style-type: <counter-style> | <string> | none` (Lists 3 §3.2).
pub(crate) fn parse_list_style_type(i: &mut Input<'_>) -> PResult<ListStyleType> {
    if i.try_ident("none") {
        return Ok(ListStyleType::None);
    }
    if let Ok(s) = i.try_parse(|i| i.expect_string()) {
        return Ok(ListStyleType::String(Arc::from(s)));
    }
    parse_counter_style(i)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecContentItem {
    Plain(ContentItem),
    Image(SpecImage),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecContent {
    Normal,
    None,
    Items(Vec<SpecContentItem>),
}

impl SpecContent {
    pub(crate) fn compute(&self, cx: &CompCx<'_>) -> Content {
        match self {
            SpecContent::Normal => Content::Normal,
            SpecContent::None => Content::None,
            SpecContent::Items(items) => Content::Items(
                items
                    .iter()
                    .filter_map(|it| match it {
                        SpecContentItem::Plain(p) => Some(p.clone()),
                        SpecContentItem::Image(img) => img.compute(cx).map(ContentItem::Image),
                    })
                    .collect(),
            ),
        }
    }
}

/// `content: normal | none | [ <content-replacement> | <content-list> ] [
/// / [ <string> | <counter> | <attr()> ]+ ]?` (Generated Content 3 §1).
/// The alternative text after `/` is parsed and not used.
pub(crate) fn parse_content(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecContent> {
    if i.try_ident("normal") {
        return Ok(SpecContent::Normal);
    }
    if i.try_ident("none") {
        return Ok(SpecContent::None);
    }
    let mut items = Vec::new();
    while let Ok(it) = parse_content_item(i, cx, true) {
        items.push(it);
        if items.len() > MAX_LIST_ITEMS {
            return Err(ParseError);
        }
    }
    if items.is_empty() {
        return Err(ParseError);
    }
    if i.try_delim('/') {
        let mut alt = 0;
        while parse_content_item(i, cx, false).is_ok() {
            alt += 1;
        }
        if alt == 0 {
            return Err(ParseError);
        }
    }
    Ok(SpecContent::Items(items))
}

fn parse_content_item(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    allow_image_quotes: bool,
) -> PResult<SpecContentItem> {
    if let Ok(s) = i.try_parse(|i| i.expect_string()) {
        return Ok(SpecContentItem::Plain(ContentItem::String(Arc::from(s))));
    }
    if allow_image_quotes
        && let Some(q) = i.try_keyword(&[
            ("open-quote", 0u8),
            ("close-quote", 1),
            ("no-open-quote", 2),
            ("no-close-quote", 3),
        ])
    {
        return Ok(SpecContentItem::Plain(match q {
            0 => ContentItem::OpenQuote,
            1 => ContentItem::CloseQuote,
            2 => ContentItem::NoOpenQuote,
            _ => ContentItem::NoCloseQuote,
        }));
    }
    if let Some(name) = i.peek_function_name() {
        let lname = name.to_ascii_lowercase();
        match lname.as_str() {
            "counter" => {
                let (_, args) = i.expect_function()?;
                return Input::parse_nested(args, |a| {
                    let n = parse_custom_ident(a, &["none"])?;
                    let style = if a.try_comma() {
                        parse_list_style_type(a)?
                    } else {
                        ListStyleType::Decimal
                    };
                    Ok(SpecContentItem::Plain(ContentItem::Counter(n, style)))
                });
            }
            "counters" => {
                let (_, args) = i.expect_function()?;
                return Input::parse_nested(args, |a| {
                    let n = parse_custom_ident(a, &["none"])?;
                    a.expect_comma()?;
                    let sep = Arc::from(a.expect_string()?);
                    let style = if a.try_comma() {
                        parse_list_style_type(a)?
                    } else {
                        ListStyleType::Decimal
                    };
                    Ok(SpecContentItem::Plain(ContentItem::Counters(n, sep, style)))
                });
            }
            "attr" => {
                let (_, args) = i.expect_function()?;
                return Input::parse_nested(args, |a| {
                    let n = a.expect_ident()?;
                    if !a.is_exhausted() {
                        report(
                            CompatArea::Css,
                            "attr() with type or fallback",
                            "only attr(name) is used",
                        );
                        while a.next().is_some() {}
                    }
                    Ok(SpecContentItem::Plain(ContentItem::Attr(Arc::from(n))))
                });
            }
            "leader" | "target-counter" | "target-counters" | "target-text" | "content"
            | "string" => {
                report(CompatArea::Css, "content function", name);
                return Err(ParseError);
            }
            _ => {}
        }
    }
    if allow_image_quotes {
        return parse_image(i, cx).map(SpecContentItem::Image);
    }
    Err(ParseError)
}

/// `quotes: auto | none | match-parent | [ <string> <string> ]+`
/// (Generated Content 3 §3.1). `None` = auto; `Some(empty)` = none.
pub(crate) fn parse_quotes(i: &mut Input<'_>) -> PResult<Option<Quotes>> {
    if i.try_ident("auto") || i.try_ident("match-parent") {
        return Ok(None);
    }
    if i.try_ident("none") {
        return Ok(Some(Arc::from(Vec::new())));
    }
    let mut pairs = Vec::new();
    while let Ok(open) = i.try_parse(|i| i.expect_string()) {
        let close = i.expect_string()?;
        pairs.push((Arc::from(open), Arc::from(close)));
        if pairs.len() > MAX_LIST_ITEMS {
            return Err(ParseError);
        }
    }
    if pairs.is_empty() {
        return Err(ParseError);
    }
    Ok(Some(Arc::from(pairs)))
}

/// `counter-reset: [ <counter-name> <integer>? | <reversed-counter-name>
/// <integer>? ]+ | none` and `counter-increment`/`counter-set: [
/// <counter-name> <integer>? ]+ | none` (CSS Lists 3 §4.1–§4.3;
/// `<reversed-counter-name> = reversed( <counter-name> )` only in
/// `counter-reset`).
pub(crate) fn parse_counters(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    allow_reversed: bool,
) -> PResult<Vec<SpecCounter>> {
    if i.try_ident("none") {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    loop {
        let reversed = allow_reversed
            && i.peek_function_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("reversed"));
        let name = if reversed {
            let (_, args) = i.expect_function()?;
            let name = Input::parse_nested(args, |a| parse_custom_ident(a, &["none"]))?;
            if &*name != "list-item" {
                // Layout counts down only `list-item` (the HTML `<ol
                // reversed>` case); other reversed counters are reset
                // normally there.
                report(
                    CompatArea::Css,
                    "reversed() counters other than list-item",
                    "counted upwards",
                );
            }
            name
        } else {
            match parse_custom_ident(i, &["none"]) {
                Ok(n) => n,
                Err(_) => break,
            }
        };
        let value = parse_integer(i, cx, None).ok();
        out.push(SpecCounter {
            name,
            value,
            reversed,
        });
        if out.len() > MAX_LIST_ITEMS {
            return Err(ParseError);
        }
    }
    if out.is_empty() {
        return Err(ParseError);
    }
    Ok(out)
}

/// The `reversed()` entries of a computed `counter-reset` (CSS Lists 3
/// §4.1), in order.
pub(crate) fn compute_reversed(list: &[SpecCounter]) -> Arc<[ReversedCounterReset]> {
    list.iter()
        .filter(|c| c.reversed)
        .map(|c| ReversedCounterReset {
            name: Arc::clone(&c.name),
            has_value: c.value.is_some(),
        })
        .collect()
}

pub(crate) fn compute_counters(
    list: &[SpecCounter],
    default: i32,
    cx: &CompCx<'_>,
) -> Arc<[CounterChange]> {
    list.iter()
        .map(|SpecCounter { name, value: v, .. }| CounterChange {
            name: Arc::clone(name),
            value: v.as_ref().map_or(default, |n| {
                let f = n.compute(cx.units);
                if f.is_nan() {
                    0
                } else {
                    f.clamp(i32::MIN as f32, i32::MAX as f32) as i32
                }
            }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn with<T>(s: &str, f: impl FnOnce(&mut Input<'_>, &ParseCx<'_>) -> PResult<T>) -> Option<T> {
        let ctx = ParserContext::default();
        let cx = ParseCx::new(&ctx);
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = f(&mut i, &cx).ok()?;
        i.is_exhausted().then_some(r)
    }

    #[test]
    fn content_values() {
        let c = with(
            "\"Chapter \" counter(chapter, upper-roman) \". \" attr(title) open-quote",
            parse_content,
        )
        .unwrap();
        let SpecContent::Items(items) = c else {
            panic!()
        };
        assert_eq!(items.len(), 5);
        assert!(with("counters(item, \".\")", parse_content).is_some());
        assert!(with("url(a.png) / \"alt\"", parse_content).is_some());
        assert!(with("\"x\" /", parse_content).is_none());
        assert!(with("counter(none)", parse_content).is_none());
        assert_eq!(with("normal", parse_content), Some(SpecContent::Normal));
    }

    #[test]
    fn counters_and_quotes() {
        let c = with("chapter section 2", |i, cx| parse_counters(i, cx, true)).unwrap();
        assert_eq!(c.len(), 2);
        assert!(c[1].value.is_some());
        let r = with("reversed(list-item) 4 a", |i, cx| {
            parse_counters(i, cx, true)
        })
        .unwrap();
        assert!(r[0].reversed && r[0].value.is_some() && !r[1].reversed);
        assert!(with("reversed(list-item)", |i, cx| parse_counters(i, cx, false)).is_none());
        assert!(with("reversed(none)", |i, cx| parse_counters(i, cx, true)).is_none());
        assert!(with("none 1", |i, cx| parse_counters(i, cx, true)).is_none());
        assert!(
            with("\"«\" \"»\" \"‹\" \"›\"", |i, _| parse_quotes(i))
                .unwrap()
                .is_some()
        );
        assert!(with("\"«\"", |i, _| parse_quotes(i)).is_none());
        assert_eq!(
            with("lower-roman", |i, _| parse_list_style_type(i)),
            Some(ListStyleType::LowerRoman)
        );
        assert!(matches!(
            with("armenian", |i, _| parse_list_style_type(i)),
            Some(ListStyleType::Other(_))
        ));
        assert_eq!(
            with("'-'", |i, _| parse_list_style_type(i)),
            Some(ListStyleType::String(Arc::from("-")))
        );
    }
}
