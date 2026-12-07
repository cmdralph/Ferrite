//! The `console` namespace (Console Standard §1 "Namespace console"):
//! logging with format specifiers, `assert`, `count`, `group`, `time`,
//! `table`, `trace` and `dir`, writing to the page's console buffer
//! through [`ScriptHost::console_message`].
//!
//! Approximations of a text console:
//! - `table()` prints its data like `log()` (the standard allows this
//!   when the data cannot be shown as a table, and a one-line text entry
//!   cannot show one).
//! - `group()` indents later messages by two spaces per open group;
//!   `groupCollapsed()` is the same as `group()` (nothing to collapse).
//! - `clear()` closes every group; entries already in the buffer stay.
//! - `%c` styling is dropped.
//!
//! The methods ignore `this` (they work detached: `const log =
//! console.log; log(1)`), as in browsers.

mod printer;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use ferrite_script::{CallArgs, ErrorKind, Realm, Throw, Value};

use self::printer::{Originals, format_message, print_value, stack_frames};
use super::host;
use super::webidl::{boolean, dom_string};
use super::window;
use crate::script::{ConsoleLevel, ScriptHost};

/// Labels kept by `count()` and by `time()` (each).
const MAX_LABELS: usize = 10_000;
/// Bytes of label text kept by `count()` and by `time()` (each).
const MAX_LABEL_BYTES: usize = 1 << 20;
/// Open groups shown as indentation (deeper groups indent no further).
const MAX_INDENT: u32 = 32;
/// Console calls made while a console call is printing (a getter that
/// logs the object being logged) beyond which messages are dropped, so
/// such recursion cannot exhaust the native stack.
const MAX_NESTED_CALLS: u32 = 4;

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct ConsoleState {
    /// Built-ins the printer uses, captured before page script runs.
    originals: RefCell<Option<Rc<Originals>>>,
    /// Console Standard §1 "count map".
    counts: RefCell<Labels<u64>>,
    /// Console Standard §1 "timer table".
    timers: RefCell<Labels<Instant>>,
    /// Console Standard §1 "group stack" depth.
    group_depth: Cell<u32>,
    /// Console calls in progress.
    active: Cell<u32>,
}

/// A bounded label map.
struct Labels<T> {
    map: HashMap<String, T>,
    bytes: usize,
}

impl<T> Default for Labels<T> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            bytes: 0,
        }
    }
}

impl<T> Labels<T> {
    fn get_mut(&mut self, label: &str) -> Option<&mut T> {
        self.map.get_mut(label)
    }

    /// Add `label`; `false` when the bounds are reached.
    fn insert(&mut self, label: &str, value: T) -> bool {
        if self.map.len() >= MAX_LABELS || self.bytes + label.len() > MAX_LABEL_BYTES {
            return false;
        }
        self.bytes += label.len();
        self.map.insert(label.to_string(), value);
        true
    }

    fn remove(&mut self, label: &str) -> Option<T> {
        let value = self.map.remove(label)?;
        self.bytes = self.bytes.saturating_sub(label.len());
        Some(value)
    }
}

