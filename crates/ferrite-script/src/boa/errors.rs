//! Describing thrown values for reporting (HTML §8.1.4.7 "report an
//! exception").
//!
//! Boa keeps an Error object's backtrace in its [[ErrorData]] and exposes
//! it only through the `Error.prototype.stack` getter, as lines of the form
//! `    at name (path:line:column)`, innermost frame first. The position of
//! an error is the first such frame with a source position.

use boa_engine::builtins::error::Error as ErrorData;
use boa_engine::value::JsVariant;
use boa_engine::{Context, JsObject, JsString, JsValue};

use crate::api::{ErrorReport, Throw};

use super::convert::{rust_string, to_js};
use super::state::{Position, shared};

/// Describe `thrown`. Never throws: anything that fails while reading the
/// value (a throwing `name` getter, a throwing `toString`) falls back to a
/// generic description.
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
        _ => {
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
            report.stack = position.stack;
        }
    }
    report
}

/// ECMA-262 §20.5.3.4 Error.prototype.toString, computed by the host so a
/// script overriding `toString` cannot change (or break) the report.
fn error_message(error: &JsObject, context: &mut Context) -> String {
    let field = |key: &'static str, default: &str, context: &mut Context| match error
        .get(JsString::from(key), context)
    {
        Ok(v) if v.is_undefined() => Some(default.to_string()),
        Ok(v) => v.to_string(context).ok().map(|s| rust_string(&s)),
        Err(_) => None,
    };
    let name = field("name", "Error", context);
    let message = field("message", "", context);
    match (name, message) {
        (Some(name), Some(message)) if name.is_empty() => message,
        (Some(name), Some(message)) if message.is_empty() => name,
        (Some(name), Some(message)) => format!("{name}: {message}"),
        _ => "Error".to_string(),
    }
}

/// The error's stack trace from the original `Error.prototype.stack`
/// getter, if Boa recorded one.
fn error_stack(error: &JsValue, context: &mut Context) -> Option<String> {
    let getter = shared(context).originals()?.error_stack?;
    let stack = getter.call(error, &[], context).ok()?;
    let stack = rust_string(&stack.as_string()?);
    (!stack.trim().is_empty()).then_some(stack)
}

/// The position of the innermost frame of a stack trace that has one.
pub(crate) fn first_frame(stack: &str) -> Option<Position> {
    stack.lines().find_map(parse_frame)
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
    fn parses_syntax_error_positions() {
        assert_eq!(
            parse_error_position("expected token ';', got 'x' at line 7, col 12"),
            Some((7, 12))
        );
        assert_eq!(parse_error_position("abrupt end"), None);
    }
}
