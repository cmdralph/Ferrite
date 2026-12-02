//! Custom properties and `var()`/`env()` substitution (CSS Variables 1 §2–§3,
//! CSS Environment Variables 1 §3).
//!
//! Custom property values are computed per element: references to other
//! custom properties are substituted (cycles make every property in the
//! cycle guaranteed-invalid, §2.3), and the result is stored as text in
//! [`CustomProperties`]. Work is bounded per element by a budget of
//! substituted component values, which defeats exponential expansion
//! (`--b: var(--a) var(--a)`, `--c: var(--b) var(--b)`, ...): once it is
//! spent, further substitutions fail and the properties involved are
//! invalid at computed-value time.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use smallvec::SmallVec;

use crate::computed::CustomProperties;
use crate::parser::parse_component_values;
use crate::syntax::{ComponentValue, Numeric, Token, serialize_component_values};

/// Component values that may be produced by substitution per element.
pub(crate) const SUBSTITUTION_BUDGET: usize = 1 << 17;
/// Maximum depth of custom properties referring to custom properties.
const MAX_DEPTH: usize = 128;

/// A fast hasher for pointer-identity keys (the Fx hash). Only used for
/// keys the page cannot choose (allocation addresses), never for strings.
#[derive(Clone, Copy, Default)]
pub(crate) struct PtrHasher(u64);

impl std::hash::Hasher for PtrHasher {
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u64(u64::from(*b));
        }
    }

    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type PtrMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<PtrHasher>>;

/// Stored text → its component values.
type ParsedCache = PtrMap<usize, (Arc<str>, Arc<[ComponentValue]>)>;
/// Declared token list → its serialization.
type SerializedCache = PtrMap<usize, (Arc<[ComponentValue]>, Arc<str>)>;
/// A custom property change: name and new text (`None` = removed).
type Change<'a> = (&'a Arc<str>, Option<Arc<str>>);

thread_local! {
    /// Parsed values of inherited custom properties, keyed by the address
    /// of their stored text: the same design tokens are inherited (shared)
    /// by every element. Entries hold the text alive, so an address cannot
    /// be reused while cached.
    static PARSED: RefCell<ParsedCache> = RefCell::new(PtrMap::default());
}

pub(crate) const PARSED_CACHE_MAX: usize = 4096;
/// Values longer than this are not cached, and the caches are cleared once
/// they hold this many bytes of text in all, so a page with huge custom
/// property values cannot pin unbounded memory.
const CACHE_MAX_VALUE_BYTES: usize = 64 * 1024;
const CACHE_MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;

thread_local! {
    static PARSED_BYTES: Cell<usize> = const { Cell::new(0) };
    static SERIALIZED_BYTES: Cell<usize> = const { Cell::new(0) };
}

/// Account for an insertion of `len` bytes; true when the cache must be
/// cleared first.
fn over_budget(
    total: &'static std::thread::LocalKey<Cell<usize>>,
    len: usize,
    entries: usize,
) -> bool {
    total.with(|t| {
        if t.get() + len > CACHE_MAX_TOTAL_BYTES || entries >= PARSED_CACHE_MAX {
            t.set(len);
            true
        } else {
            t.set(t.get() + len);
            false
        }
    })
}

/// The component values of a stored custom property value.
pub(crate) fn parsed_custom(text: &Arc<str>) -> Arc<[ComponentValue]> {
    let key = Arc::as_ptr(text).cast::<u8>() as usize;
    PARSED.with(|c| {
        let mut c = c.borrow_mut();
        if let Some((t, v)) = c.get(&key)
            && Arc::ptr_eq(t, text)
        {
            return Arc::clone(v);
        }
        let v: Arc<[ComponentValue]> = Arc::from(parse_component_values(text));
        if text.len() > CACHE_MAX_VALUE_BYTES {
            return v;
        }
        if over_budget(&PARSED_BYTES, text.len(), c.len()) {
            c.clear();
        }
        c.insert(key, (Arc::clone(text), Arc::clone(&v)));
        v
    })
}

/// Does `values` contain `var()` or `env()` anywhere (CSS Variables 1 §3)?
pub(crate) fn contains_var(values: &[ComponentValue]) -> bool {
    let mut stack: SmallVec<[&[ComponentValue]; 8]> = SmallVec::new();
    stack.push(values);
    while let Some(vs) = stack.pop() {
        for v in vs {
            match v {
                ComponentValue::Function { name, args } => {
                    if name.eq_ignore_ascii_case("var") || name.eq_ignore_ascii_case("env") {
                        return true;
                    }
                    stack.push(args);
                }
                ComponentValue::Block { contents, .. } => stack.push(contents),
                ComponentValue::Token(_) => {}
            }
        }
    }
    false
}

