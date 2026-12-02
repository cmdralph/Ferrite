//! Selector parsing from component values (Selectors 4 §16 grammar, CSS
//! Nesting 1 §2 for nested style rules).
//!
//! ```text
//! <complex-selector>  = <complex-selector-unit> [ <combinator>? <complex-selector-unit> ]*
//! <complex-selector-unit> = [ <compound-selector>? <pseudo-compound-selector>* ]!
//! <compound-selector> = [ <type-selector>? <subclass-selector>* ]!
//! <relative-selector> = <combinator>? <complex-selector>
//! <combinator> = '>' | '+' | '~'
//! ```
//!
//! Whitespace separates compounds (descendant combinator) and may surround
//! combinators; it is not allowed inside a compound. Invalid selectors make
//! the whole list invalid, except inside the forgiving lists of `:is()` and
//! `:where()`, which drop just the invalid complex selectors.

use std::sync::Arc;

use ferrite_dom::{Atom, Namespace};

use super::{
    AttrCase, AttrNamespace, AttrOperator, AttrSelector, Combinator, ComplexSelector, Compound,
    IsKind, MAX_SELECTOR_DEPTH, Namespaces, NthKind, NthSelector, PseudoClass,
    PseudoElementSelector, SelectorFlags, SelectorList, Simple, Specificity, TextDirection,
    is_html_case_insensitive_attribute,
};
use crate::parser::{parse_anb, parse_component_values, split_on_commas};
use crate::syntax::{BlockKind, ComponentValue, HashKind, Token};

/// Why a selector is invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectorError {
    /// Nothing to parse (or an empty compound).
    Empty,
    /// A token that does not fit the grammar.
    Unexpected,
    UnknownPseudoClass(Box<str>),
    UnknownPseudoElement(Box<str>),
    UndeclaredNamespacePrefix(Box<str>),
    /// Exceeds [`MAX_SELECTOR_DEPTH`].
    TooComplex,
}

impl SelectorError {
    /// The `ferrite://compat` feature name for unsupported (rather than
    /// merely malformed) selectors.
    pub fn compat_feature(&self) -> Option<String> {
        match self {
            SelectorError::UnknownPseudoClass(n) => Some(format!(":{n}")),
            SelectorError::UnknownPseudoElement(n) => Some(format!("::{n}")),
            SelectorError::TooComplex => Some("selector nesting depth limit".to_owned()),
            _ => None,
        }
    }
}

/// Context for parsing a selector list.
#[derive(Clone, Copy, Debug, Default)]
pub struct SelectorParseContext<'a> {
    /// `@namespace` declarations of the sheet.
    pub namespaces: Option<&'a Namespaces>,
    /// The parent style rule's selectors, when parsing a nested style rule
    /// (CSS Nesting §2): the prelude is a `<relative-selector-list>` and `&`
    /// stands for these selectors. `None` at top level, where `&` means
    /// `:scope`.
    pub nesting: Option<&'a SelectorList>,
}

/// Parse a `<selector-list>` (or, with [`SelectorParseContext::nesting`], a
/// nested style rule's `<relative-selector-list>`) from component values.
pub fn parse_selector_list(
    values: &[ComponentValue],
    ctx: &SelectorParseContext<'_>,
) -> Result<SelectorList, SelectorError> {
    let mut p = Parser::new(ctx);
    let groups = split_on_commas(values);
    if groups.is_empty() {
        return Err(SelectorError::Empty);
    }
    let mut out = Vec::with_capacity(groups.len());
    for g in groups {
        p.saw_nesting = false;
        let (mut sel, leading) = p.complex(g, ctx.nesting.is_some(), true, false)?;
        if let Some(parent) = p.nesting_list.clone() {
            p.resolve_nesting(&mut sel, leading, &parent);
        }
        if usize::from(sel.depth) > MAX_SELECTOR_DEPTH {
            return Err(SelectorError::TooComplex);
        }
        out.push(sel);
    }
    Ok(SelectorList::new(out))
}

/// [`parse_selector_list`] on text.
pub fn parse_selector_list_str(
    css: &str,
    ctx: &SelectorParseContext<'_>,
) -> Result<SelectorList, SelectorError> {
    parse_selector_list(&parse_component_values(css), ctx)
}

/// Parse a single `<complex-selector>` (for `@supports selector()`).
pub(crate) fn parse_single_complex(
    values: &[ComponentValue],
    ctx: &SelectorParseContext<'_>,
) -> Result<ComplexSelector, SelectorError> {
    let mut p = Parser::new(ctx);
    let (sel, _) = p.complex(values, false, true, false)?;
    if usize::from(sel.depth) > MAX_SELECTOR_DEPTH {
        return Err(SelectorError::TooComplex);
    }
    Ok(sel)
}

