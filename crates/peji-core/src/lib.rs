//! UI-agnostic interaction core for Peji.
//!
//! This crate owns viewport state and coordinate transforms only. It has no
//! dependency on egui/eframe or any other GUI library.

mod viewport;

pub use viewport::{MAX_SCALE, MIN_SCALE, Rotation, ViewRect, Viewport, ViewportOutput};