/// Number of component values in `values`, counting nested ones.
fn weight(values: &[ComponentValue]) -> usize {
    let mut n = 0;
    let mut stack: SmallVec<[&[ComponentValue]; 8]> = SmallVec::new();
    stack.push(values);
    while let Some(vs) = stack.pop() {
        n += vs.len();
        for v in vs {
            match v {
                ComponentValue::Function { args, .. } => stack.push(args),
                ComponentValue::Block { contents, .. } => stack.push(contents),
                ComponentValue::Token(_) => {}
            }
        }
    }
    n
}

/// Substitution failed: the value is invalid at computed-value time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Invalid;

fn spend(budget: &Cell<usize>, n: usize) -> Result<(), Invalid> {
    let left = budget.get();
    if n > left {
        budget.set(0);
        return Err(Invalid);
    }
    budget.set(left - n);
    Ok(())
}

/// Split `var( <custom-property-name> , <declaration-value>? )` arguments
/// into the name and the optional fallback.
fn var_args(args: &[ComponentValue]) -> Result<(&str, Option<&[ComponentValue]>), Invalid> {
    let mut i = 0;
    while args.get(i).is_some_and(ComponentValue::is_whitespace) {
        i += 1;
    }
    let name = match args.get(i) {
        Some(ComponentValue::Token(Token::Ident(n))) => n,
        _ => return Err(Invalid),
    };
    i += 1;
    while args.get(i).is_some_and(ComponentValue::is_whitespace) {
        i += 1;
    }
    match args.get(i) {
        None => Ok((name, None)),
        Some(ComponentValue::Token(Token::Comma)) => {
            Ok((name, Some(args.get(i + 1..).unwrap_or(&[]))))
        }
        Some(_) => Err(Invalid),
    }
}

fn trim(v: &[ComponentValue]) -> &[ComponentValue] {
    let start = v.iter().position(|x| !x.is_whitespace()).unwrap_or(v.len());
    let end = v
        .iter()
        .rposition(|x| !x.is_whitespace())
        .map_or(start, |e| e + 1);
    v.get(start..end).unwrap_or(&[])
}

/// Environment variables (CSS Environment Variables 1 §2): the safe-area
/// insets are zero on a desktop window; others are unknown.
fn env_value(name: &str) -> Option<Vec<ComponentValue>> {
    let lname = name.to_ascii_lowercase();
    if lname.starts_with("safe-area-inset-") || lname.starts_with("safe-area-max-inset-") {
        return Some(vec![ComponentValue::Token(Token::Dimension(
            Numeric {
                value: 0.0,
                is_integer: true,
                has_sign: false,
            },
            Arc::from("px"),
        ))]);
    }
    None
}

/// Substitute `var()` and `env()` in `values`, appending to `out`.
/// `lookup` returns a custom property's value, or `None` when it is
/// guaranteed-invalid.
pub(crate) fn substitute(
    values: &[ComponentValue],
    lookup: &mut dyn FnMut(&str) -> Option<Arc<[ComponentValue]>>,
    budget: &Cell<usize>,
    out: &mut Vec<ComponentValue>,
) -> Result<(), Invalid> {
    for v in values {
        match v {
            ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("var") => {
                let (prop, fallback) = var_args(args)?;
                if !prop.starts_with("--") {
                    return Err(Invalid);
                }
                match lookup(prop) {
                    Some(val) => {
                        spend(budget, weight(&val))?;
                        out.extend(val.iter().cloned());
                    }
                    None => match fallback {
                        Some(fb) => substitute(trim(fb), lookup, budget, out)?,
                        None => return Err(Invalid),
                    },
                }
            }
            ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("env") => {
                let (env, fallback) = var_args(args)?;
                match env_value(env) {
                    Some(val) => {
                        spend(budget, val.len())?;
                        out.extend(val);
                    }
                    None => match fallback {
                        Some(fb) => substitute(trim(fb), lookup, budget, out)?,
                        None => return Err(Invalid),
                    },
                }
            }
            ComponentValue::Function { name, args } => {
                spend(budget, 1)?;
                let mut inner = Vec::with_capacity(args.len());
                substitute(args, lookup, budget, &mut inner)?;
                out.push(ComponentValue::Function {
                    name: Arc::clone(name),
                    args: inner,
                });
            }
            ComponentValue::Block { kind, contents } => {
                spend(budget, 1)?;
                let mut inner = Vec::with_capacity(contents.len());
                substitute(contents, lookup, budget, &mut inner)?;
                out.push(ComponentValue::Block {
                    kind: *kind,
                    contents: inner,
                });
            }
            ComponentValue::Token(_) => {
                spend(budget, 1)?;
                out.push(v.clone());
            }
        }
    }
    Ok(())
}