struct Cursor<'a> {
    v: &'a [ComponentValue],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn new(v: &'a [ComponentValue]) -> Self {
        Self { v, i: 0 }
    }
    fn peek(&self) -> Option<&'a ComponentValue> {
        self.v.get(self.i)
    }
    fn tok(&self, offset: usize) -> Option<&'a Token> {
        self.v
            .get(self.i + offset)
            .and_then(ComponentValue::as_token)
    }
    fn bump(&mut self, n: usize) {
        self.i = (self.i + n).min(self.v.len());
    }
    /// Skip whitespace; true if any was skipped.
    fn skip_ws(&mut self) -> bool {
        let start = self.i;
        while self.peek().is_some_and(ComponentValue::is_whitespace) {
            self.i += 1;
        }
        self.i != start
    }
    fn at_end(&self) -> bool {
        self.i >= self.v.len()
    }
    fn combinator(&self) -> Option<Combinator> {
        match self.tok(0)? {
            Token::Delim('>') => Some(Combinator::Child),
            Token::Delim('+') => Some(Combinator::NextSibling),
            Token::Delim('~') => Some(Combinator::LaterSibling),
            _ => None,
        }
    }
}

/// One parsed compound, before default-namespace handling.
struct ParsedCompound {
    simples: Vec<Simple>,
    specificity: Specificity,
    explicit_type: bool,
    pseudo_element: Option<PseudoElementSelector>,
}

struct Parser<'c> {
    ctx: &'c SelectorParseContext<'c>,
    /// The parent selectors usable by `&` (pseudo-element selectors
    /// removed: `&` cannot represent pseudo-elements).
    nesting_list: Option<SelectorList>,
    /// Specificity of `&` (largest of the parent's selectors).
    nesting_specificity: Specificity,
    /// Whether the current top-level complex selector contains `&`.
    saw_nesting: bool,
    in_has: bool,
    /// Functional pseudo-class nesting depth (recursion guard).
    depth: usize,
}

impl<'c> Parser<'c> {
    fn new(ctx: &'c SelectorParseContext<'c>) -> Self {
        let (nesting_list, nesting_specificity) = match ctx.nesting {
            Some(parent) => {
                let usable: Vec<ComplexSelector> = parent
                    .iter()
                    .filter(|s| s.pseudo_element.is_none())
                    .cloned()
                    .collect();
                let list = if usable.len() == parent.len() {
                    parent.clone()
                } else {
                    SelectorList::new(usable)
                };
                (Some(list), parent.max_specificity())
            }
            None => (None, Specificity::ZERO),
        };
        Self {
            ctx,
            nesting_list,
            nesting_specificity,
            saw_nesting: false,
            in_has: false,
            depth: 0,
        }
    }

    fn default_namespace(&self) -> Option<&Namespace> {
        self.ctx.namespaces.and_then(|n| n.default.as_ref())
    }

    fn resolve_prefix(&self, prefix: &str) -> Result<Namespace, SelectorError> {
        self.ctx
            .namespaces
            .and_then(|n| n.prefixes.get(prefix))
            .cloned()
            .ok_or_else(|| SelectorError::UndeclaredNamespacePrefix(prefix.into()))
    }

    /// Parse a selector list inside a functional pseudo-class.
    fn inner_list(
        &mut self,
        values: &[ComponentValue],
        forgiving: bool,
        relative: bool,
    ) -> Result<SelectorList, SelectorError> {
        if self.depth >= MAX_SELECTOR_DEPTH {
            return Err(SelectorError::TooComplex);
        }
        self.depth += 1;
        let mut out = Vec::new();
        let mut result = Ok(());
        let groups = split_on_commas(values);
        for g in groups.iter() {
            match self.complex(g, relative, false, true) {
                Ok((sel, _)) => out.push(sel),
                Err(e) => {
                    if !forgiving {
                        result = Err(e);
                        break;
                    }
                }
            }
        }
        self.depth -= 1;
        result?;
        if out.is_empty() && !forgiving {
            return Err(SelectorError::Empty);
        }
        Ok(SelectorList::new(out))
    }

