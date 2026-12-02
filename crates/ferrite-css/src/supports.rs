//! `@supports` conditions (CSS Conditional 5 §6,
//! <https://drafts.csswg.org/css-conditional-5/#at-supports>).
//!
//! ```text
//! <supports-condition> = not <supports-in-parens>
//!                      | <supports-in-parens> [ and <supports-in-parens> ]*
//!                      | <supports-in-parens> [ or <supports-in-parens> ]*
//! <supports-in-parens> = ( <supports-condition> ) | <supports-feature> | <general-enclosed>
//! <supports-feature>   = selector( <complex-selector> ) | font-tech( … ) | font-format( … )
//!                      | ( <declaration> )
//! ```
//!
//! A declaration is supported when [`properties::parse_declaration`]
//! accepts it (custom properties always are); `selector()` when the
//! complex selector parses and can match (unknown `-webkit-`
//! pseudo-elements are not "supported"); `font-tech()` and `font-format()`
//! are false until web fonts load (Milestone 10). `<general-enclosed>` is
//! false. The result does not depend on the device, so conditions are
//! evaluated once, at parse time.

use crate::parser::parse_declaration;
use crate::properties::{self, ParserContext};
use crate::selectors::parser::parse_single_complex;
use crate::selectors::{Namespaces, SelectorFlags, SelectorParseContext};
use crate::syntax::{BlockKind, ComponentValue, RawDeclaration, Token, serialize_component_values};

/// Evaluate a `<supports-condition>`; `None` when the prelude does not
/// match the grammar (the rule is then dropped).
pub fn evaluate_condition(
    values: &[ComponentValue],
    ctx: &ParserContext,
    namespaces: Option<&Namespaces>,
) -> Option<bool> {
    let parts: Vec<&ComponentValue> = values.iter().filter(|v| !v.is_whitespace()).collect();
    condition(&parts, ctx, namespaces)
}

/// The `supports(…)` import condition (CSS Cascade 5 §2.1): a
/// `<supports-condition>` or a bare `<declaration>`.
pub fn evaluate_import_condition(
    args: &[ComponentValue],
    ctx: &ParserContext,
    namespaces: Option<&Namespaces>,
) -> bool {
    if let Some(r) = evaluate_condition(args, ctx, namespaces) {
        return r;
    }
    declaration_supported(args, ctx)
}

fn kw(v: Option<&&ComponentValue>, k: &str) -> bool {
    matches!(v, Some(ComponentValue::Token(Token::Ident(s))) if s.eq_ignore_ascii_case(k))
}

fn condition(
    parts: &[&ComponentValue],
    ctx: &ParserContext,
    ns: Option<&Namespaces>,
) -> Option<bool> {
    if kw(parts.first(), "not") {
        if parts.len() != 2 {
            return None;
        }
        return Some(!in_parens(parts.get(1)?, ctx, ns)?);
    }
    let mut result = in_parens(parts.first()?, ctx, ns)?;
    let mut op: Option<bool> = None;
    let mut i = 1;
    while i < parts.len() {
        let is_and = if kw(parts.get(i), "and") {
            true
        } else if kw(parts.get(i), "or") {
            false
        } else {
            return None;
        };
        if op.is_some_and(|o| o != is_and) {
            return None;
        }
        op = Some(is_and);
        let next = in_parens(parts.get(i + 1)?, ctx, ns)?;
        result = if is_and {
            result && next
        } else {
            result || next
        };
        i += 2;
    }
    Some(result)
}

fn in_parens(v: &ComponentValue, ctx: &ParserContext, ns: Option<&Namespaces>) -> Option<bool> {
    match v {
        ComponentValue::Block {
            kind: BlockKind::Paren,
            contents,
        } => {
            let parts: Vec<&ComponentValue> =
                contents.iter().filter(|v| !v.is_whitespace()).collect();
            if let Some(r) = condition(&parts, ctx, ns) {
                return Some(r);
            }
            // `( <declaration> )`, else <general-enclosed> (false).
            Some(declaration_supported(contents, ctx))
        }
        ComponentValue::Function { name, args } => {
            if name.eq_ignore_ascii_case("selector") {
                let sctx = SelectorParseContext {
                    namespaces: ns,
                    nesting: None,
                };
                return Some(
                    parse_single_complex(args, &sctx)
                        .is_ok_and(|s| !s.flags.contains(SelectorFlags::NEVER)),
                );
            }
            // font-tech(), font-format(): no web fonts yet. Any other
            // function is <general-enclosed>.
            Some(false)
        }
        _ => None,
    }
}

fn declaration_supported(contents: &[ComponentValue], ctx: &ParserContext) -> bool {
    let text = serialize_component_values(contents);
    let Ok(decl) = parse_declaration(&text) else {
        return false;
    };
    is_supported(&decl, ctx)
}

/// Whether the property code accepts `decl`.
pub(crate) fn is_supported(decl: &RawDeclaration, ctx: &ParserContext) -> bool {
    if decl.name.starts_with("--") {
        return true;
    }
    properties::parse_declaration(decl, ctx).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    fn eval(s: &str) -> Option<bool> {
        evaluate_condition(&parse_component_values(s), &ParserContext::default(), None)
    }

    #[test]
    fn grammar() {
        assert_eq!(eval("(--x: 1)"), Some(true));
        assert_eq!(eval("not (--x: 1)"), Some(false));
        assert_eq!(eval("(--x: 1) and (--y: 2)"), Some(true));
        assert_eq!(eval("(--x: 1) or (foo: bar)"), Some(true));
        assert_eq!(eval("((--x: 1))"), Some(true));
        assert_eq!(eval("(--x: 1) and (--y: 2) or (--z: 3)"), None);
        assert_eq!(eval("not (--x: 1) and (--y: 2)"), None);
        assert_eq!(eval("--x: 1"), None);
        assert_eq!(eval(""), None);
        assert_eq!(eval("(foo)"), Some(false));
        assert_eq!(eval("not (foo)"), Some(true));
        assert_eq!(eval("foo(bar)"), Some(false));
        assert_eq!(eval("not foo(bar)"), Some(true));
    }

    #[test]
    fn selector_function() {
        assert_eq!(eval("selector(a > b)"), Some(true));
        assert_eq!(eval("selector(:has(> img))"), Some(true));
        assert_eq!(eval("selector(:focus-visible)"), Some(true));
        assert_eq!(eval("selector(:foo)"), Some(false));
        assert_eq!(eval("selector(a, b)"), Some(false));
        assert_eq!(eval("selector(::-webkit-foo)"), Some(false));
        assert_eq!(eval("selector(::file-selector-button)"), Some(false));
        assert_eq!(eval("selector(a::before)"), Some(true));
        assert_eq!(eval("font-tech(color-COLRv1)"), Some(false));
        assert_eq!(eval("font-format(woff2)"), Some(false));
    }

    #[test]
    fn import_condition() {
        let ctx = ParserContext::default();
        assert!(evaluate_import_condition(
            &parse_component_values("--x: 1"),
            &ctx,
            None
        ));
        assert!(!evaluate_import_condition(
            &parse_component_values("foo bar"),
            &ctx,
            None
        ));
    }
}
