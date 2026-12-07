//! The pre-parse recursion bound.
//!
//! Boa's parser, compiler and AST destructor are recursive: source text
//! nested deeply enough overflows the Rust stack, which aborts the whole
//! browser rather than throwing. Before Boa sees source text (scripts,
//! `eval`, the `Function` constructors) it is scanned here and rejected
//! with a SyntaxError when its estimated recursion exceeds a budget.
//!
//! # The estimate
//!
//! Measured on a 16 MiB stack, Boa overflows at about 580 nested brackets
//! (each costs ~30 KiB: a full descent through the expression grammar), at
//! 5,500–10,000 links of prefix and right-associative chains (`!!!x`,
//! `a=b=…`, `a?b:c?…`, `x=>x=>…`, `if(a)if(b)…`, `else if` chains: ~1.5–3
//! KiB each), and at ~28,000 links of left-associative chains (`a+b+…`,
//! `a.b.c…`, `a,b,c…`: under 0.75 KiB each, in the compiler and the AST
//! destructor). The scanner charges [`BRACKET`], [`HEAVY`] and [`LIGHT`]
//! points accordingly and allows [`BUDGET`] points — under half of what
//! overflows, leaving the rest of the tab thread's stack to the embedder,
//! to natives re-entering `eval`, and to differences between build
//! profiles.
//!
//! Points are kept per bracket level: an open bracket costs [`BRACKET`] for
//! as long as it is open, and inside a level the operators since the last
//! statement boundary add up (a chain is one ever-deeper AST path). Points
//! do not add up across siblings: the elements of array literals, call
//! arguments and object literals are separate subtrees, so each starts from
//! zero; in a comma *expression* each comma costs [`LIGHT`] plus the
//! deepest element. A `;`, or a token that can only start a new statement
//! (a name, number or string after a value and a line break — automatic
//! semicolon insertion, ECMA-262 §12.10 — or after a `}`), resets the
//! level.
//!
//! # Lexing conservatively
//!
//! The scanner approximates the ECMAScript lexer (ECMA-262 §12): it skips
//! comments (including Annex B HTML-like comments), string literals,
//! template text and regular expression literals. Its one hazard is getting
//! out of step with the real lexer and treating code as a literal or
//! comment, which would hide brackets. The only lexical ambiguity is
//! whether `/` starts a regular expression or is division (§12 "goal
//! symbols"), which depends on the syntactic context. The scanner decides
//! it from the previous token, tracking whether each `(` follows a control
//! keyword (after whose `)` a `/` starts a regular expression). Where the
//! previous token leaves it undecided — after `}`, after `yield`/`await`/
//! `of`, and for a `-->` that may or may not be an HTML-like comment — the
//! scanner turns *pessimistic* until the end of the line: every opening
//! bracket costs [`BRACKET`], every operator character [`HEAVY`], nothing is
//! released and no literal or comment is entered. If that stretch contains
//! something that could carry a literal or comment past the line end (a
//! backtick, `/*`, a trailing `\`, or a `}` that may close a template
//! substitution), it stays pessimistic to the end of the source.
//!
//! The same rule — when unsure, charge more — settles the syntactic
//! guesses: a `{` counts as an object literal (whose commas separate
//! siblings) only after an operator or an expression keyword on the same
//! line, `[` and `(` count as lists only when what precedes them certainly
//! is (or certainly is not) a value, and resets happen only before tokens
//! that cannot continue an expression. Legitimate scripts are rejected only
//! by genuinely extreme nesting (about 250 open brackets) or by combining
//! an ambiguous `/` with deep nesting.

/// Points of an open bracket.
const BRACKET: u32 = 40;
/// Points of a prefix, right-associative or statement-nesting operator.
const HEAVY: u32 = 4;
/// Points of a left-associative operator, member access, call or comma.
const LIGHT: u32 = 1;
/// The points a source may reach (about 7.5 MiB of Boa's stack).
const BUDGET: u32 = 10_000;

/// The SyntaxError message for source that nests too deeply.
pub(crate) fn too_deep_message() -> &'static str {
    "source nests too deeply"
}

/// Where the budget was exceeded: an offset in UTF-16 code units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TooDeep {
    pub(crate) offset: usize,
}

