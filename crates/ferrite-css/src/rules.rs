//! The CSS rule tree: turning the parser's grammar-agnostic [`RawRule`]s
//! into typed rules (style rules with CSS Nesting, `@media`, `@supports`,
//! `@layer`, `@import`, `@font-face`, `@namespace`), with error recovery
//! as the specs require: an invalid rule is dropped on its own; an invalid
//! declaration is dropped from its block.
//!
//! - Style rules and nesting: CSS Nesting 1 (<https://drafts.csswg.org/css-nesting-1/>).
//!   Nested selectors are resolved against their parent's at parse time
//!   ([`crate::selectors::parser`]), so every [`StyleRule`] carries
//!   absolute selectors. Declarations after a nested rule form *nested
//!   declarations rules* (§3.3), which match exactly like their parent.
//! - Rule ordering: `@import` must precede every rule but `@charset` and
//!   `@layer` statements; `@namespace` must precede everything but those
//!   and `@import` (CSS Cascade 5 §2, CSS Namespaces 3 §2).
//! - `@container`, `@scope` and `@starting-style` contents are kept but
//!   never apply in Milestone 2; `@page`, `@keyframes`, `@counter-style`,
//!   `@property`, `@font-feature-values` and friends are recognized and
//!   skipped. Both are reported to `ferrite://compat`.

use std::sync::Arc;

use ferrite_gfx::compat::{self, CompatArea};

use crate::media::MediaList;
use crate::parser::{BlockContents, BlockItem, RawRule, split_on_commas};
use crate::properties::{
    self, CssWideKeyword, ParserContext, PropertyDeclaration, PropertyParseError,
};
use crate::selectors::{Namespaces, SelectorList, SelectorParseContext, parse_selector_list};
use crate::stylist::FontFaceRule;
use crate::supports;
use crate::syntax::{ComponentValue, RawDeclaration, Token};

/// A dotted layer name (`a.b.c`), relative to the enclosing layer.
pub type LayerName = Arc<[Arc<str>]>;

/// The declarations of one rule (or `style` attribute), with importance.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeclarationBlock {
    pub declarations: Vec<PropertyDeclaration>,
    /// Parallel to `declarations`.
    pub important: Vec<bool>,
}

impl DeclarationBlock {
    pub fn push(&mut self, decl: PropertyDeclaration, important: bool) {
        self.declarations.push(decl);
        self.important.push(important);
    }

    pub fn len(&self) -> usize {
        self.declarations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&PropertyDeclaration, bool)> {
        self.declarations.iter().zip(self.important.iter().copied())
    }

    pub fn has_important(&self) -> bool {
        self.important.iter().any(|&i| i)
    }

    pub fn has_normal(&self) -> bool {
        self.important.iter().any(|&i| !i)
    }
}

/// A style rule (or a nested declarations rule).
#[derive(Debug)]
pub struct StyleRule {
    /// Absolute selectors (nesting already resolved).
    pub selectors: SelectorList,
    pub block: Arc<DeclarationBlock>,
    /// Nested rules, in order (CSS Nesting 1).
    pub children: Vec<CssRule>,
    /// A nested declarations rule (CSS Nesting §3.3).
    pub nested_declarations: bool,
    pub line: u32,
}

/// An `@import` rule (CSS Cascade 5 §2).
#[derive(Debug)]
pub struct ImportRule {
    /// The absolute URL (as written when it cannot be resolved).
    pub url: Arc<str>,
    /// `None`: not layered; `Some(None)`: anonymous layer; `Some(Some(n))`: named.
    pub layer: Option<Option<LayerName>>,
    /// The `supports()` condition's result (true without one).
    pub supports: bool,
    pub media: MediaList,
    pub line: u32,
}