    /// Parse one complex (or relative) selector. Returns the selector and
    /// its leading combinator, if any.
    fn complex(
        &mut self,
        values: &[ComponentValue],
        relative: bool,
        allow_pseudo_elements: bool,
        in_function: bool,
    ) -> Result<(ComplexSelector, Option<Combinator>), SelectorError> {
        let mut c = Cursor::new(values);
        c.skip_ws();
        if c.at_end() {
            return Err(SelectorError::Empty);
        }
        let mut leading = None;
        if relative && let Some(comb) = c.combinator() {
            leading = Some(comb);
            c.bump(1);
            c.skip_ws();
        }
        // Left to right while parsing.
        let mut compounds: Vec<ParsedCompound> = Vec::new();
        let mut combinators: Vec<Combinator> = Vec::new();
        loop {
            let compound = self.compound(&mut c, allow_pseudo_elements)?;
            let has_pe = compound.pseudo_element.is_some();
            compounds.push(compound);
            let ws = c.skip_ws();
            if c.at_end() {
                break;
            }
            if has_pe {
                // Nothing may follow a pseudo-element's compound.
                return Err(SelectorError::Unexpected);
            }
            if let Some(comb) = c.combinator() {
                c.bump(1);
                c.skip_ws();
                combinators.push(comb);
            } else if ws {
                combinators.push(Combinator::Descendant);
            } else {
                return Err(SelectorError::Unexpected);
            }
        }

        // Default namespace (CSS Namespaces §5; Selectors 4 §4.2): applies
        // to every compound without an explicit type selector, except the
        // subject compounds of selectors inside functional pseudo-classes.
        let default_ns = self.default_namespace().cloned();
        let n = compounds.len();
        let mut specificity = Specificity::ZERO;
        let mut pseudo_element = None;
        let mut out: Vec<Compound> = Vec::with_capacity(n + 1);
        for (i, mut pc) in compounds.into_iter().enumerate().rev() {
            let is_subject = i + 1 == n;
            if !pc.explicit_type
                && let Some(ns) = &default_ns
                && !(in_function && is_subject)
            {
                pc.simples.insert(0, Simple::Namespace(ns.clone()));
            }
            specificity = specificity.plus(pc.specificity);
            if pc.pseudo_element.is_some() {
                specificity = specificity.plus(Specificity::ONE_TYPE);
                pseudo_element = pc.pseudo_element.take();
            }
            // compounds[i] is linked to compounds[i-1] (its left) by combinators[i-1].
            let combinator = if i > 0 {
                combinators.get(i - 1).copied()
            } else {
                None
            };
            out.push(Compound {
                simples: pc.simples.into_boxed_slice(),
                combinator,
            });
        }
        if relative && self.ctx.nesting.is_none() || (relative && in_function) {
            // A `:has()` argument: anchor the selector.
            let comb = leading.unwrap_or(Combinator::Descendant);
            if let Some(left) = out.last_mut() {
                left.combinator = Some(comb);
            }
            out.push(Compound {
                simples: Box::new([Simple::RelativeAnchor]),
                combinator: None,
            });
        }
        let mut sel = ComplexSelector {
            compounds: out.into_boxed_slice(),
            pseudo_element,
            specificity,
            flags: SelectorFlags::default(),
            depth: 0,
            ancestor_hashes: [0; 4],
        };
        sel.finish();
        Ok((sel, leading))
    }

    /// Apply CSS Nesting §2's relative-selector rules to a top-level
    /// selector of a nested style rule: a selector starting with a
    /// combinator, or without `&`, is relative to `&`.
    fn resolve_nesting(
        &mut self,
        sel: &mut ComplexSelector,
        leading: Option<Combinator>,
        parent: &SelectorList,
    ) {
        if leading.is_some() || !self.saw_nesting {
            let comb = leading.unwrap_or(Combinator::Descendant);
            let mut compounds = std::mem::take(&mut sel.compounds).into_vec();
            if let Some(left) = compounds.last_mut() {
                left.combinator = Some(comb);
            }
            compounds.push(Compound {
                simples: Box::new([Simple::Is(IsKind::Nesting, parent.clone())]),
                combinator: None,
            });
            sel.compounds = compounds.into_boxed_slice();
            sel.specificity = sel.specificity.plus(self.nesting_specificity);
        }
        splice_nesting(sel, parent);
        sel.finish();
    }