impl TooDeep {
    /// The 1-based line and column of the offset in `src`.
    pub(crate) fn line_column(&self, src: &[u16]) -> (u32, u32) {
        let mut line: u32 = 1;
        let mut column: u32 = 1;
        let mut i = 0;
        while i < self.offset.min(src.len()) {
            let c = src[i];
            if c == CR && src.get(i + 1) == Some(&LF) {
                i += 1;
            }
            if is_line_terminator(c) {
                line = line.saturating_add(1);
                column = 1;
            } else {
                column = column.saturating_add(1);
            }
            i += 1;
        }
        (line, column)
    }
}

/// Check that `src` stays within the recursion budget.
pub(crate) fn check(src: &[u16]) -> Result<(), TooDeep> {
    Scanner::new(src).run()
}

const LF: u16 = 0x0A;
const CR: u16 = 0x0D;

const fn ascii(c: u8) -> u16 {
    c as u16
}

/// An ASCII digit.
fn is_digit(c: u16) -> bool {
    (0x30..=0x39).contains(&c)
}

/// ECMA-262 §12.3 LineTerminator.
fn is_line_terminator(c: u16) -> bool {
    matches!(c, LF | CR | 0x2028 | 0x2029)
}

/// ECMA-262 §12.2 WhiteSpace (the same set Boa's lexer uses).
fn is_whitespace(c: u16) -> bool {
    matches!(
        c,
        0x09 | 0x0B | 0x0C | 0x20 | 0xA0 | 0xFEFF | 0x1680 | 0x2000
            ..=0x200A | 0x202F | 0x205F | 0x3000
    )
}

/// Identifier characters, generously: anything that is not ASCII
/// punctuation, whitespace or a line terminator. (Characters Boa rejects
/// end the parse, so treating them as identifier parts is harmless.)
fn is_identifier_part(c: u16) -> bool {
    match c {
        0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A => true,
        0x24 | 0x5F => true, // $ _
        0..=0x7F => false,
        _ => !is_whitespace(c) && !is_line_terminator(c),
    }
}

/// The punctuators of ECMA-262 §12.8 that matter here, longest first
/// (brackets, `;`, `,`, quotes and `/` are handled separately).
const PUNCTUATORS: &[&str] = &[
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=",
    "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "%=", "&=", "|=", "^=", "**",
    "<<", ">>", "=", "!", "~", "+", "-", "*", "%", "<", ">", "&", "|", "^", "?", ":", ".",
];

/// What the previous token was (for `/`, `{`, `(`, `[` and resets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prev {
    Start,
    /// A name, literal, `)`, `]` or postfix `++`/`--`: an expression ended.
    Value,
    /// `}` closing a block, object literal or function body.
    CloseBrace,
    /// `)` closing the head of `if`/`while`/`for`/`with`/`switch`/`catch`.
    CloseControl,
    /// `;`, a block's `{`, or a label/case `:`: a statement starts.
    Statement,
    /// `=>`.
    Arrow,
    /// Any other punctuator: an expression continues.
    Operator,
    /// `return`, `typeof`, `in`, … : an expression follows.
    ExpressionKeyword,
    /// `else`, `do`, `var`, `function`, …
    OtherKeyword,
    /// `yield`, `await`, `of`: a keyword or a name, depending on context.
    Ambiguous,
}

/// How a `/` after the previous token lexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slash {
    Regex,
    Divide,
    Ambiguous,
}

/// The kind of a bracket level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The source's top level (statements).
    Top,
    /// `(`; `control` for the head of a control statement.
    Paren {
        control: bool,
    },
    Bracket,
    Block,
    Object,
    /// `${` in a template literal.
    Substitution,
    /// Opened while pessimistic.
    Unknown,
}

/// One bracket level.
#[derive(Clone, Copy, Debug)]
struct Level {
    kind: Kind,
    /// Commas separate siblings (array literal, arguments, object literal).
    list: bool,
    /// Points of the levels outside this one.
    outer: u32,
    /// Points of the operators of the current element.
    ops: u32,
    /// The most points of an earlier element of a comma expression.
    ops_max: u32,
    /// Points of the commas of a comma expression.
    seq: u32,
    /// Unmatched `?`s.
    ternary: u32,
    /// A `case`/`default` awaits its `:`.
    case_pending: bool,
}

