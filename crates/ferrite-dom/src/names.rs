//! Name validation and attribute access by name (DOM §1.5.1 "validate and extract", §4.9).
//!
//! The validity rules are the current DOM Standard's (DOM §1.5 "valid
//! namespace prefix", "valid attribute local name", "valid element local
//! name", "valid doctype name"), which replaced the XML `Name`/`QName`
//! productions: element names starting with an ASCII alpha only exclude
//! whitespace, NULL, `/` and `>`; other element names follow the
//! custom-element-like character classes.
//!
//! The attribute methods implement DOM §4.9's "get/set/remove an
//! attribute by name" and their namespaced counterparts on top of the
//! recorded primitives [`Document::set_attribute`] and
//! [`Document::remove_attribute`], so every change is journaled.

use std::borrow::Cow;

use crate::atom::Atom;
use crate::document::{Document, DocumentKind};
use crate::error::DomError;
use crate::node::{Namespace, NodeId, QualName};

/// Whether `name` is to be validated as an element or attribute name
/// (DOM §1.5 "validate and extract" `context`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameContext {
    Element,
    Attribute,
}

fn has_forbidden(s: &str, extra: &[char]) -> bool {
    s.chars()
        .any(|c| c.is_ascii_whitespace() || c == '\0' || extra.contains(&c))
}

/// DOM §1.5 "valid namespace prefix": non-empty, without ASCII whitespace,
/// NULL, `/` or `>`.
pub fn is_valid_namespace_prefix(s: &str) -> bool {
    !s.is_empty() && !has_forbidden(s, &['/', '>'])
}

/// DOM §1.5 "valid attribute local name": non-empty, without ASCII
/// whitespace, NULL, `/`, `=` or `>`.
pub fn is_valid_attribute_local_name(s: &str) -> bool {
    !s.is_empty() && !has_forbidden(s, &['/', '=', '>'])
}

/// DOM §1.5 "valid element local name".
pub fn is_valid_element_local_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_alphabetic() {
        return !has_forbidden(s, &['/', '>']);
    }
    let non_ascii = |c: char| c as u32 >= 0x80;
    if !(first == ':' || first == '_' || non_ascii(first)) {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_') || non_ascii(c))
}

/// DOM §1.5 "valid doctype name": without ASCII whitespace, NULL or `>`
/// (the empty string is valid).
pub fn is_valid_doctype_name(s: &str) -> bool {
    !has_forbidden(s, &['>'])
}

/// DOM §1.5 "validate and extract" a `namespace` and `qualified` name in
/// `context`: returns (namespace, prefix, local name), or an
/// InvalidCharacterError for an invalid prefix or local name, or a
/// NamespaceError for a prefix without a namespace and for misuse of the
/// `xml`/`xmlns` prefixes. An empty `namespace` is null. The local name is
/// everything after the first `:`.
pub fn validate_and_extract(
    namespace: Option<&str>,
    qualified: &str,
    context: NameContext,
) -> Result<(Namespace, Option<Atom>, Atom), DomError> {
    // Step 1.
    let namespace = namespace.filter(|n| !n.is_empty());
    // Steps 2–4.
    let (prefix, local) = match qualified.split_once(':') {
        Some((p, l)) => {
            if !is_valid_namespace_prefix(p) {
                return Err(DomError::InvalidCharacter);
            }
            (Some(p), l)
        }
        None => (None, qualified),
    };
    // Steps 6–7.
    let valid_local = match context {
        NameContext::Attribute => is_valid_attribute_local_name(local),
        NameContext::Element => is_valid_element_local_name(local),
    };
    if !valid_local {
        return Err(DomError::InvalidCharacter);
    }
    // Steps 8–11.
    if prefix.is_some() && namespace.is_none() {
        return Err(DomError::Namespace);
    }
    if prefix == Some("xml") && namespace != Some(Namespace::XML_URL) {
        return Err(DomError::Namespace);
    }
    let xmlns_named = qualified == "xmlns" || prefix == Some("xmlns");
    let is_xmlns_ns = namespace == Some(Namespace::XMLNS_URL);
    if xmlns_named != is_xmlns_ns {
        return Err(DomError::Namespace);
    }
    Ok((
        Namespace::from_url(namespace.unwrap_or("")),
        prefix.map(Atom::from),
        Atom::from(local),
    ))
}

