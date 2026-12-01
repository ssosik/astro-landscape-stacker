//! Region compositing and per-region adjustments (milestone M4).
//!
//! This crate compiles both natively (full-resolution export on the server) and to wasm32
//! (live preview on a proxy in the browser), so the preview matches the export. Keep it free
//! of threads, file I/O and native-only dependencies.
//!
//! The first piece to land here is the port of `reference/python/composite_layers.py`
//! (stage 15 in PLAN.md): recombining the sky and ground layers through the matte, in
//! linear light.
