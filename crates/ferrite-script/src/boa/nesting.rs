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
//! Measured in a release build on a 16 MiB stack, Boa overflows at about
//! 590 nested brackets (each costs ~28 KiB: a full descent through the
//! expression grammar); at 3,600–8,500 links of prefix and
//! right-associative chains (`!!!x`, `a=b=…`, `a?b:c?…`, `x=>x=>…`,
//! `a||b||…`, whose right operand Boa parses by recursing, `if(a)if(b)…`,
//! `for(;;)for(;;)…`, `else if` chains: 2–4.5 KiB each); and at ~18,700
//! links of left-associative chains (`a+b+…`, `a.b.c…`, `a,b,c…`: ~0.9
//! KiB each, in the compiler and the AST destructor). Boa deep-copies some
//! subtrees, and a copied link costs twice as much (left-associative chains
//! overflow at ~9,400 links): every parenthesized expression (it clones
//! the CoverParenthesizedExpressionAndArrowParameterList, §13.2), whole
//! function declarations, the initializers of `var` declarations (as it
//! collects VarScopedDeclarations, §8.2.7), member expressions that are
//! assigned to or updated, destructuring defaults, parameters, and
//! parenthesized `for`-`in`/`of` heads.
//!
//! The scanner charges [`BRACKET`] points for an open bracket and [`HEAVY`]
//! points for a prefix, right-associative or statement-nesting operator. A
//! left-associative operator or comma costs [`LIGHT`] points, enough for a
//! copied link, except in a top-level statement other than a `var`
//! declaration, which Boa does not copy: there it costs [`TOP_LIGHT`]
//! (bundlers emit top-level chains of thousands of links). Member accesses,
//! calls and tagged templates, which may be assignment targets, cost
//! [`LIGHT`] everywhere. A source may reach [`BUDGET`] points. The margins
//! this leaves (the length at which Boa overflows over the longest length
//! accepted) are about 1.5 for arrow and `for` chains in a function body,
//! 1.9 for left-associative chains in a top-level statement, and 2.3–6 for
//! the other constructs measured. The rest of the tab thread's stack is
//! left to the embedder, to natives re-entering `eval`, and to differences
//! between builds: the overflow points of release builds vary with
//! inlining, and the workspace builds this crate, where Boa's parser is
//! instantiated for scripts, with optimizations in dev builds too
//! (`Cargo.toml`). `eval` and `Function` source is parsed by code compiled
//! in `boa_engine`, which overflows later still.
//!
//! Points are kept per bracket level: an open bracket costs [`BRACKET`] for
//! as long as it is open, and inside a level the operators since the last
//! statement boundary add up (a chain is one ever-deeper AST path). Points
//! do not add up across siblings: the elements of array literals, call
//! arguments and object literals, and the declarators of a `var`, `let` or
//! `const` declaration (§14.3.1, §14.3.2), which Boa keeps in a flat list,
//! are separate subtrees, so each starts from zero; in a comma *expression*
//! each comma costs a left-associative operator's points plus the deepest
//! element. A `;`, or a token that can only start a new statement
//! (a name, number or string after a value and a line break — automatic
//! semicolon insertion, ECMA-262 §12.10 — or after a statement's `}`),
//! resets the level's expression chain. Statement nesting (`if`, `else`,
//! loops, `do`, labels) is a second chain, which a statement's `;` or `}`
//! ends only if the next token does not continue the statement (`else`,
//! the `while` of `do … while`, `catch`, `finally`): `if (a); else if (b);
//! else …` nests ever deeper.
//!
//! # The stack that is there
//!
//! Scripts may use part of the tab thread's stack and the rest is kept for
//! host work ([`crate::Limits::native_stack`]): 16 MiB each. `eval` checks
//! that limit before it parses, so however deep the script that calls it
//! is, the 16 MiB the bounds here are measured on are still there. Realms
//! made for threads with less stack get proportionally less of every bound
//! ([`Bounds`]).
//!
//! # Lexing like Boa
//!
//! The scanner tokenizes as Boa's lexer does (ECMA-262 §12, with the Annex B
//! §B.1.1 HTML-like comments of classic scripts): it skips comments, string
//! literals, template text and regular expression literals, and tracks
//! brackets, template substitutions and the previous token. In a regular
//! expression literal it counts what costs regress stack, memory or time,
//! which is bounded separately (see [`Track::scan_regex`]). What its tokens
//! cannot always settle is whether `/` starts a regular expression or
//! divides (§12 "goal symbols"), which depends on the parser's state. Boa's
//! parser settles it like this:
//!
//! - Where an expression must start (after an operator, `(`, a keyword
//!   that takes an expression, the `)` of a control head, the `}` of a
//!   statement or of an arrow function body), `/` starts a regular
//!   expression: Boa re-lexes a division token as one there.
//! - Right after an expression on the same line (a name, a literal, `)`,
//!   `]`, the `}` of an object literal or a function expression), `/`
//!   divides: were it lexed as a regular expression instead, two
//!   expressions would be adjacent, a SyntaxError before anything after it
//!   is parsed.
//! - After an expression and a line break, Boa divides or — when it has
//!   already peeked at the `/` with the regular expression goal, as it does
//!   after `async` or `let` — ends the statement there and starts a regular
//!   expression. After `yield`, `await` and `of` (keywords or names), and
//!   after a `}` the scanner cannot classify, the scanner cannot tell
//!   either.
//!
//! Even where Boa divides or rejects the source at a `/`, its lexer may
//! already have read a regular expression literal there, and had regress
//! validate it: the parser often peeks at the next token before it knows
//! which goal symbol applies (after a key in an object literal, a class
//! body or a binding pattern, after a parameter or a declared name, after
//! `async`, `let`, `using`, …). So every `/` after a value on the same line
//! is also checked as a literal, except where the value is certainly an
//! operand of an expression, after which Boa's lexer is always set to
//! divide (see [`Context::expression`]): in a long minified line, the text
//! from a division to the next `/` may look like a costly literal. Boa
//! never peeks past such a literal at more than one other token, which is
//! checked too (see [`Track::check_peeked_after`]).
//!
//! An undecided `/` forks the scan into two *tracks*, one reading a regular
//! expression and one a division. The scan follows every live track, each
//! with its own bracket levels and points, always advancing the one furthest
//! behind, and keeps this invariant: until Boa's parse fails, its tokens so
//! far are those of some live track, and that track's points bound the
//! recursion Boa has reached. A fork keeps it. A track ends only where its
//! own tokens are certainly a SyntaxError (an unterminated literal or
//! comment, a `\` outside an identifier escape, a stray character, a closing
//! bracket that does not match), where Boa, had it read the source that way,
//! has stopped (but for one token it may have peeked at: see
//! [`Track::check_peeked_after`]). Two tracks at the same offset in the same
//! state merge, keeping the larger points. (Each level carries a keyed hash
//! of the levels outside it, so telling apart tracks that stay apart does
//! not walk their bracket levels.) Every track checks the budget, so a
//! source is rejected if any reading of it nests too deeply. (The last live
//! track scans on past such errors, as a second line of defence.) The
//! readings of ordinary code reconverge within a token or two; a source that
//! keeps more than [`MAX_TRACKS`] of them apart is rejected. So is one whose
//! undecided or peeked-at `/`s, each read ahead to the end of its regular
//! expression (or line), add up to more than [`LOOKAHEAD_FACTOR`] times its
//! length: that keeps the scan linear.
//!
//! Beyond `/`, guesses charge more when unsure: a `{` counts as an object
//! literal (whose commas separate siblings) only after an operator or an
//! expression keyword; `[` and `(` count as lists only when what precedes
//! them certainly is (or certainly is not) a value; and a `}` claims to end
//! a statement or an expression only when its `{` certainly opened a
//! block, a body or an object literal (the scanner follows `function` and
//! `class` keywords to their bodies), so that a `/` after any other `}`
//! forks. Legitimate scripts are rejected only by genuinely extreme
//! nesting (about 250 open brackets), or by a line with more than 2^23 code
//! units between a `/` that may divide or begin a literal and the next one,
//! since Boa's lexer may read that far as a literal (none of 114 scripts of
//! more than a megabyte, 14 with a line as long, has more than 2^16 there).
//!
//! # Not covered
//!
//! The bound is on stack depth, not on time. Within it, some sources take
//! Boa super-linear time: many names declared in one scope (40,000 take
//! seconds) and multi-megabyte sources. The time regular expression literals
//! take is bounded only one literal at a time, and only where it is out of
//! proportion to the literal's length (see [`MAX_REGEX_WORK`]): each literal
//! may take 0.1 to 0.2 s as it is lexed, over and above time linear in its
//! length (0.02 s per megabyte of plain characters, up to 8 s of
//! case-insensitive classes such as `[\S]`, so about a minute for the
//! longest), and as much again as it is compiled, every time it is
//! evaluated. It may take up to about 100 bytes of memory per
//! character as it is lexed and 200 as it is compiled, for at most
//! [`MAX_REGEX_LENGTH`] characters (our patched Boa compiles at most 2^20).
//! A source may hold many such literals. That is left to the watchdog for
//! hung scripts, which cannot interrupt Boa within one literal. The time a
//! regular expression takes to match is not bounded here at all.
//!
//! Regular expressions built from strings at run time (`new RegExp(s)`,
//! `s.match(p)`, `s.search(p)`, …) are not source text, so they are not
//! scanned. regress bounds the nesting of their groups, and our patched Boa
//! their length and alternations (vendor/README.md,
//! [`runtime_alternations`]). The time they take is not bounded; our patched
//! regress bounds the memory to match them. Nor is JSON text scanned here,
//! though Boa parses it as a script: Boa bounds its nesting
//! ([`json_nesting`]).

use std::hash::{BuildHasher, RandomState};

/// Points of an open bracket.
const BRACKET: u32 = 40;
/// Points of a prefix, right-associative or statement-nesting operator, and
/// of `||`.
const HEAVY: u32 = 4;
/// Points of a left-associative operator, member access, call or comma.
const LIGHT: u32 = 3;
/// Points of a left-associative operator or comma in a statement at the top
/// level, which Boa does not copy (outside a `var` declaration).
const TOP_LIGHT: u32 = 1;
/// The points a source may reach with [`REFERENCE_STACK`]: 6–11 MiB of
/// Boa's stack in a release build, depending on the construct (see the
/// module documentation).
const BUDGET: u32 = 10_000;
/// The native stack the bounds on recursion are measured on.
const REFERENCE_STACK: usize = 16 << 20;
/// The stack to keep for one alternative of a pattern that regress compiles:
/// 3.5 times the 291 bytes measured in a dev build (with the `i`, `v` and no
/// flags, in groups and with a group in each; 96 in a lookbehind).
const ALTERNATIVE_STACK: usize = 1 << 10;
/// The stack to keep for one level of nesting in a JSON text, which Boa
/// parses as a script: 2.2 times the 30 KiB measured in a dev build (for
/// arrays, objects and both, with and without a reviver).
const JSON_LEVEL_STACK: usize = 64 << 10;
/// The longest body of a regular expression literal, in code units. It
/// bounds the memory that Boa's lexer takes to validate one. Our patched Boa
/// compiles only patterns of up to 2^20 units; the limit here is higher
/// because what looks like a literal may be the text between two divisions
/// (`f(t/2, "…".length/2)`), and bundles hold strings of megabytes.
const MAX_REGEX_LENGTH: usize = 1 << 23;
/// The most groups a regular expression literal may nest. regress, which
/// validates the literals for Boa, rejects deeper nesting (its limit of 256
/// disjunctions counts the outermost one), but only after a pass over the
/// literal that copies the rest of it at every `(`.
const MAX_REGEX_NESTING: u32 = 255;
/// The most `|`s a regular expression literal may hold. regress (0.12)
/// builds a disjunction of n alternatives as a chain of nodes n deep, which
/// it walks by recursing: when Boa's lexer has it validate the literal (and
/// drops what it built), and again when evaluating the literal compiles it.
/// Measured on a 16 MiB stack, a literal of about 262,000 `|`s overflows as
/// it is lexed, and one of about 105,000 alternatives (58,000 in a dev
/// build) as it is compiled; nesting the alternation in groups or a
/// lookbehind, or adding a named back reference to as many groups (which
/// regress also turns into a chain), overflows no sooner. The longest
/// alternation in a corpus of 4,673 real-world scripts has 2,195 (a syntax
/// highlighter's keywords).
///
/// The bound is for the stack, not for time: evaluating a literal of 10,000
/// alternatives compiles it in about 0.09 s. That time is linear in the
/// size of the source, so a source of many such literals is a matter for
/// the watchdog for hung scripts, not for a lower bound here.
const MAX_REGEX_ALTERNATIONS: u32 = 10_000;
/// The most groups a regular expression literal may hold. regress takes
/// time over them, not stack (see also [`MAX_REGEX_WORK`]). Measured in a
/// release build, 5,000 groups take 0.01 s, 40,000 1.2 s. The literals of
/// the corpus hold up to 79 groups (emoji-regex 10.6: 181).
const MAX_REGEX_GROUPS: u32 = 5_000;
/// The most named groups a regular expression literal may hold. regress
/// compares the positions of every two groups of one name (duplicate names
/// may stand in different alternatives), and compiling the literal does so
/// again: 1,000 such groups nested 250 deep take 0.05 s each time, 5,000
/// 1.3 s. The literals of the corpus hold up to 7 named groups.
const MAX_REGEX_NAMED_GROUPS: u32 = 1_000;
/// The most a regular expression literal's named back references (`\k<…>`)
/// times its named groups may come to. regress builds each reference to a
/// name that n groups share as a chain of n nodes: 40,000 references to
/// 1,000 groups (208 KB) take 3.6 GB as the literal is lexed. The literals
/// of the corpus hold up to 2 references and 7 named groups.
const MAX_REGEX_NAMED_REFERENCES: u64 = 100_000;
/// The most work regress may take beyond reading a regular expression
/// literal once, as it validates the literal for Boa's lexer, in units of
/// about 0.1 ns in a release build: the worst literals accepted take 0.1 to
/// 0.2 s. (Compiling an evaluated literal repeats all but the copies.) The
/// weights below are measured. regress (0.12) takes time quadratic in the literal's
/// length over each of these:
///
/// - It reads a vector's iterator, whose clones copy the rest of the
///   literal: at every `(` (it tries each kind of group in turn), at every
///   `{` (a quantifier or not) and at some escapes. (400,000 `{`s take
///   16 s.)
/// - An unclosed `\u{` makes it read the rest of the literal in vain.
/// - It keeps a class as a sorted vector, into which it inserts.
/// - It records the alternatives around every named group, also of groups
///   after an unbalanced `)`, where it fails only later, and compares them
///   for every two groups of one name.
/// - It intersects and subtracts the sets of `v` classes (§22.2.1
///   ClassSetExpression) interval by interval.
///
/// In a corpus of 30,000 real-world scripts, literals take up to 0.11
/// billion units, and the text after a division that is checked as one up
/// to 0.02 billion.
const MAX_REGEX_WORK: u128 = 1_000_000_000;
/// The copies regress makes of the rest of a literal at a `(` in its first
/// pass over the literal, which reads the names of all its groups …
const COPIES_GROUP_FIRST_PASS: u128 = 1;
/// … and in its second, which builds the literal (it tries each kind of
/// group in turn). Each pass makes one more at a `(?<`, a named group
/// (whose name it reads) or a lookbehind.
const COPIES_GROUP: u128 = 7;
/// … at a `{`: two, which it restores (a restored copy takes about twice as
/// long, since the copy is the one kept).
const COPIES_BRACE: u128 = 4;
/// … at `\x`, `\c`, `\k` and `\1`–`\9`: one, which it may restore.
const COPIES_ESCAPE: u128 = 2;
/// … at `\u`: up to three (a surrogate pair), twice in a group's name.
const COPIES_UNICODE_ESCAPE: u128 = 4;
/// Work per code unit read from a `\u{` to the next `}`.
const WORK_ESCAPE_UNIT: u128 = 32;
/// Work per character already in a class as another one is inserted (only
/// those outside ASCII can be many).
const WORK_CLASS_INSERT: u128 = 3;
/// Work per group around a named group, as its alternatives are recorded …
const WORK_GROUP_PATH: u128 = 200;
/// … and as they are compared with those of one earlier named group.
const WORK_GROUP_COMPARE: u128 = 6;
/// Work of a property escape (`\p{…}`), which copies a table and may fold
/// its case or subtract it from another (0.3 ms each).
const WORK_PROPERTY: u128 = 4_000_000;
/// Work per two code units of a literal with the `v` flag, where a property
/// escape counts as [`SET_PROPERTY_UNITS`] units.
const WORK_SET_PAIR: u128 = 2;
/// See [`WORK_SET_PAIR`].
const SET_PROPERTY_UNITS: u128 = 300;
/// The most readings of a source scanned at once.
const MAX_TRACKS: usize = 16;
/// How far undecided `/`s may make the scan read ahead in all: this many
/// times the source's length, plus [`LOOKAHEAD_SLACK`] code units.
const LOOKAHEAD_FACTOR: usize = MAX_TRACKS;
/// See [`LOOKAHEAD_FACTOR`].
const LOOKAHEAD_SLACK: usize = 1 << 16;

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