    /// `<compound-selector> <pseudo-compound-selector>?`
    fn compound(
        &mut self,
        c: &mut Cursor<'_>,
        allow_pseudo_elements: bool,
    ) -> Result<ParsedCompound, SelectorError> {
        let mut pc = ParsedCompound {
            simples: Vec::new(),
            specificity: Specificity::ZERO,
            explicit_type: false,
            pseudo_element: None,
        };
        self.type_selector(c, &mut pc)?;
        while let Some(v) = c.peek() {
            match v {
                ComponentValue::Token(Token::Whitespace) => break,
                ComponentValue::Token(Token::Delim('>' | '+' | '~')) => break,
                _ if pc.pseudo_element.is_some() => {
                    // Only user-action pseudo-classes may follow a
                    // pseudo-element (§3.6.3); they are matched against the
                    // originating element.
                    if let (Some(Token::Colon), Some(Token::Ident(name))) = (c.tok(0), c.tok(1))
                        && let Some(p) = PseudoClass::from_name(name)
                        && p.is_user_action()
                    {
                        c.bump(2);
                        pc.simples.push(Simple::PseudoClass(p));
                        pc.specificity = pc.specificity.plus(Specificity::ONE_CLASS);
                        continue;
                    }
                    return Err(SelectorError::Unexpected);
                }
                ComponentValue::Token(Token::Hash(name, HashKind::Id)) => {
                    c.bump(1);
                    pc.simples.push(Simple::Id(Atom::from(&**name)));
                    pc.specificity = pc.specificity.plus(Specificity::ONE_ID);
                }
                ComponentValue::Token(Token::Delim('.')) => match c.tok(1) {
                    Some(Token::Ident(name)) => {
                        c.bump(2);
                        pc.simples.push(Simple::Class(Atom::from(&**name)));
                        pc.specificity = pc.specificity.plus(Specificity::ONE_CLASS);
                    }
                    _ => return Err(SelectorError::Unexpected),
                },
                ComponentValue::Block {
                    kind: BlockKind::Square,
                    contents,
                } => {
                    c.bump(1);
                    let attr = self.attribute(contents)?;
                    pc.simples.push(Simple::Attr(Box::new(attr)));
                    pc.specificity = pc.specificity.plus(Specificity::ONE_CLASS);
                }
                ComponentValue::Token(Token::Delim('&')) => {
                    c.bump(1);
                    self.saw_nesting = true;
                    match &self.nesting_list {
                        Some(list) => {
                            pc.simples.push(Simple::Is(IsKind::Nesting, list.clone()));
                            pc.specificity = pc.specificity.plus(self.nesting_specificity);
                        }
                        // CSS Nesting §2.1: outside a style rule `&` is
                        // `:scope` (with zero specificity).
                        None => pc.simples.push(Simple::PseudoClass(PseudoClass::Scope)),
                    }
                }
                ComponentValue::Token(Token::Colon) => {
                    if matches!(c.tok(1), Some(Token::Colon)) {
                        c.bump(2);
                        let pe = self.pseudo_element(c.peek())?;
                        c.bump(1);
                        if !allow_pseudo_elements {
                            return Err(SelectorError::Unexpected);
                        }
                        pc.pseudo_element = Some(pe);
                    } else {
                        c.bump(1);
                        let Some(next) = c.peek() else {
                            return Err(SelectorError::Unexpected);
                        };
                        c.bump(1);
                        match next {
                            ComponentValue::Token(Token::Ident(name))
                                if PseudoElementSelector::is_legacy_single_colon(name) =>
                            {
                                if !allow_pseudo_elements {
                                    return Err(SelectorError::Unexpected);
                                }
                                pc.pseudo_element = PseudoElementSelector::from_name(name);
                            }
                            ComponentValue::Token(Token::Ident(name)) => {
                                let (simple, spec) = self.pseudo_class(name)?;
                                pc.simples.push(simple);
                                pc.specificity = pc.specificity.plus(spec);
                            }
                            ComponentValue::Function { name, args } => {
                                let (simple, spec) = self.functional_pseudo_class(name, args)?;
                                pc.simples.push(simple);
                                pc.specificity = pc.specificity.plus(spec);
                            }
                            _ => return Err(SelectorError::Unexpected),
                        }
                    }
                }
                _ => return Err(SelectorError::Unexpected),
            }
        }
        if pc.simples.is_empty() && !pc.explicit_type && pc.pseudo_element.is_none() {
            return Err(SelectorError::Empty);
        }
        Ok(pc)
    }

    /// `<type-selector>` = `<wq-name> | <ns-prefix>? '*'`.
    fn type_selector(
        &mut self,
        c: &mut Cursor<'_>,
        pc: &mut ParsedCompound,
    ) -> Result<(), SelectorError> {
        let is_name = |t: Option<&Token>| matches!(t, Some(Token::Ident(_) | Token::Delim('*')));
        // (namespace constraint: None = default, Some(None) = any, Some(Some(ns)))
        let (ns, name_tok): (Option<Option<Namespace>>, Option<&Token>) = match (c.tok(0), c.tok(1))
        {
            (Some(Token::Ident(prefix)), Some(Token::Delim('|'))) if is_name(c.tok(2)) => {
                let ns = self.resolve_prefix(prefix)?;
                let t = c.tok(2);
                c.bump(3);
                (Some(Some(ns)), t)
            }
            (Some(Token::Delim('*')), Some(Token::Delim('|'))) if is_name(c.tok(2)) => {
                let t = c.tok(2);
                c.bump(3);
                (Some(None), t)
            }
            (Some(Token::Delim('|')), _) if is_name(c.tok(1)) => {
                let t = c.tok(1);
                c.bump(2);
                (Some(Some(Namespace::None)), t)
            }
            (Some(t @ (Token::Ident(_) | Token::Delim('*'))), _) => {
                c.bump(1);
                (None, Some(t))
            }
            _ => return Ok(()),
        };
        pc.explicit_type = true;
        let ns = match ns {
            Some(explicit) => explicit,
            None => self.default_namespace().cloned(),
        };
        if let Some(ns) = ns {
            pc.simples.push(Simple::Namespace(ns));
        }
        if let Some(Token::Ident(name)) = name_tok {
            pc.simples.push(Simple::LocalName {
                name: Atom::from(&**name),
                lower: Atom::from_ascii_lowercase(name),
            });
            pc.specificity = pc.specificity.plus(Specificity::ONE_TYPE);
        }
        Ok(())
    }