/// A namespace operation: name, `length`, function.
type Operation = (&'static str, u32, ferrite_script::NativeFn);

const OPERATIONS: &[Operation] = &[
    // Logging (Console Standard §1.1).
    ("assert", 0, assert),
    ("clear", 0, clear),
    ("debug", 0, debug),
    ("error", 0, error),
    ("info", 0, info),
    ("log", 0, log),
    ("table", 0, table),
    ("trace", 0, trace),
    ("warn", 0, warn),
    ("dir", 0, dir),
    ("dirxml", 0, dirxml),
    // Counting (§1.2).
    ("count", 0, count),
    ("countReset", 0, count_reset),
    // Grouping (§1.3).
    ("group", 0, group),
    ("groupCollapsed", 0, group_collapsed),
    ("groupEnd", 0, group_end),
    // Timing (§1.4).
    ("time", 0, time),
    ("timeLog", 0, time_log),
    ("timeEnd", 0, time_end),
];

/// Define the `console` namespace object on the global (WebIDL §3.13
/// "Namespaces": a writable, configurable, non-enumerable global property
/// whose operations are writable, enumerable, configurable data
/// properties), and capture the built-ins the printer relies on.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    let host = host(realm)?;
    let originals = Originals::capture(realm);
    *host.bindings.console.originals.borrow_mut() = Some(Rc::new(originals));
    let console = realm.new_object();
    for &(name, length, f) in OPERATIONS {
        let function = realm.new_function(name, length, f, None);
        realm.define_property(
            &console,
            name,
            ferrite_script::PropertyDef::Data {
                value: Value::Object(function),
                writable: true,
                enumerable: true,
                configurable: true,
            },
        )?;
    }
    let global = realm.global();
    realm.define_property(
        &global,
        "console",
        ferrite_script::PropertyDef::Data {
            value: Value::Object(console),
            writable: true,
            enumerable: false,
            configurable: true,
        },
    )
}

/// A console call in progress: counts nested calls and ends the count
/// when dropped.
struct Active {
    host: Rc<ScriptHost>,
}

impl Active {
    /// `None` when too many console calls are already printing.
    fn enter(realm: &mut dyn Realm) -> Result<Option<Self>, Throw> {
        let host = host(realm)?;
        let active = &host.bindings.console.active;
        if active.get() >= MAX_NESTED_CALLS {
            return Ok(None);
        }
        active.set(active.get() + 1);
        Ok(Some(Self { host }))
    }

    fn originals(&self) -> Rc<Originals> {
        self.host
            .bindings
            .console
            .originals
            .borrow()
            .clone()
            .unwrap_or_default()
    }

    /// Add `message` to the console, indented by the open groups.
    fn emit(&self, level: ConsoleLevel, message: &str) {
        let depth = self.host.bindings.console.group_depth.get().min(MAX_INDENT);
        if depth == 0 {
            self.host.console_message(level, message);
            return;
        }
        let indent = "  ".repeat(depth as usize);
        let mut text = String::with_capacity(message.len() + indent.len());
        for (i, line) in message.split('\n').enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str(&indent);
            text.push_str(line);
        }
        self.host.console_message(level, text);
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        let active = &self.host.bindings.console.active;
        active.set(active.get().saturating_sub(1));
    }
}

/// Console Standard §2.1 "Logger": nothing for no arguments, else the
/// Formatter and Printer's text at `level`.
fn logger(realm: &mut dyn Realm, level: ConsoleLevel, args: &[Value]) -> Result<Value, Throw> {
    if args.is_empty() {
        return Ok(Value::Undefined);
    }
    let Some(active) = Active::enter(realm)? else {
        return Ok(Value::Undefined);
    };
    let originals = active.originals();
    let message = format_message(realm, &originals, args);
    active.emit(level, &message);
    Ok(Value::Undefined)
}

fn log(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    logger(realm, ConsoleLevel::Log, args.args)
}

fn info(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    logger(realm, ConsoleLevel::Info, args.args)
}

fn warn(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    logger(realm, ConsoleLevel::Warn, args.args)
}

fn error(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    logger(realm, ConsoleLevel::Error, args.args)
}

fn debug(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    logger(realm, ConsoleLevel::Debug, args.args)
}

/// `dirxml(...data)`: the data, as `log()` prints it.
fn dirxml(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    logger(realm, ConsoleLevel::Log, args.args)
}

/// `table(tabularData, properties)`: printed like `log(tabularData)` —
/// the standard's fallback when the data is not shown as a table.
/// `properties` (the columns to show) has nothing to select from then.
fn table(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    logger(
        realm,
        ConsoleLevel::Log,
        args.args.get(..1).unwrap_or_default(),
    )
}

