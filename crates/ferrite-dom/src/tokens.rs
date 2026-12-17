//! DOMTokenList over an attribute's ordered set of tokens (DOM §7.1).
//!
//! A [`TokenList`] names an element and an un-namespaced attribute
//! (`class` for `classList`, `rel` for `relList`, …); the token set is
//! re-parsed from the attribute on every call (DOM §7.1 "attribute change
//! steps" keep the set in sync with the attribute, so reading through is
//! equivalent). Changes go through the recorded
//! [`Document::set_attribute`], so they are journaled.

use std::collections::HashSet;

use crate::atom::Atom;
use crate::document::Document;
use crate::error::DomError;
use crate::node::{Namespace, NodeId, QualName};

/// Above this many tokens, [`parse_ordered_set`] deduplicates through a
/// hash set instead of pairwise.
const PAIRWISE_DEDUP_LIMIT: usize = 32;

/// Infra §4.7 "ordered set parser" on ASCII whitespace: split, drop empty
/// strings, keep the first occurrence of each token.
pub fn parse_ordered_set(input: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    let mut seen: Option<HashSet<&str>> = None;
    for t in input
        .split(|c: char| c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
    {
        if let Some(set) = &mut seen {
            if set.insert(t) {
                out.push(t);
            }
            continue;
        }
        if !out.contains(&t) {
            out.push(t);
        }
        if out.len() > PAIRWISE_DEDUP_LIMIT {
            seen = Some(out.iter().copied().collect());
        }
    }
    out
}

/// Infra §4.7 "ordered set serializer": tokens joined by single spaces.
pub fn serialize_ordered_set<S: AsRef<str>>(set: &[S]) -> String {
    let mut out = String::new();
    for (i, t) in set.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(t.as_ref());
    }
    out
}

/// DOM §7.1 token validation for `add`, `remove`, `toggle`, `replace`:
/// SyntaxError for the empty string, InvalidCharacterError for ASCII
/// whitespace.
fn validate_token(token: &str) -> Result<(), DomError> {
    if token.is_empty() {
        return Err(DomError::Syntax);
    }
    if token.chars().any(|c| c.is_ascii_whitespace()) {
        return Err(DomError::InvalidCharacter);
    }
    Ok(())
}

/// A DOMTokenList: the token set of `element`'s attribute `local` (in no
/// namespace).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenList {
    pub element: NodeId,
    pub local: Atom,
}

impl TokenList {
    pub fn new(element: NodeId, local: Atom) -> Self {
        Self { element, local }
    }

    pub fn attr<'d>(&self, doc: &'d Document) -> Option<&'d str> {
        doc.get(self.element)?
            .as_element()?
            .get_attr_ns(&Namespace::None, &self.local)
    }

    /// The token set (DOM §7.1 "token set").
    pub fn tokens(&self, doc: &Document) -> Vec<String> {
        self.attr(doc)
            .map(|v| {
                parse_ordered_set(v)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `length`.
    pub fn len(&self, doc: &Document) -> usize {
        self.attr(doc).map_or(0, |v| parse_ordered_set(v).len())
    }

    pub fn is_empty(&self, doc: &Document) -> bool {
        self.len(doc) == 0
    }

    /// `item(index)`.
    pub fn item(&self, doc: &Document, index: usize) -> Option<String> {
        self.attr(doc)
            .and_then(|v| parse_ordered_set(v).get(index).map(|t| (*t).to_owned()))
    }

    /// `contains(token)` (no validation).
    pub fn contains(&self, doc: &Document, token: &str) -> bool {
        self.attr(doc)
            .is_some_and(|v| parse_ordered_set(v).contains(&token))
    }

    /// The `value` getter: the attribute's value, or the empty string.
    pub fn value(&self, doc: &Document) -> String {
        self.attr(doc).unwrap_or_default().to_owned()
    }

    /// The `value` setter: set the attribute's value verbatim.
    pub fn set_value(&self, doc: &mut Document, value: &str) {
        doc.set_attribute(
            self.element,
            QualName::attr(self.local.clone()),
            value.to_owned(),
        );
    }

    /// DOM §7.1 "update steps": without the attribute and with an empty
    /// set, nothing happens; otherwise the attribute becomes the
    /// serialized set.
    fn update(&self, doc: &mut Document, set: &[String]) {
        if self.attr(doc).is_none() && set.is_empty() {
            return;
        }
        let value = serialize_ordered_set(set);
        self.set_value(doc, &value);
    }

    /// `add(...tokens)`: every token is validated before any change.
    pub fn add(&self, doc: &mut Document, tokens: &[&str]) -> Result<(), DomError> {
        for t in tokens {
            validate_token(t)?;
        }
        let mut set = self.tokens(doc);
        for t in tokens {
            if !set.iter().any(|s| s == t) {
                set.push((*t).to_owned());
            }
        }
        self.update(doc, &set);
        Ok(())
    }

    /// `remove(...tokens)`: every token is validated before any change.
    pub fn remove(&self, doc: &mut Document, tokens: &[&str]) -> Result<(), DomError> {
        for t in tokens {
            validate_token(t)?;
        }
        let mut set = self.tokens(doc);
        set.retain(|s| !tokens.contains(&s.as_str()));
        self.update(doc, &set);
        Ok(())
    }

    /// `toggle(token, force)`: returns whether the token is present
    /// afterwards.
    pub fn toggle(
        &self,
        doc: &mut Document,
        token: &str,
        force: Option<bool>,
    ) -> Result<bool, DomError> {
        validate_token(token)?;
        let mut set = self.tokens(doc);
        if set.iter().any(|s| s == token) {
            if force == Some(true) {
                return Ok(true);
            }
            set.retain(|s| s != token);
            self.update(doc, &set);
            return Ok(false);
        }
        if force == Some(false) {
            return Ok(false);
        }
        set.push(token.to_owned());
        self.update(doc, &set);
        Ok(true)
    }

    /// `replace(token, newToken)`: SyntaxError if either is empty, then
    /// InvalidCharacterError if either has whitespace; false (and no
    /// change) when `token` is absent. The first occurrence of either
    /// token becomes `new_token` and other occurrences go (Infra ordered
    /// set "replace").
    pub fn replace(
        &self,
        doc: &mut Document,
        token: &str,
        new_token: &str,
    ) -> Result<bool, DomError> {
        if token.is_empty() || new_token.is_empty() {
            return Err(DomError::Syntax);
        }
        validate_token(token)?;
        validate_token(new_token)?;
        let set = self.tokens(doc);
        if !set.iter().any(|s| s == token) {
            return Ok(false);
        }
        let mut out: Vec<String> = Vec::with_capacity(set.len());
        let mut placed = false;
        for s in set {
            if s == token || s == new_token {
                if !placed {
                    out.push(new_token.to_owned());
                    placed = true;
                }
            } else {
                out.push(s);
            }
        }
        self.update(doc, &out);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_set_parse_and_serialize() {
        assert_eq!(parse_ordered_set("  a b\ta\n c "), vec!["a", "b", "c"]);
        assert_eq!(serialize_ordered_set(&["a", "b"]), "a b");
        let many: String = (0..100).map(|i| format!("t{} t{} ", i % 50, i)).collect();
        assert_eq!(parse_ordered_set(&many).len(), 100);
    }
}
