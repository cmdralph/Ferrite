//! The CSS parser: CSS Syntax 3 §5 ("Parsing"), §6 (the An+B
//! microsyntax) and the `unicode-range` descriptor value (§5.5.11 plus CSS
//! Fonts 4 §4.5).
//!
//! <https://drafts.csswg.org/css-syntax-3/#parsing>
//!
//! This follows the current Editor's Draft, including the CSS Nesting
//! changes: block contents mix declarations with nested qualified rules and
//! at-rules ("consume a block's contents", §5.5.5), and declaration runs
//! that follow a nested rule are kept as separate runs (they become
//! *nested declarations rules*).
//!
//! The parser is grammar-agnostic. The spec's "if *rule*/*decl* is valid in
//! the current context" checks are left to the consumer (selectors,
//! properties, at-rule grammars): every syntactically well-formed
//! declaration and rule is returned. The one place where this is
//! observable is a non-custom declaration whose whole value is a `{}` block
//! (`foo: {}`) and that is invalid for its property: the spec would
//! re-parse it as an (invalid) qualified rule, which ends the current
//! declaration run; here it stays a declaration that the property code
//! drops. No CSS property accepts such a value today.
//!
//! Robustness: nesting (blocks, functions, rules) deeper than
//! [`MAX_NESTING_DEPTH`] is consumed but dropped and reported to the
//! compat log, so hostile input cannot overflow the stack. Bracket matching
//! is precomputed ([`TokenStream::matching`]), so the declaration-or-rule
//! ambiguity in block contents costs at most one extra pass over a rule's
//! prelude (the early exits of the spec's implementation note), never a
//! re-parse of whole blocks.

use std::sync::Arc;

use ferrite_gfx::compat::{self, CompatArea};

use crate::syntax::{BlockKind, ComponentValue, RawDeclaration, Token};
use crate::tokenizer::{TokenStream, filter_code_points};

/// Maximum nesting depth of blocks, functions and rules. Deeper content is
/// consumed (so parsing resumes at the right place) but dropped.
pub const MAX_NESTING_DEPTH: usize = 256;

/// A rule (§5.1 "CSS tree"), before grammar-specific processing.
#[derive(Clone, Debug, PartialEq)]
pub enum RawRule {
    /// A qualified rule: a prelude (a selector list, for style rules) and a
    /// `{}` block. Per "consume a qualified rule" (§5.5.3), a leading
    /// declaration run of `block` is the rule's own declarations and later
    /// runs are nested declarations rules; see
    /// [`BlockContents::leading_declarations`] and
    /// [`BlockContents::child_items`].
    Qualified {
        prelude: Vec<ComponentValue>,
        block: BlockContents,
        /// 1-based line of the first prelude token.
        line: u32,
    },
    /// An at-rule (§5.5.2). `name` is the at-keyword's value as written
    /// (at-rule names are ASCII case-insensitive; compare with
    /// `eq_ignore_ascii_case`). `block` is `None` for statement at-rules
    /// ending in `;` (or EOF, or `}` when nested).
    At {
        name: Arc<str>,
        prelude: Vec<ComponentValue>,
        block: Option<BlockContents>,
        /// 1-based line of the at-keyword.
        line: u32,
    },
}

impl RawRule {
    pub fn line(&self) -> u32 {
        match self {
            RawRule::Qualified { line, .. } | RawRule::At { line, .. } => *line,
        }
    }

    pub fn prelude(&self) -> &[ComponentValue] {
        match self {
            RawRule::Qualified { prelude, .. } | RawRule::At { prelude, .. } => prelude,
        }
    }

    pub fn block(&self) -> Option<&BlockContents> {
        match self {
            RawRule::Qualified { block, .. } => Some(block),
            RawRule::At { block, .. } => block.as_ref(),
        }
    }
}

/// The result of "consume a block's contents" (§5.5.5): rules and runs of
/// declarations, in source order. A run ends where a rule starts; two
/// `Declarations` items are adjacent only when the at-rule between them
/// was dropped for exceeding [`MAX_NESTING_DEPTH`] (an at-rule ends the
/// current run even when it is invalid, §5.5.5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockContents {
    pub items: Vec<BlockItem>,
}

/// One item of [`BlockContents`].
#[derive(Clone, Debug, PartialEq)]
pub enum BlockItem {
    /// A run of consecutive declarations.
    Declarations(Vec<RawDeclaration>),
    /// A nested qualified rule or at-rule.
    Rule(RawRule),
}

impl BlockContents {
    /// The declarations before the first nested rule: a style rule's own
    /// declarations (§5.5.3 "consume a qualified rule", `{`-token branch).
    pub fn leading_declarations(&self) -> &[RawDeclaration] {
        match self.items.first() {
            Some(BlockItem::Declarations(d)) => d,
            _ => &[],
        }
    }

    /// The items after the leading declaration run: a style rule's child
    /// rules, where each `Declarations` item is a nested declarations rule
    /// (CSS Nesting §3.3).
    pub fn child_items(&self) -> &[BlockItem] {
        match self.items.first() {
            Some(BlockItem::Declarations(_)) => self.items.get(1..).unwrap_or_default(),
            _ => &self.items,
        }
    }

    /// Every declaration in source order, ignoring rules (for blocks whose
    /// grammar only accepts declarations, such as `@font-face`).
    pub fn declarations(&self) -> impl Iterator<Item = &RawDeclaration> {
        self.items.iter().flat_map(|item| match item {
            BlockItem::Declarations(d) => d.as_slice(),
            BlockItem::Rule(_) => &[],
        })
    }