/// The bounds on recursion for a given native stack.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bounds {
    /// The points a source may reach.
    points: u32,
    /// The `|`s a regular expression literal may hold.
    alternations: u32,
}

impl Bounds {
    /// The bounds for source that is parsed with `stack` bytes of native
    /// stack left: the measured ones, or less in proportion. More stack
    /// does not raise them, as the bounds are far above what real scripts
    /// need.
    pub(crate) fn for_stack(stack: usize) -> Self {
        let share = |bound: u32| {
            let scaled = u128::from(bound) * stack as u128 / REFERENCE_STACK as u128;
            u32::try_from(scaled).map_or(bound, |scaled| scaled.min(bound))
        };
        Self {
            points: share(BUDGET),
            alternations: share(MAX_REGEX_ALTERNATIONS),
        }
    }
}

impl Default for Bounds {
    fn default() -> Self {
        Self::for_stack(crate::Limits::default().native_stack)
    }
}

/// The most `|`s a pattern compiled at run time (`new RegExp(s)`) may hold
/// with `stack` bytes of native stack left ([`ALTERNATIVE_STACK`]).
pub(crate) fn runtime_alternations(stack: usize) -> usize {
    stack / ALTERNATIVE_STACK
}

/// The most levels the arrays and objects of a JSON text may nest with
/// `stack` bytes of native stack left ([`JSON_LEVEL_STACK`]). On a tab's
/// thread `serde_json`, which Boa validates the text with, refuses less (more
/// than 127 levels).
pub(crate) fn json_nesting(stack: usize) -> usize {
    stack / JSON_LEVEL_STACK
}

/// Check that `src` stays within `bounds`.
pub(crate) fn check(src: &[u16], bounds: Bounds) -> Result<(), TooDeep> {
    let keys = RandomState::new();
    let mut first = Track::new(src, &keys, bounds);
    // §12.5 Hashbang comment.
    if first.starts_with("#!") {
        first.skip_line();
    }
    let mut tracks = vec![first];
    let mut lookahead = src
        .len()
        .saturating_mul(LOOKAHEAD_FACTOR)
        .saturating_add(LOOKAHEAD_SLACK);
    // Advance the track furthest behind, so that tracks meet at equal
    // offsets.
    while let Some(index) = (0..tracks.len()).min_by_key(|&i| tracks[i].pos) {
        let step = tracks[index].step(&mut lookahead)?;
        let track = tracks.swap_remove(index);
        match step {
            Step::Token => keep(&mut tracks, track)?,
            Step::Fork(other) => {
                keep(&mut tracks, track)?;
                keep(&mut tracks, other)?;
            }
            // The last reading scans on (see the module documentation).
            Step::Error if tracks.is_empty() => keep(&mut tracks, track)?,
            // Boa may have peeked at the next token.
            Step::Error => track.check_peeked_after(track.pos, &mut lookahead)?,
            Step::End => {}
        }
    }
    Ok(())
}

/// Add `track` to the live tracks, merging it into one in the same state.
fn keep<'a>(tracks: &mut Vec<Track<'a>>, track: Track<'a>) -> Result<(), TooDeep> {
    if let Some(same) = tracks.iter_mut().find(|other| other.same_state(&track)) {
        same.absorb(&track);
        return Ok(());
    }
    if tracks.len() >= MAX_TRACKS {
        return Err(TooDeep { offset: track.pos });
    }
    tracks.push(track);
    Ok(())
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

/// An ASCII hexadecimal digit.
fn is_hex_digit(c: u16) -> bool {
    is_digit(c) || (0x41..=0x46).contains(&c) || (0x61..=0x66).contains(&c)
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

/// The flags (the ASCII letters after a regular expression literal) Boa's
/// lexer accepts: at most eight, each of `dgimsuvy` once, not both `u` and
/// `v`. Other flags fail the literal before regress validates it. (More
/// than eight letters repeat one.)
fn valid_regex_flags(flags: &[u16]) -> bool {
    const FLAGS: &[u8; 8] = b"dgimsuvy";
    const UNICODE: u8 = 1 << 5 | 1 << 6;
    let mut seen = 0u8;
    for &c in flags {
        let Some(flag) = FLAGS.iter().position(|&f| ascii(f) == c) else {
            return false;
        };
        let bit = 1 << flag;
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    seen & UNICODE != UNICODE
}

/// Work that grows with the distance from where it started to where it ends:
/// a sum of weights times distances, known once the end is.
#[derive(Clone, Copy, Default)]
struct OpenWork {
    weight: u128,
    weighted_offsets: u128,
}

impl OpenWork {
    fn start(&mut self, weight: u128, offset: usize) {
        self.weight += weight;
        self.weighted_offsets += weight * offset as u128;
    }

    /// The work if all of it ends at `offset` (at or after every start).
    fn end(&self, offset: usize) -> u128 {
        (self.weight * offset as u128).saturating_sub(self.weighted_offsets)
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
    /// A name, literal, `)`, `]`, postfix `++`/`--`, or the `}` of an
    /// object literal or a function or class expression: an expression
    /// ended.
    Value,
    /// The `}` of a statement (a block, a declaration's or method's body)
    /// or of an arrow function's body.
    CloseStatement,
    /// A `}` that may close a statement or an expression.
    CloseUnknown,
    /// `)` closing the head of `if`/`while`/`for`/`with`/`switch`/`catch`.
    CloseControl,
    /// `;`, a block's `{`, or a label/case `:`: a statement starts.
    Statement,
    /// A statement or an expression starts (after a `{` or `:` that may
    /// belong to a block or to an object literal).
    Either,
    /// `=>`.
    Arrow,
    /// Any other punctuator: an expression continues.
    Operator,
    /// `return`, `typeof`, `in`, `extends`, … : an expression follows.
    ExpressionKeyword,
    /// `else`, `do`, `function`, `class`, `try`, …
    OtherKeyword,
    /// `var` or `const`: a binding pattern may follow.
    Binding,
    /// `yield`, `await`, `of`: a keyword or a name, depending on context.
    Ambiguous,
}

/// The kind of a bracket level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    /// The source's top level (statements).
    Top,
    /// `(`; `control` for the head of a control statement, `do_while` for
    /// the condition of a `do … while` (which ends the statement).
    Paren {
        control: bool,
        do_while: bool,
    },
    Bracket,
    /// A `{` holding statements: a block, a body, a class body.
    Block,
    /// An object literal or object binding pattern.
    Object,
    /// A `{` that may be a block or an object literal.
    Brace,
    /// `${` in a template literal.
    Substitution,
}

/// What the `}` of a brace level ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Close {
    /// A statement (a block, a declaration, a method body): a `/` after it
    /// starts a regular expression.
    Statement,
    /// An arrow function's body: a `/` after it starts a regular expression
    /// (after a line break) or is a SyntaxError, but the enclosing
    /// statement goes on.
    Body,
    /// An expression (an object literal, a function or class expression).
    Value,
    /// Unknown.
    Unknown,
}

/// Everything about a level but its points (see [`Level::shape`]).
type Shape = (
    Kind,
    bool,
    Close,
    bool,
    bool,
    bool,
    u32,
    u32,
    bool,
    Option<Close>,
    Option<Close>,
    u32,
);

/// One bracket level.
#[derive(Clone, Copy, Debug)]
struct Level {
    kind: Kind,
    /// Commas separate siblings (array literal, arguments, object literal).
    list: bool,
    /// What the closing `}` ends (brace levels).
    close: Close,
    /// The commas that follow separate the declarators of a `var`, `let`
    /// or `const` declaration (§14.3.1, §14.3.2), which Boa keeps in a
    /// flat list: siblings, like [`Level::list`], until a statement may
    /// start.
    declarators: bool,
    /// A `var` declaration may be in progress, whose initializers Boa
    /// copies (as it collects VarScopedDeclarations, §8.2.7): until the
    /// statement certainly ends.
    copied: bool,
    /// Boa certainly parses what is inside as expressions: the arguments,
    /// index, parentheses, array literal, template substitution or object
    /// literal of an operand (see [`Context::expression`]).
    expression: bool,
    /// It may be a class body (where names are keys).
    class: bool,
    /// A keyed hash of the shapes of the levels outside this one (which
    /// cannot change while this one is open), so that comparing two tracks
    /// rarely walks their stacks (see [`Track::same_state`]).
    outer_shape: u64,
    /// Points of the levels outside this one.
    outer: u32,
    /// Points of the operators of the current element.
    ops: u32,
    /// The most points of an earlier element of a comma expression.
    ops_max: u32,
    /// Points of the commas of a comma expression.
    seq: u32,
    /// Points of the statements the current statement is nested in.
    stmt: u32,
    /// A statement ended; the next token decides whether it continues.
    stmt_end: bool,
    /// `do` statements of the statement chain awaiting their `while`.
    dos: u32,
    /// Unmatched `?`s.
    ternary: u32,
    /// A `case`/`default` awaits its `:`.
    case_pending: bool,
    /// A `function` keyword awaits its body: what that body's `}` ends.
    function_body: Option<Close>,
    /// A `class` keyword awaits its body: what that body's `}` ends.
    class_body: Option<Close>,
    /// Class expressions in that class's heritage, awaiting their bodies.
    inner_classes: u32,
}

impl Level {
    fn new(kind: Kind, list: bool, close: Close, outer: u32, outer_shape: u64) -> Self {
        Self {
            kind,
            list,
            close,
            declarators: false,
            copied: false,
            expression: false,
            class: false,
            outer_shape,
            outer,
            ops: 0,
            ops_max: 0,
            seq: 0,
            stmt: 0,
            stmt_end: false,
            dos: 0,
            ternary: 0,
            case_pending: false,
            function_body: None,
            class_body: None,
            inner_classes: 0,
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
        own.saturating_add(self.stmt).saturating_add(chain)
    }

    /// The expression chain ends (the statement chain is decided by the
    /// next token).
    fn reset(&mut self) {
        self.ops = 0;
        self.ops_max = 0;
        self.seq = 0;
        self.ternary = 0;
        self.case_pending = false;
        self.declarators = false;
        self.copied = false;
        self.function_body = None;
        self.class_body = None;
        self.inner_classes = 0;
    }

    /// Everything but the points (and the summary of the outer levels, and
    /// [`Level::expression`] and [`Level::class`], on which merging tracks
    /// need not agree).
    fn shape(&self) -> Shape {
        (
            self.kind,
            self.list,
            self.close,
            self.declarators,
            self.copied,
            self.stmt_end,
            self.dos,
            self.ternary,
            self.case_pending,
            self.function_body,
            self.class_body,
            self.inner_classes,
        )
    }

    /// Everything but the points is the same.
    fn same_shape(&self, other: &Self) -> bool {
        self.shape() == other.shape()
    }

    /// Take the larger points of `other`, a level of the same shape.
    fn absorb(&mut self, other: &Self) {
        self.outer = self.outer.max(other.outer);
        self.ops = self.ops.max(other.ops);
        self.ops_max = self.ops_max.max(other.ops_max);
        self.seq = self.seq.max(other.seq);
        self.stmt = self.stmt.max(other.stmt);
        self.expression &= other.expression;
        self.class |= other.class;
    }
}

/// What the scan knows about the previous token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Context {
    prev: Prev,
    /// It was `.` or `?.`: a name is a property name, `(` calls and `[`
    /// indexes.
    dot: bool,
    /// It was a control keyword (or `for await`).
    control: bool,
    /// It was the `while` of a `do` statement.
    do_while: bool,
    /// It was `return` or `throw` (whose operand may not follow a line
    /// break).
    restricted: bool,
    /// A line terminator since it.
    newline: bool,
    /// It was a `)` closing a parenthesis other than a control head.
    close_paren: bool,
    /// It was the `:` of a label.
    label: bool,
    /// It was the name `let` (a binding pattern may follow).
    after_let: bool,
    /// It was the name `let` where a declaration may start (see
    /// [`Track::starts_statement_list_item`]).
    let_item: bool,
    /// It was the name `async`: what the body of a `function` right after
    /// it would end.
    after_async: Option<Close>,
    /// It was a name (not a property name after a `.`) other than
    /// [`PEEKED_NAMES`].
    name: bool,
    /// Boa certainly parses it as part of an expression. After a value (an
    /// operand), its lexer then reads a `/` as a division, never as a
    /// regular expression; after an operator, an operand follows. Keys,
    /// binding patterns, parameters and the names in declarations are no
    /// operands, nor is whatever the scanner cannot tell from them.
    expression: bool,
}

impl Context {
    fn after(prev: Prev) -> Self {
        Self {
            prev,
            dot: false,
            control: false,
            do_while: false,
            restricted: false,
            newline: false,
            close_paren: false,
            label: false,
            after_let: false,
            let_item: false,
            after_async: None,
            name: false,
            expression: false,
        }
    }

    /// The same state, but for [`Context::expression`], on which merging
    /// tracks need not agree.
    fn same_state(&self, other: &Self) -> bool {
        let expression = self.expression;
        *self
            == Self {
                expression,
                ..*other
            }
    }
}

/// The outcome of scanning one token.
enum Step<'a> {
    Token,
    /// The token was an undecided `/`: this track divided, the other one
    /// read a regular expression.
    Fork(Track<'a>),
    /// The token is a SyntaxError.
    Error,
    /// The source (or an unterminated comment) ended.
    End,
}

/// One reading of the source.
#[derive(Clone, Debug)]
struct Track<'a> {
    src: &'a [u16],
    /// The keys of [`Level::outer_shape`], shared by all tracks of a scan
    /// (and random, so that a source cannot pick stacks that collide).
    keys: &'a RandomState,
    bounds: Bounds,
    pos: usize,
    /// Never empty: the bottom level is [`Kind::Top`].
    levels: Vec<Level>,
    context: Context,
}