/// A typed rule.
#[derive(Debug)]
pub enum CssRule {
    Style(Arc<StyleRule>),
    Media {
        media: MediaList,
        rules: Vec<CssRule>,
    },
    Supports {
        /// Evaluated at parse time (independent of the device).
        enabled: bool,
        rules: Vec<CssRule>,
    },
    /// `@layer name { … }` or anonymous `@layer { … }`.
    LayerBlock {
        name: Option<LayerName>,
        rules: Vec<CssRule>,
    },
    /// `@layer a, b.c;`
    LayerStatement {
        names: Vec<LayerName>,
    },
    Import(Arc<ImportRule>),
    FontFace(Arc<FontFaceRule>),
    Namespace {
        prefix: Option<Arc<str>>,
        url: Arc<str>,
    },
    /// Parsed group rules whose contents never apply in this milestone
    /// (`@container`, `@scope`, `@starting-style`).
    Inactive {
        name: Arc<str>,
        rules: Vec<CssRule>,
    },
    /// Recognized at-rules that are skipped (`@page`, `@keyframes`, ...).
    Skipped {
        name: Arc<str>,
    },
}

/// The result of parsing a stylesheet's rules.
#[derive(Debug, Default)]
pub(crate) struct ParsedSheet {
    pub rules: Vec<CssRule>,
    /// Some declaration uses viewport-relative units: styles depend on the
    /// viewport size beyond media queries.
    pub uses_viewport_units: bool,
}

/// Parse a whole stylesheet into rules.
pub(crate) fn parse_sheet(css: &str, base_url: Option<&str>, quirks: bool) -> ParsedSheet {
    parse_sheet_with(css, base_url, quirks, false)
}

/// [`parse_sheet`], with `user_agent` set for the built-in UA sheets
/// ([`ParserContext::user_agent`]).
pub(crate) fn parse_sheet_with(
    css: &str,
    base_url: Option<&str>,
    quirks: bool,
    user_agent: bool,
) -> ParsedSheet {
    let raw = crate::parser::parse_stylesheet(css);
    let mut p = RuleParser::new(base_url, quirks);
    p.ctx.user_agent = user_agent;
    let rules = p.top_level(&raw);
    ParsedSheet {
        rules,
        uses_viewport_units: p.viewport_units,
    }
}

/// Parse a `style` attribute (CSS Style Attributes §3: a declaration list).
/// Returns the block and whether it uses viewport units.
pub(crate) fn parse_style_attribute(
    css: &str,
    base_url: Option<&str>,
    quirks: bool,
) -> (DeclarationBlock, bool) {
    let decls = crate::parser::parse_declaration_list(css);
    let mut p = RuleParser::new(base_url, quirks);
    let block = p.declarations(&decls);
    (block, p.viewport_units)
}

/// Turn a parsed declaration into longhand declarations: the property
/// code's [`properties::parse_declaration`], with custom properties (CSS
/// Variables 1 §2) handled here when the property code does not.
pub(crate) fn expand_declaration(
    d: &RawDeclaration,
    ctx: &ParserContext,
) -> Result<Vec<PropertyDeclaration>, PropertyParseError> {
    match properties::parse_declaration(d, ctx) {
        Ok(v) => Ok(v),
        Err(e) => {
            if d.name.starts_with("--") {
                Ok(vec![custom_property(d)])
            } else {
                Err(e)
            }
        }
    }
}

fn css_wide_keyword(values: &[ComponentValue]) -> Option<CssWideKeyword> {
    let mut sig = values.iter().filter(|v| !v.is_whitespace());
    let (Some(ComponentValue::Token(Token::Ident(s))), None) = (sig.next(), sig.next()) else {
        return None;
    };
    Some(match s.to_ascii_lowercase().as_str() {
        "initial" => CssWideKeyword::Initial,
        "inherit" => CssWideKeyword::Inherit,
        "unset" => CssWideKeyword::Unset,
        "revert" => CssWideKeyword::Revert,
        "revert-layer" => CssWideKeyword::RevertLayer,
        _ => return None,
    })
}

fn custom_property(d: &RawDeclaration) -> PropertyDeclaration {
    match css_wide_keyword(&d.value) {
        Some(k) => PropertyDeclaration::Custom {
            name: d.name.clone(),
            value: None,
            keyword: Some(k),
        },
        None => PropertyDeclaration::Custom {
            name: d.name.clone(),
            value: Some(Arc::from(d.value.as_slice())),
            keyword: None,
        },
    }
}

/// Where the top-level rule sequence is (for `@import`/`@namespace` validity).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Imports,
    Namespaces,
    Body,
}