/// An attribute's or element's qualified name (DOM §4.9): `prefix:local`,
/// or the local name without a prefix.
pub fn qualified_name(name: &QualName) -> String {
    match &name.prefix {
        Some(p) => format!("{}:{}", p.as_str(), name.local.as_str()),
        None => name.local.as_str().to_owned(),
    }
}

/// Whether `name`'s qualified name is `q`, without allocating.
pub fn qualified_name_is(name: &QualName, q: &str) -> bool {
    match &name.prefix {
        Some(p) => q
            .strip_prefix(p.as_str())
            .and_then(|r| r.strip_prefix(':'))
            .is_some_and(|l| l == name.local.as_str()),
        None => q == name.local.as_str(),
    }
}

impl Document {
    /// The DOM §4.9 lowercasing rule of the by-name attribute methods: an
    /// element in the HTML namespace in an HTML document matches the
    /// ASCII-lowercased name.
    fn attribute_name_for(&self, element: NodeId, qualified: &'_ str) -> Option<String> {
        let e = self.get(element)?.as_element()?;
        (self.kind_of(element) == DocumentKind::Html
            && e.name.ns == Namespace::Html
            && qualified.bytes().any(|b| b.is_ascii_uppercase()))
        .then(|| qualified.to_ascii_lowercase())
    }

