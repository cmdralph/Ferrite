//! The message format. Both ends are the same executable, so it carries no
//! names, types or versions:
//!
//! | Value | Encoding |
//! |---|---|
//! | `bool`, `u8`, `i8` | one byte |
//! | `u16`–`u64`, `char`, lengths, variant indices | LEB128, at most 10 bytes |
//! | `i16`–`i64` | zigzag, then LEB128 |
//! | `f32`, `f64` | little-endian bits |
//! | strings, byte strings | length, bytes |
//! | `Option` | `0`, or `1` and the value |
//! | sequences, maps | length, elements |
//! | structs, tuples | fields in order |
//! | enums | variant index, fields |
//!
//! Types that need a self-describing format (`#[serde(untagged)]`, `flatten`,
//! `skip_serializing_if`) do not survive it: the first two fail, the last one
//! shifts every later field, so message types must not use them.

use serde::{Deserialize, Serialize};

use crate::de::Decoder;
use crate::ser::Encoder;

/// Why a value could not be encoded or decoded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    /// The input ended inside a value.
    #[error("the message ends inside a value")]
    UnexpectedEnd,
    /// Bytes are left over after the value.
    #[error("{0} bytes follow the value")]
    TrailingBytes(usize),
    /// An integer is out of its type's range or longer than it can be.
    #[error("an integer is out of range")]
    IntegerOverflow,
    /// A length exceeds what the rest of the message can hold.
    #[error("a length exceeds the rest of the message")]
    LengthOverflow,
    /// A byte that is neither 0 nor 1 for a `bool` or `Option`.
    #[error("invalid tag byte {0}")]
    InvalidTag(u8),
    /// A string is not UTF-8.
    #[error("a string is not valid UTF-8")]
    InvalidUtf8,
    /// A `char` is not a Unicode scalar value.
    #[error("invalid character")]
    InvalidChar,
    /// Values nest deeper than any message type does.
    #[error("values nest too deeply")]
    TooDeep,
    /// The type needs something the format does not offer.
    #[error("unsupported by the message format: {0}")]
    Unsupported(&'static str),
    /// Reported by a type's own `Serialize` or `Deserialize`.
    #[error("{0}")]
    Custom(String),
}

impl serde::ser::Error for CodecError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

impl serde::de::Error for CodecError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

/// Encode `value` into a new buffer.
pub fn to_bytes<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    to_writer_buf(value, &mut out)?;
    Ok(out)
}

/// Append the encoding of `value` to `out`. After an error `out` holds a
/// partial encoding.
pub fn to_writer_buf<T: Serialize + ?Sized>(
    value: &T,
    out: &mut Vec<u8>,
) -> Result<(), CodecError> {
    value.serialize(&mut Encoder { out })
}

