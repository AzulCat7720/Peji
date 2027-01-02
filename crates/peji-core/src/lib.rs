//! UI-agnostic interaction core for Peji.
//!
//! This crate owns viewport state, directory playlist state and command-bar
//! parsing. It has no dependency on egui/eframe or any other GUI library.

mod appearance;
mod command;
mod command_bar;
mod config;
mod context_menu;
mod drop_files;
mod input;
mod metadata;
mod metadata_edit;
mod metadata_writeback;
pub mod ocr;
mod page;
mod pdf_text;
mod playlist;
mod text_selection;
mod thumbnails;
mod viewport;

pub use appearance::{
    DEFAULT_THEME_COLOR, EdgeReveal, ThemeColor, ThemeMode, ToolbarMode, parse_hex_color,
};
pub use command::{
    CommandBarCommand, CommandParseError, ConfigCommand, HelpCommand, MetaCommand,
    NavigationCommand, OcrCommand, parse_command, parse_command_bar, parse_config_command,
    parse_help_command, parse_meta_command, parse_navigation_command, parse_ocr_command,
};
pub use command_bar::{
    COMMAND_DOCS, CommandDoc, CommandHistory, CommandLineEditor, CompletionSession,
    HISTORY_LIMIT, HistoryNavigator, command_docs, completion_candidates, find_command_doc,
    help_overview, help_topic,
};
pub use config::{
    Action, AliasMap, BindingSource, ConfigError, ConfigWarning, DEFAULT_HISTORY_LIMIT,
    DEFAULT_THUMBNAIL_CACHE_LIMIT, GeneralSettings, KeyBinding, KeyCode, LoadedConfig,
    MAX_HISTORY_LIMIT, MAX_THUMBNAIL_CACHE_LIMIT, MIN_HISTORY_LIMIT, MIN_THUMBNAIL_CACHE_LIMIT,
    ResolvedKeybindings, default_bindings, keybinding_conflict, load_config,
    parse_command_bar_with_aliases, remove_alias, render_default_config_toml, reset_all_keybindings,
    reset_keybinding, save_alias, set_history_limit, set_keybinding, set_metadata_backup,
    set_theme_color, set_theme_mode, set_thumbnail_cache_limit, set_thumbnails,
    set_toolbar_mode, write_default_config,
};
pub use context_menu::{
    ContextMenuAction, ContextMenuItem, ContextMenuState, context_menu_items,
};
pub use drop_files::{DropError, DroppedOpen, resolve_dropped_paths};
pub use input::ModifierTapTracker;
pub use metadata::{
    ExifInfo, FileBasicInfo, FileMetadata, GpsInfo, IptcInfo, MAX_METADATA_BLOCK_BYTES,
    MetadataError, MetadataField, MetadataSection, MetadataSource, XmpInfo, XmpSources,
    parse_metadata, read_metadata, sidecar_path_for,
};
pub use metadata_edit::{
    ApplyOutcome, Change, EditableField, EditableMetadata, MetadataEditError, MetadataEditor,
    MetadataPatch, UndoOutcome, UndoRecord, merge_sidecar_xmp,
};
pub use metadata_writeback::{
    BACKUP_SUFFIX, OperationKind, OperationOutcome, PendingOperation, RestoreOutcome, RestorePlan,
    SidecarRemoveOutcome, SidecarRemovePlan, WritebackError, WritebackFormat, WritebackManager,
    WritebackOutcome, WritebackPlan, WritebackPreview, WritebackSettings, WritebackStage,
    backup_path_for, execute_operation,
};
pub use ocr::{
    CroppedOcrRegion, DEFAULT_OCR_CONFIDENCE_THRESHOLD, FakeOcrBackend, OcrBackend,
    OcrDetectorSpec, OcrDictFormat, OcrDownloadProgress, OcrError, OcrImageRegion, OcrModelFile,
    OcrLineBox, OcrPageProgress, OcrPageStage, OcrPaths, OcrPipelineSpec, OcrPlan,
    OcrPlanListing, OcrPlanStatus, OcrRecognition, OcrRecognizerSpec, OcrRegistry, OcrScript,
    OcrService, OcrSettings, OcrTile, OcrUseOutcome, PageOcrDecision, PpOcrBackend,
    builtin_ocr_plans, crop_doc_region, determine_plan_status, download_and_install_plan,
    download_and_install_plan_cancellable, filter_spans_by_confidence, format_size,
    map_region_spans_to_doc_space, merge_line_boxes, page_ocr_decision, parse_character_dict,
    parse_character_dict_with_format, pixel_box_to_doc_rect, plan_directory, plan_ocr_tiles,
};
pub use page::PageCursor;
pub use pdf_text::{
    pdf_char_to_text_span, pdf_point_to_doc_point, pdf_rect_to_doc_rect, pdf_text_span,
};
pub use playlist::{Playlist, TIER1_EXTENSIONS, is_tier1_path, natural_cmp};
pub use text_selection::{
    TextSelection, assemble_text_in_reading_order, view_to_doc,
};
pub use thumbnails::{
    LARGE_DIRECTORY_THRESHOLD, ThumbnailCache, thumbnail_load_range, visible_thumbnail_range,
};
pub use viewport::{MAX_SCALE, MIN_SCALE, Rotation, ViewRect, Viewport, ViewportOutput};