struct RuleParser {
    base: Option<url::Url>,
    ctx: ParserContext,
    namespaces: Namespaces,
    viewport_units: bool,
}

/// Group rules accepted inside style rules (CSS Nesting §2.2).
fn is_nestable_group(name: &str) -> bool {
    [
        "media",
        "supports",
        "layer",
        "container",
        "scope",
        "starting-style",
    ]
    .iter()
    .any(|n| n.eq_ignore_ascii_case(name))
}

impl RuleParser {
    fn new(base_url: Option<&str>, quirks: bool) -> Self {
        let base = base_url.and_then(|b| url::Url::parse(b).ok());
        Self {
            base,
            // `..Default::default()` keeps this valid if the property code
            // adds context fields.
            #[allow(clippy::needless_update)]
            ctx: ParserContext {
                base_url: base_url.map(Arc::from),
                quirks,
                ..ParserContext::default()
            },
            namespaces: Namespaces::default(),
            viewport_units: false,
        }
    }

    fn resolve_url(&self, u: &str) -> Option<Arc<str>> {
        let resolved = match &self.base {
            Some(b) => b.join(u).ok(),
            None => url::Url::parse(u).ok(),
        };
        resolved.map(|u| Arc::from(u.as_str()))
    }

    fn top_level(&mut self, raw: &[RawRule]) -> Vec<CssRule> {
        let mut out = Vec::new();
        let mut phase = Phase::Imports;
        for r in raw {
            match r {
                RawRule::At {
                    name,
                    prelude,
                    block,
                    line,
                } => {
                    let lower = name.to_ascii_lowercase();
                    match lower.as_str() {
                        "charset" => {}
                        "import" => {
                            if phase != Phase::Imports || block.is_some() {
                                compat_invalid("@import after other rules", *line);
                                continue;
                            }
                            if let Some(i) = self.import(prelude, *line) {
                                out.push(CssRule::Import(Arc::new(i)));
                            }
                        }
                        "namespace" => {
                            if phase > Phase::Namespaces || block.is_some() {
                                continue;
                            }
                            phase = Phase::Namespaces;
                            if let Some(r) = self.namespace(prelude) {
                                out.push(r);
                            }
                        }
                        "layer" if block.is_none() => {
                            // Layer statements may precede @import.
                            if phase == Phase::Namespaces {
                                phase = Phase::Body;
                            }
                            if let Some(r) =
                                self.at_rule(&lower, prelude, block.as_ref(), *line, None)
                            {
                                out.push(r);
                            }
                        }
                        // CSS Cascade 5 §2.1: `@import` must precede all
                        // other *valid* at-rules and style rules; dropped
                        // (invalid) rules do not end the import section.
                        _ => {
                            if let Some(r) =
                                self.at_rule(&lower, prelude, block.as_ref(), *line, None)
                            {
                                phase = Phase::Body;
                                out.push(r);
                            }
                        }
                    }
                }
                RawRule::Qualified {
                    prelude,
                    block,
                    line,
                } => {
                    if let Some(r) = self.style_rule(prelude, block, *line, None) {
                        phase = Phase::Body;
                        out.push(r);
                    }
                }
            }
        }
        out
    }

    /// Rules inside a top-level group rule (no `@import`/`@namespace`).
    fn group_rules(&mut self, block: &BlockContents) -> Vec<CssRule> {
        let mut out = Vec::new();
        for r in block.rules() {
            let rule = match r {
                RawRule::At {
                    name,
                    prelude,
                    block,
                    line,
                } => {
                    let lower = name.to_ascii_lowercase();
                    if matches!(lower.as_str(), "import" | "namespace" | "charset") {
                        continue;
                    }
                    self.at_rule(&lower, prelude, block.as_ref(), *line, None)
                }
                RawRule::Qualified {
                    prelude,
                    block,
                    line,
                } => self.style_rule(prelude, block, *line, None),
            };
            out.extend(rule);
        }
        out
    }

