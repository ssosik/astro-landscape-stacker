//! Stacking algorithms on in-memory image buffers. No file I/O, no async: callers (the `cli`
//! and the `server`) decode inputs with `imageio` and hand this crate plain buffers.
//!
//! The pipeline is a port of `reference/python/milky_way_stack.py`; see `PLAN.md` for the
//! stage-by-stage mapping.

pub mod blur;
pub mod combine;
pub mod ecc;
pub mod edits;
pub mod filters;
pub mod ground;
pub mod homography;
pub mod hotpix;
pub mod image;
pub mod label;
pub mod layers;
pub mod linalg;
pub mod mask;
pub mod matte;
pub mod morph;
pub mod phasecorr;
pub mod pipeline;
pub mod plane;
pub mod regions;
pub mod resize;
pub mod stack;
pub mod starless;
pub mod stars;
pub mod stats;
pub mod store;
pub mod warp;

pub use image::Image;
pub use plane::{Mask, Plane};
