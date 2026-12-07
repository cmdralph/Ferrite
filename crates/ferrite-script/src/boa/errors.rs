//! Describing thrown values for reporting (HTML §8.1.4.7 "report an
//! exception").
//!
//! Boa keeps an Error object's backtrace in its [[ErrorData]] and exposes
//! it only through the `Error.prototype.stack` getter, as lines of the form
//! `    at name (path:line:column)`, innermost frame first. The position of
//! an error is the first such frame with a source position.
//!
//! Reporting runs no script (HTML only asks for the error's message and
//! position): `name` and `message` are read as data properties, a getter
//! or proxy on the way counts as absent, and a thrown object that is not
//! an error is described without calling its `toString`. Host entries'
//! guard frames ([`super::guard`]) are left out of positions and stacks.

use boa_engine::builtins::error::Error as ErrorData;
use boa_engine::value::JsVariant;
use boa_engine::{Context, JsObject, JsValue};

use crate::api::{ErrorReport, Throw};

use super::convert::{rust_string, to_js};
use super::guard::HOST_FRAME;
use super::props::{self, Lookup};
use super::state::{Position, shared};

/// Describe `thrown`. Never throws and never runs script.
pub(crate) fn report(thrown: &Throw, context: &mut Context) -> ErrorReport {
    let value = to_js(&thrown.0);
    let mut report = ErrorReport::default();
    match value.as_object() {
        Some(object) if object.is::<ErrorData>() => {
            report.message = error_message(&object, context);
            if let Some(stack) = error_stack(&value, context) {
                if let Some(position) = first_frame(&stack) {
                    report.filename = position.filename;
                    report.line = position.line;
                    report.column = position.column;
                }
                report.stack = Some(stack);
            }
        }
        Some(object) => report.message = object_message(&object, context),
        None => {
            report.message = match value.variant() {
                JsVariant::Symbol(symbol) => rust_string(&symbol.descriptive_string()),
                _ => value
                    .to_string(context)
                    .map(|s| rust_string(&s))
                    .unwrap_or_else(|_| "uncaught exception".to_string()),
            };
        }
    }
    if report.line == 0
        && let Some(position) = shared(context).position_of(&value)
    {
        report.filename = position.filename;
        report.line = position.line;
        report.column = position.column;
        if report.stack.is_none() {
            report.stack = position.stack.map(|stack| without_host_frames(&stack));
        }
    }
    report
}

/// A thrown object that is not an error: described the way
/// `Error.prototype.toString` would if that is the `toString` it inherits
/// (an error-like object, a `DOMException`), else as
/// `[object Tag]` ([`props::to_string_tag`]). Its own `toString` would be
/// page code, so it is not called.
fn object_message(object: &JsObject, context: &mut Context) -> String {
    let error_to_string = shared(context).originals().map(|o| o.error_to_string);
    if let Lookup::Data(to_string) = props::lookup(object, &props::key("toString"), context)
        && let (Some(to_string), Some(original)) = (to_string.as_object(), error_to_string)
        && JsObject::equals(&to_string, &original)
    {
        return error_message(object, context);
    }
    format!("[object {}]", props::to_string_tag(object, context))
}

/// A `name` or `message` read without running script (`None` when only
/// script could tell: a getter, a proxy, an object value).
fn field(error: &JsObject, key: &str, default: &str, context: &mut Context) -> Option<String> {
    let value = match props::lookup(error, &props::key(key), context) {
        Lookup::Data(value) => value,
        Lookup::Absent => JsValue::undefined(),
        Lookup::Opaque => return None,
    };
    match value.variant() {
        JsVariant::Undefined => Some(default.to_string()),
        JsVariant::Object(_) | JsVariant::Symbol(_) => None,
        // ToString of any other primitive runs no script.
        _ => value.to_string(context).ok().map(|s| rust_string(&s)),
    }
}

/// ECMA-262 §20.5.3.4 Error.prototype.toString over data properties: a
/// `name` only script could read is `"Error"`, such a `message` empty.
fn error_message(error: &JsObject, context: &mut Context) -> String {
    let name = field(error, "name", "Error", context).unwrap_or_else(|| "Error".to_string());
    let message = field(error, "message", "", context).unwrap_or_default();
    if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    }
}