    /// Children of a style rule or of a group rule nested in one.
    fn nested_items(&mut self, items: &[BlockItem], parent: &SelectorList) -> Vec<CssRule> {
        let mut out = Vec::new();
        for item in items {
            match item {
                BlockItem::Declarations(decls) => {
                    let block = self.declarations(decls);
                    if block.is_empty() {
                        continue;
                    }
                    out.push(CssRule::Style(Arc::new(StyleRule {
                        selectors: parent.clone(),
                        block: Arc::new(block),
                        children: Vec::new(),
                        nested_declarations: true,
                        line: decls.first().map_or(0, |d| d.line),
                    })));
                }
                BlockItem::Rule(RawRule::Qualified {
                    prelude,
                    block,
                    line,
                }) => out.extend(self.style_rule(prelude, block, *line, Some(parent))),
                BlockItem::Rule(RawRule::At {
                    name,
                    prelude,
                    block,
                    line,
                }) => {
                    if !is_nestable_group(name) {
                        compat::report(
                            CompatArea::Css,
                            &format!("@{} inside a style rule", name.to_ascii_lowercase()),
                            &format!("line {line}"),
                        );
                        continue;
                    }
                    let lower = name.to_ascii_lowercase();
                    out.extend(self.at_rule(&lower, prelude, block.as_ref(), *line, Some(parent)));
                }
            }
        }
        out
    }

    fn style_rule(
        &mut self,
        prelude: &[ComponentValue],
        block: &BlockContents,
        line: u32,
        parent: Option<&SelectorList>,
    ) -> Option<CssRule> {
        let ctx = SelectorParseContext {
            namespaces: Some(&self.namespaces),
            nesting: parent,
        };
        let selectors = match parse_selector_list(prelude, &ctx) {
            Ok(s) => s,
            Err(e) => {
                if let Some(feature) = e.compat_feature() {
                    compat::report(CompatArea::Css, &feature, &format!("line {line}"));
                }
                return None;
            }
        };
        for sel in selectors.iter() {
            if let Some(pe) = &sel.pseudo_element
                && pe.computed().is_none()
                && !matches!(
                    pe,
                    crate::selectors::PseudoElementSelector::UnknownWebkit(_)
                )
            {
                compat::report(
                    CompatArea::Css,
                    &format!("::{}", pe.name()),
                    &format!("rules for this pseudo-element are not applied (line {line})"),
                );
            }
        }
        let decls = self.declarations(block.leading_declarations());
        let children = self.nested_items(block.child_items(), &selectors);
        Some(CssRule::Style(Arc::new(StyleRule {
            selectors,
            block: Arc::new(decls),
            children,
            nested_declarations: false,
            line,
        })))
    }

    /// The contents of a group rule: top-level rules, or (nested in a
    /// style rule) nested items relative to `parent`.
    fn group_contents(
        &mut self,
        block: &BlockContents,
        parent: Option<&SelectorList>,
    ) -> Vec<CssRule> {
        match parent {
            Some(p) => self.nested_items(&block.items, p),
            None => self.group_rules(block),
        }
    }

