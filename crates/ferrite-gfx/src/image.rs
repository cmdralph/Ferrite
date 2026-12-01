//! Decoded raster images shared by layout (intrinsic sizes), paint
//! (display-list image table) and the compositors.

use serde::{Deserialize, Serialize};

/// Identifies a decoded image (per document; allocated by the engine's image cache).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ImageKey(pub u64);

/// A decoded raster image: straight-alpha RGBA8, row-major, no padding.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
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
