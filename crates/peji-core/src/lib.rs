//! UI-agnostic interaction core for Peji.
//!
//! This crate owns viewport state, directory playlist state and command-bar
//! parsing. It has no dependency on egui/eframe or any other GUI library.

mod command;
pub mod ocr;
mod page;
mod pdf_text;
mod playlist;
mod text_selection;
mod viewport;

pub use command::{
    CommandBarCommand, CommandParseError, OcrCommand, parse_command, parse_command_bar,
    parse_ocr_command,
};
pub use ocr::{
    FakeOcrBackend, OcrBackend, OcrDownloadProgress, OcrError, OcrImageRegion, OcrModelFile,
    OcrPaths, OcrPlan, OcrPlanListing, OcrPlanStatus, OcrRegistry, OcrService, OcrSettings,
    OcrUseOutcome, builtin_ocr_plans, determine_plan_status, download_and_install_plan,
    plan_directory,
};
pub use page::PageCursor;
pub use pdf_text::{
    pdf_char_to_text_span, pdf_point_to_doc_point, pdf_rect_to_doc_rect, pdf_text_span,
};
pub use playlist::{Playlist, TIER1_EXTENSIONS, is_tier1_path, natural_cmp};
pub use text_selection::{
    TextSelection, assemble_text_in_reading_order, view_to_doc,
};
pub use viewport::{MAX_SCALE, MIN_SCALE, Rotation, ViewRect, Viewport, ViewportOutput};