    fn at_rule(
        &mut self,
        lower: &str,
        prelude: &[ComponentValue],
        block: Option<&BlockContents>,
        line: u32,
        parent: Option<&SelectorList>,
    ) -> Option<CssRule> {
        match lower {
            "media" => {
                let block = block?;
                let media = MediaList::parse_values(prelude);
                let rules = self.group_contents(block, parent);
                Some(CssRule::Media { media, rules })
            }
            "supports" => {
                let block = block?;
                let Some(enabled) =
                    supports::evaluate_condition(prelude, &self.ctx, Some(&self.namespaces))
                else {
                    compat_invalid("@supports condition", line);
                    return None;
                };
                let rules = self.group_contents(block, parent);
                Some(CssRule::Supports { enabled, rules })
            }
            "layer" => match block {
                Some(block) => {
                    let parts = significant(prelude);
                    let name = match parts.as_slice() {
                        [] => None,
                        _ => Some(parse_layer_name(&parts)?),
                    };
                    let rules = self.group_contents(block, parent);
                    Some(CssRule::LayerBlock { name, rules })
                }
                None => {
                    let mut names = Vec::new();
                    for g in split_on_commas(prelude) {
                        names.push(parse_layer_name(&significant(g))?);
                    }
                    if names.is_empty() {
                        return None;
                    }
                    Some(CssRule::LayerStatement { names })
                }
            },
            "container" | "scope" | "starting-style" => {
                let block = block?;
                compat::report(
                    CompatArea::Css,
                    &format!("@{lower}"),
                    &format!("rules inside @{lower} are not applied (line {line})"),
                );
                let rules = self.group_contents(block, parent);
                Some(CssRule::Inactive {
                    name: Arc::from(lower),
                    rules,
                })
            }
            "font-face" if parent.is_none() => {
                let block = block?;
                match self.font_face(block) {
                    Some(f) => Some(CssRule::FontFace(Arc::new(f))),
                    None => {
                        compat_invalid("@font-face", line);
                        None
                    }
                }
            }
            "page"
            | "keyframes"
            | "-webkit-keyframes"
            | "counter-style"
            | "property"
            | "font-feature-values"
            | "font-palette-values"
            | "view-transition"
            | "position-try"
            | "color-profile"
            | "document"
            | "-moz-document"
            | "viewport"
            | "-ms-viewport"
                if parent.is_none() =>
            {
                // Each of these grammars requires a block: `@page;` is
                // invalid (and so does not end the `@import` section).
                block?;
                compat::report(
                    CompatArea::Css,
                    &format!("@{lower}"),
                    &format!("not supported; skipped (line {line})"),
                );
                Some(CssRule::Skipped {
                    name: Arc::from(lower),
                })
            }
            _ => {
                compat::report(
                    CompatArea::Css,
                    &format!("@{lower}"),
                    &format!("unknown at-rule dropped (line {line})"),
                );
                None
            }
        }
    }

    fn import(&mut self, prelude: &[ComponentValue], line: u32) -> Option<ImportRule> {
        let mut i = 0;
        let skip_ws = |i: &mut usize| {
            while prelude.get(*i).is_some_and(ComponentValue::is_whitespace) {
                *i += 1;
            }
        };
        skip_ws(&mut i);
        let url_text: Arc<str> = match prelude.get(i)? {
            ComponentValue::Token(Token::Url(u) | Token::String(u)) => u.clone(),
            ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("url") => {
                match significant(args).as_slice() {
                    [ComponentValue::Token(Token::String(u))] => u.clone(),
                    _ => return None,
                }
            }
            _ => return None,
        };
        i += 1;
        skip_ws(&mut i);
        let mut layer = None;
        match prelude.get(i) {
            Some(ComponentValue::Token(Token::Ident(s))) if s.eq_ignore_ascii_case("layer") => {
                layer = Some(None);
                i += 1;
            }
            Some(ComponentValue::Function { name, args }) if name.eq_ignore_ascii_case("layer") => {
                layer = Some(Some(parse_layer_name(&significant(args))?));
                i += 1;
            }
            _ => {}
        }
        skip_ws(&mut i);
        let mut supports = true;
        if let Some(ComponentValue::Function { name, args }) = prelude.get(i)
            && name.eq_ignore_ascii_case("supports")
        {
            supports = supports::evaluate_import_condition(args, &self.ctx, Some(&self.namespaces));
            i += 1;
        }
        let media = MediaList::parse_values(prelude.get(i..).unwrap_or_default());
        let url = self.resolve_url(&url_text).unwrap_or(url_text);
        Some(ImportRule {
            url,
            layer,
            supports,
            media,
            line,
        })
    }

    fn namespace(&mut self, prelude: &[ComponentValue]) -> Option<CssRule> {
        let parts = significant(prelude);
        let (prefix, uri) = match parts.as_slice() {
            [uri] => (None, *uri),
            [ComponentValue::Token(Token::Ident(p)), uri] => (Some(p.clone()), *uri),
            _ => return None,
        };
        let url: Arc<str> = match uri {
            ComponentValue::Token(Token::String(u) | Token::Url(u)) => u.clone(),
            ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("url") => {
                match significant(args).as_slice() {
                    [ComponentValue::Token(Token::String(u))] => u.clone(),
                    _ => return None,
                }
            }
            _ => return None,
        };
        let ns = ferrite_dom::Namespace::from_url(&url);
        match &prefix {
            Some(p) => {
                self.namespaces.prefixes.insert((**p).into(), ns);
            }
            None => self.namespaces.default = Some(ns),
        }
        Some(CssRule::Namespace { prefix, url })
    }