/// A custom property's cascaded value on this element.
#[derive(Clone, Debug)]
pub(crate) enum CustomDecl {
    Tokens(Arc<[ComponentValue]>),
    /// `initial`: the guaranteed-invalid value.
    Initial,
    /// `inherit` / `unset` (custom properties inherit).
    Inherit,
}

#[derive(Clone, Debug)]
enum State {
    Unresolved,
    Visiting(usize),
    Done(Option<Arc<[ComponentValue]>>),
}

struct Resolver<'a> {
    /// Name → index, for elements declaring many custom properties (a
    /// linear search is used for a few).
    names: Option<HashMap<&'a str, usize>>,
    decls: &'a [(Arc<str>, CustomDecl)],
    state: SmallVec<[State; 8]>,
    in_cycle: SmallVec<[bool; 8]>,
    stack: SmallVec<[usize; 8]>,
    parent: &'a CustomProperties,
    budget: &'a Cell<usize>,
}

impl Resolver<'_> {
    fn lookup(&mut self, name: &str, depth: usize) -> Option<Arc<[ComponentValue]>> {
        let found = match &self.names {
            Some(m) => m.get(name).copied(),
            None => self.decls.iter().position(|(n, _)| &**n == name),
        };
        let Some(k) = found else {
            return self.parent.get(name).map(parsed_custom);
        };
        match self.state.get(k).cloned() {
            Some(State::Done(v)) => v,
            Some(State::Visiting(pos)) => {
                // A cycle: everything on the stack from `pos` is in it.
                for &member in self.stack.get(pos..).unwrap_or(&[]) {
                    if let Some(c) = self.in_cycle.get_mut(member) {
                        *c = true;
                    }
                }
                None
            }
            Some(State::Unresolved) => self.resolve(k, depth + 1),
            None => None,
        }
    }

    fn resolve(&mut self, k: usize, depth: usize) -> Option<Arc<[ComponentValue]>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (name, decl) = self.decls.get(k)?;
        let result = match decl {
            CustomDecl::Initial => None,
            CustomDecl::Inherit => self.parent.get(&**name).map(parsed_custom),
            CustomDecl::Tokens(tokens) => {
                if contains_var(tokens) {
                    let pos = self.stack.len();
                    self.stack.push(k);
                    if let Some(s) = self.state.get_mut(k) {
                        *s = State::Visiting(pos);
                    }
                    let mut out = Vec::new();
                    let budget = self.budget;
                    let r = substitute(tokens, &mut |n| self.lookup(n, depth), budget, &mut out);
                    self.stack.pop();
                    let cyclic = self.in_cycle.get(k).copied().unwrap_or(false);
                    match r {
                        Ok(()) if !cyclic => Some(Arc::from(trim(&out))),
                        _ => None,
                    }
                } else {
                    Some(Arc::clone(tokens))
                }
            }
        };
        if let Some(s) = self.state.get_mut(k) {
            *s = State::Done(result.clone());
        }
        result
    }
}

thread_local! {
    /// Serialized text of declared custom property values, keyed by the
    /// address of their token list. The entry holds the list alive, so the
    /// address cannot be reused while it is cached.
    static SERIALIZED: RefCell<SerializedCache> = RefCell::new(PtrMap::default());
}

fn serialized(tokens: &Arc<[ComponentValue]>) -> Arc<str> {
    let key = Arc::as_ptr(tokens).cast::<ComponentValue>() as usize;
    SERIALIZED.with(|c| {
        let mut c = c.borrow_mut();
        if let Some((t, s)) = c.get(&key)
            && Arc::ptr_eq(t, tokens)
        {
            return Arc::clone(s);
        }
        let s: Arc<str> = Arc::from(serialize_component_values(tokens));
        if s.len() > CACHE_MAX_VALUE_BYTES {
            return s;
        }
        if over_budget(&SERIALIZED_BYTES, s.len(), c.len()) {
            c.clear();
        }
        c.insert(key, (Arc::clone(tokens), Arc::clone(&s)));
        s
    })
}