/// The error's stack trace from the original `Error.prototype.stack`
/// getter (a native that reads the backtrace Boa recorded), without the
/// host's guard frames.
fn error_stack(error: &JsValue, context: &mut Context) -> Option<String> {
    let getter = shared(context).originals()?.error_stack?;
    let stack = getter.call(error, &[], context).ok()?;
    let stack = without_host_frames(&rust_string(&stack.as_string()?));
    (!stack.trim().is_empty()).then_some(stack)
}

/// Whether a stack trace line is one of the host's guard frames: the guard
/// function (`(ferrite:host:line:column)`) or its native
/// (`ferrite:host (native)`).
fn is_host_frame(line: &str) -> bool {
    let Some(frame) = line.trim_start().strip_prefix("at ") else {
        return false;
    };
    frame.starts_with(HOST_FRAME) || frame.contains(&format!("({HOST_FRAME}:"))
}

/// `stack` without the host's guard frames.
fn without_host_frames(stack: &str) -> String {
    if !stack.contains(HOST_FRAME) {
        return stack.to_string();
    }
    let mut out = String::with_capacity(stack.len());
    for line in stack.split_inclusive('\n') {
        if !is_host_frame(line) {
            out.push_str(line);
        }
    }
    out
}

/// The position of the innermost frame of a stack trace that has one (the
/// host's guard frames aside).
pub(crate) fn first_frame(stack: &str) -> Option<Position> {
    stack
        .lines()
        .filter(|line| !is_host_frame(line))
        .find_map(parse_frame)
}

/// Parse `    at name (path:line:column)`.
fn parse_frame(line: &str) -> Option<Position> {
    let frame = line.trim_start().strip_prefix("at ")?.strip_suffix(')')?;
    let (_, location) = frame.rsplit_once(" (")?;
    let (rest, column) = location.rsplit_once(':')?;
    let (filename, line) = rest.rsplit_once(':')?;
    Some(Position {
        filename: filename.to_string(),
        line: line.parse().ok()?,
        column: column.parse().ok()?,
        stack: None,
    })
}

/// The position recorded in the Display of a `JsError`: the error's own
/// display (`head`, or the first line when `None`) followed by its
/// backtrace lines.
pub(crate) fn backtrace_position(display: &str, head: Option<&str>) -> Position {
    let trace = match head {
        Some(head) => display.strip_prefix(head).unwrap_or_default(),
        None => display.split_once('\n').map_or("", |(_, trace)| trace),
    };
    let trace = trace.trim_start_matches('\n');
    let mut position = first_frame(trace).unwrap_or_default();
    if !trace.trim().is_empty() {
        position.stack = Some(trace.to_string());
    }
    position
}

/// The position Boa's parser puts at the end of a syntax error message:
/// `... at line L, col C`.
pub(crate) fn parse_error_position(message: &str) -> Option<(u32, u32)> {
    let (_, tail) = message.rsplit_once(" at line ")?;
    let (line, column) = tail.split_once(", col ")?;
    let column: String = column.chars().take_while(char::is_ascii_digit).collect();
    Some((line.trim().parse().ok()?, column.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frames() {
        let p = parse_frame("    at foo (https://a.test/x.js:12:5)").unwrap();
        assert_eq!(p.filename, "https://a.test/x.js");
        assert_eq!((p.line, p.column), (12, 5));
        assert!(parse_frame("    at bar (native)").is_none());
        let p = first_frame("    at bar (native)\n    at <main> (doc.html:3:1)\n").unwrap();
        assert_eq!((p.filename.as_str(), p.line, p.column), ("doc.html", 3, 1));
    }

    #[test]
    fn host_frames_are_left_out() {
        let stack = "    at f (doc.html:2:3)\n    at ferrite:host (native)\n    \
                     at <main> (ferrite:host:3:24)\n    at <main> (doc.html:9:1)\n";
        assert_eq!(
            without_host_frames(stack),
            "    at f (doc.html:2:3)\n    at <main> (doc.html:9:1)\n"
        );
        let p = first_frame("    at <main> (ferrite:host:3:24)\n    at g (a.js:4:5)\n").unwrap();
        assert_eq!((p.filename.as_str(), p.line, p.column), ("a.js", 4, 5));
        assert_eq!(
            without_host_frames("    at f (a.js:1:1)\n"),
            "    at f (a.js:1:1)\n"
        );
    }

    #[test]
    fn parses_syntax_error_positions() {
        assert_eq!(
            parse_error_position("expected token ';', got 'x' at line 7, col 12"),
            Some((7, 12))
        );
        assert_eq!(parse_error_position("abrupt end"), None);
    }
}