    /// Every nested rule in source order.
    pub fn rules(&self) -> impl Iterator<Item = &RawRule> {
        self.items.iter().filter_map(|item| match item {
            BlockItem::Rule(r) => Some(r),
            BlockItem::Declarations(_) => None,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Why a single-construct entry point ("parse a rule", "parse a
/// declaration", "parse a component value") returned a syntax error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxError {
    /// Only whitespace/comments.
    Empty,
    /// The construct itself is malformed.
    Invalid,
    /// Something follows the construct.
    ExtraInput,
}

// --- entry points (§5.4) ---------------------------------------------------------

/// "Parse a stylesheet" (§5.4.3) from a string: top-level `<!--`/`-->` are
/// ignored. Decode bytes first with
/// [`crate::encoding::decode_stylesheet_bytes`].
pub fn parse_stylesheet(css: &str) -> Vec<RawRule> {
    Parser::run(css, |p| p.consume_stylesheet_contents())
}

/// "Parse a stylesheet's contents" (§5.4.4, formerly "parse a list of
/// rules"): identical to [`parse_stylesheet`] for string input. Used for
/// `CSSStyleSheet.replace()` and the like.
pub fn parse_rule_list(css: &str) -> Vec<RawRule> {
    parse_stylesheet(css)
}

/// "Parse a list of declarations" (§5.4.5): the `style` attribute, and
/// `CSSStyleDeclaration.cssText`. At-rules are consumed and discarded;
/// anything else that is not a declaration is skipped up to the next `;`.
pub fn parse_declaration_list(css: &str) -> Vec<RawDeclaration> {
    Parser::run(css, |p| p.parse_list_of_declarations())
}

/// [`parse_declaration_list`] that also returns, for each custom property,
/// its value as the author wrote it (CSS Variables 1 §2: the value is kept
/// as written, without the surrounding whitespace and `!important`). The
/// text is cut from the source, so it is no longer than the input.
pub fn parse_declaration_list_with_text(css: &str) -> Vec<(RawDeclaration, Option<Arc<str>>)> {
    Parser::run(css, |p| {
        p.keep_text = true;
        let mut out = Vec::new();
        p.parse_list_of_declarations_into(&mut |d, text| out.push((d, text)));
        out
    })
}

/// "Consume a block's contents" (§5.5.5) over a whole string: declarations
/// interleaved with nested rules, as inside a style rule's `{}`. (The
/// spec's former "parse a block's contents" entry point.) Parsing stops at
/// an unmatched `}`.
pub fn parse_block_contents(css: &str) -> BlockContents {
    Parser::run(css, |p| p.consume_block_contents())
}

/// "Parse a rule" (§5.4.6), e.g. for `CSSStyleSheet.insertRule()`.
pub fn parse_rule(css: &str) -> Result<RawRule, SyntaxError> {
    Parser::run(css, |p| {
        p.discard_whitespace();
        let rule = match p.peek() {
            None => return Err(SyntaxError::Empty),
            Some(Token::AtKeyword(_)) => p.consume_at_rule(false),
            Some(_) => p.consume_qualified_rule(None, false),
        };
        let rule = rule.ok_or(SyntaxError::Invalid)?;
        p.discard_whitespace();
        if p.peek().is_some() {
            return Err(SyntaxError::ExtraInput);
        }
        Ok(rule)
    })
}

/// "Parse a declaration" (§5.4.7), e.g. for `@supports (decl)`.
pub fn parse_declaration(css: &str) -> Result<RawDeclaration, SyntaxError> {
    Parser::run(css, |p| {
        p.discard_whitespace();
        if p.peek().is_none() {
            return Err(SyntaxError::Empty);
        }
        let decl = p.consume_declaration(false).ok_or(SyntaxError::Invalid)?;
        p.discard_whitespace();
        if p.peek().is_some() {
            return Err(SyntaxError::ExtraInput);
        }
        Ok(decl)
    })
}

/// "Parse a component value" (§5.4.8), e.g. for `attr()`.
pub fn parse_component_value(css: &str) -> Result<ComponentValue, SyntaxError> {
    Parser::run(css, |p| {
        p.discard_whitespace();
        if p.peek().is_none() {
            return Err(SyntaxError::Empty);
        }
        let value = p.consume_component_value().ok_or(SyntaxError::Invalid)?;
        p.discard_whitespace();
        if p.peek().is_some() {
            return Err(SyntaxError::ExtraInput);
        }
        Ok(value)
    })
}

/// "Parse a list of component values" (§5.4.9): a property value, a
/// selector list, a media query list, a presentational attribute.
pub fn parse_component_values(css: &str) -> Vec<ComponentValue> {
    Parser::run(css, |p| p.consume_component_values(None, false))
}

/// "Parse a comma-separated list of component values" (§5.4.10). As
/// specified, a trailing comma does not produce a trailing empty group.
pub fn parse_comma_separated_component_values(css: &str) -> Vec<Vec<ComponentValue>> {
    Parser::run(css, |p| {
        let mut groups = Vec::new();
        while p.peek().is_some() {
            groups.push(p.consume_component_values(Some(Stop::Comma), false));
            p.discard_token();
        }
        groups
    })
}

/// Split already-parsed component values at top-level commas (the token
/// form of §5.4.10, for values that are already component values). Unlike
/// §5.4.10, every comma separates two groups, so a leading or trailing
/// comma yields an empty group that grammars can reject. Empty input
/// yields no groups.
pub fn split_on_commas(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    if values.is_empty() {
        return Vec::new();
    }
    values
        .split(|v| matches!(v, ComponentValue::Token(Token::Comma)))
        .collect()
}

/// "Consume the value of a unicode-range descriptor" (§5.5.11): tokenize
/// `text` with *unicode ranges allowed* and consume a list of component
/// values. The parser already does this for `unicode-range` declarations.
pub fn parse_unicode_range_descriptor(text: &str) -> Vec<ComponentValue> {
    let filtered = filter_code_points(text);
    let mut p = Parser::new(&filtered, TokenStream::new(&filtered, true), 0);
    p.consume_component_values(None, false)
}

// --- the parser (§5.5) ----------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    Semicolon,
    Comma,
}

fn is_stop(t: &Token, stop: Option<Stop>) -> bool {
    match stop {
        Some(Stop::Semicolon) => matches!(t, Token::Semicolon),
        Some(Stop::Comma) => matches!(t, Token::Comma),
        None => false,
    }
}

struct Parser<'a> {
    /// The filtered source the tokens came from (for the original text of
    /// `unicode-range` values).
    src: &'a str,
    ts: TokenStream,
    pos: usize,
    depth: usize,
    depth_reported: bool,
    /// Whether [`Self::consume_declaration`] records the source text of a
    /// custom property's value in `value_text`.
    keep_text: bool,
    value_text: Option<Arc<str>>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, ts: TokenStream, depth: usize) -> Self {
        Self {
            src,
            ts,
            pos: 0,
            depth,
            depth_reported: false,
            keep_text: false,
            value_text: None,
        }
    }

    /// Normalize a string into a token stream (§5.4 "normalize") and run
    /// `f` over it.
    fn run<R>(css: &str, f: impl FnOnce(&mut Parser<'_>) -> R) -> R {
        let filtered = filter_code_points(css);
        let ts = TokenStream::new(&filtered, false);
        let mut p = Parser::new(&filtered, ts, 0);
        f(&mut p)
    }

    #[inline]
    fn peek(&self) -> Option<&Token> {
        self.ts.tokens.get(self.pos)
    }

    #[inline]
    fn discard_token(&mut self) {
        if self.pos < self.ts.tokens.len() {
            self.pos += 1;
        }
    }

    fn discard_whitespace(&mut self) {
        while matches!(self.peek(), Some(Token::Whitespace)) {
            self.pos += 1;
        }
    }

    fn line_at(&self, i: usize) -> u32 {
        self.ts.lines.get(i).copied().unwrap_or(1)
    }

    /// Index just past the block or function opened at `i`.
    fn after_block(&self, i: usize) -> usize {
        let len = self.ts.tokens.len();
        match self.ts.matching.get(i) {
            Some(&m) if (m as usize) < len => m as usize + 1,
            _ => len,
        }
    }

    /// Consume the block or function at `pos` without building it.
    fn skip_block(&mut self) {
        self.pos = self.after_block(self.pos);
    }

    fn too_deep(&mut self) {
        if !self.depth_reported {
            self.depth_reported = true;
            compat::report(
                CompatArea::Css,
                "nesting depth limit",
                "blocks, functions or rules nested deeper than 256 levels were dropped",
            );
        }
    }

    /// §5.5.1 "consume a stylesheet's contents".
    fn consume_stylesheet_contents(&mut self) -> Vec<RawRule> {
        let mut rules = Vec::new();
        loop {
            match self.peek() {
                None => return rules,
                Some(Token::Whitespace | Token::Cdo | Token::Cdc) => self.pos += 1,
                Some(Token::AtKeyword(_)) => {
                    if let Some(rule) = self.consume_at_rule(false) {
                        rules.push(rule);
                    }
                }
                Some(_) => {
                    if let Some(rule) = self.consume_qualified_rule(None, false) {
                        rules.push(rule);
                    }
                }
            }
        }
    }

    /// §5.5.2 "consume an at-rule". The caller has checked that the next
    /// token is an at-keyword.
    fn consume_at_rule(&mut self, nested: bool) -> Option<RawRule> {
        let line = self.line_at(self.pos);
        let name = match self.peek() {
            Some(Token::AtKeyword(name)) => name.clone(),
            _ => return None,
        };
        self.pos += 1;
        let mut prelude = Vec::new();
        loop {
            match self.peek() {
                Some(Token::Semicolon) => {
                    self.pos += 1;
                    break;
                }
                None => break,
                Some(Token::CloseCurly) => {
                    if nested {
                        break;
                    }
                    prelude.push(ComponentValue::Token(Token::CloseCurly));
                    self.pos += 1;
                }
                Some(Token::OpenCurly) => {
                    let block = self.consume_block()?;
                    return Some(RawRule::At {
                        name,
                        prelude,
                        block: Some(block),
                        line,
                    });
                }
                Some(_) => {
                    if let Some(v) = self.consume_component_value() {
                        prelude.push(v);
                    }
                }
            }
        }
        Some(RawRule::At {
            name,
            prelude,
            block: None,
            line,
        })
    }

    /// §5.5.3 "consume a qualified rule". Returns `None` for "nothing"
    /// (EOF, the stop token, or `}` when nested, before any block).
    fn consume_qualified_rule(&mut self, stop: Option<Stop>, nested: bool) -> Option<RawRule> {
        let line = self.line_at(self.pos);
        let mut prelude = Vec::new();
        loop {
            match self.peek() {
                None => return None,
                Some(t) if is_stop(t, stop) => return None,
                Some(Token::CloseCurly) => {
                    if nested {
                        return None;
                    }
                    prelude.push(ComponentValue::Token(Token::CloseCurly));
                    self.pos += 1;
                }
                Some(Token::OpenCurly) => {
                    if looks_like_custom_property(&prelude) {
                        if nested {
                            self.consume_bad_declaration_remnants(true);
                        } else {
                            self.skip_block();
                        }
                        return None;
                    }
                    let block = self.consume_block()?;
                    return Some(RawRule::Qualified {
                        prelude,
                        block,
                        line,
                    });
                }
                Some(_) => {
                    if let Some(v) = self.consume_component_value() {
                        prelude.push(v);
                    }
                }
            }
        }
    }

    /// §5.5.4 "consume a block". `None` when the block is nested too deeply
    /// (it is then skipped and the rule owning it is dropped).
    fn consume_block(&mut self) -> Option<BlockContents> {
        if self.depth >= MAX_NESTING_DEPTH {
            self.too_deep();
            self.skip_block();
            return None;
        }
        self.discard_token();
        self.depth += 1;
        let contents = self.consume_block_contents();
        self.depth -= 1;
        self.discard_token();
        Some(contents)
    }

    /// §5.5.5 "consume a block's contents". Returns at EOF or at a `}` (not
    /// consumed).
    fn consume_block_contents(&mut self) -> BlockContents {
        fn flush(items: &mut Vec<BlockItem>, decls: &mut Vec<RawDeclaration>) {
            if !decls.is_empty() {
                items.push(BlockItem::Declarations(std::mem::take(decls)));
            }
        }
        let mut items = Vec::new();
        let mut decls = Vec::new();
        loop {
            match self.peek() {
                Some(Token::Whitespace | Token::Semicolon) => self.pos += 1,
                None | Some(Token::CloseCurly) => break,
                Some(Token::AtKeyword(_)) => {
                    flush(&mut items, &mut decls);
                    if let Some(rule) = self.consume_at_rule(true) {
                        items.push(BlockItem::Rule(rule));
                    }
                }
                Some(_) => {
                    let mark = self.pos;
                    if let Some(decl) = self.consume_declaration(true) {
                        decls.push(decl);
                        continue;
                    }
                    self.pos = mark;
                    if let Some(rule) = self.consume_qualified_rule(Some(Stop::Semicolon), true) {
                        flush(&mut items, &mut decls);
                        items.push(BlockItem::Rule(rule));
                    }
                }
            }
        }
        // The spec text returns `rules` at EOF/`}` without appending a
        // pending `decls`; that would drop every trailing declaration
        // (`a { color: red }`), so it is clearly meant to be appended.
        flush(&mut items, &mut decls);
        BlockContents { items }
    }

    /// "Parse a list of declarations" (§5.4.5), the loop part.
    fn parse_list_of_declarations(&mut self) -> Vec<RawDeclaration> {
        let mut decls = Vec::new();
        self.parse_list_of_declarations_into(&mut |d, _| decls.push(d));
        decls
    }

    fn parse_list_of_declarations_into(
        &mut self,
        sink: &mut dyn FnMut(RawDeclaration, Option<Arc<str>>),
    ) {
        loop {
            self.discard_whitespace();
            match self.peek() {
                None => return,
                Some(Token::Semicolon) => self.pos += 1,
                Some(Token::AtKeyword(_)) => {
                    let _ = self.consume_at_rule(false);
                }
                Some(_) => match self.consume_declaration(false) {
                    Some(decl) => {
                        let text = self.value_text.take();
                        sink(decl, text);
                    }
                    // Equivalent to the spec's remnant consumption at the
                    // point of failure: component values are skipped
                    // whole, so the end point is the same.
                    None => self.consume_bad_declaration_remnants(false),
                },
            }
        }
    }

    /// §5.5.6 "consume a declaration", except that on failure the remnants
    /// of the bad declaration are *not* consumed (callers either restore a
    /// mark or call [`Self::consume_bad_declaration_remnants`]).
    ///
    /// Early exits (the spec's implementation note, generic form): for a
    /// non-custom property, a top-level `{}` block that is not the whole
    /// value fails immediately, without consuming the block.
    fn consume_declaration(&mut self, nested: bool) -> Option<RawDeclaration> {
        let name_index = self.pos;
        let name = match self.peek() {
            Some(Token::Ident(name)) => name.clone(),
            _ => return None,
        };
        self.pos += 1;
        self.discard_whitespace();
        if !matches!(self.peek(), Some(Token::Colon)) {
            return None;
        }
        self.pos += 1;
        self.discard_whitespace();
        let custom = name.starts_with("--");
        let value_start = self.pos;
        let mut value = Vec::new();
        let mut seen_non_whitespace = false;
        loop {
            match self.peek() {
                None | Some(Token::Semicolon) => break,
                Some(Token::CloseCurly) => {
                    if nested {
                        break;
                    }
                    value.push(ComponentValue::Token(Token::CloseCurly));
                    self.pos += 1;
                    seen_non_whitespace = true;
                }
                Some(Token::OpenCurly) if !custom => {
                    // A top-level {}-block must be the entire value.
                    if seen_non_whitespace || !self.block_is_whole_value(nested) {
                        return None;
                    }
                    seen_non_whitespace = true;
                    if let Some(v) = self.consume_component_value() {
                        value.push(v);
                    }
                }
                Some(t) => {
                    if !t.is_whitespace() {
                        seen_non_whitespace = true;
                    }
                    if let Some(v) = self.consume_component_value() {
                        value.push(v);
                    }
                }
            }
        }
        let value_end = self.pos;
        let mut important = strip_important(&mut value);
        trim_trailing_whitespace(&mut value);
        if self.keep_text {
            self.value_text = custom
                .then(|| self.custom_value_text(value_start, value_end, important))
                .flatten();
        }
        if !custom && name.eq_ignore_ascii_case("unicode-range") {
            value = self.unicode_range_value(value_start, value_end);
            important = strip_important(&mut value);
            trim_trailing_whitespace(&mut value);
        }
        Some(RawDeclaration {
            name: normalize_property_name(name, custom),
            value,
            important,
            line: self.line_at(name_index),
        })
    }

    /// The source text of the value that spans tokens `start..end`, without
    /// trailing whitespace and the `!important` that `important` says it
    /// ends in; `None` when it is empty or does not have the expected
    /// shape.
    fn custom_value_text(&self, start: usize, end: usize, important: bool) -> Option<Arc<str>> {
        let tokens = &self.ts.tokens;
        let mut end = end;
        let skip_ws = |end: &mut usize| {
            while *end > start && matches!(tokens.get(*end - 1), Some(Token::Whitespace)) {
                *end -= 1;
            }
        };
        skip_ws(&mut end);
        if important {
            if end <= start || !tokens.get(end - 1).is_some_and(|t| t.is_ident("important")) {
                return None;
            }
            end -= 1;
            skip_ws(&mut end);
            if end <= start || !matches!(tokens.get(end - 1), Some(Token::Delim('!'))) {
                return None;
            }
            end -= 1;
            skip_ws(&mut end);
        }
        if end <= start {
            return Some(Arc::from(""));
        }
        let from = *self.ts.offsets.get(start)? as usize;
        let to = *self.ts.offsets.get(end)? as usize;
        let text = self.src.get(from..to)?;
        Some(Arc::from(text.trim_end_matches([' ', '\t', '\n'])))
    }

    /// For a `{` at `pos` starting a declaration value: is the block the
    /// whole value, i.e. followed only by whitespace, an optional
    /// `!important`, and the end of the declaration?
    fn block_is_whole_value(&self, nested: bool) -> bool {
        let tokens = &self.ts.tokens;
        let mut i = self.after_block(self.pos);
        let skip_ws = |i: &mut usize| {
            while matches!(tokens.get(*i), Some(Token::Whitespace)) {
                *i += 1;
            }
        };
        skip_ws(&mut i);
        if matches!(tokens.get(i), Some(Token::Delim('!'))) {
            i += 1;
            skip_ws(&mut i);
            if !tokens.get(i).is_some_and(|t| t.is_ident("important")) {
                return false;
            }
            i += 1;
            skip_ws(&mut i);
        }
        match tokens.get(i) {
            None | Some(Token::Semicolon) => true,
            Some(Token::CloseCurly) => nested,
            Some(_) => false,
        }
    }

    /// The `unicode-range` special case of §5.5.6 step 8: re-tokenize the
    /// original text of the value with unicode ranges allowed (§5.5.11).
    fn unicode_range_value(&self, start: usize, end: usize) -> Vec<ComponentValue> {
        let from = self.ts.offsets.get(start).copied().unwrap_or(0) as usize;
        let to = self.ts.offsets.get(end).copied().unwrap_or(0) as usize;
        let text = self.src.get(from..to).unwrap_or_default();
        let mut p = Parser::new(text, TokenStream::new(text, true), self.depth);
        p.depth_reported = self.depth_reported;
        p.consume_component_values(None, false)
    }

    /// "Consume the remnants of a bad declaration" (§5.5.6).
    fn consume_bad_declaration_remnants(&mut self, nested: bool) {
        loop {
            match self.peek() {
                None => return,
                Some(Token::Semicolon) => {
                    self.pos += 1;
                    return;
                }
                Some(Token::CloseCurly) => {
                    if nested {
                        return;
                    }
                    self.pos += 1;
                }
                Some(
                    Token::OpenCurly | Token::OpenSquare | Token::OpenParen | Token::Function(_),
                ) => {
                    self.skip_block();
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    /// §5.5.7 "consume a list of component values".
    fn consume_component_values(
        &mut self,
        stop: Option<Stop>,
        nested: bool,
    ) -> Vec<ComponentValue> {
        let mut values = Vec::new();
        loop {
            match self.peek() {
                None => return values,
                Some(t) if is_stop(t, stop) => return values,
                Some(Token::CloseCurly) => {
                    if nested {
                        return values;
                    }
                    values.push(ComponentValue::Token(Token::CloseCurly));
                    self.pos += 1;
                }
                Some(_) => {
                    if let Some(v) = self.consume_component_value() {
                        values.push(v);
                    }
                }
            }
        }
    }

    /// §5.5.8 "consume a component value", with §5.5.9 "consume a simple
    /// block" and §5.5.10 "consume a function". `None` at EOF, or when the
    /// value is nested too deeply (it is then skipped).
    fn consume_component_value(&mut self) -> Option<ComponentValue> {
        let token = self.peek()?;
        let (kind, name) = match token {
            Token::OpenCurly => (Some(BlockKind::Curly), None),
            Token::OpenSquare => (Some(BlockKind::Square), None),
            Token::OpenParen => (Some(BlockKind::Paren), None),
            Token::Function(name) => (None, Some(name.clone())),
            t => {
                let t = t.clone();
                self.pos += 1;
                return Some(ComponentValue::Token(t));
            }
        };
        if self.depth >= MAX_NESTING_DEPTH {
            self.too_deep();
            self.skip_block();
            return None;
        }
        // The matching table says where the block ends (its mirror token,
        // or EOF); everything before that is the block's value.
        let end = self.after_block(self.pos);
        let close = end.saturating_sub(1);
        let closed = self
            .ts
            .matching
            .get(self.pos)
            .is_some_and(|&m| (m as usize) == close);
        let inner_end = if closed { close } else { end };
        self.pos += 1;
        self.depth += 1;
        let mut contents = Vec::new();
        while self.pos < inner_end {
            if let Some(v) = self.consume_component_value() {
                contents.push(v);
            }
        }
        self.depth -= 1;
        self.pos = end;
        Some(match (kind, name) {
            (Some(kind), _) => ComponentValue::Block { kind, contents },
            (None, Some(name)) => ComponentValue::Function {
                name,
                args: contents,
            },
            (None, None) => ComponentValue::Block {
                kind: BlockKind::Paren,
                contents,
            },
        })
    }
}

/// §5.5.3: the first two non-whitespace prelude values are an ident
/// starting with `--` and a colon.
fn looks_like_custom_property(prelude: &[ComponentValue]) -> bool {
    let mut it = prelude.iter().filter(|v| !v.is_whitespace());
    matches!(it.next(), Some(ComponentValue::Token(Token::Ident(n))) if n.starts_with("--"))
        && matches!(it.next(), Some(ComponentValue::Token(Token::Colon)))
}

/// §5.5.6 step 6: remove a trailing `!important`, returning whether one was
/// present.
fn strip_important(value: &mut Vec<ComponentValue>) -> bool {
    let mut non_ws = value
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, v)| !v.is_whitespace());
    let Some((_, last)) = non_ws.next() else {
        return false;
    };
    if !matches!(last, ComponentValue::Token(t) if t.is_ident("important")) {
        return false;
    }
    match non_ws.next() {
        Some((bang, ComponentValue::Token(Token::Delim('!')))) => {
            value.truncate(bang);
            true
        }
        _ => false,
    }
}

/// §5.5.6 step 7.
fn trim_trailing_whitespace(value: &mut Vec<ComponentValue>) {
    while value.last().is_some_and(ComponentValue::is_whitespace) {
        value.pop();
    }
}

/// Property names are ASCII case-insensitive except for custom properties
/// (the `RawDeclaration::name` contract).
fn normalize_property_name(name: Arc<str>, custom: bool) -> Arc<str> {
    if custom || !name.bytes().any(|b| b.is_ascii_uppercase()) {
        name
    } else {
        Arc::from(name.to_ascii_lowercase())
    }
}

// --- An+B (§6) ----------------------------------------------------------------

/// Parse `<an+b>` (§6.2) from component values (the argument of
/// `:nth-child()` and friends, without any `of S` part). Leading and
/// trailing whitespace is ignored. Returns `(A, B)`, saturated to `i32`.
pub fn parse_anb(values: &[ComponentValue]) -> Option<(i32, i32)> {
    let mut tokens = Vec::with_capacity(values.len());
    for v in values {
        tokens.push(v.as_token()?);
    }
    let start = tokens.iter().position(|t| !t.is_whitespace())?;
    let end = tokens.iter().rposition(|t| !t.is_whitespace())? + 1;
    let tokens = tokens.get(start..end)?;
    let mut i = 0;
    let first = *tokens.first()?;
    i += 1;

    // (A, the rest of the n-ident after the "n").
    let (a, rest): (f64, String) = match first {
        Token::Ident(s) if s.eq_ignore_ascii_case("odd") => return single(tokens, i, (2, 1)),
        Token::Ident(s) if s.eq_ignore_ascii_case("even") => return single(tokens, i, (2, 0)),
        Token::Number(n) if n.is_integer => return single(tokens, i, (0, sat(n.value))),
        Token::Dimension(n, unit) if n.is_integer => {
            (n.value, strip_n_prefix(unit, false)?.to_string())
        }
        Token::Ident(s) => {
            let rest = strip_n_prefix(s, true)?;
            let a = if starts_with_ci(s, "-n") { -1.0 } else { 1.0 };
            (a, rest.to_string())
        }
        Token::Delim('+') => {
            // '+'? n...: no whitespace allowed between '+' and the ident.
            let Token::Ident(s) = *tokens.get(i)? else {
                return None;
            };
            i += 1;
            (1.0, strip_n_prefix(s, false)?.to_string())
        }
        _ => return None,
    };
    let a = sat(a);

    let skip_ws = |i: &mut usize| {
        while tokens.get(*i).is_some_and(|t| t.is_whitespace()) {
            *i += 1;
        }
    };
    if rest.is_empty() {
        skip_ws(&mut i);
        match tokens.get(i) {
            None => Some((a, 0)),
            // <n-dimension> <signed-integer>
            Some(Token::Number(n)) if n.is_integer && n.has_sign => {
                single(tokens, i + 1, (a, sat(n.value)))
            }
            // <n-dimension> ['+' | '-'] <signless-integer>
            Some(Token::Delim(c @ ('+' | '-'))) => {
                let negate = *c == '-';
                i += 1;
                skip_ws(&mut i);
                match tokens.get(i) {
                    Some(Token::Number(n)) if n.is_integer && !n.has_sign => {
                        let b = if negate { -n.value } else { n.value };
                        single(tokens, i + 1, (a, sat(b)))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    } else if rest == "-" {
        // <ndash-dimension> <signless-integer>
        skip_ws(&mut i);
        match tokens.get(i) {
            Some(Token::Number(n)) if n.is_integer && !n.has_sign => {
                single(tokens, i + 1, (a, sat(-n.value)))
            }
            _ => None,
        }
    } else {
        // <ndashdigit-dimension> / <ndashdigit-ident> / <dashndashdigit-ident>
        let digits = rest.strip_prefix('-')?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let b = digits.bytes().fold(0i64, |acc, d| {
            acc.saturating_mul(10).saturating_add(i64::from(d - b'0'))
        });
        let b = i32::try_from(-b).unwrap_or(i32::MIN);
        single(tokens, i, (a, b))
    }
}

/// `result` if `tokens[i..]` is empty.
fn single(tokens: &[&Token], i: usize, result: (i32, i32)) -> Option<(i32, i32)> {
    if i >= tokens.len() {
        Some(result)
    } else {
        None
    }
}

fn sat(v: f64) -> i32 {
    // `as` saturates (and maps NaN to 0).
    v as i32
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.as_bytes()
            .iter()
            .zip(prefix.as_bytes())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// The part of an ident after a leading `n` (or `-n` when `allow_dash`).
fn strip_n_prefix(s: &str, allow_dash: bool) -> Option<&str> {
    if allow_dash && starts_with_ci(s, "-n") {
        return s.get(2..);
    }
    if starts_with_ci(s, "n") {
        return s.get(1..);
    }
    None
}

// --- unicode-range (CSS Fonts 4 §4.5) ----------------------------------------

/// Validate a `unicode-range` descriptor value (as produced by the parser,
/// which re-tokenizes it per §5.5.11): a comma-separated list of
/// `<unicode-range-token>`s. Returns the inclusive ranges, or `None` when
/// the declaration is invalid (CSS Fonts 4 §4.5: a range whose end is
/// before its start or beyond U+10FFFF, or anything that is not a
/// unicode-range token).
pub fn parse_unicode_ranges(values: &[ComponentValue]) -> Option<Vec<(u32, u32)>> {
    let mut ranges = Vec::new();
    for group in split_on_commas(values) {
        let mut it = group.iter().filter(|v| !v.is_whitespace());
        match (it.next(), it.next()) {
            (Some(ComponentValue::Token(Token::UnicodeRange(start, end))), None)
                if start <= end && *end <= 0x10FFFF =>
            {
                ranges.push((*start, *end));
            }
            _ => return None,
        }
    }
    if ranges.is_empty() {
        None
    } else {
        Some(ranges)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::serialize_component_values;

    fn ser(values: &[ComponentValue]) -> String {
        serialize_component_values(values)
    }

    fn decl_names(block: &BlockContents) -> Vec<String> {
        block.declarations().map(|d| d.name.to_string()).collect()
    }

    #[test]
    fn simple_stylesheet() {
        let rules =
            parse_stylesheet("<!-- a { color: red; Margin: 0 !IMPORTANT } -->\n@import 'x';");
        assert_eq!(rules.len(), 2);
        let RawRule::Qualified {
            prelude,
            block,
            line,
        } = &rules[0]
        else {
            panic!("expected a qualified rule");
        };
        assert_eq!(ser(prelude), "a ");
        assert_eq!(*line, 1);
        let decls = block.leading_declarations();
        assert_eq!(decls.len(), 2);
        assert_eq!(&*decls[0].name, "color");
        assert_eq!(ser(&decls[0].value), "red");
        assert!(!decls[0].important);
        assert_eq!(&*decls[1].name, "margin");
        assert!(decls[1].important);
        assert_eq!(ser(&decls[1].value), "0");
        let RawRule::At {
            name, block, line, ..
        } = &rules[1]
        else {
            panic!("expected an at-rule");
        };
        assert_eq!(&**name, "import");
        assert!(block.is_none());
        assert_eq!(*line, 2);
    }

    #[test]
    fn nesting_and_nested_declarations() {
        let rules = parse_stylesheet(
            ".a { color: red; &:hover { color: blue } b:focus{} margin: 0; @media print { x: y } z: 1 }",
        );
        let block = rules[0].block().unwrap();
        let kinds: Vec<&str> = block
            .items
            .iter()
            .map(|i| match i {
                BlockItem::Declarations(_) => "decls",
                BlockItem::Rule(RawRule::Qualified { .. }) => "rule",
                BlockItem::Rule(RawRule::At { .. }) => "at",
            })
            .collect();
        assert_eq!(kinds, ["decls", "rule", "rule", "decls", "at", "decls"]);
        assert_eq!(decl_names(block), ["color", "margin", "z"]);
        assert_eq!(block.leading_declarations().len(), 1);
        assert_eq!(block.child_items().len(), 5);
        let media = block.rules().nth(2).and_then(RawRule::block).unwrap();
        assert_eq!(decl_names(media), ["x"]);
    }

    #[test]
    fn declaration_vs_rule_disambiguation() {
        // `a:hover {}` is a rule; `--x: {a} b` is a custom property.
        let b = parse_block_contents("a:hover { c: d } --x: {a} b; e: {f}; g: {h} i; j: k");
        let names = decl_names(&b);
        assert_eq!(names, ["--x", "e", "j"]);
        // `g: {h}` re-parses as a (selector-invalid) rule that stops before `i;`.
        assert_eq!(b.rules().count(), 2);
        // The custom-property-looking rule at top level is dropped.
        assert!(parse_stylesheet("--x:hover { a: b } p {}").len() == 1);
    }

    #[test]
    fn declaration_list() {
        let d = parse_declaration_list(
            "color: red; ; @foo bar { } x y; width:1px; a b {c:d} e: f; g:h",
        );
        let names: Vec<_> = d.iter().map(|d| d.name.to_string()).collect();
        assert_eq!(names, ["color", "width", "g"]);
        assert_eq!(d[0].line, 1);
    }

    #[test]
    fn single_entry_points() {
        assert_eq!(parse_rule("  "), Err(SyntaxError::Empty));
        assert_eq!(parse_rule("a {} b {}"), Err(SyntaxError::ExtraInput));
        assert_eq!(parse_rule("a"), Err(SyntaxError::Invalid));
        assert!(parse_rule(" @a b; ").is_ok());
        assert_eq!(parse_declaration("a"), Err(SyntaxError::Invalid));
        assert_eq!(
            parse_declaration("a: b; c: d"),
            Err(SyntaxError::ExtraInput)
        );
        assert_eq!(
            parse_declaration(" a : b ").map(|d| ser(&d.value)),
            Ok("b".into())
        );
        assert_eq!(parse_component_value(" x y"), Err(SyntaxError::ExtraInput));
        assert_eq!(parse_component_value("/**/"), Err(SyntaxError::Empty));
        let groups = parse_comma_separated_component_values("a, b c,d");
        assert_eq!(groups.len(), 3);
    }

    #[test]
    fn unicode_range_declarations() {
        let rules = parse_stylesheet("@font-face { unicode-range: U+0-7F, u+4?? ; src: url(x) }");
        let block = rules[0].block().unwrap();
        let d = block.declarations().next().unwrap();
        assert_eq!(
            parse_unicode_ranges(&d.value),
            Some(vec![(0, 0x7F), (0x400, 0x4FF)])
        );
        assert_eq!(
            parse_unicode_ranges(&parse_unicode_range_descriptor("U+5-1")),
            None
        );
        assert_eq!(
            parse_unicode_ranges(&parse_unicode_range_descriptor("U+110000")),
            None
        );
        assert_eq!(
            parse_unicode_ranges(&parse_unicode_range_descriptor("U+1,")),
            None
        );
        assert_eq!(
            parse_unicode_ranges(&parse_unicode_range_descriptor("u+1e1ee1-1e1ee5")),
            None
        );
    }

    #[test]
    fn anb() {
        let p = |s: &str| parse_anb(&parse_component_values(s));
        assert_eq!(p("odd"), Some((2, 1)));
        assert_eq!(p(" EVEN "), Some((2, 0)));
        assert_eq!(p("3"), Some((0, 3)));
        assert_eq!(p("-n+3"), Some((-1, 3)));
        assert_eq!(p("+n - 2"), Some((1, -2)));
        assert_eq!(p("2n+ 1"), Some((2, 1)));
        assert_eq!(p("n- 1"), Some((1, -1)));
        assert_eq!(p("-n-1"), Some((-1, -1)));
        assert_eq!(p("3n-2"), Some((3, -2)));
        assert_eq!(p("+ n"), None);
        assert_eq!(p("3 n"), None);
        assert_eq!(p("3n + -6"), None);
        assert_eq!(p("99999999999n"), Some((i32::MAX, 0)));
        assert_eq!(p("n-99999999999999999999999"), Some((1, i32::MIN)));
    }

    #[test]
    fn deep_nesting_is_bounded() {
        for open in ["(", "[", "{", "f(", "a{", "@a{"] {
            let s = open.repeat(100_000);
            let _ = parse_stylesheet(&s);
            let _ = parse_component_values(&s);
            let _ = parse_declaration_list(&s);
            let _ = parse_block_contents(&s);
        }
        let v = parse_component_values(&"(".repeat(1000));
        let mut depth = 0;
        let mut cur = v.first();
        while let Some(ComponentValue::Block { contents, .. }) = cur {
            depth += 1;
            cur = contents.first();
        }
        assert_eq!(depth, MAX_NESTING_DEPTH);
        // Parsing resumes after the dropped content.
        let rules = parse_stylesheet(&format!("{}{} b {{}}", "a{".repeat(1000), "}".repeat(1000)));
        assert_eq!(rules.len(), 2);
    }

    #[test]
    fn line_numbers() {
        let rules = parse_stylesheet("a {\n  b: c;\n  d: e }\n\n@x;");
        let decls: Vec<u32> = rules[0]
            .block()
            .unwrap()
            .declarations()
            .map(|d| d.line)
            .collect();
        assert_eq!(decls, [2, 3]);
        assert_eq!(rules[1].line(), 5);
    }

    /// Timing probe, not a pass/fail test: run with
    /// `cargo test --release -p ferrite-css --lib bench_ -- --ignored --nocapture`.
    /// `FERRITE_CSS_BENCH=<file.css>` adds a real stylesheet.
    #[test]
    #[ignore = "timing probe; run in release with --nocapture"]
    fn bench_parse() {
        use std::time::Instant;
        fn time(label: &str, css: &str) -> f64 {
            let mut best = f64::MAX;
            for _ in 0..5 {
                let t = Instant::now();
                let rules = parse_stylesheet(css);
                std::hint::black_box(&rules);
                best = best.min(t.elapsed().as_secs_f64() * 1e3);
            }
            let mut tok_ms = f64::MAX;
            let mut count = 0;
            for _ in 0..5 {
                let t = Instant::now();
                let tokens = crate::tokenizer::tokenize(css);
                tok_ms = tok_ms.min(t.elapsed().as_secs_f64() * 1e3);
                count = tokens.len();
            }
            eprintln!(
                "{label:<28} {:>8} KB {:>8} tokens  tokenize {tok_ms:>7.2} ms  parse_stylesheet {best:>7.2} ms",
                css.len() / 1024,
                count
            );
            best
        }
        if let Some(path) = std::env::var_os("FERRITE_CSS_BENCH") {
            let css = std::fs::read_to_string(path).unwrap();
            time("FERRITE_CSS_BENCH", &css);
            time("FERRITE_CSS_BENCH x5", &css.repeat(5));
        }
        // `FERRITE_CSS_BENCH_HTML=<page.html>`: every `style="..."` attribute
        // (naive extraction, no entity decoding) through the style-attribute
        // entry point, and every `<style>` element through parse_stylesheet.
        if let Some(path) = std::env::var_os("FERRITE_CSS_BENCH_HTML") {
            let html = std::fs::read_to_string(path).unwrap();
            let attrs: Vec<&str> = html
                .split("style=\"")
                .skip(1)
                .filter_map(|s| s.split('"').next())
                .collect();
            let sheets: Vec<&str> = html
                .split("<style")
                .skip(1)
                .filter_map(|s| s.split_once('>').map(|(_, rest)| rest))
                .filter_map(|s| s.split("</style>").next())
                .collect();
            let mut best = f64::MAX;
            let mut decls = 0;
            for _ in 0..5 {
                let t = Instant::now();
                decls = attrs
                    .iter()
                    .map(|a| parse_declaration_list(a).len())
                    .sum::<usize>();
                for sheet in &sheets {
                    std::hint::black_box(parse_stylesheet(sheet));
                }
                best = best.min(t.elapsed().as_secs_f64() * 1e3);
            }
            let bytes: usize = sheets.iter().map(|s| s.len()).sum();
            eprintln!(
                "page: {} style attributes ({decls} declarations), {} <style> ({} KB): {best:.2} ms",
                attrs.len(),
                sheets.len(),
                bytes / 1024
            );
        }
        let rule = ".mw-parser-output .infobox th.infobox-label, div#content > p:not(.x)::before \
            { color: #202122; margin: 0.5em 1em !important; background: url(data:image/svg+xml,abc) \
            no-repeat; font: 14px/1.6 sans-serif; --x: { a } b; &:hover { color: red } }\n";
        time("synthetic 1 MB", &rule.repeat(1024 * 1024 / rule.len()));
        // Hostile families: time at n and 4n should scale by ~4.
        type Family = (&'static str, fn(usize) -> String);
        let families: [Family; 8] = [
            ("decl-or-rule preludes", |n| {
                format!("a{{{}}}", "x:y z {} ".repeat(n))
            }),
            ("block-first decls", |n| {
                format!("a{{{}}}", "x:{} y;".repeat(n))
            }),
            ("unclosed blocks", |n| "x:{".repeat(n)),
            ("deep parens", |n| "(".repeat(n)),
            ("deep rules", |n| "a{".repeat(n)),
            ("stray closers", |n| "}]) ".repeat(n)),
            ("bad decls in list", |n| {
                format!("a{{{}}}", "a{b ".repeat(n))
            }),
            ("custom prop braces", |n| {
                format!(":root{{--x:{}}}", "{".repeat(n))
            }),
        ];
        for (name, make) in families {
            let n = 50_000;
            let small = time(name, &make(n));
            let big = time(name, &make(4 * n));
            eprintln!("    ratio 4n/n = {:.1}", big / small.max(1e-3));
        }
    }
}
