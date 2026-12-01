//! Stacking algorithms on in-memory image buffers. No file I/O, no async: callers (the `cli`
//! and the `server`) decode inputs with `imageio` and hand this crate plain buffers.
//!
//! The pipeline is a port of `reference/python/milky_way_stack.py`; see `PLAN.md` for the
//! stage-by-stage mapping.

pub mod blur;
pub mod filters;
pub mod hotpix;
pub mod image;
pub mod label;
pub mod mask;
pub mod morph;
pub mod plane;
pub mod resize;
pub mod stats;

pub use image::Image;
pub use plane::{Mask, Plane};