/// `assert(condition, ...data)`: when `condition` is falsy, an error
/// entry "Assertion failed" (followed by the data: prefixed to a leading
/// string as "Assertion failed: …").
fn assert(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    if boolean(args.arg(0)) {
        return Ok(Value::Undefined);
    }
    const MESSAGE: &str = "Assertion failed";
    let mut data: Vec<Value> = args.args.get(1..).unwrap_or_default().to_vec();
    match data.first_mut() {
        None => data.push(Value::String(MESSAGE.to_string())),
        Some(Value::String(first)) => *first = format!("{MESSAGE}: {first}"),
        Some(_) => data.insert(0, Value::String(format!("{MESSAGE}:"))),
    }
    logger(realm, ConsoleLevel::Error, &data)
}

/// `clear()`: empty the group stack. Entries already printed stay in the
/// buffer.
fn clear(realm: &mut dyn Realm, _args: &CallArgs<'_>) -> Result<Value, Throw> {
    let host = host(realm)?;
    host.bindings.console.group_depth.set(0);
    Ok(Value::Undefined)
}

/// `trace(...data)`: the formatted data (or "console.trace") followed by
/// the stack of the calling script.
fn trace(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Some(active) = Active::enter(realm)? else {
        return Ok(Value::Undefined);
    };
    let originals = active.originals();
    let mut message = if args.args.is_empty() {
        "console.trace".to_string()
    } else {
        format_message(realm, &originals, args.args)
    };
    let here = realm.new_error(ErrorKind::Error, "");
    let report = realm.error_report(&here);
    // The trace starts at the caller: `trace` itself (a native frame)
    // is not shown.
    let frames = stack_frames(report.stack.as_deref().unwrap_or_default());
    let callers = frames.iter().skip_while(|f| f.ends_with("(native)"));
    for frame in callers {
        message.push('\n');
        message.push_str(frame);
    }
    active.emit(ConsoleLevel::Log, &message);
    Ok(Value::Undefined)
}

/// `dir(item, options)`: `item` printed as an object (a string too is
/// shown as its value); `options` has no effect on a text console.
fn dir(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Some(active) = Active::enter(realm)? else {
        return Ok(Value::Undefined);
    };
    let originals = active.originals();
    let message = print_value(realm, &originals, args.arg(0));
    active.emit(ConsoleLevel::Log, &message);
    Ok(Value::Undefined)
}

/// A `DOMString label = "default"` argument.
fn label(realm: &mut dyn Realm, v: &Value) -> Result<String, Throw> {
    match v {
        Value::Undefined => Ok("default".to_string()),
        v => dom_string(realm, v),
    }
}

/// `count(label)`: how many times `count()` was called with `label`, as
/// "label: n".
fn count(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let label = label(realm, args.arg(0))?;
    let host = host(realm)?;
    let n = {
        let mut counts = host.bindings.console.counts.borrow_mut();
        match counts.get_mut(&label) {
            Some(n) => {
                *n = n.saturating_add(1);
                Some(*n)
            }
            None => counts.insert(&label, 1).then_some(1),
        }
    };
    let (level, message) = match n {
        Some(n) => (ConsoleLevel::Info, format!("{label}: {n}")),
        None => (
            ConsoleLevel::Warn,
            format!("Too many counters: '{label}' is not counted"),
        ),
    };
    logger(realm, level, &[Value::String(message)])
}

/// `countReset(label)`: restart `label`'s count (a warning if there is
/// none).
fn count_reset(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let label = label(realm, args.arg(0))?;
    let host = host(realm)?;
    let found = match host.bindings.console.counts.borrow_mut().get_mut(&label) {
        Some(n) => {
            *n = 0;
            true
        }
        None => false,
    };
    if found {
        return Ok(Value::Undefined);
    }
    let message = format!("Count for '{label}' does not exist");
    logger(realm, ConsoleLevel::Warn, &[Value::String(message)])
}