    /// `[ <wq-name> ]` or `[ <wq-name> <attr-matcher> <string>|<ident> <attr-modifier>? ]`.
    fn attribute(&mut self, contents: &[ComponentValue]) -> Result<AttrSelector, SelectorError> {
        let mut c = Cursor::new(contents);
        c.skip_ws();
        let (ns, name) = match (c.tok(0), c.tok(1), c.tok(2)) {
            (Some(Token::Ident(prefix)), Some(Token::Delim('|')), Some(Token::Ident(n))) => {
                let ns = self.resolve_prefix(prefix)?;
                c.bump(3);
                (AttrNamespace::Is(ns), n.clone())
            }
            (Some(Token::Delim('*')), Some(Token::Delim('|')), Some(Token::Ident(n))) => {
                c.bump(3);
                (AttrNamespace::Any, n.clone())
            }
            (Some(Token::Delim('|')), Some(Token::Ident(n)), _) => {
                c.bump(2);
                (AttrNamespace::None, n.clone())
            }
            (Some(Token::Ident(n)), _, _) => {
                c.bump(1);
                (AttrNamespace::None, n.clone())
            }
            _ => return Err(SelectorError::Unexpected),
        };
        let local = Atom::from(&*name);
        let lower = Atom::from_ascii_lowercase(&name);
        c.skip_ws();
        if c.at_end() {
            return Ok(AttrSelector {
                ns,
                local,
                lower,
                op: AttrOperator::Exists,
                value: "".into(),
                case: AttrCase::Sensitive,
            });
        }
        let op = match (c.tok(0), c.tok(1)) {
            (Some(Token::Delim('=')), _) => {
                c.bump(1);
                AttrOperator::Equals
            }
            (Some(Token::Delim(d)), Some(Token::Delim('='))) => {
                let op = match d {
                    '~' => AttrOperator::Includes,
                    '|' => AttrOperator::DashMatch,
                    '^' => AttrOperator::Prefix,
                    '$' => AttrOperator::Suffix,
                    '*' => AttrOperator::Substring,
                    _ => return Err(SelectorError::Unexpected),
                };
                c.bump(2);
                op
            }
            _ => return Err(SelectorError::Unexpected),
        };
        c.skip_ws();
        let value: Box<str> = match c.tok(0) {
            Some(Token::Ident(v) | Token::String(v)) => (**v).into(),
            _ => return Err(SelectorError::Unexpected),
        };
        c.bump(1);
        c.skip_ws();
        let mut case = None;
        if let Some(Token::Ident(m)) = c.tok(0) {
            case = Some(if m.eq_ignore_ascii_case("i") {
                AttrCase::Insensitive
            } else if m.eq_ignore_ascii_case("s") {
                AttrCase::Sensitive
            } else {
                return Err(SelectorError::Unexpected);
            });
            c.bump(1);
            c.skip_ws();
        }
        if !c.at_end() {
            return Err(SelectorError::Unexpected);
        }
        let case = case.unwrap_or(
            if ns == AttrNamespace::None && is_html_case_insensitive_attribute(&lower) {
                AttrCase::HtmlLegacy
            } else {
                AttrCase::Sensitive
            },
        );
        Ok(AttrSelector {
            ns,
            local,
            lower,
            op,
            value,
            case,
        })
    }

    fn pseudo_element(
        &self,
        v: Option<&ComponentValue>,
    ) -> Result<PseudoElementSelector, SelectorError> {
        match v {
            Some(ComponentValue::Token(Token::Ident(name))) => {
                PseudoElementSelector::from_name(name).ok_or_else(|| {
                    SelectorError::UnknownPseudoElement(name.to_ascii_lowercase().into())
                })
            }
            // Functional pseudo-elements (`::part()`, `::slotted()`,
            // `::highlight()`, ...) are not supported; Appendix B makes
            // unknown functional `-webkit-` ones invalid too.
            Some(ComponentValue::Function { name, .. }) => {
                Err(SelectorError::UnknownPseudoElement(
                    format!("{}()", name.to_ascii_lowercase()).into(),
                ))
            }
            _ => Err(SelectorError::Unexpected),
        }
    }