impl Level {
    fn new(kind: Kind, list: bool, outer: u32) -> Self {
        Self {
            kind,
            list,
            outer,
            ops: 0,
            ops_max: 0,
            seq: 0,
            ternary: 0,
            case_pending: false,
        }
    }

    /// Points of this level (excluding the levels outside it).
    fn points(&self) -> u32 {
        let own = if self.kind == Kind::Top { 0 } else { BRACKET };
        let chain = if self.list {
            self.ops
        } else {
            self.seq.saturating_add(self.ops_max.max(self.ops))
        };
        own.saturating_add(chain)
    }

    fn reset(&mut self) {
        self.ops = 0;
        self.ops_max = 0;
        self.seq = 0;
        self.ternary = 0;
        self.case_pending = false;
    }
}

/// The pessimistic mode (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pessimism {
    Off,
    /// Until the end of the line; `hazard` once something seen could carry
    /// a literal or comment past it.
    Line {
        hazard: bool,
    },
    /// Until the end of the source.
    Sticky,
}

struct Scanner<'a> {
    src: &'a [u16],
    pos: usize,
    /// Never empty: the bottom level is [`Kind::Top`].
    levels: Vec<Level>,
    prev: Prev,
    /// The previous token was `.` or `?.` (so a keyword is a property
    /// name).
    after_dot: bool,
    /// The previous token was a control keyword (or `for await`).
    control_pending: bool,
    /// The previous token was `return`/`throw`/… (for `{` after a line
    /// break: `return` then a block, by automatic semicolon insertion).
    restricted: bool,
    /// A line terminator since the previous token.
    newline_before: bool,
    pessimism: Pessimism,
}

/// Keywords after which an expression (or a `(` head) follows.
const CONTROL_KEYWORDS: &[&str] = &["if", "while", "for", "with", "switch", "catch"];
/// Prefix keyword operators.
const PREFIX_KEYWORDS: &[&str] = &["typeof", "void", "delete", "new"];
/// Keywords followed by an expression that do not nest by themselves.
const EXPRESSION_KEYWORDS: &[&str] = &["return", "throw", "case", "default", "in", "instanceof"];
/// Keywords that are not values.
const OTHER_KEYWORDS: &[&str] = &[
    "else", "do", "extends", "var", "const", "function", "class", "try", "finally", "break",
    "continue", "debugger", "export",
];
/// Names that continue an expression or statement after a line break or
/// `}`, so they never mark a statement boundary.
const CONTINUATIONS: &[&str] = &[
    "in",
    "instanceof",
    "of",
    "else",
    "catch",
    "finally",
    "while",
];

impl<'a> Scanner<'a> {
    fn new(src: &'a [u16]) -> Self {
        Self {
            src,
            pos: 0,
            levels: vec![Level::new(Kind::Top, false, 0)],
            prev: Prev::Start,
            after_dot: false,
            control_pending: false,
            restricted: false,
            newline_before: true,
            pessimism: Pessimism::Off,
        }
    }

    fn peek(&self, ahead: usize) -> Option<u16> {
        self.src.get(self.pos + ahead).copied()
    }

    fn at(&self, ahead: usize, c: u8) -> bool {
        self.peek(ahead) == Some(ascii(c))
    }

    fn starts_with(&self, text: &str) -> bool {
        text.bytes()
            .enumerate()
            .all(|(i, b)| self.peek(i) == Some(ascii(b)))
    }

    fn slash(&self) -> Slash {
        match self.prev {
            Prev::Value => Slash::Divide,
            Prev::CloseBrace | Prev::Ambiguous => Slash::Ambiguous,
            _ => Slash::Regex,
        }
    }

    fn top(&mut self) -> &mut Level {
        if self.levels.is_empty() {
            self.levels.push(Level::new(Kind::Top, false, 0));
        }
        let last = self.levels.len() - 1;
        &mut self.levels[last]
    }

    fn total(&self) -> u32 {
        self.levels
            .last()
            .map_or(0, |level| level.outer.saturating_add(level.points()))
    }

    fn within_budget(&self) -> Result<(), TooDeep> {
        if self.total() > BUDGET {
            Err(TooDeep { offset: self.pos })
        } else {
            Ok(())
        }
    }

