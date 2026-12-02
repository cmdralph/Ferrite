//! A whitespace-skipping cursor over component values, used by every
//! property grammar (CSS Values 4 §2 "value definition syntax": tokens are
//! separated by optional whitespace unless a grammar says otherwise).

use crate::syntax::{ComponentValue, Token};

/// A grammar did not match. Carries no detail: callers either try another
/// alternative or reject the declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ParseError;

pub(crate) type PResult<T> = Result<T, ParseError>;

/// Cursor over a slice of component values.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Input<'a> {
    values: &'a [ComponentValue],
    pos: usize,
}

impl<'a> Input<'a> {
    pub(crate) fn new(values: &'a [ComponentValue]) -> Self {
        Self { values, pos: 0 }
    }

    pub(crate) fn skip_whitespace(&mut self) {
        while self.values.get(self.pos).is_some_and(|v| v.is_whitespace()) {
            self.pos += 1;
        }
    }

    /// The next non-whitespace value, consuming it.
    #[allow(clippy::should_implement_trait)]
    pub(crate) fn next(&mut self) -> Option<&'a ComponentValue> {
        self.skip_whitespace();
        let v = self.values.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }

    /// The next non-whitespace value, without consuming it.
    pub(crate) fn peek(&self) -> Option<&'a ComponentValue> {
        self.values[self.pos.min(self.values.len())..]
            .iter()
            .find(|v| !v.is_whitespace())
    }

    /// Only whitespace (or nothing) remains.
    pub(crate) fn is_exhausted(&self) -> bool {
        self.peek().is_none()
    }

    pub(crate) fn expect_exhausted(&self) -> PResult<()> {
        if self.is_exhausted() {
            Ok(())
        } else {
            Err(ParseError)
        }
    }

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn reset(&mut self, pos: usize) {
        self.pos = pos.min(self.values.len());
    }

    /// The unconsumed values (including leading whitespace).
    pub(crate) fn rest(&self) -> &'a [ComponentValue] {
        &self.values[self.pos.min(self.values.len())..]
    }

    /// Run `f`; on failure, rewind to where we were.
    pub(crate) fn try_parse<T>(
        &mut self,
        f: impl FnOnce(&mut Input<'a>) -> PResult<T>,
    ) -> PResult<T> {
        let start = self.pos;
        let r = f(self);
        if r.is_err() {
            self.pos = start;
        }
        r
    }

    pub(crate) fn expect_ident(&mut self) -> PResult<&'a str> {
        match self.next() {
            Some(ComponentValue::Token(Token::Ident(s))) => Ok(s),
            _ => Err(ParseError),
        }
    }

    /// Peek at the next identifier, if any.
    pub(crate) fn peek_ident(&self) -> Option<&'a str> {
        match self.peek() {
            Some(ComponentValue::Token(Token::Ident(s))) => Some(s),
            _ => None,
        }
    }

    /// Consume the next value if it is the identifier `name`
    /// (ASCII case-insensitive).
    pub(crate) fn try_ident(&mut self, name: &str) -> bool {
        if self
            .peek_ident()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
        {
            self.next();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect_ident_matching(&mut self, name: &str) -> PResult<()> {
        if self.try_ident(name) {
            Ok(())
        } else {
            Err(ParseError)
        }
    }

    /// Consume an identifier that maps through `table` (ASCII
    /// case-insensitive).
    pub(crate) fn try_keyword<T: Clone>(&mut self, table: &[(&str, T)]) -> Option<T> {
        let ident = self.peek_ident()?;
        let v = table
            .iter()
            .find(|(k, _)| ident.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())?;
        self.next();
        Some(v)
    }

    pub(crate) fn try_comma(&mut self) -> bool {
        if matches!(self.peek(), Some(ComponentValue::Token(Token::Comma))) {
            self.next();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect_comma(&mut self) -> PResult<()> {
        if self.try_comma() {
            Ok(())
        } else {
            Err(ParseError)
        }
    }

    pub(crate) fn try_delim(&mut self, c: char) -> bool {
        if matches!(self.peek(), Some(ComponentValue::Token(Token::Delim(d))) if *d == c) {
            self.next();
            true
        } else {
            false
        }
    }

    /// Consume a function, returning its (name, arguments).
    pub(crate) fn expect_function(&mut self) -> PResult<(&'a str, &'a [ComponentValue])> {
        match self.next() {
            Some(ComponentValue::Function { name, args }) => Ok((name, args)),
            _ => Err(ParseError),
        }
    }

    /// Peek at the name of the next function, if the next value is one.
    pub(crate) fn peek_function_name(&self) -> Option<&'a str> {
        match self.peek() {
            Some(ComponentValue::Function { name, .. }) => Some(name),
            _ => None,
        }
    }

    pub(crate) fn expect_string(&mut self) -> PResult<&'a str> {
        match self.next() {
            Some(ComponentValue::Token(Token::String(s))) => Ok(s),
            _ => Err(ParseError),
        }
    }

    /// Run `f` over a whole sub-slice (function arguments, block contents),
    /// requiring it to consume everything.
    pub(crate) fn parse_nested<T>(
        values: &'a [ComponentValue],
        f: impl FnOnce(&mut Input<'a>) -> PResult<T>,
    ) -> PResult<T> {
        let mut input = Input::new(values);
        let r = f(&mut input)?;
        input.expect_exhausted()?;
        Ok(r)
    }

    /// Parse a comma-separated list of at least one item, each with `f`.
    pub(crate) fn parse_comma_list<T>(
        &mut self,
        mut f: impl FnMut(&mut Input<'a>) -> PResult<T>,
    ) -> PResult<Vec<T>> {
        let mut out = Vec::new();
        loop {
            out.push(f(self)?);
            if out.len() > MAX_LIST_ITEMS {
                return Err(ParseError);
            }
            if !self.try_comma() {
                return Ok(out);
            }
        }
    }
}

/// Upper bound on comma-separated list lengths (background layers,
/// shadows, transitions, ...). Hostile pages cannot make computed values
/// arbitrarily large.
pub(crate) const MAX_LIST_ITEMS: usize = 1024;

/// ASCII case-insensitive lookup in a keyword table.
pub(crate) fn keyword<T: Copy>(ident: &str, table: &[(&str, T)]) -> Option<T> {
    table
        .iter()
        .find(|(k, _)| ident.eq_ignore_ascii_case(k))
        .map(|(_, v)| *v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    #[test]
    fn skips_whitespace_and_rewinds() {
        let v = parse_component_values("  a , b  ");
        let mut i = Input::new(&v);
        assert_eq!(i.expect_ident().unwrap(), "a");
        let r: PResult<()> = i.try_parse(|i| {
            i.expect_comma()?;
            i.expect_ident_matching("c")
        });
        assert!(r.is_err());
        assert!(i.try_comma());
        assert!(i.try_ident("B"));
        assert!(i.is_exhausted());
    }
}