    /// CSS Fonts 4 §4: the descriptors we keep.
    fn font_face(&mut self, block: &BlockContents) -> Option<FontFaceRule> {
        let mut family = None;
        let mut sources = Vec::new();
        let mut weight = (400u16, 400u16);
        let mut italic = false;
        for d in block.declarations() {
            match d.name.as_ref() {
                "font-family" => {
                    let parts = significant(&d.value);
                    family = match parts.as_slice() {
                        [ComponentValue::Token(Token::String(s))] => Some(s.clone()),
                        idents if !idents.is_empty() => {
                            let mut names = Vec::new();
                            for v in idents {
                                let ComponentValue::Token(Token::Ident(s)) = v else {
                                    return None;
                                };
                                names.push(s.to_string());
                            }
                            Some(Arc::from(names.join(" ")))
                        }
                        _ => None,
                    };
                }
                "src" => {
                    for g in split_on_commas(&d.value) {
                        if let Some(src) = self.font_source(g) {
                            sources.push(src);
                        }
                    }
                }
                "font-weight" => {
                    let parts = significant(&d.value);
                    let one = |v: &&ComponentValue| match v {
                        ComponentValue::Token(Token::Ident(s))
                            if s.eq_ignore_ascii_case("normal") =>
                        {
                            Some(400)
                        }
                        ComponentValue::Token(Token::Ident(s))
                            if s.eq_ignore_ascii_case("bold") =>
                        {
                            Some(700)
                        }
                        ComponentValue::Token(Token::Number(n))
                            if (1.0..=1000.0).contains(&n.value) =>
                        {
                            Some(n.value.round() as u16)
                        }
                        _ => None,
                    };
                    weight = match parts.as_slice() {
                        [a] => {
                            let w = one(a)?;
                            (w, w)
                        }
                        [a, b] => {
                            let (a, b) = (one(a)?, one(b)?);
                            (a.min(b), a.max(b))
                        }
                        _ => return None,
                    };
                }
                "font-style" => {
                    italic = matches!(
                        significant(&d.value).first(),
                        Some(ComponentValue::Token(Token::Ident(s)))
                            if s.eq_ignore_ascii_case("italic") || s.eq_ignore_ascii_case("oblique")
                    );
                }
                _ => {}
            }
        }
        let family = family?;
        if sources.is_empty() {
            return None;
        }
        Some(FontFaceRule {
            family,
            sources,
            weight,
            italic,
        })
    }

    /// `url(…) [format(…)]? [tech(…)]?`; `local()` sources are skipped.
    fn font_source(&self, g: &[ComponentValue]) -> Option<(Arc<str>, Option<Arc<str>>)> {
        let parts = significant(g);
        let url = match parts.first()? {
            ComponentValue::Token(Token::Url(u)) => u.clone(),
            ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("url") => {
                match significant(args).as_slice() {
                    [ComponentValue::Token(Token::String(u))] => u.clone(),
                    _ => return None,
                }
            }
            _ => return None,
        };
        let mut format = None;
        for p in parts.iter().skip(1) {
            if let ComponentValue::Function { name, args } = p
                && name.eq_ignore_ascii_case("format")
            {
                format = match significant(args).first() {
                    Some(ComponentValue::Token(Token::String(s) | Token::Ident(s))) => {
                        Some(s.clone())
                    }
                    _ => None,
                };
            }
        }
        Some((self.resolve_url(&url)?, format))
    }

    /// A declaration block: each declaration expanded by the property code.
    fn declarations(&mut self, raw: &[RawDeclaration]) -> DeclarationBlock {
        let mut block = DeclarationBlock::default();
        for d in raw {
            if !self.viewport_units && uses_viewport_units(&d.value) {
                self.viewport_units = true;
            }
            match expand_declaration(d, &self.ctx) {
                Ok(decls) => {
                    for decl in decls {
                        block.push(decl, d.important);
                    }
                }
                Err(e) => report_declaration(d, &e),
            }
        }
        block
    }
}