    fn lowered<'q>(&self, element: NodeId, qualified: &'q str) -> Cow<'q, str> {
        match self.attribute_name_for(element, qualified) {
            Some(l) => Cow::Owned(l),
            None => Cow::Borrowed(qualified),
        }
    }

    /// DOM §4.9 "get an attribute by name": the first attribute whose
    /// qualified name is `qualified` (lowercased for HTML elements in HTML
    /// documents).
    fn find_attribute_by_name(&self, element: NodeId, qualified: &str) -> Option<QualName> {
        let q = self.lowered(element, qualified);
        self.get(element)?
            .as_element()?
            .attrs
            .iter()
            .find(|a| qualified_name_is(&a.name, &q))
            .map(|a| a.name.clone())
    }

    /// `getAttribute(qualifiedName)` (DOM §4.9).
    pub fn get_attribute_by_name(&self, element: NodeId, qualified: &str) -> Option<&str> {
        let q = self.lowered(element, qualified);
        self.get(element)?
            .as_element()?
            .attrs
            .iter()
            .find(|a| qualified_name_is(&a.name, &q))
            .map(|a| a.value.as_str())
    }

    /// `hasAttribute(qualifiedName)` (DOM §4.9).
    pub fn has_attribute_by_name(&self, element: NodeId, qualified: &str) -> bool {
        self.get_attribute_by_name(element, qualified).is_some()
    }

    /// `setAttribute(qualifiedName, value)` (DOM §4.9): InvalidCharacterError
    /// unless `qualified` is a valid attribute local name; changes the
    /// first attribute with that qualified name, else appends a new
    /// attribute with no namespace. No-op on non-elements.
    pub fn set_attribute_by_name(
        &mut self,
        element: NodeId,
        qualified: &str,
        value: &str,
    ) -> Result<(), DomError> {
        if !is_valid_attribute_local_name(qualified) {
            return Err(DomError::InvalidCharacter);
        }
        let name = match self.find_attribute_by_name(element, qualified) {
            Some(existing) => existing,
            None => QualName::attr(Atom::from(self.lowered(element, qualified).as_ref())),
        };
        self.set_attribute(element, name, value.to_owned());
        Ok(())
    }

    /// `removeAttribute(qualifiedName)` (DOM §4.9 "remove an attribute by
    /// name"). Returns the removed value.
    pub fn remove_attribute_by_name(&mut self, element: NodeId, qualified: &str) -> Option<String> {
        let name = self.find_attribute_by_name(element, qualified)?;
        self.remove_attribute(element, &name.ns, &name.local)
    }

    /// `toggleAttribute(qualifiedName, force)` (DOM §4.9). Returns whether
    /// the attribute is present afterwards.
    pub fn toggle_attribute(
        &mut self,
        element: NodeId,
        qualified: &str,
        force: Option<bool>,
    ) -> Result<bool, DomError> {
        if !is_valid_attribute_local_name(qualified) {
            return Err(DomError::InvalidCharacter);
        }
        match self.find_attribute_by_name(element, qualified) {
            None => {
                if force == Some(false) {
                    return Ok(false);
                }
                let local = Atom::from(self.lowered(element, qualified).as_ref());
                self.set_attribute(element, QualName::attr(local), String::new());
                Ok(true)
            }
            Some(name) => {
                if force == Some(true) {
                    return Ok(true);
                }
                self.remove_attribute(element, &name.ns, &name.local);
                Ok(false)
            }
        }
    }

    /// `setAttributeNS(namespace, qualifiedName, value)` (DOM §4.9):
    /// "validate and extract" in the attribute context, then "set an
    /// attribute value" matching on (namespace, local name); an existing
    /// attribute keeps its prefix.
    pub fn set_attribute_ns(
        &mut self,
        element: NodeId,
        namespace: Option<&str>,
        qualified: &str,
        value: &str,
    ) -> Result<(), DomError> {
        let (ns, prefix, local) =
            validate_and_extract(namespace, qualified, NameContext::Attribute)?;
        let existing = self.element(element).and_then(|e| {
            e.attrs
                .iter()
                .find(|a| a.name.ns == ns && a.name.local == local)
                .map(|a| a.name.clone())
        });
        let name = existing.unwrap_or_else(|| QualName::new(prefix, ns, local));
        self.set_attribute(element, name, value.to_owned());
        Ok(())
    }

    /// `getAttributeNS(namespace, localName)` (DOM §4.9); an empty
    /// namespace is null.
    pub fn get_attribute_ns(
        &self,
        element: NodeId,
        namespace: Option<&str>,
        local: &str,
    ) -> Option<&str> {
        let ns = Namespace::from_url(namespace.unwrap_or(""));
        self.get(element)?
            .as_element()?
            .attrs
            .iter()
            .find(|a| a.name.ns == ns && a.name.local.as_str() == local)
            .map(|a| a.value.as_str())
    }

    /// `removeAttributeNS(namespace, localName)` (DOM §4.9). Returns the
    /// removed value.
    pub fn remove_attribute_ns(
        &mut self,
        element: NodeId,
        namespace: Option<&str>,
        local: &str,
    ) -> Option<String> {
        let ns = Namespace::from_url(namespace.unwrap_or(""));
        self.remove_attribute(element, &ns, &Atom::from(local))
    }

    /// `getAttributeNames()` (DOM §4.9): qualified names in attribute
    /// list order.
    pub fn attribute_qualified_names(&self, element: NodeId) -> Vec<String> {
        self.get(element)
            .and_then(|n| n.as_element())
            .map(|e| e.attrs.iter().map(|a| qualified_name(&a.name)).collect())
            .unwrap_or_default()
    }

    /// Whether `createElement` creates HTML-namespace elements (DOM §4.5:
    /// HTML documents and `application/xhtml+xml` documents).
    fn creates_html_elements(&self) -> bool {
        self.kind == DocumentKind::Html
            || self
                .content_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("application/xhtml+xml"))
    }

    /// `createElement(localName)` (DOM §4.5): InvalidCharacterError unless
    /// `local` is a valid element local name; lowercased in HTML
    /// documents; in the HTML namespace in HTML and XHTML documents, else
    /// in no namespace.
    pub fn create_element_checked(&mut self, local: &str) -> Result<NodeId, DomError> {
        if !is_valid_element_local_name(local) {
            return Err(DomError::InvalidCharacter);
        }
        let local = if self.kind == DocumentKind::Html {
            Atom::from_ascii_lowercase(local)
        } else {
            Atom::from(local)
        };
        let ns = if self.creates_html_elements() {
            Namespace::Html
        } else {
            Namespace::None
        };
        Ok(self.create_element(QualName::new(None, ns, local), Vec::new()))
    }

    /// `createElementNS(namespace, qualifiedName)` (DOM §4.5 "internal
    /// createElementNS steps"): "validate and extract" in the element
    /// context, then create the element as given (no case folding).
    pub fn create_element_ns_checked(
        &mut self,
        namespace: Option<&str>,
        qualified: &str,
    ) -> Result<NodeId, DomError> {
        let (ns, prefix, local) = validate_and_extract(namespace, qualified, NameContext::Element)?;
        Ok(self.create_element(QualName::new(prefix, ns, local), Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualified_name_matching() {
        let n = QualName::new(Some(Atom::from("x")), Namespace::XLink, Atom::from("href"));
        assert!(qualified_name_is(&n, "x:href"));
        assert!(!qualified_name_is(&n, "href"));
        assert!(!qualified_name_is(&n, "x:hre"));
        assert_eq!(qualified_name(&n), "x:href");
    }
}
