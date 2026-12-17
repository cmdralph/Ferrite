//! Decoded raster images shared by layout (intrinsic sizes), paint
//! (display-list image table) and the compositors.

use serde::de::{self, Deserializer};
use serde::ser::{SerializeStruct, Serializer};
use serde::{Deserialize, Serialize};

/// Identifies a decoded image (per document; allocated by the engine's image cache).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ImageKey(pub u64);

/// A decoded raster image: straight-alpha RGBA8, row-major, no padding.
///
/// Serialized with the pixels as one byte string. Decoding checks that
/// the size is not zero and the pixels fill it exactly (see
/// [`ImageData::new`]); nothing is allocated from the dimensions.
#[derive(Debug, PartialEq)]
pub struct ImageData {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl ImageData {
    /// Returns `None` when the buffer length doesn't match the dimensions.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        (rgba.len() == expected && width > 0 && height > 0).then_some(Self {
            width,
            height,
            rgba,
        })
    }
}

/// Byte strings for `#[serde(with = ...)]` and hand-written impls: bytes go
/// out as one byte string; coming in, they are collected from a byte string
/// or (for formats that have none) a sequence of numbers, never allocating
/// from an announced length.
pub mod bytes {
    use std::fmt;

    use serde::de::{self, Deserializer, SeqAccess, Visitor};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct BytesVisitor;
        impl<'de> Visitor<'de> for BytesVisitor {
            type Value = Vec<u8>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a byte string")
            }

            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }

            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
                Ok(v)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
                let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                while let Some(byte) = seq.next_element::<u8>()? {
                    bytes.push(byte);
                }
                Ok(bytes)
            }
        }
        deserializer.deserialize_byte_buf(BytesVisitor)
    }
}

/// Serializes a byte slice as a byte string.
struct ByteString<'a>(&'a [u8]);

impl Serialize for ByteString<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        bytes::serialize(self.0, serializer)
    }
}

impl Serialize for ImageData {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut image = serializer.serialize_struct("ImageData", 3)?;
        image.serialize_field("width", &self.width)?;
        image.serialize_field("height", &self.height)?;
        image.serialize_field("rgba", &ByteString(&self.rgba))?;
        image.end()
    }
}

/// Owned bytes, deserialized with [`bytes::deserialize`].
struct OwnedBytes(Vec<u8>);

impl<'de> Deserialize<'de> for OwnedBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        bytes::deserialize(deserializer).map(OwnedBytes)
    }
}

impl<'de> Deserialize<'de> for ImageData {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename = "ImageData")]
        struct Wire {
            width: u32,
            height: u32,
            rgba: OwnedBytes,
        }
        let Wire {
            width,
            height,
            rgba: OwnedBytes(rgba),
        } = Wire::deserialize(deserializer)?;
        let len = rgba.len();
        ImageData::new(width, height, rgba).ok_or_else(|| {
            de::Error::custom(format!(
                "{len} pixel bytes do not fill an image of {width}x{height}"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_checks_the_pixel_count() {
        assert!(ImageData::new(2, 1, vec![0; 8]).is_some());
        assert!(ImageData::new(2, 1, vec![0; 7]).is_none());
        assert!(ImageData::new(0, 1, Vec::new()).is_none());
        assert!(ImageData::new(u32::MAX, u32::MAX, vec![0; 4]).is_none());
    }
}