    fn pseudo_class(&self, name: &str) -> Result<(Simple, Specificity), SelectorError> {
        let p = PseudoClass::from_name(name)
            .ok_or_else(|| SelectorError::UnknownPseudoClass(name.to_ascii_lowercase().into()))?;
        Ok((Simple::PseudoClass(p), Specificity::ONE_CLASS))
    }

    fn functional_pseudo_class(
        &mut self,
        name: &str,
        args: &[ComponentValue],
    ) -> Result<(Simple, Specificity), SelectorError> {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "is" | "where" => {
                let list = self.inner_list(args, true, false)?;
                let (kind, spec) = if lower == "is" {
                    (IsKind::Is, list.max_specificity())
                } else {
                    (IsKind::Where, Specificity::ZERO)
                };
                Ok((Simple::Is(kind, list), spec))
            }
            "not" => {
                let list = self.inner_list(args, false, false)?;
                let spec = list.max_specificity();
                Ok((Simple::Not(list), spec))
            }
            "has" => {
                if self.in_has {
                    return Err(SelectorError::Unexpected);
                }
                self.in_has = true;
                let list = self.inner_list(args, false, true);
                self.in_has = false;
                let list = list?;
                let spec = list.max_specificity();
                Ok((Simple::Has(list), spec))
            }
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                let kind = match lower.as_str() {
                    "nth-child" => NthKind::Child,
                    "nth-last-child" => NthKind::LastChild,
                    "nth-of-type" => NthKind::OfType,
                    _ => NthKind::LastOfType,
                };
                let of_pos = if matches!(kind, NthKind::Child | NthKind::LastChild) {
                    args.iter().position(|v| {
                        matches!(v, ComponentValue::Token(Token::Ident(s)) if s.eq_ignore_ascii_case("of"))
                    })
                } else {
                    None
                };
                let anb = args.get(..of_pos.unwrap_or(args.len())).unwrap_or_default();
                let (a, b) = parse_anb(anb).ok_or(SelectorError::Unexpected)?;
                let mut spec = Specificity::ONE_CLASS;
                let of = match of_pos {
                    Some(p) => {
                        let rest = args.get(p + 1..).unwrap_or_default();
                        let list = self.inner_list(rest, false, false)?;
                        spec = spec.plus(list.max_specificity());
                        Some(list)
                    }
                    None => None,
                };
                Ok((Simple::Nth(Box::new(NthSelector { kind, a, b, of })), spec))
            }
            "lang" => {
                let mut ranges: Vec<Box<str>> = Vec::new();
                for group in split_on_commas(args) {
                    let toks: Vec<&ComponentValue> =
                        group.iter().filter(|v| !v.is_whitespace()).collect();
                    match toks.as_slice() {
                        [ComponentValue::Token(Token::Ident(s) | Token::String(s))] => {
                            ranges.push((**s).into());
                        }
                        _ => return Err(SelectorError::Unexpected),
                    }
                }
                if ranges.is_empty() {
                    return Err(SelectorError::Unexpected);
                }
                Ok((Simple::Lang(Arc::from(ranges)), Specificity::ONE_CLASS))
            }
            "dir" => {
                let toks: Vec<&ComponentValue> =
                    args.iter().filter(|v| !v.is_whitespace()).collect();
                let dir = match toks.as_slice() {
                    [ComponentValue::Token(Token::Ident(s))] => {
                        if s.eq_ignore_ascii_case("ltr") {
                            Some(TextDirection::Ltr)
                        } else if s.eq_ignore_ascii_case("rtl") {
                            Some(TextDirection::Rtl)
                        } else {
                            None
                        }
                    }
                    _ => return Err(SelectorError::Unexpected),
                };
                Ok((Simple::Dir(dir), Specificity::ONE_CLASS))
            }
            // No shadow DOM, no custom states: valid, never match.
            "host" | "host-context" | "state" => {
                let text = format!(
                    ":{lower}({})",
                    crate::syntax::serialize_component_values(args)
                );
                Ok((Simple::Never(text.into()), Specificity::ONE_CLASS))
            }
            _ => Err(SelectorError::UnknownPseudoClass(
                format!("{lower}()").into(),
            )),
        }
    }
}