    /// Charge `points` to the innermost level.
    fn charge(&mut self, points: u32) -> Result<(), TooDeep> {
        let level = self.top();
        level.ops = level.ops.saturating_add(points);
        self.within_budget()
    }

    fn push(&mut self, kind: Kind, list: bool) -> Result<(), TooDeep> {
        let outer = self.total();
        self.levels.push(Level::new(kind, list, outer));
        self.within_budget()
    }

    fn pop(&mut self) -> Option<Kind> {
        if self.levels.len() > 1 {
            self.levels.pop().map(|level| level.kind)
        } else {
            None
        }
    }

    /// Record the token just scanned.
    fn token(&mut self, prev: Prev) {
        self.prev = prev;
        self.after_dot = false;
        self.control_pending = false;
        self.restricted = false;
        self.newline_before = false;
    }

    /// Before a name, number or string: a statement boundary if the
    /// previous token ended a statement-able expression on an earlier line,
    /// or closed a brace.
    fn statement_boundary(&mut self) {
        let boundary = match self.prev {
            Prev::Value => self.newline_before,
            Prev::CloseBrace => true,
            _ => false,
        };
        if boundary {
            self.top().reset();
        }
    }

    fn run(mut self) -> Result<(), TooDeep> {
        // §12.5 Hashbang comment.
        if self.starts_with("#!") {
            self.skip_line();
        }
        while self.pos < self.src.len() {
            if self.pessimism != Pessimism::Off {
                self.pessimistic_step()?;
                continue;
            }
            let c = self.src[self.pos];
            if is_line_terminator(c) {
                self.pos += 1;
                self.newline_before = true;
                continue;
            }
            if is_whitespace(c) {
                self.pos += 1;
                continue;
            }
            if is_digit(c) || c == ascii(b'.') && self.peek(1).is_some_and(is_digit) {
                self.statement_boundary();
                self.number();
                continue;
            }
            if c > 0x7F || c == ascii(b'\\') || c == ascii(b'#') || is_identifier_part(c) {
                self.word()?;
                continue;
            }
            self.punctuation(c)?;
        }
        Ok(())
    }

    /// ASCII punctuation at `pos`.
    fn punctuation(&mut self, c: u16) -> Result<(), TooDeep> {
        let ch = u8::try_from(c).unwrap_or(0);
        match ch {
            b'/' if self.at(1, b'/') => self.skip_line(),
            b'/' if self.at(1, b'*') => self.skip_block_comment(),
            b'/' => match self.slash() {
                Slash::Regex => self.regex(),
                Slash::Divide => {
                    // `/=` assigns (right-associative); `/` divides.
                    let assign = self.at(1, b'=');
                    self.pos += if assign { 2 } else { 1 };
                    self.token(Prev::Operator);
                    self.charge(if assign { HEAVY } else { LIGHT })?;
                }
                Slash::Ambiguous => self.pessimism = Pessimism::Line { hazard: false },
            },
            b'\'' | b'"' => {
                self.statement_boundary();
                self.string(c);
            }
            b'`' => {
                if self.prev == Prev::Value {
                    self.charge(LIGHT)?;
                }
                self.pos += 1;
                self.template()?;
            }
            b';' => {
                self.pos += 1;
                self.top().reset();
                self.token(Prev::Statement);
            }
            b',' => {
                self.pos += 1;
                let level = self.top();
                if level.list {
                    level.ops = 0;
                } else {
                    level.ops_max = level.ops_max.max(level.ops);
                    level.ops = 0;
                    level.seq = level.seq.saturating_add(LIGHT);
                }
                self.token(Prev::Operator);
                self.within_budget()?;
            }
            b'(' => {
                let control = self.control_pending;
                let call = self.prev == Prev::Value;
                if call {
                    self.charge(LIGHT)?;
                }
                self.pos += 1;
                self.token(Prev::Operator);
                self.push(Kind::Paren { control }, call && !control)?;
            }
            b'[' => {
                let index = matches!(self.prev, Prev::Value | Prev::CloseBrace | Prev::Ambiguous);
                if index {
                    self.charge(LIGHT)?;
                }
                self.pos += 1;
                self.token(Prev::Operator);
                self.push(Kind::Bracket, !index)?;
            }
            b'{' => {
                let object = match self.prev {
                    Prev::Operator => true,
                    Prev::ExpressionKeyword => !(self.restricted && self.newline_before),
                    _ => false,
                };
                self.pos += 1;
                if object {
                    self.token(Prev::Operator);
                    self.push(Kind::Object, true)?;
                } else {
                    self.token(Prev::Statement);
                    self.push(Kind::Block, false)?;
                }
            }
            b')' => {
                let kind = self.pop();
                self.pos += 1;
                self.token(if kind == Some(Kind::Paren { control: true }) {
                    Prev::CloseControl
                } else {
                    Prev::Value
                });
            }
            b']' => {
                self.pop();
                self.pos += 1;
                self.token(Prev::Value);
            }
            b'}' => {
                let kind = self.pop();
                self.pos += 1;
                if kind == Some(Kind::Substitution) {
                    self.template()?;
                } else {
                    self.token(Prev::CloseBrace);
                }
            }
            // Annex B §B.1.1 SingleLineHTMLOpenComment.
            b'<' if self.starts_with("<!--") => self.skip_line(),
            // SingleLineHTMLCloseComment, or `--` then `>`: undecided.
            b'-' if (self.newline_before || self.prev == Prev::Start)
                && self.starts_with("-->") =>
            {
                self.pessimism = Pessimism::Line { hazard: false };
            }
            _ => self.operator()?,
        }
        Ok(())
    }

