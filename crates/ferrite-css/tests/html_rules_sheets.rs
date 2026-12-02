//! The HTML user-agent and quirks-mode style sheets
//! (`ferrite_css::html_rules`): they parse cleanly with the CSS Syntax
//! parser, and every declaration is accepted by the property parser.
//!
//! The property check needs the real `properties::parse_declaration` and
//! is `#[ignore]`d until the properties work is merged:
//!
//! ```text
//! cargo test -p ferrite-css --test html_rules_sheets -- --ignored --nocapture
//! ```
//!
//! It prints every dropped declaration.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ferrite_css::html_rules::{quirks_mode_stylesheet, user_agent_stylesheet};
use ferrite_css::properties::{ParserContext, parse_declaration};
use ferrite_css::syntax::{BlockKind, serialize_component_values};
use ferrite_css::{
    BlockItem, ComponentValue, RawDeclaration, RawRule, Token, parse_component_values,
    parse_stylesheet,
};

/// A style rule's selector text and declarations, flattened out of
/// `@media` blocks.
struct StyleRule {
    selector: String,
    declarations: Vec<RawDeclaration>,
}

/// Flatten a sheet, checking that it only contains `@namespace`, `@media`
/// and style rules whose blocks hold declarations only.
fn style_rules(css: &str) -> Vec<StyleRule> {
    let mut out = Vec::new();
    let rules = parse_stylesheet(css);
    assert!(!rules.is_empty());
    assert!(
        matches!(&rules[0], RawRule::At { name, block: None, .. } if name.eq_ignore_ascii_case("namespace")),
        "the sheet starts with @namespace"
    );
    for rule in &rules[1..] {
        collect(rule, &mut out, 0);
    }
    out
}

fn collect(rule: &RawRule, out: &mut Vec<StyleRule>, depth: usize) {
    match rule {
        RawRule::At {
            name, block, line, ..
        } => {
            assert!(
                name.eq_ignore_ascii_case("media") && depth == 0,
                "unexpected @{name} at line {line}"
            );
            let block = block.as_ref().expect("@media has a block");
            for item in &block.items {
                match item {
                    BlockItem::Rule(r) => collect(r, out, depth + 1),
                    BlockItem::Declarations(d) => {
                        panic!("declarations directly in @media at line {line}: {d:?}")
                    }
                }
            }
        }
        RawRule::Qualified {
            prelude,
            block,
            line,
        } => {
            let selector = serialize_component_values(prelude).trim().to_owned();
            assert!(!selector.is_empty(), "empty selector at line {line}");
            assert!(
                !prelude.iter().any(|v| matches!(
                    v,
                    ComponentValue::Token(Token::BadString | Token::BadUrl | Token::Semicolon)
                        | ComponentValue::Block {
                            kind: BlockKind::Curly,
                            ..
                        }
                )),
                "malformed selector at line {line}: {selector}"
            );
            assert!(
                block.child_items().is_empty(),
                "nested rule or stray tokens in the rule at line {line}: {selector}"
            );
            let declarations = block.leading_declarations().to_vec();
            assert!(!declarations.is_empty(), "empty rule at line {line}");
            for d in &declarations {
                assert!(
                    d.name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
                    "bad property name {:?} at line {}",
                    d.name,
                    d.line
                );
                assert!(
                    !d.value.is_empty(),
                    "empty value for {} at line {}",
                    d.name,
                    d.line
                );
            }
            out.push(StyleRule {
                selector,
                declarations,
            });
        }
    }
}

#[test]
fn ua_sheet_is_well_formed() {
    let rules = style_rules(user_agent_stylesheet());
    let decls: usize = rules.iter().map(|r| r.declarations.len()).sum();
    // 150 style rules (one inside @media) with 258 declarations as of
    // 2026-12-01; the bounds catch accidental truncation.
    assert!(rules.len() >= 150, "{} rules", rules.len());
    assert!(decls >= 258, "{decls} declarations");
    // Spot checks on content.
    let find = |sel: &str| {
        rules
            .iter()
            .find(|r| r.selector == sel)
            .unwrap_or_else(|| panic!("no rule for {sel}"))
    };
    let decl = |sel: &str, prop: &str| {
        let d = rules
            .iter()
            .filter(|r| r.selector == sel)
            .flat_map(|r| &r.declarations)
            .find(|d| &*d.name == prop)
            .unwrap_or_else(|| panic!("no {prop} for {sel}"));
        serialize_component_values(&d.value)
    };
    let css = |text: &str| serialize_component_values(&parse_component_values(text));
    assert_eq!(decl("h1", "font-size"), css("2.00em"));
    assert_eq!(decl("h1", "margin-block"), css("0.67em"));
    assert_eq!(decl("h6", "font-size"), css("0.67em"));
    assert_eq!(decl(":link", "color"), "LinkText");
    assert_eq!(decl("noscript", "display"), "none");
    assert!(find("noscript").declarations[0].important);
    assert_eq!(decl("body", "margin"), "8px");
    assert_eq!(decl("td, th", "padding"), "1px");
    assert_eq!(decl("mark", "background"), "yellow");
    assert!(
        !rules
            .iter()
            .any(|r| r.selector.contains("article") && r.selector.ends_with("h1")),
        "no h1-in-sectioning-content rules (removed from HTML in 2025)"
    );
}

#[test]
fn quirks_sheet_is_well_formed() {
    let rules = style_rules(quirks_mode_stylesheet());
    assert_eq!(rules.len(), 8);
    assert!(rules.iter().any(|r| r.selector == "form"));
    assert!(
        rules
            .iter()
            .any(|r| r.selector == "table" && r.declarations.len() == 7)
    );
}

/// Run every declaration of `css` through the property parser and return
/// the rejected ones as `line N: selector { name: value }`.
fn rejected(css: &str) -> (usize, Vec<String>) {
    let ctx = ParserContext::default();
    let mut total = 0;
    let mut failures = Vec::new();
    for rule in style_rules(css) {
        for d in &rule.declarations {
            total += 1;
            if let Err(e) = parse_declaration(d, &ctx) {
                failures.push(format!(
                    "line {}: {} {{ {}: {} }}  ({e:?})",
                    d.line,
                    rule.selector.replace('\n', " "),
                    d.name,
                    serialize_component_values(&d.value)
                ));
            }
        }
    }
    (total, failures)
}

#[test]
#[ignore = "needs the real properties::parse_declaration (PROPERTIES agent)"]
fn ua_sheet_has_no_dropped_declarations() {
    let (total, failures) = rejected(user_agent_stylesheet());
    for f in &failures {
        println!("{f}");
    }
    println!("{} of {total} UA declarations rejected", failures.len());
    assert!(failures.is_empty());
}

#[test]
#[ignore = "needs the real properties::parse_declaration (PROPERTIES agent)"]
fn quirks_sheet_has_no_dropped_declarations() {
    let (total, failures) = rejected(quirks_mode_stylesheet());
    for f in &failures {
        println!("{f}");
    }
    println!("{} of {total} quirks declarations rejected", failures.len());
    assert!(failures.is_empty());
}