/// When the leftmost compound of a nested selector is `&` (optionally
/// with more simple selectors) and the parent is a single complex selector
/// without a pseudo-element, replace `:is(parent)` by the parent's own
/// compounds: `:is(A B) C` ≡ `A B C` only when `&` is leftmost. This keeps
/// the rule's ancestor hashes and avoids `:is()` matching for the common
/// `.a { .b { } }` shape. Specificity is unchanged.
fn splice_nesting(sel: &mut ComplexSelector, parent: &SelectorList) {
    let [parent_sel] = &*parent.0 else {
        return;
    };
    if parent_sel.pseudo_element.is_some() {
        return;
    }
    let Some(left) = sel.compounds.last() else {
        return;
    };
    let nesting_count = left
        .simples
        .iter()
        .filter(|s| matches!(s, Simple::Is(IsKind::Nesting, l) if l.key() == parent.key()))
        .count();
    if nesting_count != 1 {
        return;
    }
    let Some(parent_subject) = parent_sel.compounds.first() else {
        return;
    };
    let mut merged: Vec<Simple> = parent_subject.simples.to_vec();
    merged.extend(
        left.simples
            .iter()
            .filter(|s| !matches!(s, Simple::Is(IsKind::Nesting, _)))
            .cloned(),
    );
    let mut compounds: Vec<Compound> = sel
        .compounds
        .get(..sel.compounds.len() - 1)
        .unwrap_or_default()
        .to_vec();
    compounds.push(Compound {
        simples: merged.into_boxed_slice(),
        combinator: parent_subject.combinator,
    });
    compounds.extend(parent_sel.compounds.iter().skip(1).cloned());
    sel.compounds = compounds.into_boxed_slice();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<SelectorList, SelectorError> {
        SelectorList::parse(s)
    }

    fn spec(s: &str) -> (u32, u32, u32) {
        let l = parse(s).unwrap();
        let sp = l.0[0].specificity;
        (sp.ids(), sp.classes(), sp.types())
    }

    #[test]
    fn round_trip_serialization() {
        for (input, expected) in [
            ("div", "div"),
            ("*", "*"),
            ("div.a#b", "div.a#b"),
            ("a   >b+c ~ d e", "a > b + c ~ d e"),
            ("[href]", "[href]"),
            ("[ data-x |= 'en' i ]", "[data-x|=\"en\" i]"),
            ("a:hover::before", "a:hover::before"),
            ("p:first-line", "p::first-line"),
            (":is(.a, .b) :where(c)", ":is(.a, .b) :where(c)"),
            (":not(.a .b)", ":not(.a .b)"),
            (":has(> img, + .x)", ":has(> img, + .x)"),
            (":nth-child(2n+1 of .a)", ":nth-child(2n+1 of .a)"),
            (":nth-last-of-type(-n+3)", ":nth-last-of-type(-n+3)"),
            (":nth-child(odd)", ":nth-child(2n+1)"),
            (":lang(de, \"*-CH\")", ":lang(\"de\", \"*-CH\")"),
            ("a, b", "a, b"),
        ] {
            assert_eq!(parse(input).unwrap().to_css(), expected, "{input}");
        }
    }

    #[test]
    fn invalid_selectors() {
        for s in [
            "",
            " ",
            "a,",
            ",a",
            "a >",
            "> a",
            "a > > b",
            "#123",
            ".",
            ".1a",
            "a!",
            "::before .x",
            "::before::after",
            "::-moz-selection",
            "::part(x)",
            "::-webkit-foo()",
            ":foo",
            ":nth-child(foo)",
            ":not()",
            ":not(::before)",
            ":not(.a, :foo)",
            ":has(:has(a))",
            ":has()",
            ":has(::before)",
            "[a=b c]",
            "[a~b]",
            "[a=b x]",
            "ns|a",
            "a||b",
            "&div",
            "a:hover:not(.b)::before:not(.c)",
            ":lang()",
            ":dir(ltr rtl)",
        ] {
            assert!(parse(s).is_err(), "{s:?} should be invalid");
        }
    }

    #[test]
    fn valid_selectors() {
        for s in [
            "*|*",
            "|a",
            "*|a",
            "::-webkit-scrollbar",
            "input::file-selector-button",
            "::backdrop",
            "::-webkit-scrollbar:hover",
            "a::before:hover",
            ":is()",
            ":is(:foo, .a)",
            ":where(::before, .a)",
            ":-webkit-autofill",
            ":host",
            ":host(.a)",
            ":state(checked)",
            ":dir(foo)",
            "[a=\"b\" s]",
            "[*|a]",
            "a:not(.b, .c > d)",
            "&",
            "& > a",
            "div&",
        ] {
            assert!(parse(s).is_ok(), "{s:?} should be valid");
        }
    }

    #[test]
    fn specificity() {
        assert_eq!(spec("*"), (0, 0, 0));
        assert_eq!(spec("li"), (0, 0, 1));
        assert_eq!(spec("ul li"), (0, 0, 2));
        assert_eq!(spec("ul ol+li"), (0, 0, 3));
        assert_eq!(spec("h1 + *[rel=up]"), (0, 1, 1));
        assert_eq!(spec("ul ol li.red"), (0, 1, 3));
        assert_eq!(spec("li.red.level"), (0, 2, 1));
        assert_eq!(spec("#x34y"), (1, 0, 0));
        assert_eq!(spec("#s12:not(FOO)"), (1, 0, 1));
        assert_eq!(spec(".foo :is(.bar, #baz)"), (1, 1, 0));
        assert_eq!(spec(":where(#a) .b"), (0, 1, 0));
        assert_eq!(spec(":has(> #a, .b)"), (1, 0, 0));
        assert_eq!(spec(":nth-child(2n of #a, .b)"), (1, 1, 0));
        assert_eq!(spec("a::before"), (0, 0, 2));
        assert_eq!(spec("a:before"), (0, 0, 2));
        assert_eq!(spec(":root"), (0, 1, 0));
        assert_eq!(spec("&"), (0, 0, 0));
    }

    #[test]
    fn namespaces() {
        let mut ns = Namespaces::default();
        ns.prefixes.insert("svg".into(), Namespace::Svg);
        ns.default = Some(Namespace::Html);
        let ctx = SelectorParseContext {
            namespaces: Some(&ns),
            nesting: None,
        };
        let l = parse_selector_list_str("svg|rect, div, .a, :is(.b)", &ctx).unwrap();
        let has_ns = |i: usize, want: &Namespace| {
            l.0[i].compounds[0]
                .simples
                .iter()
                .any(|s| matches!(s, Simple::Namespace(n) if n == want))
        };
        assert!(has_ns(0, &Namespace::Svg));
        assert!(has_ns(1, &Namespace::Html));
        assert!(has_ns(2, &Namespace::Html));
        // The default namespace does not apply inside :is()'s subject.
        let Simple::Is(_, inner) = &l.0[3].compounds[0].simples[1] else {
            panic!("{:?}", l.0[3]);
        };
        assert!(
            !inner.0[0].compounds[0]
                .simples
                .iter()
                .any(|s| matches!(s, Simple::Namespace(_)))
        );
        assert!(matches!(
            parse_selector_list_str("foo|a", &ctx),
            Err(SelectorError::UndeclaredNamespacePrefix(_))
        ));
    }

    #[test]
    fn nesting_resolution() {
        let parent = parse(".a").unwrap();
        let ctx = SelectorParseContext {
            namespaces: None,
            nesting: Some(&parent),
        };
        let p = |s: &str| parse_selector_list_str(s, &ctx).unwrap();
        // Implicit `& ` and spliced into the parent's compounds.
        assert_eq!(p(".b").to_css(), ".a .b");
        assert_eq!(p("> .b").to_css(), ".a > .b");
        assert_eq!(p("&.b").to_css(), ".a.b");
        assert_eq!(p("&:hover").to_css(), ".a:hover");
        assert_eq!(p(".b &").to_css(), ".b &");
        assert_eq!(p(".b &").0[0].specificity, Specificity::new(0, 2, 0));
        assert_eq!(p("+ .b").to_css(), ".a + .b");

        let parent = parse(".x, #y > .z").unwrap();
        let ctx = SelectorParseContext {
            namespaces: None,
            nesting: Some(&parent),
        };
        let l = parse_selector_list_str(".b", &ctx).unwrap();
        assert_eq!(l.to_css(), "& .b");
        assert_eq!(l.0[0].specificity, Specificity::new(1, 2, 0));
    }

    #[test]
    fn ancestor_hashes() {
        use crate::bloom::hash_name;
        let h = |s: &str| parse(s).unwrap().0[0].ancestor_hashes;
        let has = |s: &str, name: &str| h(s).contains(&hash_name(name));
        assert!(has(".a .b", "a"));
        assert!(!has(".a .b", "b"));
        assert!(has("#x > p", "x"));
        assert!(!has(".a + .b", "a"));
        assert!(has(".x .a + .b", "x"));
        assert!(has(":is(.a .b) c", "a"));
        assert!(has("c:where(#m span)", "m"));
        assert!(!has(":is(.a .b, .c .d) e", "a"));
        assert!(!has(":not(.a .b) c", "a"));
        assert!(has("div span", "div"));
    }

    #[test]
    fn depth_limit() {
        let deep = "a ".repeat(MAX_SELECTOR_DEPTH + 10);
        assert_eq!(parse(&deep).unwrap_err(), SelectorError::TooComplex);
        let ok = "a ".repeat(50);
        assert!(parse(&ok).is_ok());
        // Deeper than the CSS parser's nesting limit: never a panic, and
        // whatever survives stays within the matching depth bound.
        let nested = format!("{}a{}", ":is(".repeat(300), ")".repeat(300));
        if let Ok(l) = parse(&nested) {
            assert!(usize::from(l.0[0].depth) <= MAX_SELECTOR_DEPTH);
        }
    }
}