    /// An operator punctuator (§12.8).
    fn operator(&mut self) -> Result<(), TooDeep> {
        let found = PUNCTUATORS
            .iter()
            .find(|p| self.starts_with(p))
            .copied()
            // Not a punctuator (`@`, a stray control character): Boa
            // rejects it; skip it.
            .unwrap_or("");
        if found.is_empty() {
            self.pos += 1;
            self.token(Prev::Operator);
            return Ok(());
        }
        // `?.` before a digit is `?` then a number (§12.8).
        let found = if found == "?." && self.peek(2).is_some_and(is_digit) {
            "?"
        } else {
            found
        };
        self.pos += found.len();
        let prefix_position = self.prev != Prev::Value;
        let mut prev = Prev::Operator;
        let points = match found {
            "=>" => {
                prev = Prev::Arrow;
                HEAVY
            }
            "." | "?." => {
                self.token(Prev::Operator);
                self.after_dot = true;
                return self.charge(LIGHT);
            }
            "++" | "--" if !prefix_position && !self.newline_before => {
                prev = Prev::Value;
                0
            }
            "?" => {
                let level = self.top();
                level.ternary = level.ternary.saturating_add(1);
                HEAVY
            }
            ":" => {
                let level = self.top();
                if level.ternary > 0 {
                    level.ternary -= 1;
                    HEAVY
                } else if level.case_pending {
                    level.case_pending = false;
                    prev = Prev::Statement;
                    0
                } else if level.kind == Kind::Object {
                    0
                } else {
                    // A label.
                    prev = Prev::Statement;
                    HEAVY
                }
            }
            "+" | "-" if !prefix_position => LIGHT,
            "==" | "!=" | "===" | "!==" | "<" | ">" | "<=" | ">=" | "<<" | ">>" | ">>>" | "&"
            | "|" | "^" | "&&" | "||" | "??" | "*" | "%" => LIGHT,
            // Prefix operators, assignments, `**`, `...`.
            _ => HEAVY,
        };
        self.token(prev);
        self.charge(points)
    }