fn report_declaration(d: &RawDeclaration, e: &PropertyParseError) {
    // Vendor-prefixed properties are expected to be unknown.
    if d.name.starts_with('-') {
        return;
    }
    let feature = match e {
        PropertyParseError::UnknownProperty => format!("property {}", d.name),
        PropertyParseError::InvalidValue => format!("value of {}", d.name),
    };
    compat::report(CompatArea::Css, &feature, &format!("line {}", d.line));
}

fn compat_invalid(what: &str, line: u32) {
    compat::report(
        CompatArea::Css,
        &format!("invalid {what}"),
        &format!("line {line}"),
    );
}

fn significant(values: &[ComponentValue]) -> Vec<&ComponentValue> {
    values.iter().filter(|v| !v.is_whitespace()).collect()
}

/// `<layer-name> = <ident> [ '.' <ident> ]*` with no whitespace; CSS-wide
/// keywords are invalid (CSS Cascade 5 §6.4.2). Takes significant values.
fn parse_layer_name(parts: &[&ComponentValue]) -> Option<LayerName> {
    // Whitespace was stripped by the caller; re-check adjacency through
    // the alternation of idents and '.' delimiters.
    let mut names: Vec<Arc<str>> = Vec::new();
    let mut expect_ident = true;
    for p in parts {
        match (expect_ident, p) {
            (true, ComponentValue::Token(Token::Ident(s))) => {
                if [
                    "initial",
                    "inherit",
                    "unset",
                    "revert",
                    "revert-layer",
                    "default",
                ]
                .iter()
                .any(|k| s.eq_ignore_ascii_case(k))
                {
                    return None;
                }
                names.push(s.clone());
                expect_ident = false;
            }
            (false, ComponentValue::Token(Token::Delim('.'))) => expect_ident = true,
            _ => return None,
        }
    }
    if expect_ident || names.is_empty() {
        return None;
    }
    Some(Arc::from(names))
}