/// `group(...data)`: print the group label (the formatted data, or
/// "console.group") and indent what follows.
fn group(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    if args.args.is_empty() {
        logger(
            realm,
            ConsoleLevel::Log,
            &[Value::String("console.group".to_string())],
        )?;
    } else {
        logger(realm, ConsoleLevel::Log, args.args)?;
    }
    let host = host(realm)?;
    let depth = &host.bindings.console.group_depth;
    depth.set(depth.get().saturating_add(1));
    Ok(Value::Undefined)
}

/// `groupCollapsed(...data)`: `group()` (a text console shows no
/// expanded state).
fn group_collapsed(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    group(realm, args)
}

/// `groupEnd()`: close the innermost group, if any.
fn group_end(realm: &mut dyn Realm, _args: &CallArgs<'_>) -> Result<Value, Throw> {
    let host = host(realm)?;
    let depth = &host.bindings.console.group_depth;
    depth.set(depth.get().saturating_sub(1));
    Ok(Value::Undefined)
}

/// `time(label)`: start a timer (a warning if `label` already has one).
fn time(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let label = label(realm, args.arg(0))?;
    let host = host(realm)?;
    let now = window::now(&host);
    let message = {
        let mut timers = host.bindings.console.timers.borrow_mut();
        if timers.get_mut(&label).is_some() {
            Some(format!("Timer '{label}' already exists"))
        } else if !timers.insert(&label, now) {
            Some(format!("Too many timers: '{label}' is not started"))
        } else {
            None
        }
    };
    match message {
        Some(message) => logger(realm, ConsoleLevel::Warn, &[Value::String(message)]),
        None => Ok(Value::Undefined),
    }
}

/// Milliseconds with at most three decimals, trailing zeros dropped.
fn milliseconds(ms: f64) -> String {
    let text = format!("{ms:.3}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    text.to_string()
}

/// `timeLog(label, ...data)` and `timeEnd(label)`: "label: X ms" (and
/// the data), a warning if `label` has no timer.
fn report_timer(realm: &mut dyn Realm, args: &CallArgs<'_>, end: bool) -> Result<Value, Throw> {
    let label = label(realm, args.arg(0))?;
    let host = host(realm)?;
    let now = window::now(&host);
    let started = {
        let mut timers = host.bindings.console.timers.borrow_mut();
        if end {
            timers.remove(&label)
        } else {
            timers.get_mut(&label).map(|started| *started)
        }
    };
    let Some(started) = started else {
        let message = format!("Timer '{label}' does not exist");
        return logger(realm, ConsoleLevel::Warn, &[Value::String(message)]);
    };
    let elapsed = now.saturating_duration_since(started).as_secs_f64() * 1000.0;
    let Some(active) = Active::enter(realm)? else {
        return Ok(Value::Undefined);
    };
    // Printed without the Formatter: a `%` in the label is not a
    // specifier.
    let mut message = format!("{label}: {} ms", milliseconds(elapsed));
    if !end {
        let originals = active.originals();
        for v in args.args.iter().skip(1) {
            if message.len() > printer::MAX_OUTPUT {
                break;
            }
            message.push(' ');
            message.push_str(&print_value(realm, &originals, v));
        }
    }
    active.emit(ConsoleLevel::Info, &message);
    Ok(Value::Undefined)
}

fn time_log(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    report_timer(realm, args, false)
}

fn time_end(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    report_timer(realm, args, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_drop_trailing_zeros() {
        assert_eq!(milliseconds(0.0), "0");
        assert_eq!(milliseconds(1000.0), "1000");
        assert_eq!(milliseconds(1.5), "1.5");
        assert_eq!(milliseconds(0.12345), "0.123");
    }

    #[test]
    fn labels_are_bounded() {
        let mut labels = Labels::<u64>::default();
        for i in 0..MAX_LABELS {
            assert!(labels.insert(&i.to_string(), 0));
        }
        assert!(!labels.insert("one more", 0));
        assert!(labels.remove("0").is_some());
        assert!(labels.insert("one more", 0));
        let mut labels = Labels::<u64>::default();
        assert!(!labels.insert(&"x".repeat(MAX_LABEL_BYTES + 1), 0));
    }
}
