//! Pluggable OCR backend contract and scheme management skeleton.
//!
//! This slice intentionally does **not** include a real OCR engine or model
//! inference. It defines the backend boundary, the built-in scheme registry,
//! model directory/status rules, background download + SHA-256 verification,
//! and persisted OCR settings. The UI shell only calls into this module.

mod backend;
mod download;
mod page;
mod ppocr;
mod region;
mod registry;
mod service;
mod settings;
mod storage;

pub use backend::{
    FakeOcrBackend, OcrBackend, OcrError, OcrImageRegion, filter_spans_by_confidence,
};
pub use download::{
    OcrDownloadProgress, download_and_install_plan, download_and_install_plan_cancellable,
};
pub use page::{
    OcrLineBox, OcrPageProgress, OcrPageStage, OcrTile, PageOcrDecision, merge_line_boxes,
    page_ocr_decision, pixel_box_to_doc_rect, plan_ocr_tiles,
};
pub use ppocr::{
    DEFAULT_OCR_CONFIDENCE_THRESHOLD, PpOcrBackend, parse_character_dict,
    parse_character_dict_with_format,
};
pub use region::{CroppedOcrRegion, crop_doc_region, map_region_spans_to_doc_space};
pub use registry::{
    OcrDetectorSpec, OcrDictFormat, OcrModelFile, OcrPipelineSpec, OcrPlan, OcrRecognizerSpec,
    OcrRegistry, OcrScript, builtin_ocr_plans,
};
pub use service::{OcrPaths, OcrPlanListing, OcrRecognition, OcrService, OcrUseOutcome};
pub use settings::OcrSettings;
pub use storage::{OcrPlanStatus, determine_plan_status, format_size, plan_directory};