/// Whether a value mentions viewport- or container-relative units.
pub(crate) fn uses_viewport_units(values: &[ComponentValue]) -> bool {
    let mut stack: Vec<&[ComponentValue]> = vec![values];
    while let Some(vs) = stack.pop() {
        for v in vs {
            match v {
                ComponentValue::Token(Token::Dimension(_, unit)) => {
                    let u = unit.to_ascii_lowercase();
                    let base = u.trim_start_matches(['s', 'l', 'd']);
                    if matches!(base, "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax")
                        || u.starts_with("cq")
                    {
                        return true;
                    }
                }
                ComponentValue::Function { args, .. } => stack.push(args),
                ComponentValue::Block { contents, .. } => stack.push(contents),
                ComponentValue::Token(_) => {}
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(css: &str) -> ParsedSheet {
        parse_sheet(css, Some("https://example.test/dir/sheet.css"), false)
    }

    fn selectors_of(rules: &[CssRule], out: &mut Vec<String>) {
        for r in rules {
            match r {
                CssRule::Style(s) => {
                    out.push(s.selectors.to_css());
                    selectors_of(&s.children, out);
                }
                CssRule::Media { rules, .. }
                | CssRule::Supports { rules, .. }
                | CssRule::LayerBlock { rules, .. }
                | CssRule::Inactive { rules, .. } => selectors_of(rules, out),
                _ => {}
            }
        }
    }

    fn all_selectors(css: &str) -> Vec<String> {
        let mut out = Vec::new();
        selectors_of(&parse(css).rules, &mut out);
        out
    }

    #[test]
    fn style_rules_and_recovery() {
        assert_eq!(
            all_selectors("a { --x: 1 } b:foo { --x: 2 } c, d { --y: 3 } ::-moz-x {} e {}"),
            vec!["a", "c, d", "e"]
        );
    }

    #[test]
    fn nesting() {
        let css = ".a { --x: 1; .b { --y: 2 } --z: 3; &:hover { } > .c { .d & {} } @media (min-width: 1px) { --w: 4; .e {} } }";
        assert_eq!(
            all_selectors(css),
            vec![
                ".a", ".a .b", ".a", ".a:hover", ".a > .c", ".d &", ".a", ".a .e"
            ]
        );
        let sheet = parse(css);
        let CssRule::Style(a) = &sheet.rules[0] else {
            panic!()
        };
        assert_eq!(a.block.len(), 1);
        let CssRule::Style(nd) = &a.children[1] else {
            panic!()
        };
        assert!(nd.nested_declarations);
        assert_eq!(nd.block.len(), 1);
    }

    #[test]
    fn imports_and_namespaces_ordering() {
        let s = parse(
            "@charset \"utf-8\"; @layer base; @import url(a.css) layer(x.y) supports(--x: 1) screen; @import 'b.css';\
             @namespace svg url(http://www.w3.org/2000/svg); @import 'late.css'; a {} @namespace x 'y';",
        );
        let imports: Vec<&ImportRule> = s
            .rules
            .iter()
            .filter_map(|r| match r {
                CssRule::Import(i) => Some(&**i),
                _ => None,
            })
            .collect();
        assert_eq!(imports.len(), 2);
        assert_eq!(&*imports[0].url, "https://example.test/dir/a.css");
        assert_eq!(&*imports[1].url, "https://example.test/dir/b.css");
        assert!(imports[0].supports);
        assert_eq!(imports[0].layer.clone().unwrap().unwrap().len(), 2);
        assert_eq!(imports[0].media.text(), "screen");
        let prefixes: Vec<&str> = s
            .rules
            .iter()
            .filter_map(|r| match r {
                CssRule::Namespace { prefix, .. } => prefix.as_deref(),
                _ => None,
            })
            .collect();
        assert_eq!(prefixes, vec!["svg"]);
    }

    #[test]
    fn layers() {
        let s = parse(
            "@layer a, b.c; @layer { x {} } @layer d.e { y {} } @layer inherit { z {} } @layer a b {}",
        );
        assert_eq!(s.rules.len(), 3);
        assert!(matches!(&s.rules[0], CssRule::LayerStatement { names } if names.len() == 2));
        assert!(matches!(
            &s.rules[1],
            CssRule::LayerBlock { name: None, .. }
        ));
        assert!(matches!(&s.rules[2], CssRule::LayerBlock { name: Some(n), .. } if n.len() == 2));
    }

    #[test]
    fn font_face() {
        let s = parse(
            "@font-face { font-family: \"My Font\"; src: local(x), url(f.woff2) format('woff2'), url('g.ttf'); font-weight: 300 700; font-style: italic }\
             @font-face { font-family: Open Sans; src: url(h.woff) } @font-face { src: url(x.woff) }",
        );
        let faces: Vec<&FontFaceRule> = s
            .rules
            .iter()
            .filter_map(|r| match r {
                CssRule::FontFace(f) => Some(&**f),
                _ => None,
            })
            .collect();
        assert_eq!(faces.len(), 2);
        assert_eq!(&*faces[0].family, "My Font");
        assert_eq!(faces[0].sources.len(), 2);
        assert_eq!(&*faces[0].sources[0].0, "https://example.test/dir/f.woff2");
        assert_eq!(faces[0].sources[0].1.as_deref(), Some("woff2"));
        assert_eq!(faces[0].weight, (300, 700));
        assert!(faces[0].italic);
        assert_eq!(&*faces[1].family, "Open Sans");
    }

    #[test]
    fn custom_properties_and_viewport_units() {
        let s = parse("a { --x: initial; --y: { a } b; --e:; width: 10vw }");
        assert!(s.uses_viewport_units);
        let CssRule::Style(a) = &s.rules[0] else {
            panic!()
        };
        // Three custom properties plus `width` (real property parser).
        assert_eq!(a.block.len(), 4);
        assert!(matches!(
            &a.block.declarations[0],
            PropertyDeclaration::Custom {
                keyword: Some(CssWideKeyword::Initial),
                ..
            }
        ));
        assert!(!parse("a { --x: 1px }").uses_viewport_units);
    }

    #[test]
    fn skipped_and_inactive() {
        let s = parse(
            "@page { margin: 1in } @keyframes k { from {} } @container (min-width: 1px) { a {} } @foo {} b {}",
        );
        assert!(matches!(&s.rules[0], CssRule::Skipped { .. }));
        assert!(matches!(&s.rules[1], CssRule::Skipped { .. }));
        assert!(matches!(&s.rules[2], CssRule::Inactive { .. }));
        assert!(matches!(&s.rules[3], CssRule::Style(_)));
    }
}