/// Decode exactly one value from `input`.
pub fn from_bytes<'de, T: Deserialize<'de>>(input: &'de [u8]) -> Result<T, CodecError> {
    let mut decoder = Decoder::new(input);
    let value = T::deserialize(&mut decoder)?;
    match decoder.remaining() {
        0 => Ok(value),
        left => Err(CodecError::TrailingBytes(left)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fmt::Debug;
    use std::net::SocketAddr;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::de::Decoder;

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    enum Shape {
        Unit,
        New(String),
        Tuple(u8, i64),
        Struct { a: Option<f32>, b: Vec<u32> },
    }

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct Everything {
        flag: bool,
        small: (u8, i8, u16, i16),
        large: (u32, i32, u64, i64),
        floats: (f32, f64),
        letter: char,
        text: String,
        nothing: (),
        shapes: Vec<Shape>,
        table: BTreeMap<u64, String>,
        when: SystemTime,
        span: Duration,
        peer: Option<SocketAddr>,
    }

    fn sample() -> Everything {
        Everything {
            flag: true,
            small: (u8::MAX, i8::MIN, u16::MAX, i16::MIN),
            large: (u32::MAX, i32::MIN, u64::MAX, i64::MIN),
            floats: (-0.0, f64::MAX),
            letter: '🦀',
            text: "grüße".into(),
            nothing: (),
            shapes: vec![
                Shape::Unit,
                Shape::New(String::new()),
                Shape::Tuple(7, -1),
                Shape::Struct {
                    a: Some(1.5),
                    b: vec![0, 127, 128, 300],
                },
            ],
            table: BTreeMap::from([(1, "one".into()), (900, "nine hundred".into())]),
            when: SystemTime::UNIX_EPOCH + Duration::new(1_800_000_000, 5),
            span: Duration::from_millis(1234),
            peer: Some(SocketAddr::from(([127, 0, 0, 1], 443))),
        }
    }

    fn round_trip<T>(value: &T)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + Debug,
    {
        let bytes = to_bytes(value).unwrap();
        assert_eq!(&from_bytes::<T>(&bytes).unwrap(), value);
    }

    #[test]
    fn values_round_trip() {
        round_trip(&sample());
        round_trip(&Some(Some(())));
        round_trip(&Vec::<String>::new());
        for n in [0, 1, 127, 128, 16_383, 16_384, u64::MAX - 1, u64::MAX] {
            round_trip(&n);
        }
        for n in [0, -1, 1, 63, 64, -64, -65, i64::MAX, i64::MIN] {
            round_trip(&n);
        }
    }

    #[test]
    fn the_encoding_is_compact() {
        assert_eq!(to_bytes(&5u64).unwrap(), [5]);
        assert_eq!(to_bytes(&300u32).unwrap(), [0xac, 2]);
        assert_eq!(to_bytes(&-1i32).unwrap(), [1]);
        assert_eq!(to_bytes("ab").unwrap(), [2, b'a', b'b']);
        assert_eq!(to_bytes(&Shape::Tuple(9, 0)).unwrap(), [2, 9, 0]);
    }

    #[test]
    fn every_truncation_and_extension_fails_cleanly() {
        let bytes = to_bytes(&sample()).unwrap();
        for end in 0..bytes.len() {
            assert!(from_bytes::<Everything>(&bytes[..end]).is_err(), "{end}");
        }
        let mut longer = bytes;
        longer.push(0);
        assert_eq!(
            from_bytes::<Everything>(&longer),
            Err(CodecError::TrailingBytes(1))
        );
    }

    #[test]
    fn corrupt_bytes_never_panic() {
        let bytes = to_bytes(&sample()).unwrap();
        for at in 0..bytes.len() {
            for value in [0, 1, 2, 0x7f, 0x80, 0xff] {
                let mut broken = bytes.clone();
                broken[at] = value;
                let _ = from_bytes::<Everything>(&broken);
            }
        }
    }

    #[test]
    fn announced_lengths_are_not_trusted() {
        // 2^62 elements announced, none there.
        let mut huge = Vec::new();
        to_writer_buf(&(1u64 << 62), &mut huge).unwrap();
        assert_eq!(
            from_bytes::<Vec<u64>>(&huge),
            Err(CodecError::LengthOverflow)
        );
        assert_eq!(from_bytes::<String>(&huge), Err(CodecError::LengthOverflow));
        // Elements of no size would loop without reading anything.
        assert_eq!(
            from_bytes::<Vec<()>>(&huge),
            Err(CodecError::LengthOverflow)
        );
    }

    /// What a visitor learns about a sequence or map before it reads any
    /// element: the size hint serde sizes `Vec::with_capacity` from.
    struct Hint(Option<usize>);

    impl<'de> serde::de::Visitor<'de> for Hint {
        type Value = Hint;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a sequence or a map")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, seq: A) -> Result<Hint, A::Error> {
            Ok(Hint(seq.size_hint()))
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Hint, A::Error> {
            Ok(Hint(map.size_hint()))
        }
    }

    #[test]
    fn what_a_decoder_may_reserve_is_bounded_by_the_bytes_left() {
        use serde::Deserializer;

        // Whatever length the message announces, the hint (serde caps what
        // it reserves further, at 1 MiB) never exceeds the bytes that
        // follow, so a decoded value is at most `size_of::<element>()`
        // times the message, and an announced length with no elements
        // behind it reserves nothing.
        for announced in [
            0u64,
            1,
            5,
            127,
            128,
            4_000,
            4_001,
            1 << 20,
            1 << 62,
            u64::MAX,
        ] {
            for filler in [0usize, 1, 5, 127, 4_000] {
                let mut input = to_bytes(&announced).unwrap();
                input.resize(input.len() + filler, 0);
                for map in [false, true] {
                    let mut decoder = Decoder::new(&input);
                    let result = if map {
                        (&mut decoder).deserialize_map(Hint(None))
                    } else {
                        (&mut decoder).deserialize_seq(Hint(None))
                    };
                    match result {
                        Ok(Hint(Some(hint))) => {
                            assert!(
                                hint as u64 <= filler as u64 && hint as u64 == announced,
                                "{announced} announced, {filler} bytes follow, hint {hint}"
                            );
                            assert_eq!(decoder.remaining(), filler);
                        }
                        Ok(Hint(None)) => panic!("a decoder offers no hint"),
                        Err(e) => {
                            assert_eq!(e, CodecError::LengthOverflow);
                            assert!(announced > filler as u64, "{announced} / {filler}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn nested_announced_lengths_with_no_elements_fail_cleanly() {
        // Four levels of `Vec`, each announcing as many elements as bytes
        // remain, with elements of 1 to 10 bytes each: no level finds what
        // it announced, so decoding ends in an error.
        let mut input = Vec::new();
        to_writer_buf(&4_000u64, &mut input).unwrap();
        input.resize(4_001, 0x7f);
        assert!(from_bytes::<Vec<Vec<Vec<Vec<u64>>>>>(&input).is_err());
        let mut input = Vec::new();
        to_writer_buf(&4_000u64, &mut input).unwrap();
        input.resize(4_002, 0x7f);
        assert!(from_bytes::<Vec<Vec<Vec<Vec<String>>>>>(&input).is_err());
    }

    #[test]
    fn malformed_scalars_are_rejected() {
        assert_eq!(from_bytes::<bool>(&[2]), Err(CodecError::InvalidTag(2)));
        assert_eq!(
            from_bytes::<Option<u8>>(&[9, 1]),
            Err(CodecError::InvalidTag(9))
        );
        assert_eq!(
            from_bytes::<u16>(&[0xff, 0xff, 4]),
            Err(CodecError::IntegerOverflow)
        );
        assert_eq!(
            from_bytes::<u64>(&[0xff; 11]),
            Err(CodecError::IntegerOverflow)
        );
        assert_eq!(
            from_bytes::<String>(&[1, 0xff]),
            Err(CodecError::InvalidUtf8)
        );
        let surrogate = to_bytes(&0xd800u32).unwrap();
        assert_eq!(from_bytes::<char>(&surrogate), Err(CodecError::InvalidChar));
        assert!(from_bytes::<Shape>(&[4]).is_err(), "no such variant");
    }

    #[test]
    fn recursion_is_bounded() {
        #[derive(Debug, Serialize, Deserialize)]
        struct Nested(Option<Box<Nested>>);
        // Each 1 opens another level.
        assert!(matches!(
            from_bytes::<Nested>(&[1; 100_000]),
            Err(CodecError::TooDeep)
        ));
    }
}
