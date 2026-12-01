//! Ferrite's HTML parser, implemented against the WHATWG HTML Living Standard §13.
//!
//! Module ownership:
//! - [`tokenizer`]: §13.2.5 tokenization (+ named character references)
//! - [`tree_builder`]: §13.2.6 tree construction, §13.4 fragment parsing
//! - [`encoding`]: §13.2.3 encoding sniffing and decoding to UTF-8
//! - [`serialize`]: §13.3 fragment serialization (`innerHTML` getter)
//! - [`parser`]: streaming driver + the public `parse_*` entry points

pub mod encoding;
pub mod parser;
pub mod serialize;
pub mod tokenizer;
pub mod tree_builder;