/// Compute the custom properties of an element: the parent's, overridden
/// by this element's cascaded custom declarations (in any order) with
/// references substituted. `None` when the result equals the parent's.
pub(crate) fn compute_custom_properties(
    decls: &[(Arc<str>, CustomDecl)],
    parent: &CustomProperties,
    budget: &Cell<usize>,
) -> Option<CustomProperties> {
    let mut r = Resolver {
        names: (decls.len() > 16).then(|| {
            decls
                .iter()
                .enumerate()
                .map(|(k, (n, _))| (&**n, k))
                .collect()
        }),
        decls,
        state: smallvec::smallvec![State::Unresolved; decls.len()],
        in_cycle: smallvec::smallvec![false; decls.len()],
        stack: SmallVec::new(),
        parent,
        budget,
    };
    let mut changes: SmallVec<[Change<'_>; 8]> = SmallVec::new();
    for k in 0..decls.len() {
        let v = match r.state.get(k) {
            Some(State::Done(v)) => v.clone(),
            _ => r.resolve(k, 0),
        };
        let Some((name, decl)) = decls.get(k) else {
            continue;
        };
        let text = match (v, decl) {
            (None, _) => None,
            (Some(_), CustomDecl::Inherit) => continue,
            (Some(tokens), CustomDecl::Tokens(declared)) if Arc::ptr_eq(&tokens, declared) => {
                Some(serialized(declared))
            }
            (Some(tokens), _) => Some(Arc::from(serialize_component_values(&tokens))),
        };
        if parent.get(&**name) != text.as_ref() {
            changes.push((name, text));
        }
    }
    if changes.is_empty() {
        return None;
    }
    let mut map = parent.clone();
    for (name, text) in changes {
        match text {
            Some(t) => {
                map.insert(Arc::clone(name), t);
            }
            None => {
                map.remove(&**name);
            }
        }
    }
    Some(map)
}

/// Substitute `var()`/`env()` in a property value using the element's
/// computed custom properties.
pub(crate) fn substitute_in_value(
    tokens: &[ComponentValue],
    custom: &CustomProperties,
    budget: &Cell<usize>,
) -> Result<Vec<ComponentValue>, Invalid> {
    let mut out = Vec::with_capacity(tokens.len());
    substitute(
        tokens,
        &mut |n| custom.get(n).map(parsed_custom),
        budget,
        &mut out,
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::serialize_component_values as ser;

    fn decls(src: &[(&str, &str)]) -> Vec<(Arc<str>, CustomDecl)> {
        src.iter()
            .map(|(n, v)| {
                (
                    Arc::from(*n),
                    CustomDecl::Tokens(Arc::from(parse_component_values(v))),
                )
            })
            .collect()
    }

    #[test]
    fn substitution_and_fallbacks() {
        let budget = Cell::new(SUBSTITUTION_BUDGET);
        let m = compute_custom_properties(
            &decls(&[
                ("--a", "1px"),
                ("--b", "var(--a) var(--a)"),
                ("--c", "var(--nope, 3px)"),
                ("--d", "var(--nope)"),
            ]),
            &CustomProperties::new(),
            &budget,
        )
        .unwrap();
        assert_eq!(m.get("--b").map(|s| &**s), Some("1px 1px"));
        assert_eq!(m.get("--c").map(|s| &**s), Some("3px"));
        assert!(!m.contains_key("--d"), "guaranteed-invalid");
    }

    #[test]
    fn cycles_are_invalid() {
        // CSS Variables 1 §2.3 example.
        let budget = Cell::new(SUBSTITUTION_BUDGET);
        let m = compute_custom_properties(
            &decls(&[
                ("--one", "calc(var(--two) + 20px)"),
                ("--two", "calc(var(--one) - 20px)"),
                ("--three", "var(--one, 5px)"),
                ("--self", "var(--self)"),
            ]),
            &CustomProperties::new(),
            &budget,
        )
        .unwrap();
        assert!(!m.contains_key("--one"));
        assert!(!m.contains_key("--two"));
        assert!(!m.contains_key("--self"));
        assert_eq!(
            m.get("--three").map(|s| &**s),
            Some("5px"),
            "fallback used for a cyclic reference"
        );
    }

    #[test]
    fn exponential_expansion_is_bounded() {
        let mut src: Vec<(String, String)> = vec![("--v0".into(), "x x x x x x x x".into())];
        for k in 1..40 {
            let p = format!("var(--v{})", k - 1);
            src.push((format!("--v{k}"), [p.as_str(); 8].join(" ")));
        }
        let d: Vec<(Arc<str>, CustomDecl)> = src
            .iter()
            .map(|(n, v)| {
                (
                    Arc::from(n.as_str()),
                    CustomDecl::Tokens(Arc::from(parse_component_values(v))),
                )
            })
            .collect();
        let budget = Cell::new(SUBSTITUTION_BUDGET);
        let start = std::time::Instant::now();
        let m = compute_custom_properties(&d, &CustomProperties::new(), &budget).unwrap();
        assert!(start.elapsed().as_secs() < 5);
        assert!(m.contains_key("--v1"));
        assert!(!m.contains_key("--v39"));
    }

    #[test]
    fn env_safe_area() {
        let budget = Cell::new(1000);
        let v = parse_component_values("env(safe-area-inset-top) env(foo, 2px)");
        let out = substitute_in_value(&v, &CustomProperties::new(), &budget).unwrap();
        assert_eq!(ser(&out), "0px 2px");
        let v = parse_component_values("env(foo)");
        assert!(substitute_in_value(&v, &CustomProperties::new(), &budget).is_err());
    }
}