/// Keywords after which an expression (or a `(` head) follows.
const CONTROL_KEYWORDS: &[&str] = &["if", "while", "for", "with", "switch", "catch"];
/// Prefix keyword operators.
const PREFIX_KEYWORDS: &[&str] = &["typeof", "void", "delete", "new"];
/// Keywords followed by an expression that do not nest by themselves.
const EXPRESSION_KEYWORDS: &[&str] = &["return", "throw", "case", "default", "in", "instanceof"];
/// Keywords that are neither values nor followed by an expression.
const OTHER_KEYWORDS: &[&str] = &["try", "finally", "break", "continue", "debugger", "export"];
/// Names that are no plain operands: Boa peeks at the tokens after them, or
/// a declaration may follow.
const PEEKED_NAMES: &[&str] = &["async", "import", "let", "super", "using"];
/// Names that continue an expression or statement after a line break or
/// `}`, so they never mark a statement boundary. (So does the `while` of a
/// `do`; see [`Track::do_while`].)
const CONTINUATIONS: &[&str] = &[
    "in",
    "instanceof",
    "of",
    "else",
    "catch",
    "finally",
    "extends",
];
/// Names that continue a statement after its `;` or `}`. (So does the
/// `while` of a `do`.)
const STATEMENT_CONTINUATIONS: &[&str] = &["else", "catch", "finally"];
/// The words Boa lexes as keywords (boa_ast's `Keyword`) or as literals.
/// Where a declaration may start, `let` followed by any other name, even on
/// the next line, starts a lexical declaration (§14.3.1; Boa's
/// `allowed_token_after_let`, which accepts `await`, `async`, `let`, `of`
/// and `yield` too: the scanner does not count on those).
const KEYWORDS: &[&str] = &[
    "await",
    "async",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "null",
    "of",
    "return",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "using",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

impl<'a> Track<'a> {
    fn new(src: &'a [u16], keys: &'a RandomState, bounds: Bounds) -> Self {
        Self {
            src,
            keys,
            bounds,
            pos: 0,
            levels: vec![Level::new(Kind::Top, false, Close::Statement, 0, 0)],
            context: Context {
                newline: true,
                ..Context::after(Prev::Start)
            },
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

    /// The name `word` (not a prefix of a longer name) is next.
    fn at_word(&self, word: &str) -> bool {
        self.starts_with(word)
            && !self
                .peek(word.len())
                .is_some_and(|c| is_identifier_part(c) || c == ascii(b'\\'))
    }

    fn skip_while(&mut self, f: impl Fn(u16) -> bool) {
        while self.peek(0).is_some_and(&f) {
            self.pos += 1;
        }
    }

    /// The same offset and state: the two readings go on alike. Readings
    /// that stay apart usually differ in their innermost level or in the
    /// summary of the levels outside it, which settles the comparison
    /// without walking the stacks; tracks in the same state are compared
    /// in full (innermost level first) before they merge.
    fn same_state(&self, other: &Self) -> bool {
        self.pos == other.pos
            && self.context.same_state(&other.context)
            && self.levels.len() == other.levels.len()
            && match (self.levels.last(), other.levels.last()) {
                (Some(a), Some(b)) => a.outer_shape == b.outer_shape && a.same_shape(b),
                _ => true,
            }
            && self
                .levels
                .iter()
                .rev()
                .zip(other.levels.iter().rev())
                .all(|(a, b)| a.same_shape(b))
    }

    /// Take the larger points of `other`, a track in the same state.
    fn absorb(&mut self, other: &Self) {
        for (level, theirs) in self.levels.iter_mut().zip(&other.levels) {
            level.absorb(theirs);
        }
        self.context.expression &= other.context.expression;
    }

    fn top(&mut self) -> &mut Level {
        if self.levels.is_empty() {
            self.levels
                .push(Level::new(Kind::Top, false, Close::Statement, 0, 0));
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
        if self.total() > self.bounds.points {
            Err(TooDeep { offset: self.pos })
        } else {
            Ok(())
        }
    }

    /// Points of a left-associative operator or comma at the innermost
    /// level: [`TOP_LIGHT`] in a top-level statement Boa does not copy,
    /// [`LIGHT`] anywhere else.
    fn binary_points(&self) -> u32 {
        match self.levels.last() {
            Some(level) if level.kind == Kind::Top && !level.copied => TOP_LIGHT,
            _ => LIGHT,
        }
    }

    /// Charge `points` to the innermost level's expression chain.
    fn charge(&mut self, points: u32) -> Result<(), TooDeep> {
        let level = self.top();
        level.ops = level.ops.saturating_add(points);
        self.within_budget()
    }

    /// Charge `points` to the innermost level's statement chain.
    fn charge_statement(&mut self, points: u32) -> Result<(), TooDeep> {
        let level = self.top();
        level.stmt = level.stmt.saturating_add(points);
        self.within_budget()
    }

    fn push(&mut self, kind: Kind, list: bool, close: Close) -> Result<(), TooDeep> {
        let outer = self.total();
        let outer_shape = self.levels.last().map_or(0, |level| {
            self.keys.hash_one((level.outer_shape, level.shape()))
        });
        self.levels
            .push(Level::new(kind, list, close, outer, outer_shape));
        self.within_budget()
    }

    /// Record the token just scanned.
    fn token(&mut self, prev: Prev) {
        self.context = Context::after(prev);
    }

    /// Record the token just scanned, which is certainly part of an
    /// expression if `expression` is set (see [`Context::expression`]).
    fn expression_token(&mut self, prev: Prev, expression: bool) {
        self.token(prev);
        self.context.expression = expression;
    }

    /// The next token certainly starts an operand.
    fn operand_follows(&self) -> bool {
        self.context.expression && self.context.prev != Prev::Value
    }

    /// The word here, one that an expression follows, is certainly that
    /// keyword, not a key (`class A { return(a) {} }`): where an operand
    /// starts, or where no key can stand. (`infix`: after an operand, too.)
    fn expression_keyword(&self, infix: bool) -> bool {
        let keys = self.levels.last().is_none_or(|level| match level.kind {
            Kind::Block => level.class,
            Kind::Object | Kind::Brace => true,
            Kind::Top | Kind::Paren { .. } | Kind::Bracket | Kind::Substitution => false,
        });
        !keys
            || self.operand_follows()
            || infix && self.context.prev == Prev::Value && self.context.expression
    }

    /// Before a name, number or string: a statement boundary if the
    /// previous token ended a statement-able expression on an earlier line,
    /// or closed a statement's (or an unknown) brace.
    fn statement_boundary(&mut self) {
        if self.after_statement() {
            let level = self.top();
            level.reset();
            level.stmt = 0;
            level.stmt_end = false;
            level.dos = 0;
        }
    }

    /// The previous token ended a statement-able expression on an earlier
    /// line, or closed a statement's (or an unknown) brace.
    fn after_statement(&self) -> bool {
        match self.context.prev {
            Prev::Value => self.context.newline,
            Prev::CloseStatement | Prev::CloseUnknown => true,
            _ => false,
        }
    }

    /// A statement may start at the next token: [`Track::after_statement`],
    /// or after `yield`, `await` or `of` (keywords or names) and a line
    /// break.
    fn may_start_statement(&self) -> bool {
        self.after_statement() || self.context.prev == Prev::Ambiguous && self.context.newline
    }

    /// A StatementListItem (§14) starts at the next token, where Boa may
    /// read a declaration: at the top level or in a block or body, at the
    /// start, after a `;`, a block's `{`, a `case` clause's `:` or a
    /// statement's `}`, or after an expression and a line break (automatic
    /// semicolon insertion). Not after a label (whose item is a statement),
    /// a control statement's head, `else` or `do`, nor inside an expression.
    /// (After a `}` the scanner cannot classify, or that of an arrow
    /// function's body, the next statement starts or, on the same line,
    /// the parse fails. In a class body, a declaration's comma is a
    /// SyntaxError.)
    fn starts_statement_list_item(&self) -> bool {
        let statements = self
            .levels
            .last()
            .is_some_and(|level| matches!(level.kind, Kind::Top | Kind::Block));
        statements
            && match self.context.prev {
                Prev::Start | Prev::CloseStatement | Prev::CloseUnknown => true,
                Prev::Statement => !self.context.label,
                Prev::Value => self.context.newline,
                _ => false,
            }
    }

    /// The innermost level is the head of a control statement (where a
    /// declaration may stand only in a `for`).
    fn in_control_head(&self) -> bool {
        self.levels
            .last()
            .is_some_and(|level| matches!(level.kind, Kind::Paren { control: true, .. }))
    }

    /// The next token is the `while` of a `do` statement whose body just
    /// ended (with a `;` or `}`, or by automatic semicolon insertion). The
    /// body is one statement, so the first statement that ends on the
    /// `do`'s level, and is not continued by `else`, `catch` or `finally`,
    /// is the body; any other `while` starts a loop.
    fn do_while(&self) -> bool {
        self.levels
            .last()
            .is_some_and(|level| level.dos > 0 && (level.stmt_end || self.after_statement()))
            && self.at_word("while")
    }

    /// After a statement's `;` or `}`: unless the next token continues the
    /// statement, its statement chain ends.
    fn continue_statement(&mut self, do_while: bool) {
        if !self.levels.last().is_some_and(|level| level.stmt_end) {
            return;
        }
        let continues = do_while || STATEMENT_CONTINUATIONS.iter().any(|w| self.at_word(w));
        let level = self.top();
        level.stmt_end = false;
        if !continues {
            level.stmt = 0;
            level.dos = 0;
        }
    }

    /// What the body of a `function` or `class` keyword here ends: a
    /// declaration where a statement starts, an expression where an
    /// expression does.
    fn body_position(&self) -> Close {
        let context = self.context;
        if let Some(close) = context.after_async
            && !context.newline
        {
            return close;
        }
        match context.prev {
            Prev::Start
            | Prev::Statement
            | Prev::CloseStatement
            | Prev::CloseUnknown
            | Prev::CloseControl
            | Prev::OtherKeyword => Close::Statement,
            // Automatic semicolon insertion.
            Prev::Value if context.newline => Close::Statement,
            Prev::ExpressionKeyword if context.restricted && context.newline => Close::Statement,
            Prev::Operator | Prev::ExpressionKeyword | Prev::Arrow => Close::Value,
            Prev::Value | Prev::Binding | Prev::Ambiguous | Prev::Either => Close::Unknown,
        }
    }

    /// Scan one token (and the white space and comments before it).
    /// `lookahead` is what is left of the code units that undecided `/`s
    /// may read ahead.
    fn step(&mut self, lookahead: &mut usize) -> Result<Step<'a>, TooDeep> {
        if !self.skip_space() {
            return Ok(Step::End);
        }
        let do_while = self.do_while();
        self.continue_statement(do_while);
        let Some(c) = self.peek(0) else {
            return Ok(Step::End);
        };
        if c != ascii(b',') && self.may_start_statement() {
            // Should a statement start here (by automatic semicolon
            // insertion, §12.10), the commas that follow are operators.
            self.top().declarators = false;
        }
        if is_digit(c) || c == ascii(b'.') && self.peek(1).is_some_and(is_digit) {
            self.statement_boundary();
            let operand = self.operand_follows();
            self.number();
            self.context.expression = operand;
            return Ok(Step::Token);
        }
        if c > 0x7F || c == ascii(b'\\') || c == ascii(b'#') || is_identifier_part(c) {
            return self.word(do_while);
        }
        self.punctuation(c, lookahead)
    }

    /// Skip white space, line terminators and comments (§12.2–§12.4 and
    /// Annex B §B.1.1); false at the end of the source or of an
    /// unterminated comment.
    fn skip_space(&mut self) -> bool {
        while let Some(c) = self.peek(0) {
            if is_line_terminator(c) {
                self.pos += 1;
                self.context.newline = true;
            } else if is_whitespace(c) {
                self.pos += 1;
            } else if c == ascii(b'/') && self.at(1, b'/') {
                self.skip_line();
            } else if c == ascii(b'/') && self.at(1, b'*') {
                if !self.skip_block_comment() {
                    return false;
                }
            } else if c == ascii(b'<') && self.starts_with("<!--") {
                // SingleLineHTMLOpenComment.
                self.skip_line();
            } else if c == ascii(b'-') && self.context.newline && self.starts_with("-->") {
                // SingleLineHTMLCloseComment. (Should Boa not take it for
                // one, `--` then `>` is a SyntaxError.)
                self.skip_line();
            } else {
                return true;
            }
        }
        false
    }

    /// ASCII punctuation at `pos`.
    fn punctuation(&mut self, c: u16, lookahead: &mut usize) -> Result<Step<'a>, TooDeep> {
        let ch = u8::try_from(c).unwrap_or(0);
        match ch {
            b'/' => return self.slash(lookahead),
            b'\'' | b'"' => {
                self.statement_boundary();
                let operand = self.operand_follows();
                let terminated = self.string(c);
                self.context.expression = operand;
                return Ok(if terminated { Step::Token } else { Step::Error });
            }
            b'`' => {
                if matches!(
                    self.context.prev,
                    Prev::Value | Prev::CloseUnknown | Prev::Ambiguous
                ) {
                    // A tagged template is a call.
                    self.charge(LIGHT)?;
                }
                self.pos += 1;
                return self.template();
            }
            b')' | b']' | b'}' => return self.close(ch),
            b';' => {
                self.pos += 1;
                let level = self.top();
                level.reset();
                let for_head = matches!(level.kind, Kind::Paren { .. });
                if !for_head {
                    level.stmt_end = true;
                }
                // In the head of a `for`, an expression follows.
                self.token(if for_head {
                    Prev::Operator
                } else {
                    Prev::Statement
                });
            }
            b',' => {
                self.pos += 1;
                let points = self.binary_points();
                let level = self.top();
                if level.list || level.declarators {
                    level.ops = 0;
                } else {
                    level.ops_max = level.ops_max.max(level.ops);
                    level.ops = 0;
                    level.seq = level.seq.saturating_add(points);
                }
                let operand = level.expression && level.kind != Kind::Object;
                self.expression_token(Prev::Operator, operand);
                self.within_budget()?;
            }
            b'(' => {
                let control = self.context.control;
                let do_while = self.context.do_while;
                let call = !control && (self.context.dot || self.context.prev == Prev::Value);
                if call {
                    self.charge(LIGHT)?;
                }
                let expression = if call {
                    self.context.expression
                } else {
                    !control && self.operand_follows()
                };
                self.pos += 1;
                self.expression_token(Prev::Operator, expression);
                self.push(Kind::Paren { control, do_while }, call, Close::Value)?;
                self.top().expression = expression;
            }
            b'[' => {
                let index = self.context.dot
                    || matches!(
                        self.context.prev,
                        Prev::Value | Prev::CloseStatement | Prev::CloseUnknown | Prev::Ambiguous
                    );
                if index {
                    self.charge(LIGHT)?;
                }
                let expression = if index {
                    self.context.expression
                } else {
                    self.operand_follows()
                };
                self.pos += 1;
                self.expression_token(Prev::Operator, expression);
                self.push(Kind::Bracket, !index, Close::Value)?;
                self.top().expression = expression;
            }
            b'{' => self.open_brace()?,
            _ => return self.operator(),
        }
        Ok(Step::Token)
    }

    /// `/` that is not a comment.
    fn slash(&mut self, lookahead: &mut usize) -> Result<Step<'a>, TooDeep> {
        match self.context.prev {
            Prev::Value if !self.context.newline => {
                if !self.context.expression {
                    // Boa divides or fails, but it may have lexed the `/` as
                    // a regular expression while peeking (see the module
                    // documentation), which has regress validate it.
                    let (end, terminated) = self.read_regex_ahead(lookahead)?;
                    if terminated {
                        self.check_peeked_after(end, lookahead)?;
                    }
                }
                self.divide()?;
                Ok(Step::Token)
            }
            Prev::Value | Prev::CloseUnknown | Prev::Ambiguous => {
                let (end, terminated) = self.read_regex_ahead(lookahead)?;
                let regex = terminated.then(|| {
                    let mut regex = self.clone();
                    regex.pos = end;
                    regex.token(Prev::Value);
                    regex
                });
                self.divide()?;
                Ok(regex.map_or(Step::Token, Step::Fork))
            }
            _ => {
                let (end, terminated) = self.scan_regex()?;
                self.pos = end;
                let operand = self.operand_follows();
                self.expression_token(Prev::Value, operand);
                Ok(if terminated { Step::Token } else { Step::Error })
            }
        }
    }

    /// [`Track::scan_regex`] for a `/` the scan does not (only) read as a
    /// regular expression, charging what it reads ahead to `lookahead`:
    /// reading ahead at every `/` of a long line would take quadratic time.
    fn read_regex_ahead(&self, lookahead: &mut usize) -> Result<(usize, bool), TooDeep> {
        let (end, terminated) = self.scan_regex()?;
        *lookahead = lookahead
            .checked_sub(end - self.pos)
            .ok_or(TooDeep { offset: self.pos })?;
        Ok((end, terminated))
    }

    /// The token after one that Boa certainly rejects (a regular expression
    /// literal in the wrong place, which Boa may lex while peeking, or a
    /// closing bracket that does not match), if it is a regular expression
    /// literal: Boa may peek at it before it rejects the first (in object
    /// literals and class bodies, in object binding patterns, where it takes
    /// the commas for optional, and after `export async`), but at no more.
    fn check_peeked_after(&self, end: usize, lookahead: &mut usize) -> Result<(), TooDeep> {
        let mut next = Self {
            src: self.src,
            keys: self.keys,
            bounds: self.bounds,
            pos: end,
            levels: Vec::new(),
            context: Context::after(Prev::Value),
        };
        let found = next.skip_space();
        *lookahead = lookahead
            .checked_sub(next.pos.saturating_sub(end))
            .ok_or(TooDeep { offset: self.pos })?;
        if found && next.at(0, b'/') {
            next.read_regex_ahead(lookahead)?;
        }
        Ok(())
    }

    /// `/` or `/=` as an operator.
    fn divide(&mut self) -> Result<(), TooDeep> {
        // `/=` assigns (right-associative); `/` divides.
        let assign = self.at(1, b'=');
        self.pos += if assign { 2 } else { 1 };
        self.expression_token(Prev::Operator, true);
        let points = if assign { HEAVY } else { self.binary_points() };
        self.charge(points)
    }

    /// `{`: a block, a body, an object literal or binding pattern, or
    /// unknown.
    fn open_brace(&mut self) -> Result<(), TooDeep> {
        let context = self.context;
        let operand = self.operand_follows();
        let level = self.top();
        let class = level.class_body.is_some();
        // The body of a `function` (after its parameters) or a `class`
        // (after its name or heritage) whose keyword is at this level.
        let body = if context.close_paren && level.function_body.is_some() {
            level.function_body.take()
        } else if level.class_body.is_some()
            && matches!(
                context.prev,
                Prev::Value
                    | Prev::OtherKeyword
                    | Prev::CloseStatement
                    | Prev::CloseUnknown
                    | Prev::Ambiguous
            )
        {
            if level.inner_classes > 0 {
                // A class expression in the heritage of the outer one.
                level.inner_classes -= 1;
                Some(Close::Value)
            } else {
                level.class_body.take()
            }
        } else {
            None
        };
        let (kind, close) = match (body, context.prev) {
            (Some(close), _) => (Kind::Block, close),
            (None, Prev::Operator) => (Kind::Object, Close::Value),
            // `return` then a line break: automatic semicolon insertion.
            (None, Prev::ExpressionKeyword) if !(context.restricted && context.newline) => {
                (Kind::Object, Close::Value)
            }
            // A binding pattern, after which only `=` (or the `in` or `of`
            // of a `for` head) may follow: anything else is a SyntaxError
            // right there. So the declaration goes on after its `}`.
            (None, Prev::Binding) => (Kind::Object, Close::Value),
            // `let {` on one line declares (or is a SyntaxError).
            (None, Prev::Value) if context.after_let && !context.newline => {
                level.declarators = true;
                (Kind::Object, Close::Value)
            }
            (None, Prev::Arrow) => (Kind::Block, Close::Body),
            (None, Prev::Ambiguous | Prev::Either) => (Kind::Brace, Close::Unknown),
            // A block, a method body, or a block after automatic semicolon
            // insertion (anything else is a SyntaxError). After `let` and a
            // line break, a binding pattern where a declaration may stand
            // (whose `}` only `=` may follow), a block elsewhere.
            (None, _) => (Kind::Block, Close::Statement),
        };
        self.pos += 1;
        self.token(match kind {
            Kind::Object => Prev::Operator,
            Kind::Block => Prev::Statement,
            _ => Prev::Either,
        });
        self.push(kind, kind == Kind::Object, close)?;
        let level = self.top();
        level.expression = operand && kind == Kind::Object;
        level.class = class;
        Ok(())
    }

    /// `)`, `]` or `}`.
    fn close(&mut self, ch: u8) -> Result<Step<'a>, TooDeep> {
        self.pos += 1;
        // Boa's lexer keeps the goal it had after the last operand inside
        // (but not that after the body of an arrow function). A call's `)`
        // sets it.
        let after_operand = self.context.prev == Prev::Value && self.context.expression;
        let popped = if self.levels.len() > 1 {
            self.levels.pop()
        } else {
            None
        };
        let Some(level) = popped else {
            // Nothing to close.
            self.token(Prev::CloseUnknown);
            return Ok(Step::Error);
        };
        let matched = matches!(
            (ch, level.kind),
            (b')', Kind::Paren { .. })
                | (b']', Kind::Bracket)
                | (
                    b'}',
                    Kind::Block | Kind::Object | Kind::Brace | Kind::Substitution
                )
        );
        if !matched {
            self.token(Prev::CloseUnknown);
            return Ok(Step::Error);
        }
        match level.kind {
            Kind::Substitution => return self.template(),
            // The `do` statement ends here or at a `;` right after (which
            // §12.10.1 inserts if missing).
            Kind::Paren { do_while: true, .. } => self.token(Prev::CloseStatement),
            Kind::Paren { control: true, .. } => self.token(Prev::CloseControl),
            Kind::Paren { control: false, .. } => {
                let operand = level.expression && (level.list || after_operand);
                self.expression_token(Prev::Value, operand);
                self.context.close_paren = true;
            }
            Kind::Bracket => {
                self.expression_token(Prev::Value, level.expression && after_operand);
            }
            _ => match level.close {
                Close::Statement => {
                    self.token(Prev::CloseStatement);
                    self.top().stmt_end = true;
                }
                Close::Body => self.token(Prev::CloseStatement),
                Close::Value => self.token(Prev::Value),
                Close::Unknown => self.token(Prev::CloseUnknown),
            },
        }
        Ok(Step::Token)
    }

    /// An operator punctuator (§12.8).
    fn operator(&mut self) -> Result<Step<'a>, TooDeep> {
        let Some(found) = PUNCTUATORS.iter().find(|p| self.starts_with(p)).copied() else {
            // Not a punctuator (`@`, a control character): Boa's lexer
            // rejects it.
            self.pos += 1;
            self.token(Prev::Operator);
            return Ok(Step::Error);
        };
        // `?.` before a digit is `?` then a number (§12.8).
        let found = if found == "?." && self.peek(2).is_some_and(is_digit) {
            "?"
        } else {
            found
        };
        self.pos += found.len();
        let after_value = self.context.prev == Prev::Value;
        let ambiguous = self.context.prev == Prev::Ambiguous;
        let newline = self.context.newline;
        let operand = after_value && self.context.expression;
        // A spread may hold a binding, and a `*` may precede a method's key.
        let mut expression = match found {
            "..." => false,
            "*" => operand,
            _ => true,
        };
        let mut prev = Prev::Operator;
        let mut statement = false;
        let mut label = false;
        let points = match found {
            "=>" => {
                prev = Prev::Arrow;
                HEAVY
            }
            "." | "?." => {
                let operand = operand || self.context.name;
                self.expression_token(Prev::Operator, operand);
                self.context.dot = true;
                self.charge(LIGHT)?;
                return Ok(Step::Token);
            }
            "++" | "--" if after_value && !newline => {
                prev = Prev::Value;
                expression = operand;
                0
            }
            // Postfix after `yield`, `await` or `of` as a name, prefix
            // after the keyword: what follows is as undecided.
            "++" | "--" if ambiguous && !newline => {
                prev = Prev::Ambiguous;
                HEAVY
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
                } else {
                    expression = level.kind == Kind::Object && level.expression;
                    match level.kind {
                        Kind::Object => 0,
                        Kind::Top | Kind::Block if level.case_pending => {
                            level.case_pending = false;
                            prev = Prev::Statement;
                            0
                        }
                        Kind::Top | Kind::Block => {
                            // A label.
                            statement = true;
                            label = true;
                            prev = Prev::Statement;
                            HEAVY
                        }
                        _ => {
                            // A label or a property name.
                            statement = true;
                            prev = Prev::Either;
                            HEAVY
                        }
                    }
                }
            }
            "+" | "-" if after_value => self.binary_points(),
            "==" | "!=" | "===" | "!==" | "<" | ">" | "<=" | ">=" | "<<" | ">>" | ">>>" | "&"
            | "|" | "^" | "&&" | "??" | "*" | "%" => self.binary_points(),
            // Prefix operators, assignments, `**`, `...`, and `||`, whose
            // right operand Boa parses by recursing (a right-nested chain).
            _ => HEAVY,
        };
        self.expression_token(prev, expression && prev != Prev::Ambiguous);
        self.context.label = label;
        if statement {
            self.charge_statement(points)?;
        } else {
            self.charge(points)?;
        }
        Ok(Step::Token)
    }

    /// A name, keyword or private name; `do_while` if it is the `while` of
    /// a `do` statement.
    fn word(&mut self, do_while: bool) -> Result<Step<'a>, TooDeep> {
        let start = self.pos;
        let mut escaped = false;
        if self.at(0, b'#') {
            self.pos += 1;
        }
        while let Some(c) = self.peek(0) {
            if c == ascii(b'\\') {
                // §12.7.1 identifier escapes: `\uXXXX` or `\u{…}`; any
                // other `\` is a SyntaxError.
                if !self.at(1, b'u') {
                    self.pos += 1;
                    self.token(Prev::Value);
                    return Ok(Step::Error);
                }
                escaped = true;
                self.pos += 2;
                if self.at(0, b'{') {
                    self.pos += 1;
                    self.skip_while(is_hex_digit);
                    if self.at(0, b'}') {
                        self.pos += 1;
                    }
                }
            } else if is_identifier_part(c) {
                self.pos += 1;
            } else {
                break;
            }
        }
        let src = self.src;
        let word = src.get(start..self.pos).unwrap_or(&[]);
        if matches!(word, [c] if *c == ascii(b'#')) {
            // `#` not starting a private name.
            self.token(Prev::Value);
            return Ok(Step::Error);
        }
        if self.context.dot {
            // A property name.
            let operand = self.context.expression;
            self.expression_token(Prev::Value, operand);
            return Ok(Step::Token);
        }
        let is = |keyword: &&str| word.iter().copied().eq(keyword.encode_utf16());
        // Keywords are short, lower-case ASCII and unescaped (an escaped
        // keyword is a name or a SyntaxError).
        let maybe_keyword =
            !escaped && word.len() <= 10 && word.iter().all(|c| (0x61..=0x7A).contains(c));
        if !do_while && (!maybe_keyword || !CONTINUATIONS.iter().any(is)) {
            self.statement_boundary();
        }
        // `let` and a name on one line: a declaration (Boa reads one
        // wherever a declaration may stand) or a SyntaxError, unless the
        // name is an operator. Across a line break, a declaration where one
        // may start, unless the name is a keyword or a private name, which
        // bind nothing (elsewhere `let` is a name, and a semicolon is
        // inserted after it).
        let declares = if self.context.newline {
            self.context.let_item
                && !escaped
                && word.first() != Some(&ascii(b'#'))
                && !(maybe_keyword && KEYWORDS.iter().any(is))
        } else {
            !(maybe_keyword && ["in", "instanceof", "of"].iter().any(is))
        };
        if self.context.after_let && declares {
            self.top().declarators = true;
        }
        let name = !escaped
            && word.first() != Some(&ascii(b'#'))
            && !(maybe_keyword && PEEKED_NAMES.iter().any(is));
        let operand = name && self.operand_follows();
        if !maybe_keyword {
            self.expression_token(Prev::Value, operand);
            self.context.name = name;
            return Ok(Step::Token);
        }
        let control = self.context.control;
        if CONTROL_KEYWORDS.iter().any(is) {
            if do_while {
                let level = self.top();
                level.dos = level.dos.saturating_sub(1);
            }
            self.token(Prev::OtherKeyword);
            self.context.control = true;
            self.context.do_while = do_while;
            self.charge_statement(HEAVY)?;
        } else if control && is(&"await") {
            // `for await (`.
            self.token(Prev::OtherKeyword);
            self.context.control = true;
        } else if is(&"yield") || is(&"await") {
            self.token(Prev::Ambiguous);
            self.charge(HEAVY)?;
        } else if is(&"of") {
            if self.in_control_head() {
                // A `for … of` head's expression follows. (Elsewhere `of`
                // is a name.)
                self.top().declarators = false;
            }
            let points = self.binary_points();
            self.token(Prev::Ambiguous);
            self.charge(points)?;
        } else if PREFIX_KEYWORDS.iter().any(is) {
            let expression = self.expression_keyword(false);
            self.expression_token(Prev::ExpressionKeyword, expression);
            self.charge(HEAVY)?;
        } else if is(&"extends") {
            // `class extends class extends …` nests class expressions.
            self.token(Prev::ExpressionKeyword);
            self.charge(BRACKET)?;
        } else if EXPRESSION_KEYWORDS.iter().any(is) {
            let points = if is(&"in") || is(&"instanceof") {
                self.binary_points()
            } else {
                0
            };
            let control_head = self.in_control_head();
            let expression = self.expression_keyword(is(&"in") || is(&"instanceof"));
            let level = self.top();
            if (is(&"case") || is(&"default")) && matches!(level.kind, Kind::Top | Kind::Block) {
                level.case_pending = true;
            }
            if is(&"in") && control_head {
                // A `for … in` head's expression follows: an initializer
                // there may not hold `in` unparenthesized (§14.7.4). (In
                // any other declaration's initializer, `in` is an
                // operator.)
                level.declarators = false;
            }
            self.expression_token(Prev::ExpressionKeyword, expression);
            self.context.restricted = is(&"return") || is(&"throw");
            self.charge(points)?;
        } else if is(&"function") {
            let close = self.body_position();
            let level = self.top();
            level.function_body = Some(if level.function_body.is_some() {
                Close::Unknown
            } else {
                close
            });
            self.token(Prev::OtherKeyword);
        } else if is(&"class") {
            let close = self.body_position();
            let level = self.top();
            if level.class_body.is_some() {
                level.inner_classes = level.inner_classes.saturating_add(1);
            } else {
                level.class_body = Some(close);
            }
            self.token(Prev::OtherKeyword);
        } else if is(&"var") || is(&"const") {
            let level = self.top();
            level.declarators = true;
            level.copied |= is(&"var");
            self.token(Prev::Binding);
        } else if is(&"else") || is(&"do") {
            if is(&"do") {
                let level = self.top();
                level.dos = level.dos.saturating_add(1);
            }
            self.token(Prev::OtherKeyword);
            self.charge_statement(HEAVY)?;
        } else if OTHER_KEYWORDS.iter().any(is) {
            self.token(Prev::OtherKeyword);
        } else if is(&"let") {
            let item = self.starts_statement_list_item();
            self.token(Prev::Value);
            self.context.after_let = true;
            self.context.let_item = item;
        } else if is(&"async") {
            let close = self.body_position();
            self.token(Prev::Value);
            self.context.after_async = Some(close);
        } else {
            self.expression_token(Prev::Value, operand);
            self.context.name = name;
        }
        Ok(Step::Token)
    }

    /// A numeric literal (§12.9.3).
    fn number(&mut self) {
        let radix = self.at(0, b'0')
            && self
                .peek(1)
                .is_some_and(|c| u8::try_from(c).is_ok_and(|b| b"xXoObB".contains(&b)));
        let decimal = |c: u16| is_digit(c) || c == ascii(b'_');
        if radix {
            self.pos += 2;
        } else {
            self.skip_while(decimal);
            if self.at(0, b'.') {
                self.pos += 1;
                self.skip_while(decimal);
            }
            if self.at(0, b'e') || self.at(0, b'E') {
                self.pos += 1;
                if self.at(0, b'+') || self.at(0, b'-') {
                    self.pos += 1;
                }
            }
        }
        // Digits, the BigInt suffix — and any name right after the number,
        // a SyntaxError (but never a `.`, which may start a member access).
        self.skip_while(|c| c <= 0x7F && is_identifier_part(c));
        self.token(Prev::Value);
    }

    /// Skip to (not past) the next line terminator.
    fn skip_line(&mut self) {
        self.skip_while(|c| !is_line_terminator(c));
    }

    /// Skip a `/* … */` comment; one containing a line terminator counts as
    /// one (§12.4). False if it is unterminated.
    fn skip_block_comment(&mut self) -> bool {
        self.pos += 2;
        while let Some(c) = self.peek(0) {
            if c == ascii(b'*') && self.at(1, b'/') {
                self.pos += 2;
                return true;
            }
            if is_line_terminator(c) {
                self.context.newline = true;
            }
            self.pos += 1;
        }
        false
    }

    /// A string literal (§12.9.4): an unescaped LF or CR ends it (LS and
    /// PS do not); false if it is unterminated.
    fn string(&mut self, quote: u16) -> bool {
        self.pos += 1;
        let mut terminated = false;
        while let Some(c) = self.peek(0) {
            if c == quote {
                self.pos += 1;
                terminated = true;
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
        terminated
    }

    /// A regular expression literal (§12.9.5) starting at `pos`; classes
    /// may contain `/`. Where it ends, and whether it is terminated.
    ///
    /// Boa's lexer has regress validate every terminated literal it reads
    /// whose flags are valid, and evaluating the literal compiles it.
    /// regress rejects groups and classes nested deeper than its limit, but
    /// recurses over alternations however long. So such a literal is
    /// rejected here if its groups nest deeper than [`MAX_REGEX_NESTING`],
    /// or if it holds more than [`MAX_REGEX_ALTERNATIONS`] `|`s,
    /// [`MAX_REGEX_GROUPS`] groups or [`MAX_REGEX_NAMED_GROUPS`] named
    /// groups (at the first offending character), or if it is longer than
    /// [`MAX_REGEX_LENGTH`], or if its named back references would take more
    /// memory than [`MAX_REGEX_NAMED_REFERENCES`] allows or regress more work
    /// than [`MAX_REGEX_WORK`]. (Escaped characters, and those in classes,
    /// are no groups or alternations.)
    fn scan_regex(&self) -> Result<(usize, bool), TooDeep> {
        let at = |i: usize| self.src.get(i).copied();
        let start = self.pos + 1;
        let mut i = start;
        let mut class = false;
        let mut depth: u32 = 0;
        let mut groups: u32 = 0;
        let mut named: u32 = 0;
        let mut references: u32 = 0;
        let mut alternations: u32 = 0;
        let mut properties: u32 = 0;
        // regress's second pass, which builds the literal, reaches here.
        let mut built = true;
        // The groups open in its first pass, which reads on past an
        // unbalanced `)`.
        let mut open_groups: u32 = 0;
        // The characters in the class that may be apart from all others.
        let mut class_size: u32 = 0;
        let mut work: u128 = 0;
        let mut copies = OpenWork::default();
        let mut unclosed_escapes = OpenWork::default();
        let mut too_deep = None;
        let terminated = loop {
            let Some(c) = at(i) else {
                break false;
            };
            if is_line_terminator(c) {
                break false;
            }
            let offset = i;
            i += 1;
            let mut read = c;
            if c == ascii(b'\\') {
                let Some(escaped) = at(i).filter(|&next| !is_line_terminator(next)) else {
                    break false;
                };
                read = escaped;
                i += 1;
                match u8::try_from(escaped).unwrap_or(0) {
                    b'u' => {
                        // Also in a group's name, which both passes read.
                        copies.start(COPIES_UNICODE_ESCAPE, offset);
                        if at(i) == Some(ascii(b'{')) {
                            unclosed_escapes.start(WORK_ESCAPE_UNIT, offset);
                        }
                    }
                    b'k' if built => {
                        copies.start(COPIES_ESCAPE, offset);
                        if !class && at(i) == Some(ascii(b'<')) {
                            references = references.saturating_add(1);
                        }
                    }
                    b'x' | b'c' | b'1'..=b'9' if built => copies.start(COPIES_ESCAPE, offset),
                    b'p' | b'P' => properties = properties.saturating_add(1),
                    _ => {}
                }
                if class && (escaped == ascii(b'u') || escaped > 0x7F) {
                    class_size = class_size.saturating_add(1);
                    work += WORK_CLASS_INSERT * u128::from(class_size);
                }
            } else if c == ascii(b'[') {
                if !class {
                    class_size = 0;
                }
                class = true;
            } else if c == ascii(b']') {
                class = false;
            } else if class {
                if c > 0x7F {
                    class_size = class_size.saturating_add(1);
                    work += WORK_CLASS_INSERT * u128::from(class_size);
                }
            } else if c == ascii(b'/') {
                break true;
            } else if c == ascii(b'(') {
                // `(?<name>` or a lookbehind (`(?<=`, `(?<!`).
                let angle = at(i) == Some(ascii(b'?')) && at(i + 1) == Some(ascii(b'<'));
                let lookbehind =
                    at(i + 2).is_some_and(|next| next == ascii(b'=') || next == ascii(b'!'));
                let mut copied = COPIES_GROUP_FIRST_PASS + u128::from(angle);
                if angle && !lookbehind {
                    // The first pass reads them all.
                    let path = u128::from(open_groups) + 1;
                    work += path * (WORK_GROUP_PATH + WORK_GROUP_COMPARE * u128::from(named));
                    named = named.saturating_add(1);
                }
                open_groups = open_groups.saturating_add(1);
                if built {
                    depth = depth.saturating_add(1);
                    groups = groups.saturating_add(1);
                    copied += COPIES_GROUP + u128::from(angle);
                }
                copies.start(copied, offset);
                if (depth > MAX_REGEX_NESTING
                    || groups > MAX_REGEX_GROUPS
                    || named > MAX_REGEX_NAMED_GROUPS)
                    && too_deep.is_none()
                {
                    too_deep = Some(TooDeep { offset });
                }
            } else if c == ascii(b')') {
                // An unbalanced one ends the second pass.
                built &= depth > 0;
                depth = depth.saturating_sub(1);
                open_groups = open_groups.saturating_sub(1);
            } else if c == ascii(b'|') && built {
                alternations = alternations.saturating_add(1);
                if alternations > self.bounds.alternations && too_deep.is_none() {
                    too_deep = Some(TooDeep { offset });
                }
            } else if c == ascii(b'{') && built {
                copies.start(COPIES_BRACE, offset);
            }
            if read == ascii(b'}') {
                work += unclosed_escapes.end(i);
                unclosed_escapes = OpenWork::default();
            }
        };
        if !terminated {
            return Ok((i.min(self.src.len()), false));
        }
        let end = i - 1;
        let flags_len = self
            .src
            .get(i..)
            .unwrap_or(&[])
            .iter()
            .take_while(|&&c| u8::try_from(c).is_ok_and(|b| b.is_ascii_alphabetic()))
            .count();
        let flags = self.src.get(i..i + flags_len).unwrap_or(&[]);
        let literal_end = i + flags_len;
        // Boa validates only literals with valid flags.
        if !valid_regex_flags(flags) {
            return Ok((literal_end, true));
        }
        work += copies.end(end) + unclosed_escapes.end(end);
        let sets = flags.contains(&ascii(b'v'));
        if sets || flags.contains(&ascii(b'u')) {
            work += WORK_PROPERTY * u128::from(properties);
        }
        if sets {
            let units = (end - start) as u128 + SET_PROPERTY_UNITS * u128::from(properties);
            work += WORK_SET_PAIR * units * units;
        }
        let named_references = u64::from(references) * u64::from(named);
        if end - start > MAX_REGEX_LENGTH
            || work > MAX_REGEX_WORK
            || named_references > MAX_REGEX_NAMED_REFERENCES
        {
            // These depend on all of the literal.
            too_deep = too_deep.or(Some(TooDeep { offset: self.pos }));
        }
        match too_deep {
            Some(too_deep) => Err(too_deep),
            None => Ok((literal_end, true)),
        }
    }

    /// Template text (§12.9.6), from just after a backtick or the `}`
    /// closing a substitution, up to the closing backtick or the next `${`.
    fn template(&mut self) -> Result<Step<'a>, TooDeep> {
        while let Some(c) = self.peek(0) {
            if c == ascii(b'\\') {
                self.pos += 2;
                continue;
            }
            if c == ascii(b'`') {
                self.pos += 1;
                self.token(Prev::Value);
                return Ok(Step::Token);
            }
            if c == ascii(b'$') && self.at(1, b'{') {
                self.pos += 2;
                self.expression_token(Prev::Operator, true);
                self.push(Kind::Substitution, false, Close::Value)?;
                self.top().expression = true;
                return Ok(Step::Token);
            }
            self.pos += 1;
        }
        // Unterminated.
        self.pos = self.src.len();
        self.token(Prev::Value);
        Ok(Step::Error)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// [`check`] as a tab does it.
    fn check_tab(src: &[u16]) -> Result<(), TooDeep> {
        check(src, Bounds::for_stack(REFERENCE_STACK))
    }

    #[test]
    fn bounds_follow_the_stack() {
        let at = |stack| {
            let bounds = Bounds::for_stack(stack);
            (bounds.points, bounds.alternations)
        };
        assert_eq!(at(REFERENCE_STACK), (BUDGET, MAX_REGEX_ALTERNATIONS));
        assert_eq!(at(usize::MAX), (BUDGET, MAX_REGEX_ALTERNATIONS));
        assert_eq!(
            at(REFERENCE_STACK / 8),
            (BUDGET / 8, MAX_REGEX_ALTERNATIONS / 8)
        );
        assert_eq!(at(0), (0, 0));
        // Literals are compiled by the same function as patterns from
        // strings, so its bound must not be the lower one.
        assert!(runtime_alternations(REFERENCE_STACK) > MAX_REGEX_ALTERNATIONS as usize);
        assert_eq!(json_nesting(REFERENCE_STACK), 256);
        assert_eq!(json_nesting(1 << 20), 16);
    }

    fn ok(src: &str) -> bool {
        let units: Vec<u16> = src.encode_utf16().collect();
        check_tab(&units).is_ok()
    }

    fn nested(open: &str, close: &str, n: usize) -> String {
        format!("{}{}", open.repeat(n), close.repeat(n))
    }

    /// Parentheses nested far past the budget, closed.
    fn deep() -> String {
        format!("{}1{}", "(".repeat(3000), ")".repeat(3000))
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
        // Escaped parentheses (a regular expression's own groups are
        // bounded separately: see `bounds_regular_expression_groups`).
        let escaped = "\\(".repeat(5000);
        assert!(ok(&format!("x = /{escaped}/")));
        assert!(ok(&format!("<!-- {parens}\nx")));
        assert!(ok(&format!("if (a) /{escaped}/.test(b)")));
        assert!(ok(&format!("x = /[/]{escaped}/")));
        assert!(ok(&format!("x = /[{parens}]/")));
    }

    #[test]
    fn bounds_regular_expression_groups() {
        // regress rejects groups nested deeper than 255, after a pass
        // that copies the rest of the literal at every `(`.
        assert!(ok(&format!("x = /{}/", nested("(", ")", 255))));
        assert!(!ok(&format!("x = /{}/", nested("(", ")", 256))));
        assert!(!ok(&format!("x = /{}/", nested("(?:", ")", 300))));
        assert!(!ok(&format!("x = /{}/", "(".repeat(5000))));
        assert!(!ok(&format!("if (a) /{}/.test(b)", "(".repeat(5000))));
        // In the reading where `/` starts one, too (Boa divides here).
        assert!(!ok(&format!(
            "var of = 1; x = of /'{}'/ 1",
            nested("(", ")", 300)
        )));
        // Only nesting counts here, not groups one after another (see
        // `bounds_regular_expression_group_counts`), in classes or escaped.
        assert!(ok(&format!("x = /{}/", "()".repeat(5000))));
        assert!(ok(&format!("x = /[{}]/", "(".repeat(5000))));
        assert!(ok(&format!("x = /{}/", "\\(".repeat(5000))));
        // An unterminated reading (whose parentheses here are a string's
        // in Boa's reading) is no regular expression.
        assert!(ok(&format!("x = a\n/ 2 + '{}';", "(".repeat(300))));
    }

    #[test]
    fn bounds_regular_expression_alternations() {
        // regress builds an alternation as a chain as deep as it is long,
        // and walks it by recursing: as Boa lexes the literal (270,000 `|`s
        // overflow unexecuted), and as it compiles it.
        let bars = "|".repeat(270_000);
        assert!(!ok(&format!("/{bars}/")));
        assert!(!ok(&format!("if (0) x = /{bars}/;")));
        assert!(!ok(&format!("x = /a{}/;", "|a".repeat(110_000))));
        // Nesting the alternation in groups, or spreading it over them,
        // does not hide it.
        let (open, close) = ("(?:".repeat(250), ")".repeat(250));
        assert!(!ok(&format!(
            "x = /{open}a{}{close}/;",
            "|a".repeat(270_000)
        )));
        assert!(!ok(&format!("x = /{}/;", "(?:a|a|a|a|a)".repeat(3_000))));
        // A literal may hold 10,000 `|`s.
        let alternatives = vec!["a"; 10_000].join("|");
        assert!(ok(&format!("x = /{alternatives}/;")));
        assert!(ok(&format!("x = /{open}{alternatives}{close}/;")));
        assert!(ok(&format!("x = /{}/;", "|".repeat(10_000))));
        assert!(!ok(&format!("x = /{}/;", "|".repeat(10_001))));
        // Literals do not add up, and neither do `|`s in classes or
        // escaped ones.
        assert!(ok(&format!("x = /{alternatives}/;").repeat(20)));
        assert!(ok(&format!("x = /[{bars}]/;")));
        assert!(ok(&format!("x = /{}/;", "\\|".repeat(20_000))));
        // In the reading where `/` starts one, too (Boa divides here).
        assert!(!ok(&format!("var of = 1; x = of /'{bars}'/ 1")));
        // An unterminated literal is no regular expression.
        assert!(ok(&format!("x = a\n/ 2 + '{bars}';")));
    }

    #[test]
    fn bounds_regular_expression_group_counts() {
        // regress copies the rest of a literal at every `(`: a literal may
        // hold 5,000 groups.
        assert!(ok(&format!("x = /{}/;", "(?:a)".repeat(5_000))));
        assert!(!ok(&format!("x = /{}/;", "()".repeat(5_001))));
        assert!(!ok(&format!("x = /{}/;", "(?:a)".repeat(40_000))));
        assert!(!ok(&format!("x = /a|{}/;", "(?=a)".repeat(40_000))));
        // It compares every two groups of one name: a literal may hold
        // 1,000 named groups (lookbehinds are not named).
        let named = vec!["(?<a>a)"; 1_000].join("|");
        assert!(ok(&format!("x = /{named}/;")));
        let (open, close) = ("(?:".repeat(250), ")".repeat(250));
        assert!(ok(&format!("x = /{open}{named}{close}/;")));
        let named = vec!["(?<a>a)"; 1_001].join("|");
        assert!(!ok(&format!("x = /{named}/;")));
        assert!(!ok(&format!("x = /{open}{named}{close}/;")));
        assert!(ok(&format!("x = /{}/;", "(?<=a)(?<!b)".repeat(2_000))));
        // Literals do not add up, and neither do groups in classes or
        // escaped ones.
        assert!(ok(&format!("x = /{}/;", "()".repeat(5_000)).repeat(20)));
        assert!(ok(&format!("x = /[{}]/;", "()".repeat(20_000))));
        assert!(ok(&format!("x = /{}/;", "\\(\\)".repeat(20_000))));
    }

    #[test]
    fn checks_regular_expressions_boa_peeks_at() {
        // Boa divides or fails at these `/`s, but may have lexed them as
        // regular expressions, which has regress recurse over them.
        let bars = "|".repeat(270_000);
        let literal = format!("/'{bars}'/");
        let after_another = format!("/'/ /{bars}/ '");
        for source in [
            // Keys and methods of object literals.
            "x = { x @ }",
            "x = { 'x' @ }",
            "x = { 1 @ }",
            "x = { [x] @ }",
            "x = { get @ }",
            "x = { get x @ }",
            "x = { async @ }",
            "x = { *x @ }",
            "x = { a: 1, x @ }",
            "x = { x(a @) {} }",
            "x = { return(a @) {} }",
            // … of classes.
            "class A { x @ }",
            "class A { get @ }",
            "class A { static @ }",
            "class A { static async @ }",
            "class A { #x @ }",
            "class A { x = 1; y @ }",
            "class A { x = 1\n y @ }",
            "class A { typeof\n y @ }",
            "class A { return(a @) {} }",
            "x = class extends B { y @ }",
            "x = { function: class extends (B) { return(a @) {} } }",
            // Binding patterns and parameters.
            "let { x @ } = y",
            "let { x, y @ } = y",
            "let { x: y @ } = y",
            "let [x @] = y",
            "var x @",
            "const x @",
            "function f(x @) {}",
            "function f(...x @) {}",
            "x = function (a, { b @ }) {}",
            "try {} catch (x @) {}",
            // `let`, `async` and the like in statements and expressions.
            "let @ 1",
            "let x @ 1",
            "async @ 1",
            "using @ 1",
            "using x @ 1",
            "await using @ 1",
            "x = async @ 1",
            "x = \\u0061sync @ 1",
            "x = async x @ 1",
            "x = async (x) @ 1",
            "x = async (x @) => 1",
            "x = new super @ 1",
            "x = () @ 1",
            "class A @ {}",
            "function f @ () {}",
            // The body of an arrow function leaves the goal symbol as it is.
            "x = y[z => {}] @ 1",
            "x = y[z => {}].z @ 1",
            "x = (z => {}) @ 1",
        ] {
            assert!(!ok(&source.replace('@', &literal)), "{source}");
            let short = source.replace('@', "/'||'/");
            assert!(ok(&short), "{short}");
        }
        // Boa takes the commas of an object binding pattern for optional
        // and peeks at two tokens, also after `export async`.
        for source in [
            "let { x @ } = y",
            "var { x @ } = y",
            "function f({ x @ }) {}",
            "let\n{ x @ } = y",
            "export async @",
            "export default async @",
        ] {
            assert!(!ok(&source.replace('@', &after_another)), "{source}");
            let after_comment = format!("/'/ /* a */\n /{bars}/ '");
            assert!(!ok(&source.replace('@', &after_comment)), "{source}");
        }
        // Boa divides here and peeks past the bracket before it rejects it,
        // though the other reading is a string.
        assert!(!ok(&format!("x = y\n/= {{ ] {literal}")));
        assert!(!ok(&format!("x = {{}}\n/ {{ ) {literal}")));
        // Flags are ASCII letters: anything else ends the literal, which
        // regress validates first. Boa rejects other flags before.
        for end in ["", "g", "dgimsuy", "v", "1", "$", "_", "\u{e9}", "\\u0067"] {
            assert!(!ok(&format!("let /'{bars}'/{end} 1")), "{end}");
        }
        for end in ["x", "gg", "uv", "gx1", "dgimsuyd"] {
            assert!(ok(&format!("let /'{bars}'/{end} 1")), "{end}");
        }
    }

    #[test]
    fn divisions_in_expressions_are_no_regular_expressions() {
        // What follows looks like a costly literal up to the next `/`.
        let calls = "f(a||b,{c:1});".repeat(10_000);
        for division in [
            "x = a/2",
            "x = a.b/2",
            "x = a.b(c)/2",
            "x = a[b]/2",
            "x = (a + b)/2",
            "x = a * b/2",
            "x = f(1, a/2)",
            "x = [1, a/2]",
            "x = {a: b/2}",
            "x = a ? b/2 : c/2",
            "x = a++/2",
            "x = -a/2",
            "x = new A(b)/2",
            "x = `${a/2}`",
            "x = 1/2",
            "x = a => a/2",
            "a.b/2",
            "a.b(c/2)",
            "function f() { return a/2 }",
            "function f() { return(a/2) }",
        ] {
            assert!(ok(&format!("{division};{calls}x=1/(2)")), "{division}");
        }
    }

    #[test]
    fn long_lines_of_divisions_are_accepted() {
        for line in [
            "var r=n/2,i=t[e]/2+o/(a-1)|0;u(r/i,{a:n/2,b:[r/2,i/2]});",
            "if(a/b>c){a/=2}else b=c/d/e;for(var i=0;i<n/2;i++)f(a/i);",
            "function f(a,b){return a/b+(a+b)/2}x=y.z/2;a/b;f(a/b);",
            "x={a:1,b(c){return c/2},get d(){return this.e/2}};s='[/(';",
            "class A{a=1/2;b(c){return c/this.d}static e=f/2}x=a/b;",
        ] {
            assert!(ok(&line.repeat(20_000)), "{line}");
        }
    }

    #[test]
    fn scans_peeked_at_slashes_in_linear_time() {
        let scan = |unit: &str| {
            let source: Vec<u16> = unit.repeat(2_000_000 / unit.len()).encode_utf16().collect();
            let start = Instant::now();
            let result = check_tab(&source);
            assert!(start.elapsed() < Duration::from_secs(2), "{unit}");
            result.is_ok()
        };
        // Every `/` starts a literal that reaches to the end of the line
        // (in a class), as far as Boa's lexer goes: reading each would take
        // quadratic time.
        for unit in ["1/[", "a/[", "let/[", "{x/[", "a/b[/**/"] {
            assert!(!scan(unit), "{unit}");
        }
        // So here, where the brackets of the division reading balance.
        for unit in ["({x/'['});", "let/'[';", "function f(a/'['){}"] {
            assert!(!scan(unit), "{unit}");
        }
        // After operands there is nothing to read ahead, up to the end.
        for unit in ["x=1/'[';", "x=a.b/'[';", "x=f(a/'[',b/2);"] {
            assert!(scan(unit), "{unit}");
        }
        // The value that starts a statement is not known to be one, nor
        // are the arguments of a call there: a line of them is accepted
        // unless the classes they seem to open reach its end.
        for unit in ["1/'[';", "f(a/'[',b/2);"] {
            assert!(!scan(unit), "{unit}");
            assert!(scan(&unit.replace('[', "[]")), "{unit}");
        }
    }

    #[test]
    fn bounds_regular_expression_references_to_duplicate_names() {
        // regress builds a reference to a name that n groups share as a
        // chain of n nodes.
        let literal = |groups: usize, references: usize| {
            let named = vec!["(?<a>a)"; groups].join("|");
            format!("x = /(?:{named}){}/;", "\\k<a>".repeat(references))
        };
        assert!(ok(&literal(1_000, 100)));
        assert!(!ok(&literal(1_000, 101)));
        assert!(ok(&literal(10, 2_000)));
        assert!(!ok(&literal(1_000, 40_000)));
        // In classes, escaped or without a name, `\k` refers to nothing.
        let named = vec!["(?<a>a)"; 1_000].join("|");
        assert!(ok(&format!("x = /{named}[{}]/;", "\\k<a>".repeat(1_000))));
        assert!(ok(&format!("x = /{named}{}/;", "\\\\k<a>".repeat(1_000))));
    }

    /// The least `n` up to `most` for which `source` is rejected.
    fn bound(most: usize, source: &dyn Fn(usize) -> String) -> usize {
        let (mut accepted, mut rejected) = (0, most);
        assert!(!ok(&source(rejected)));
        while rejected - accepted > 1 {
            let middle = usize::midpoint(accepted, rejected);
            if ok(&source(middle)) {
                accepted = middle;
            } else {
                rejected = middle;
            }
        }
        rejected
    }

    #[test]
    fn bounds_regular_expression_work() {
        // Copies of the rest of the literal: 4 n²/2 units for `{`s …
        let braces = bound(400_000, &|n| format!("x = /{}/;", "{".repeat(n)));
        assert!((22_000..23_000).contains(&braces), "{braces}");
        // … or 4 each for every one of the units after them.
        let tail = "a".repeat(1_000_000);
        assert!(ok(&format!("x = /{}{tail}/;", "{".repeat(249))));
        assert!(!ok(&format!("x = /{}{tail}/;", "{".repeat(251))));
        assert!(ok(&format!("x = /{tail}{}/;", "{".repeat(20_000))));
        let escapes = bound(400_000, &|n| format!("x = /{}/;", "\\x".repeat(n)));
        assert!((22_000..23_000).contains(&escapes), "{escapes}");
        assert!(ok(&format!("x = /{}{tail}/;", "()".repeat(120))));
        assert!(!ok(&format!("x = /{}{tail}/;", "()".repeat(130))));
        // `{`s in classes and escaped ones are no quantifiers.
        assert!(ok(&format!("x = /[{}]/;", "{".repeat(400_000))));
        assert!(ok(&format!("x = /{}/;", "\\{".repeat(400_000))));
        // `\u{` reads on to the next `}` (and `{` may be a quantifier).
        assert!(ok(&format!("x = /{}{tail}/;", "\\u{".repeat(24))));
        assert!(!ok(&format!("x = /{}{tail}/;", "\\u{".repeat(26))));
        assert!(ok(&format!("x = /{}/u;", "\\u{1f600}".repeat(5_000))));
        // Large classes out of order.
        let class = |n: usize| -> String {
            let last = 0x4E00 + 20_000;
            let class = (0..n).map(|i| char::from_u32(last - (i as u32 * 2) % 20_000).unwrap());
            format!("x = /[{}]/;", class.collect::<String>())
        };
        assert!(ok(&class(25_000)));
        assert!(!ok(&class(27_000)));
        assert!(ok(&format!("x = /[{}]/;", "a-z".repeat(200_000))));
        // Property escapes copy tables, `v` classes combine sets.
        assert!(ok(&format!("x = /{}/u;", "\\p{L}".repeat(240))));
        assert!(!ok(&format!("x = /{}/u;", "\\p{L}".repeat(260))));
        assert!(ok(&format!("x = /{}/;", "\\p{L}".repeat(2_000))));
        assert!(ok(&format!("x = /[[{}]&&[a]]/v;", "ab".repeat(10_000))));
        assert!(!ok(&format!("x = /[[{}]&&[a]]/v;", "ab".repeat(12_000))));
        assert!(!ok(&format!("x = /{}/v;", "\\p{RGI_Emoji}".repeat(1_000))));
        // Groups after an unbalanced `)`, where regress fails only after a
        // pass that records the groups around every named one.
        let named = "(?<a>a)".repeat(1_000);
        assert!(!ok(&format!("x = /){}{named}/;", "(".repeat(10_000))));
        assert!(ok(&format!("x = /){}/;", "(".repeat(10_000))));
        // Literals do not add up.
        assert!(ok(&format!("x = /{}/;", "{".repeat(20_000)).repeat(20)));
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
    fn ambiguous_slashes_follow_both_readings() {
        let parens = "(".repeat(5000);
        // After a block's `}`, `/` starts a regular expression.
        assert!(!ok(&format!("{{}} /'/; {parens}")));
        // After an object literal's `}` it divides, so these parens are a
        // string's (Boa reads the `/` the same way); after the block's `}`
        // the regular expression ends before the backtick.
        assert!(ok(&format!("x = {{}} /'/; {parens}'")));
        assert!(ok(&format!("{{}} /`/;\n'{parens}'")));
        // After a `}` that may close either, both readings are counted.
        assert!(!ok(&format!(
            "function* g() {{ yield {{}} /'/; {parens}' }}"
        )));
        assert!(!ok(&format!(
            "function* g() {{ yield {{}} /'/; {parens} }}"
        )));
        let closes = nested("(", ")", 200);
        assert!(ok(&format!("{{}} /x/;\n{closes}\n{closes}")));
    }

    #[test]
    fn html_close_comments() {
        let parens = "(".repeat(5000);
        // At the start of a line `-->` is a comment (or, should Boa not take
        // it for one, `--` then `>`: a SyntaxError).
        assert!(ok(&format!("x\n--> '{parens}'")));
        assert!(ok(&format!("x /*\n*/ --> {parens}")));
        assert!(ok(&format!("--> {parens}")));
        // Elsewhere it is `--` then `>`.
        assert!(!ok(&format!("x --> {parens}")));
        assert!(!ok(&format!("x /* */ --> {parens}")));
    }

    #[test]
    fn line_separators_end_comments() {
        let parens = "(".repeat(5000);
        assert!(!ok(&format!("// c\u{2028}{parens}")));
        assert!(!ok(&format!("x\n--> c\u{2029}{parens}")));
    }

    #[test]
    fn line_separators_do_not_end_strings() {
        // ECMA-262 §12.9.4: LS and PS may appear in string literals.
        let parens = deep();
        for ls in ["\u{2028}", "\u{2029}"] {
            assert!(!ok(&format!("x = {{}} / '{ls}' + {parens};")));
            assert!(!ok(&format!(
                "var await = 1; x = await / '{ls}' + {parens};"
            )));
            assert!(!ok(&format!("var of = 1; x = of / '{ls}' + {parens};")));
            assert!(!ok(&format!(
                "function* g() {{ yield {{}} / '{ls}' + {parens}; }}"
            )));
            assert!(ok(&format!("x = '{ls}((((' + '{ls}))';")));
        }
    }

    #[test]
    fn template_substitutions_stay_in_step() {
        let parens = deep();
        assert!(!ok(&format!(
            "var of = 1;\nx = `${{ of / 1 + (0)\n}}` + {parens} + `\n`;"
        )));
        assert!(!ok(&format!(
            "function* g() {{ x = `${{ yield / 1 + (0)\n}}` + {parens} + `\n`; }}"
        )));
        assert!(!ok(&format!(
            "x = `${{ a\n/ 1 + (0)\n}}` + {parens} + `\n`;"
        )));
    }

    #[test]
    fn optional_chaining_indexes_and_calls() {
        let ones = "1,".repeat(100_000);
        // `a?.[…]` holds one comma expression, like `a[…]`.
        assert!(!ok(&format!("var a = []; x = a?.[{ones}1];")));
        assert!(!ok(&format!("var a = []; x = a[{ones}1];")));
        // Arguments and array elements are siblings.
        assert!(ok(&format!("x = a?.({ones}1);")));
        assert!(ok(&format!("x = [{ones}1];")));
    }

    #[test]
    fn numbers_end_before_member_accesses() {
        let members = ".a".repeat(20_000);
        assert!(!ok(&format!("x = 1..a{members};")));
        assert!(!ok(&format!("x = 1.5{members};")));
        assert!(!ok(&format!("x = .5{members};")));
        assert!(!ok(&format!("x = 1e3{members};")));
        assert!(!ok(&format!("x = 0x1F{members};")));
        assert!(!ok(&format!("x = 1n{members};")));
        assert!(ok(
            "x = 1.5e3 + .5e-3 + 0x1F + 0b1_0n + 1_000 + 1..toString();"
        ));
    }

    #[test]
    fn class_heritage_survives_line_breaks() {
        assert!(!ok(&format!(
            "x = {}Object{};",
            "class A\nextends ".repeat(3000),
            " {}".repeat(3000)
        )));
    }

    #[test]
    fn else_chains_survive_semicolons() {
        assert!(!ok(&format!("if (0);{}", "else if (0);".repeat(3000))));
        assert!(!ok(&format!(
            "if (0) x\n{}",
            "else if (0) x\n".repeat(3000)
        )));
        assert!(!ok(&format!(
            "if (0) x = 1;{}",
            "else if (0) x = 1;".repeat(3000)
        )));
        assert!(!ok(&format!(
            "{}x;{}",
            "do ".repeat(3000),
            " while (0);".repeat(3000)
        )));
        // The `while` of a `do` continues the statement; the `else` after
        // it continues the `if`.
        assert!(!ok(&format!(
            "if (0) do x; while (0); {}",
            "else if (0) do x; while (0); ".repeat(3000)
        )));
        assert!(!ok(&format!(
            "if (0) do {{}} while (0) {}",
            "else if (0) do {{}} while (0) ".repeat(3000)
        )));
        assert!(!ok(&format!(
            "if (0) do x\nwhile (0)\n{}",
            "else if (0) do x\nwhile (0)\n".repeat(3000)
        )));
        assert!(!ok(&format!(
            "if (0) do do x; while (0) while (0) {}",
            "else if (0) do do x; while (0) while (0) ".repeat(3000)
        )));
        // Sibling statements do not add up.
        assert!(ok(&"if (a) b; else c;\n".repeat(50_000)));
        assert!(ok(&"if (a) { b } else { c }\n".repeat(50_000)));
        assert!(ok(&"while (a) b;\n".repeat(50_000)));
        assert!(ok(&"while (a) b()\n".repeat(50_000)));
        assert!(ok(&"while (a) { b() }\n".repeat(50_000)));
        assert!(ok(&"do b; while (a);\n".repeat(50_000)));
        assert!(ok(&"do b\nwhile (a)\n".repeat(50_000)));
        assert!(ok(&"do { b() } while (a)\n".repeat(50_000)));
        assert!(ok(&"do { b() } while (a) c()\n".repeat(50_000)));
        assert!(ok(&"do while (a) b(); while (c);\n".repeat(50_000)));
        assert!(ok(&"do{b()}while(a);".repeat(50_000)));
    }

    #[test]
    fn colons_and_semicolons_inside_expressions() {
        let parens = deep();
        // Keywords as property names are not `case` labels.
        assert!(!ok(&format!("x = {{default: {{}} / {parens} / 1}};")));
        assert!(!ok(&format!("x = {{case: {{}} / {parens} / 1}};")));
        // The `;`s of a `for` head do not start statements.
        assert!(!ok(&format!("for (;{{}} / {parens} / 1;) break;")));
        // A `:` that may be a label or a property name.
        assert!(!ok(&format!(
            "function* g() {{ yield {{a: {{}} / {parens} / 1}} }}"
        )));
    }

    #[test]
    fn follows_function_and_class_bodies() {
        let parens = deep();
        let regex = format!("/{}/", "\\(".repeat(5000));
        // The `}` of an expression: `/` divides.
        for expression in [
            "function () {}",
            "function* () {}",
            "async function () {}",
            "class {}",
            "class A extends B {}",
            "class A extends class B {} {}",
            "class A extends class B extends class C {} {} {}",
            "class A extends function () {} {}",
            "class A extends (B) {}",
            "{ m() {} }",
        ] {
            assert!(
                !ok(&format!("x = {expression} / {parens} / 1;")),
                "{expression}"
            );
        }
        // The `}` of a statement or of an arrow function's body: a regular
        // expression follows.
        for statement in [
            "{}",
            "function f() {}",
            "async function f() {}",
            "class A {}",
            "class A extends B {}",
            "if (a) {}",
            "label: {}",
            "try {} finally {}",
            "switch (a) {}",
            "x = function () {}\nfunction f() {}",
            "f = x => {}\n",
            "f = async () => {}\n",
        ] {
            assert!(ok(&format!("{statement} {regex};")), "{statement}");
        }
    }

    #[test]
    fn slashes_after_line_breaks_follow_both_readings() {
        let parens = deep();
        // Boa may have peeked at the `/` with the regular expression goal.
        assert!(!ok(&format!("async\n/'/;{parens}")));
        assert!(!ok(&format!("let\n/'/;{parens}")));
        assert!(!ok(&format!("x = a\n/'/;{parens}")));
        assert!(!ok(&format!("x = a\n/ {parens} / 2")));
        // Division across lines is fine.
        assert!(ok(&"x = a\n  / b;\n".repeat(20_000)));
        assert!(ok(&"x = a\n  / b / c;\n".repeat(20_000)));
    }

    #[test]
    fn minified_code_is_not_rejected() {
        let calls = "f(a,b);".repeat(5000);
        for code in [
            "if(a){b()}/x/.test(c)&&d();",
            "x=function(){}/2;",
            "x={}/2;",
            "x=a?{}:/x/;",
            "function*g(){yield/x/.test(c)}",
            "async function h(){await/x/.test(c)}",
            "for(const m of/x/g.exec(s))f(m);",
            "x=y=>{}\n/x/.test(c);",
            "o={m(){return/x/.test(c)}};",
            "x=`${a}`/2;",
            "x=a++/2;",
            "x=(a)/2/(b);",
            "x=[a]/2;",
            "x=a\n/2;",
        ] {
            assert!(ok(&format!("{code}{calls}")), "{code}");
            // One long line of them.
            assert!(ok(&code.replace('\n', ";").repeat(3000)), "{code}");
        }
    }

    #[test]
    fn readings_are_bounded() {
        // Each `of /(/` forks off a reading that never meets the others.
        assert!(!ok(&"of /(/ ".repeat(40)));
        // Readings that reconverge are fine, however many.
        assert!(ok(&"x = of / 2 / 3;\n".repeat(20_000)));
        assert!(ok(&"for (const x of /a/g.exec(s)) f(x);\n".repeat(20_000)));
    }

    /// The best time of `runs` scans of `src`.
    fn scan_time(src: &[u16], runs: usize) -> std::time::Duration {
        (0..runs)
            .map(|_| {
                let start = std::time::Instant::now();
                let _ = check_tab(src);
                start.elapsed()
            })
            .min()
            .unwrap_or_default()
    }

    #[test]
    fn lockstep_readings_scale_linearly() {
        // Each `of /x?/ 1 /2/` forks; the readings count different `?`s,
        // so they never merge, and step through the elements together.
        // Comparing them must not walk their bracket levels: scanning as
        // deep inside brackets as the budget allows takes about as long as
        // scanning at the top.
        let elements = ", 1".repeat(30_000);
        let forks = "of /x?/ 1 /2/ ".repeat(8);
        let source = |depth: usize, inner: bool| -> Vec<u16> {
            let (open, close) = ("(".repeat(depth), ")".repeat(depth));
            let text = if inner {
                format!("{open}[{forks}1{elements}]{close}")
            } else {
                format!("{forks}{open}[1{elements}]{close}")
            };
            text.encode_utf16().collect()
        };
        for inner in [true, false] {
            let (shallow, deep) = (source(0, inner), source(240, inner));
            assert!(check_tab(&deep).is_ok(), "inner {inner}");
            let mut last = Default::default();
            // The best of several runs, retried with more: the machine may
            // be busy.
            let linear = [3, 5, 7].into_iter().any(|runs| {
                last = (scan_time(&shallow, runs), scan_time(&deep, runs));
                last.1.as_secs_f64() < 5.0 * last.0.as_secs_f64().max(1e-3)
            });
            assert!(linear, "inner {inner}: {:?} then {:?}", last.0, last.1);
        }
    }

    #[test]
    fn updates_after_ambiguous_names_follow_both_readings() {
        let brackets = format!("{}1{}", "[".repeat(3000), "]".repeat(3000));
        let labels = format!("{}0", "a:".repeat(3000));
        for name in ["of", "yield", "await"] {
            for op in ["++", "--"] {
                // Postfix after a name: `/` divides.
                assert!(
                    !ok(&format!("{name}{op} / 1 + {brackets} / 1")),
                    "{name}{op}"
                );
                // A block after automatic semicolon insertion.
                assert!(!ok(&format!("{name}{op}\n{{{labels}}}")), "{name}{op}");
            }
        }
        // Prefix after the keywords.
        assert!(ok(
            &"function* g() { yield ++x / 2; yield --x; }\n".repeat(5000)
        ));
        assert!(ok(&"of++ / 2; of--\n/x/.test(s);\n".repeat(5000)));
    }

    #[test]
    fn let_and_a_line_break_open_a_block() {
        let labels = format!("{}0", "a:".repeat(3000));
        assert!(!ok(&format!("x = let\n{{{labels}}}")));
        assert!(!ok(&format!("x = let/*\n*/{{{labels}}}")));
        assert!(!ok(&format!("if (1) let\n{{{labels}}}")));
        assert!(!ok(&format!("x = () => let\n{{{labels}}}")));
        assert!(!ok(&format!("x = let\n{{1{}}}", ",1".repeat(20_000))));
        // On one line, a binding pattern (or a SyntaxError).
        let properties: Vec<String> = (0..5000).map(|i| format!("p{i}: q{i}")).collect();
        assert!(ok(&format!("let {{{}}} = o;", properties.join(", "))));
    }

    #[test]
    fn bounds_or_chains() {
        // Boa parses the right operand of `||` by recursing.
        assert!(ok(&format!("x = a{}", "||a".repeat(2400))));
        assert!(!ok(&format!("x = a{}", "||a".repeat(2600))));
        assert!(ok(&format!("x = a{}", "&&a".repeat(9000))));
    }

    #[test]
    fn bounds_copied_chains() {
        // Outside a top-level statement, Boa may copy an expression (a
        // parenthesized one, a function declaration, a `var` initializer,
        // a destructuring default, parameters), which costs about twice
        // as much per link.
        let links = 3400;
        for (open, close) in [
            ("x = (a", ")"),
            ("(function () { x = a", " })()"),
            ("function f() { x = a", " }"),
            ("var x = a", ""),
            ("[x = a", "] = []"),
            ("x = [a", "]"),
            ("f(a", ")"),
        ] {
            assert!(
                !ok(&format!("{open}{}{close}", "+a".repeat(links))),
                "{open}"
            );
            assert!(
                ok(&format!("{open}{}{close}", "+a".repeat(links / 2))),
                "{open}"
            );
        }
        // Member accesses and calls may be copied as assignment targets.
        for link in [".b", "()", "[0]", "``"] {
            assert!(!ok(&format!("a{} = 1", link.repeat(links))), "{link}");
            assert!(!ok(&format!("x = a{}", link.repeat(links))), "{link}");
        }
        // A top-level statement is not copied (bundlers emit long chains).
        let exports: Vec<String> = (0..9000).map(|i| format!("e.a{i} = b{i}")).collect();
        assert!(ok(&exports.join(", ")));
        assert!(ok(&format!("x = a{}", "+a".repeat(9000))));
        assert!(ok(&format!("if (a) x = a{}", "+a".repeat(9000))));
        // Unless a `var` declaration may still be in progress.
        assert!(!ok(&format!("var x = a\n{}", "+a\n".repeat(9000))));
        assert!(ok(&format!("var x = a;\n{}", "+a\n".repeat(9000))));
    }

    #[test]
    fn declarators_are_siblings() {
        let declarators: Vec<String> = (0..20_000).map(|i| format!("a{i} = !b")).collect();
        let list = declarators.join(", ");
        assert!(ok(&format!("var {list};")));
        assert!(ok(&format!("let {list};")));
        assert!(ok(&format!("const {list};")));
        assert!(ok(&format!("var {list}\nx = 1")));
        assert!(ok(&format!("let {{a}} = b, {list};")));
        assert!(ok(&format!("for (var {list}; a; ) b();")));
        assert!(ok(&format!("function f() {{ let {list}; }}")));
        assert!(ok(&format!("var f = x => {{}}, {list};")));
        // Where a statement may start, a comma is an operator again.
        let commas = ",1".repeat(20_000);
        for source in [
            format!("var a = 1;1{commas}"),
            format!("var a = (1{commas});"),
            format!("var a = 1\nb{commas}"),
            format!("var a = 1\n!b{commas}"),
            format!("var a = 1\n++b{commas}"),
            format!("var a = x => {{}}\nb{commas}"),
            format!("var a = of\n!b{commas}"),
            format!("function* g() {{ var a = yield\n!b{commas} }}"),
            format!("for (var a in b{commas});"),
            format!("x = let\nb{commas}"),
            format!("x = let in b{commas}"),
            format!("x = let [b]{commas}"),
            format!("if (a) let\nb{commas}"),
        ] {
            assert!(!ok(&source), "{:.40}", source);
        }
    }

    #[test]
    fn declarators_stay_siblings_after_in_and_of() {
        // Outside a `for` head, `in` is an operator and `of` a name: the
        // declarators after them are still siblings.
        let ins: Vec<String> = (0..4000).map(|i| format!("a{i}=\"x\" in o")).collect();
        let ins = ins.join(",");
        assert!(ok(&format!("var o={{}},{ins};")));
        assert!(ok(&format!("let o={{}},{ins};")));
        assert!(ok(&format!("function f() {{ const o={{}},{ins}; }}")));
        let ofs: Vec<String> = (0..4000).map(|i| format!("a{i}=of")).collect();
        let ofs = ofs.join(",");
        assert!(ok(&format!("var of=1,{ofs};")));
        assert!(ok(&format!("function f() {{ var of=1,{ofs}; }}")));
        // A `for` head's `in` or `of` ends the declaration.
        let commas = ",1".repeat(20_000);
        for source in [
            format!("for (var a in b{commas});"),
            format!("for (let a in b{commas});"),
            format!("for (var a = 1 in b{commas});"),
            format!("for (var a of b{commas});"),
            format!("for (const [a] of b{commas});"),
            format!("function f() {{ for (var a in b{commas}); }}"),
        ] {
            assert!(!ok(&source), "{:.40}", source);
        }
    }

    #[test]
    fn let_and_a_line_break_declare_where_declarations_start() {
        // Boa reads `let`, a line break and a name as a declaration where
        // a statement list item starts.
        let declarators: Vec<String> = (0..10_000).map(|i| format!("a{i}=0")).collect();
        let list = declarators.join(",");
        for source in [
            format!("let\n{list};"),
            format!("x = 1;\nlet\n{list};"),
            format!("x = 1\nlet\n{list}"),
            format!("{{ let\n{list} }}"),
            format!("if (a) {{}}\nlet /* c */\n{list};"),
            format!("function f() {{ let\n{list}; }}"),
            format!("switch (a) {{ case 1: let\n{list}; }}"),
        ] {
            assert!(ok(&source), "{:.40}", source);
        }
        // Elsewhere `let` is a name, and a semicolon is inserted after it:
        // the commas that follow are operators. So they are after a
        // keyword, or an escaped name, which the scanner takes for no
        // binding.
        let commas = ",1".repeat(20_000);
        for source in [
            format!("l: let\nb{commas}"),
            format!("if (a) b; else let\nb{commas}"),
            format!("while (a) let\nb{commas}"),
            format!("do let\nb{commas}"),
            format!("x = a ? let\nb{commas} : c"),
            format!("x = let\nb{commas}"),
            format!("let\nif (a) b{commas}"),
            format!("let\nthis{commas}"),
            format!("let\nyield{commas}"),
            format!("function* g() {{ let\nyield{commas} }}"),
            format!("let\nl\\u0065t{commas}"),
            format!("class A {{ #x; m(o) {{ let\n#x in o{commas} }} }}"),
        ] {
            assert!(!ok(&source), "{:.40}", source);
        }
    }

    #[test]
    fn survives_hostile_input() {
        let samples = [
            "\\", "\\u", "\\u{", "#", "#!", "`${", "`\\", "/", "/[", "/\\", "'\\", "}", ")", "]",
            "@", "\u{0}", "-->", "<!--", "/*", "?.", "1..", "0x", "1e", "a?.[", "${}", "}}}",
            "of /", "{", "(", "class", "function", "yield {", "\n", "\u{2028}",
        ];
        for a in samples {
            for b in samples {
                for c in samples {
                    let source = format!("{a}{b}{c}");
                    let units: Vec<u16> = source.encode_utf16().collect();
                    let _ = check_tab(&units);
                }
            }
        }
        // Lone surrogates.
        let _ = check_tab(&[0xD800, ascii(b'/'), 0xDFFF, ascii(b'`')]);
    }

    #[test]
    fn reading_ahead_is_bounded() {
        // Every `of /` would read a regular expression to the end of the
        // line (its class never closes): quadratic time, were it not
        // bounded.
        assert!(!ok(&"of/'['/1;".repeat(200_000)));
        assert!(!ok(&"yield{}/'['/1;".repeat(200_000)));
        // Forks into readings with long strings, templates and comments.
        for (repeated, close) in [("of /'/;", "'"), ("of /`/;", "`"), ("of /'/*/;", "*/")] {
            let source = format!("{repeated}{}{close}", repeated.repeat(1000)).repeat(200);
            let units: Vec<u16> = source.encode_utf16().collect();
            let _ = check_tab(&units);
        }
        // Undecided `/`s that end soon read little.
        assert!(ok(&"for (const m of /x/g.exec(s)) f(m);".repeat(50_000)));
        assert!(ok(&"x = of / 2;".repeat(50_000)));
        assert!(ok(&"x = a\n/ 2;".repeat(50_000)));
    }

    #[test]
    fn reports_positions() {
        let src: Vec<u16> = format!("a\nbb\n  {}", "(".repeat(1001))
            .encode_utf16()
            .collect();
        let err = check_tab(&src).unwrap_err();
        let (line, column) = err.line_column(&src);
        assert_eq!(line, 3);
        assert!(column > 200 && column < 300, "column {column}");
    }
}
