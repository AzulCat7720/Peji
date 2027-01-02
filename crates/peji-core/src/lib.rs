//! UI-agnostic interaction core for Peji.
//!
//! This crate owns viewport state, directory playlist state and command-bar
//! parsing. It has no dependency on egui/eframe or any other GUI library.

mod command;
mod page;
mod playlist;
mod viewport;

pub use command::{CommandParseError, parse_command};
pub use page::PageCursor;
pub use playlist::{Playlist, TIER1_EXTENSIONS, is_tier1_path, natural_cmp};
pub use viewport::{MAX_SCALE, MIN_SCALE, Rotation, ViewRect, Viewport, ViewportOutput};
