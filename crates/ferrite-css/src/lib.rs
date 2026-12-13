//! Ferrite's style system.
//!
//! - [`syntax`]: CSS Syntax 3 tokens and component values, serialization
//! - [`tokenizer`]: CSS Syntax 3 §3.3/§4 tokenizer
//! - [`parser`]: CSS Syntax 3 §5 parser (rules, declarations, component
//!   values), An+B (§6), `unicode-range` values
//! - [`encoding`]: decoding stylesheet bytes (CSS Syntax 3 §3.2)
//! - [`stylist`]: public entry point ([`Stylist`], [`StyleMap`], [`Stylesheet`], [`Device`])
//! - [`selectors`]: Selectors 4 parsing, specificity and serialization
//! - [`matching`]: right-to-left selector matching (HTML pseudo-classes)
//! - [`bloom`]: the ancestor Bloom filter used during restyle
//! - [`cascade`]: rule buckets, layers and cascade ordering ([`cascade::CascadeEntry`] debug API)
//! - [`rules`]: the typed rule tree (nesting, `@media`, `@supports`, `@layer`, `@import`, `@font-face`)
//! - [`media`]: media queries ([`MediaList`])
//! - [`supports`]: `@supports` conditions
//! - [`invalidation`]: style invalidation maps
//! - [`properties`]: property tables, value parsing, computation
//! - [`html_rules`]: HTML §15 rendering rules (UA sheet, quirks sheet, presentational hints)
//! - [`values`]: computed-value types
//! - [`quotes`]: `quotes: auto` marks by content language (CLDR)
//! - [`computed`]: [`ComputedStyle`], the contract consumed by layout and paint
//! - [`cssom`]: CSS value serialization and the declaration-block object model
//!   (`element.style`, `getComputedStyle`)
//!
//! # CSS syntax API
//!
//! Everything follows the current CSS Syntax 3 Editor's Draft
//! (<https://drafts.csswg.org/css-syntax-3/>), including the CSS Nesting
//! changes to block parsing. Every function takes hostile input: none of
//! them fails or panics, nesting is bounded by
//! [`parser::MAX_NESTING_DEPTH`] (deeper content is consumed and dropped,
//! with a compat-log entry), and all work is linear in the input.
//!
//! | Need | Function | Spec |
//! |---|---|---|
//! | Bytes of a `<link>`/`@import` sheet to text | [`decode_stylesheet_bytes`] | §3.2 |
//! | Tokens of a string | [`tokenize`] (or [`tokenizer::Tokenizer`], [`tokenizer::TokenStream`] for positions) | §3.3, §4 |
//! | A whole stylesheet (`<style>`, `<link>`) | [`parse_stylesheet`] → `Vec<`[`RawRule`]`>` | §5.4.3 |
//! | `CSSStyleSheet.replace()` | [`parse_rule_list`] | §5.4.4 |
//! | The `style` attribute, `cssText` | [`parse_declaration_list`] → `Vec<`[`RawDeclaration`]`>` | §5.4.5 |
//! | A style rule body (mixed declarations and nested rules) | [`parse_block_contents`] → [`BlockContents`] | §5.5.5 |
//! | `insertRule()` | [`parse_rule`] | §5.4.6 |
//! | `@supports (prop: value)` | [`parse_declaration`] | §5.4.7 |
//! | One value (`attr()`) | [`parse_component_value`] | §5.4.8 |
//! | A property value, selector list, media query list | [`parse_component_values`] → `Vec<`[`ComponentValue`]`>` | §5.4.9 |
//! | Comma-separated groups | [`parse_comma_separated_component_values`], or [`parser::split_on_commas`] on parsed values | §5.4.10 |
//! | `:nth-child(An+B)` | [`parse_anb`] on component values → `(A, B)` | §6 |
//! | `@font-face { unicode-range }` | [`parse_unicode_ranges`] on the declaration value | §5.5.11, CSS Fonts 4 §4.5 |
//! | Back to text (custom properties, `var()`, devtools) | [`syntax::serialize_component_values`], [`syntax::serialize_tokens`] | §9 |
//!
//! ## The rule tree
//!
//! A [`RawRule`] is either `Qualified { prelude, block, line }` or
//! `At { name, prelude, block: Option<BlockContents>, line }`. Preludes are
//! raw component values (selectors and at-rule preludes are parsed by their
//! own grammars). A [`BlockContents`] holds, in source order, runs of
//! declarations ([`BlockItem::Declarations`]) and nested rules
//! ([`BlockItem::Rule`]):
//!
//! - For a **style rule**, [`BlockContents::leading_declarations`] are the
//!   rule's own declarations and [`BlockContents::child_items`] its child
//!   rules, where each later declaration run is a *nested declarations
//!   rule* (CSS Nesting §3.3) and keeps its place among the rules.
//! - For **`@media`/`@supports`/`@layer`/`@container`** at top level, use
//!   [`BlockContents::rules`] (declarations are invalid there); nested
//!   inside a style rule their declaration runs are nested declarations
//!   rules, as above.
//! - For **descriptor blocks** (`@font-face`, `@page`'s own declarations,
//!   `@property`), use [`BlockContents::declarations`].
//!
//! The parser is grammar-agnostic: it returns every well-formed rule and
//! declaration and leaves "valid in the current context" to the consumer.
//! Declaration names are ASCII-lowercased except custom properties;
//! values have surrounding whitespace and `!important` removed
//! ([`RawDeclaration::important`]). Lines are 1-based.
//!
//! `unicode-range` declarations are special-cased by the parser (§5.5.6
//! step 8): their value holds [`syntax::Token::UnicodeRange`] tokens,
//! which ordinary tokenization never produces.
//!
//! Compare at-rule names, idents and function names with
//! `eq_ignore_ascii_case` ([`syntax::Token::is_ident`]); they keep the case
//! the author wrote.
//!
//! # Style resolution API
//!
//! | Need | API |
//! |---|---|
//! | Parse a `<link>`/`<style>`/`@import`ed sheet | [`Stylesheet::parse`]; inline `<style>`: [`Stylesheet::parse_with_base`] with the document base URL |
//! | `<link media>` / `<style media>` | [`MediaList::parse`] + [`MediaList::evaluate`], or [`Stylesheet::set_media`] (re-evaluated on device changes) |
//! | Imports to fetch | [`Stylesheet::import_urls`] (absolute), then [`Stylist::provide_import`] (and recurse into the fetched sheet's own imports) |
//! | Install sheets | [`Stylist::set_author_sheets`], [`Stylist::set_user_sheets`] |
//! | Viewport, DPR, color scheme | [`Stylist::set_device`] |
//! | Bring styles up to date | [`Stylist::restyle`] → [`StyleMap`] (+ `LAYOUT_DIRTY`/`PAINT_DIRTY`/`CHILDREN_DIRTY` bits) |
//! | After DOM changes | [`Stylist::invalidate_attribute_change`], [`Stylist::invalidate_state_change`] (after `Document::set_element_state`), [`Stylist::invalidate_children_change`] |
//! | Devtools: why does this element look like this? | [`Stylist::applicable_declarations`] → [`CascadeEntry`] list in cascade order |
//! | `querySelector`-style matching | [`SelectorList::parse`] + [`matching::matches_list`] |
//! | `@font-face` | [`Stylist::font_faces`] |
//! | A `<length>` outside elements (`<img sizes>`, with `calc()`/`min()`/`max()`) | [`eval_length`] with the [`Device`] |
//! | Skip unchanged elements | [`StyleMap`] keeps an element's `Arc<ComputedStyle>` across restyles when its values did not change: compare with `Arc::ptr_eq` |
//! | Does an element have `::before`/`::after`/`::marker`/... styles? | [`StyleMap::has_pseudo`] (O(1)), then [`StyleMap::pseudo`] |
//! | `open-quote`/`close-quote` marks | [`ComputedStyle::quote_pair`] with [`matching::element_language`] (`quotes: auto` uses [`quotes::auto_quotes`]) |
//!
//! Unsupported CSS (unknown at-rules, `@container` contents, unknown
//! pseudo-classes, pseudo-elements without rendering, unknown media
//! features, declarations the property code rejects) is dropped per the
//! specs' error handling and reported to `ferrite://compat`.

pub mod bloom;
pub mod cascade;
pub mod computed;
pub mod cssom;
pub mod encoding;
pub mod html_rules;
pub mod invalidation;
pub mod matching;
pub mod media;
pub mod parser;
pub mod properties;
pub mod query;
pub mod quotes;
pub mod rules;
pub mod selectors;
pub mod stylist;
pub mod supports;
pub mod syntax;
pub mod tokenizer;
pub mod values;

pub use cascade::{CascadeEntry, DeclarationSource};
pub use computed::{ComputedStyle, PseudoElement};
pub use encoding::decode_stylesheet_bytes;
pub use media::MediaList;
pub use parser::{
    BlockContents, BlockItem, RawRule, SyntaxError, parse_anb, parse_block_contents,
    parse_comma_separated_component_values, parse_component_value, parse_component_values,
    parse_declaration, parse_declaration_list, parse_rule, parse_rule_list, parse_stylesheet,
    parse_unicode_ranges,
};
pub use selectors::{SelectorList, Specificity};
pub use stylist::{Device, FontFaceRule, RestyleStats, StyleMap, Stylesheet, Stylist, eval_length};
pub use syntax::{ComponentValue, RawDeclaration, Token};
pub use tokenizer::tokenize;