    /// A name, keyword or private name.
    fn word(&mut self) -> Result<(), TooDeep> {
        let start = self.pos;
        while let Some(c) = self.peek(0) {
            if c == ascii(b'\\') {
                // §12.7.1 identifier escapes: `\uXXXX` or `\u{…}`.
                if self.at(1, b'u') && self.at(2, b'{') {
                    while let Some(c) = self.peek(0) {
                        self.pos += 1;
                        if c == ascii(b'}') || is_line_terminator(c) {
                            break;
                        }
                    }
                } else {
                    self.pos += 2;
                }
            } else if c == ascii(b'#') || is_identifier_part(c) {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.pos = self.pos.min(self.src.len());
        let word = &self.src[start..self.pos];
        let is = |keyword: &&str| word.iter().copied().eq(keyword.encode_utf16());
        if self.after_dot {
            self.token(Prev::Value);
            return Ok(());
        }
        // Keywords are short and lower-case ASCII.
        let maybe_keyword = word.len() <= 10 && word.iter().all(|c| (0x61..=0x7A).contains(c));
        if !maybe_keyword {
            self.statement_boundary();
            self.token(Prev::Value);
            return Ok(());
        }
        if !CONTINUATIONS.iter().any(is) {
            self.statement_boundary();
        }
        let control = self.control_pending;
        if CONTROL_KEYWORDS.iter().any(is) {
            self.token(Prev::OtherKeyword);
            self.control_pending = true;
            return self.charge(HEAVY);
        }
        if control && is(&"await") {
            // `for await (`.
            self.token(Prev::OtherKeyword);
            self.control_pending = true;
            return Ok(());
        }
        if ["yield", "await"].iter().any(is) {
            self.token(Prev::Ambiguous);
            return self.charge(HEAVY);
        }
        if is(&"of") {
            self.token(Prev::Ambiguous);
            return self.charge(LIGHT);
        }
        if PREFIX_KEYWORDS.iter().any(is) {
            self.token(Prev::ExpressionKeyword);
            return self.charge(HEAVY);
        }
        if EXPRESSION_KEYWORDS.iter().any(is) {
            let restricted = ["return", "throw"].iter().any(is);
            if ["case", "default"].iter().any(is) {
                self.top().case_pending = true;
            }
            let points = if ["in", "instanceof"].iter().any(is) {
                LIGHT
            } else {
                0
            };
            self.token(Prev::ExpressionKeyword);
            self.restricted = restricted;
            return self.charge(points);
        }
        if OTHER_KEYWORDS.iter().any(is) {
            let points = if is(&"extends") {
                // `class extends class extends …` nests class expressions.
                BRACKET
            } else if ["else", "do"].iter().any(is) {
                HEAVY
            } else {
                0
            };
            self.token(Prev::OtherKeyword);
            return self.charge(points);
        }
        self.token(Prev::Value);
        Ok(())
    }

    /// A numeric literal (digits, letters, `_` and `.`, generously).
    fn number(&mut self) {
        while let Some(c) = self.peek(0) {
            if c == ascii(b'.') || is_identifier_part(c) && c <= 0x7F {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.token(Prev::Value);
    }

    /// Skip to (not past) the next line terminator.
    fn skip_line(&mut self) {
        while let Some(c) = self.peek(0) {
            if is_line_terminator(c) {
                break;
            }
            self.pos += 1;
        }
    }

    /// Skip a `/* … */` comment; one containing a line terminator counts as
    /// one (§12.4).
    fn skip_block_comment(&mut self) {
        self.pos += 2;
        while let Some(c) = self.peek(0) {
            if c == ascii(b'*') && self.at(1, b'/') {
                self.pos += 2;
                return;
            }
            if is_line_terminator(c) {
                self.newline_before = true;
            }
            self.pos += 1;
        }
    }

    /// A string literal (§12.9.4); an unescaped LF or CR ends it.
    fn string(&mut self, quote: u16) {
        self.pos += 1;
        while let Some(c) = self.peek(0) {
            if c == quote {
                self.pos += 1;
                break;
            }
            if c == LF || c == CR {
                break;
            }
            if c == ascii(b'\\') {
                self.pos += if self.peek(1) == Some(CR) && self.peek(2) == Some(LF) {
                    3
                } else {
                    2
                };
                continue;
            }
            self.pos += 1;
        }
        self.pos = self.pos.min(self.src.len());
        self.token(Prev::Value);
    }

    /// A regular expression literal (§12.9.5); classes may contain `/`.
    /// (Its own nesting is bounded by the regular expression parser.)
    fn regex(&mut self) {
        self.pos += 1;
        let mut class = false;
        while let Some(c) = self.peek(0) {
            if is_line_terminator(c) {
                break;
            }
            self.pos += 1;
            if c == ascii(b'\\') {
                if self.peek(0).is_some_and(|n| !is_line_terminator(n)) {
                    self.pos += 1;
                }
            } else if c == ascii(b'[') {
                class = true;
            } else if c == ascii(b']') {
                class = false;
            } else if c == ascii(b'/') && !class {
                break;
            }
        }
        self.token(Prev::Value);
    }

    /// Template text (§12.9.6), from just after a backtick or the `}`
    /// closing a substitution, up to the closing backtick or the next `${`.
    fn template(&mut self) -> Result<(), TooDeep> {
        while let Some(c) = self.peek(0) {
            if c == ascii(b'\\') {
                self.pos += 2;
                continue;
            }
            if c == ascii(b'`') {
                self.pos += 1;
                self.token(Prev::Value);
                return Ok(());
            }
            if c == ascii(b'$') && self.at(1, b'{') {
                self.pos += 2;
                self.token(Prev::Operator);
                return self.push(Kind::Substitution, false);
            }
            self.pos += 1;
        }
        self.pos = self.pos.min(self.src.len());
        self.token(Prev::Value);
        Ok(())
    }

    /// One code unit in pessimistic mode.
    fn pessimistic_step(&mut self) -> Result<(), TooDeep> {
        let c = self.src[self.pos];
        if is_line_terminator(c)
            && let Pessimism::Line { hazard } = self.pessimism
        {
            if hazard {
                self.pessimism = Pessimism::Sticky;
            } else {
                self.pessimism = Pessimism::Off;
                self.pos += 1;
                // Whatever the line held, the next `/` stays undecided.
                self.token(Prev::Ambiguous);
                self.newline_before = true;
                return Ok(());
            }
        }
        let mut hazard = false;
        match u8::try_from(c).unwrap_or(0) {
            b'(' | b'[' | b'{' => self.push(Kind::Unknown, false)?,
            b'`' => hazard = true,
            b'/' => {
                hazard = self.at(1, b'*');
                self.charge(HEAVY)?;
            }
            b'\\' => hazard = self.peek(1).is_some_and(is_line_terminator),
            b'}' => {
                hazard = self
                    .levels
                    .iter()
                    .any(|level| level.kind == Kind::Substitution)
            }
            b'!' | b'%' | b'&' | b'*' | b'+' | b'-' | b',' | b'.' | b':' | b'<' | b'=' | b'>'
            | b'?' | b'^' | b'|' | b'~' => self.charge(HEAVY)?,
            _ => {}
        }
        if hazard && let Pessimism::Line { .. } = self.pessimism {
            self.pessimism = Pessimism::Line { hazard: true };
        }
        self.pos += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(src: &str) -> bool {
        let units: Vec<u16> = src.encode_utf16().collect();
        check(&units).is_ok()
    }

    fn nested(open: &str, close: &str, n: usize) -> String {
        format!("{}{}", open.repeat(n), close.repeat(n))
    }

    #[test]
    fn bounds_brackets() {
        assert!(ok(&nested("(", ")", 200)));
        assert!(!ok(&nested("(", ")", 300)));
        assert!(!ok(&nested("[", "]", 5000)));
        assert!(!ok(&format!(
            "x = {}1{}",
            "{a:".repeat(2000),
            "}".repeat(2000)
        )));
        assert!(ok(&format!(
            "x = {}1{}",
            "{a:".repeat(150),
            "}".repeat(150)
        )));
        // Sequential nesting does not add up.
        assert!(ok(&nested("(", ")", 200).repeat(50)));
        assert!(ok(&"function f() { if (a) { b(); } }\n".repeat(5000)));
    }

    #[test]
    fn bounds_chains() {
        assert!(ok(&format!("{}x", "!".repeat(2000))));
        assert!(!ok(&format!("{}x", "!".repeat(3000))));
        assert!(!ok(&format!("x = {}1", "a ? b : ".repeat(2000))));
        assert!(!ok(&format!("{}1", "if (a) ".repeat(3000))));
        assert!(!ok(&format!(
            "if (a) {{}} {}",
            "else if (a) {} ".repeat(2000)
        )));
        assert!(!ok(&format!("x = {}1", "x => ".repeat(3000))));
        assert!(!ok(&format!("x = {}1", "a = ".repeat(3000))));
        assert!(!ok(&format!("1{}", " + 1".repeat(20_000))));
        assert!(!ok(&format!("a{}", ".b".repeat(20_000))));
        assert!(!ok(&format!("1{}", ", 1".repeat(20_000))));
        assert!(!ok(&format!("x = ({})", "1,".repeat(20_000))));
        assert!(!ok(&format!("x = {{}}[{}1]", "1,".repeat(20_000))));
        assert!(!ok(&format!("switch ({}1) {{}}", "1,".repeat(20_000))));
        assert!(!ok(&format!("{}1", "a:\n".repeat(3000))));
        // Line breaks between operands do not end an expression.
        assert!(!ok(&format!("1{}", "\n+ 1".repeat(20_000))));
        assert!(!ok(&format!("{}1", "if (a)\n".repeat(3000))));
    }

    #[test]
    fn siblings_and_statements_reset() {
        let elements = vec!["1 + 2 * 3"; 50_000].join(", ");
        assert!(ok(&format!("x = [{elements}];")));
        assert!(ok(&format!("f({elements});")));
        let properties: Vec<String> = (0..50_000).map(|i| format!("k{i}: !a")).collect();
        assert!(ok(&format!("x = {{{}}};", properties.join(", "))));
        assert!(ok(&"x = a ? b : c;\n".repeat(50_000)));
        assert!(ok(&"x = a ? b : c\n".repeat(50_000)));
        assert!(ok(&"if (a) { b = !c }\n".repeat(50_000)));
        assert!(ok(&"class A extends B {}".repeat(5_000)));
        assert!(ok(&format!(
            "switch (x) {{ {} }}",
            "case 1: ".repeat(50_000)
        )));
        assert!(ok(&format!("var {};", vec!["a = !b"; 5_000].join(", "))));
    }

    #[test]
    fn skips_literals_and_comments() {
        let parens = "(".repeat(5000);
        assert!(ok(&format!("'{parens}'")));
        assert!(ok(&format!("\"{parens}\"")));
        assert!(ok(&format!("`{parens}`")));
        assert!(ok(&format!("// {parens}\nx")));
        assert!(ok(&format!("/* {parens} */")));
        assert!(ok(&format!("x = /{parens}/")));
        assert!(ok(&format!("<!-- {parens}\nx")));
        assert!(ok(&format!("if (a) /{parens}/.test(b)")));
        assert!(ok(&format!("x = /[/]{parens}/")));
    }

    #[test]
    fn counts_template_substitutions() {
        let deep = format!("`{}x{}`", "${`".repeat(300), "`}".repeat(300));
        assert!(!ok(&deep));
    }

    #[test]
    fn division_is_not_a_regex() {
        let parens = "(".repeat(5000);
        assert!(!ok(&format!("a = (b) / 2 + '/' + {parens}")));
        assert!(!ok(&format!("a = b / c; {parens}")));
        assert!(!ok(&format!("a = x.if / 2; {parens}")));
    }

    #[test]
    fn ambiguous_slashes_are_pessimistic() {
        let parens = "(".repeat(5000);
        // `}` then `/`: whichever way it lexes, the parens are counted.
        assert!(!ok(&format!("{{}} /'/; {parens}")));
        assert!(!ok(&format!("x = {{}} /'/; {parens}'")));
        // A backtick in the ambiguous stretch keeps the scan pessimistic.
        assert!(!ok(&format!("{{}} /`/;\n'{parens}'")));
        // Without hazards pessimism ends with the line.
        let closes = nested("(", ")", 200);
        assert!(ok(&format!("{{}} /x/;\n{closes}\n{closes}")));
    }

    #[test]
    fn html_close_comment_is_pessimistic() {
        let parens = "(".repeat(5000);
        assert!(!ok(&format!("x\n--> '{parens}'")));
    }

    #[test]
    fn line_separators_end_comments() {
        let parens = "(".repeat(5000);
        assert!(!ok(&format!("// c\u{2028}{parens}")));
    }

    #[test]
    fn reports_positions() {
        let src: Vec<u16> = format!("a\nbb\n  {}", "(".repeat(1001))
            .encode_utf16()
            .collect();
        let err = check(&src).unwrap_err();
        let (line, column) = err.line_column(&src);
        assert_eq!(line, 3);
        assert!(column > 200 && column < 300, "column {column}");
    }
}
