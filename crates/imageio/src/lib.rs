//! Image input and output: raw/DNG decoding, TIFF read/write and ICC tone curves, all to and
//! from `engine::Image` (linear float).

pub mod batch;
pub mod color;
pub mod discover;
pub mod icc;
pub mod meta;
pub mod out;
pub mod raw;
pub mod tiff;
pub mod tiles;

use std::path::Path;

use anyhow::Result;
use engine::Image;

pub use raw::{RawInfo, decode_raw};
pub use tiff::{
    Encoding16, ReadAs, read_mask, read_tiff, write_gray8, write_mask, write_tiff_f32, write_tiff16,
};

/// Load any supported frame as linear float RGB: TIFFs through their profile, everything else
/// through the raw decoder.
pub fn load_image(path: &Path, read_as: ReadAs) -> Result<Image> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "tif" || ext == "tiff" { Ok(read_tiff(path, read_as)?.image) } else { Ok(decode_raw(path)?.0) }
}
