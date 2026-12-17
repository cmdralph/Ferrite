//! Messages between the browser and its renderer processes
//! (ARCHITECTURE.md §3b): a compact binary [serde](serde) format
//! ([`codec`]) and length-prefixed [`framing`] over any byte stream.
//!
//! The browser reads what a renderer wrote as hostile input. Decoding never
//! panics, never trusts an announced length (a sequence reserves room for at
//! most as many elements as bytes remain, and serde caps that at 1 MiB per
//! sequence), and rejects anything that is not exactly one value. What a decoded value *means* (finite
//! floats, balanced display lists, permitted origins) is for the receiver to
//! check.

#![forbid(unsafe_code)]

pub mod codec;
mod de;
pub mod framing;
mod ser;

pub use codec::{CodecError, from_bytes, to_bytes, to_writer_buf};
pub use framing::{
    MAX_MESSAGE_BYTES, expect_handshake, read_message, write_handshake, write_message,
};
