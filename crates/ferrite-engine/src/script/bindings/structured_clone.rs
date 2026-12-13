//! Structured cloning (HTML §2.7 "safe passing of structured data"):
//! values serialized to a form that holds no JavaScript handles, so it can
//! outlive its realm (`history.state` survives a reload) and be
//! deserialized into another one.

use ferrite_script::{Realm, Throw, Value};

use super::dom_exception::dom_exception;

/// A serialized value (HTML §2.7.3 "StructuredSerializeInternal").
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Serialized(Record);

#[derive(Clone, Debug, PartialEq)]
enum Record {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
}

impl Serialized {
    /// The memory the serialized value holds, in bytes (what
    /// `history.state` is bounded by).
    pub(crate) fn byte_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + match &self.0 {
                Record::String(s) => s.len(),
                _ => 0,
            }
    }
}

/// HTML §2.7.5 "StructuredSerializeForStorage". A "DataCloneError"
/// `DOMException` for a value that cannot be serialized.
pub(crate) fn serialize(realm: &mut dyn Realm, value: &Value) -> Result<Serialized, Throw> {
    let record = match value {
        Value::Undefined => Record::Undefined,
        Value::Null => Record::Null,
        Value::Bool(b) => Record::Bool(*b),
        Value::Number(n) => Record::Number(*n),
        Value::String(s) => Record::String(s.clone()),
        Value::Object(_) | Value::Other(_) => {
            let message = "The value could not be cloned.";
            return Err(dom_exception(realm, "DataCloneError", message));
        }
    };
    Ok(Serialized(record))
}

/// HTML §2.7.6 "StructuredDeserialize": a new value in `realm`.
pub(crate) fn deserialize(_realm: &mut dyn Realm, serialized: &Serialized) -> Result<Value, Throw> {
    Ok(match &serialized.0 {
        Record::Undefined => Value::Undefined,
        Record::Null => Value::Null,
        Record::Bool(b) => Value::Bool(*b),
        Record::Number(n) => Value::Number(*n),
        Record::String(s) => Value::String(s.clone()),
    })
}
