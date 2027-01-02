mod fonts;
mod image_source;
mod metadata_worker;
mod ocr_worker;
mod pdf_source;
mod platform;
mod render_plan;
mod svg_source;
mod svg_text;
mod tool_resolver;
mod writeback_worker;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use core_types::{Command, DocPoint, DocRect, DocSize, DocToViewMatrix, TextSpan, ViewPoint};
use eframe::egui;
use image_source::{DecodedImage, load_raster};
use metadata_worker::MetadataLoader;
use ocr_worker::{OcrJobResult, OcrWorker};
use pdf_source::{
    INITIAL_PDF_SCALE, PdfSource, extract_pdf_page_text, is_pdf_path, load_pdf_document,
    render_pdf_page,
};
use peji_core::{
    Action, CommandBarCommand, ConfigCommand, FileMetadata, KeyBinding, KeyCode, LoadedConfig,
    MetaCommand, MetadataEditError, MetadataEditor, MetadataPatch, MetadataSource, OcrCommand,
    OcrError, OcrService, OperationKind, OperationOutcome, PageCursor, Playlist, TextSelection,
    UndoRecord, Viewport, WritebackManager, crop_doc_region, load_config,
    parse_command_bar_with_aliases, view_to_doc, write_default_config,
};
use render_plan::plan_render;
use svg_source::{
    INITIAL_SVG_SCALE, SvgDocument, is_svg_path, load_svg_document, render_svg_document,
};
use writeback_worker::WritebackWorker;

const COMMAND_HINT: &str =
    "next | prev | zoom <factor> | page <number> | copy | meta [copy|gps|diff|apply [--dry-run]|discard|undo] | meta set <field> <value> | meta tag add|remove <tag> | meta unset <field> | meta writeback [--dry-run|confirm|cancel] | meta restore [confirm|cancel] | meta sidecar remove [confirm|cancel] | fit | rot | ocr on|off|list|use <scheme> | config path|show|init | reload | quit";
const STATUS_MESSAGE_DURATION: Duration = Duration::from_secs(3);

/// The command bar opens on the typed `/` character, not on a physical key.
///
/// Matching the text event keeps Shift-layout `/` combinations and the keypad
/// `/` working consistently across platforms and keyboard layouts.
#[cfg(test)]
fn is_command_bar_trigger_event(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Text(text) if text == "/")
}

/// Translate one core key code into the egui key used by input events.
fn egui_key_for(key: KeyCode) -> Option<egui::Key> {
    Some(match key {
        KeyCode::Char(c) => match c.to_ascii_uppercase() {
            'A' => egui::Key::A,
            'B' => egui::Key::B,
            'C' => egui::Key::C,
            'D' => egui::Key::D,
            'E' => egui::Key::E,
            'F' => egui::Key::F,
            'G' => egui::Key::G,
            'H' => egui::Key::H,
            'I' => egui::Key::I,
            'J' => egui::Key::J,
            'K' => egui::Key::K,
            'L' => egui::Key::L,
            'M' => egui::Key::M,
            'N' => egui::Key::N,
            'O' => egui::Key::O,
            'P' => egui::Key::P,
            'Q' => egui::Key::Q,
            'R' => egui::Key::R,
            'S' => egui::Key::S,
            'T' => egui::Key::T,
            'U' => egui::Key::U,
            'V' => egui::Key::V,
            'W' => egui::Key::W,
            'X' => egui::Key::X,
            'Y' => egui::Key::Y,
            'Z' => egui::Key::Z,
            '0' => egui::Key::Num0,
            '1' => egui::Key::Num1,
            '2' => egui::Key::Num2,
            '3' => egui::Key::Num3,
            '4' => egui::Key::Num4,
            '5' => egui::Key::Num5,
            '6' => egui::Key::Num6,
            '7' => egui::Key::Num7,
            '8' => egui::Key::Num8,
            '9' => egui::Key::Num9,
            '+' => egui::Key::Plus,
            '-' => egui::Key::Minus,
            '/' => egui::Key::Slash,
            '.' => egui::Key::Period,
            ',' => egui::Key::Comma,
            ';' => egui::Key::Semicolon,
            '\'' => egui::Key::Quote,
            '=' => egui::Key::Equals,
            ':' => egui::Key::Colon,
            '\\' => egui::Key::Backslash,
            '|' => egui::Key::Pipe,
            '?' => egui::Key::Questionmark,
            '!' => egui::Key::Exclamationmark,
            '[' => egui::Key::OpenBracket,
            ']' => egui::Key::CloseBracket,
            '{' => egui::Key::OpenCurlyBracket,
            '}' => egui::Key::CloseCurlyBracket,
            '`' => egui::Key::Backtick,
            _ => return None,
        },
        KeyCode::Enter => egui::Key::Enter,
        KeyCode::Escape => egui::Key::Escape,
        KeyCode::Tab => egui::Key::Tab,
        KeyCode::Backspace => egui::Key::Backspace,
        KeyCode::Delete => egui::Key::Delete,
        KeyCode::Insert => egui::Key::Insert,
        KeyCode::Home => egui::Key::Home,
        KeyCode::End => egui::Key::End,
        KeyCode::PageUp => egui::Key::PageUp,
        KeyCode::PageDown => egui::Key::PageDown,
        KeyCode::Up => egui::Key::ArrowUp,
        KeyCode::Down => egui::Key::ArrowDown,
        KeyCode::Left => egui::Key::ArrowLeft,
        KeyCode::Right => egui::Key::ArrowRight,
        KeyCode::Space => egui::Key::Space,
        KeyCode::F1 => egui::Key::F1,
        KeyCode::F2 => egui::Key::F2,
        KeyCode::F3 => egui::Key::F3,
        KeyCode::F4 => egui::Key::F4,
        KeyCode::F5 => egui::Key::F5,
        KeyCode::F6 => egui::Key::F6,
        KeyCode::F7 => egui::Key::F7,
        KeyCode::F8 => egui::Key::F8,
        KeyCode::F9 => egui::Key::F9,
        KeyCode::F10 => egui::Key::F10,
        KeyCode::F11 => egui::Key::F11,
        KeyCode::F12 => egui::Key::F12,
    })
}

/// Map config `Ctrl` to egui's cross-platform COMMAND shortcut modifier,
/// matching the pre-config `Ctrl+C` handling.
fn egui_modifiers_for(binding: &KeyBinding) -> egui::Modifiers {
    egui::Modifiers {
        alt: binding.alt,
        ctrl: false,
        shift: binding.shift,
        mac_cmd: false,
        command: binding.ctrl,
    }
}

fn binding_matches_text(binding: &KeyBinding, text: &str) -> bool {
    if binding.ctrl || binding.alt {
        return false;
    }
    let KeyCode::Char(c) = binding.key else {
        return false;
    };
    if c.is_ascii_alphabetic() {
        text.eq_ignore_ascii_case(&c.to_string())
    } else {
        text == c.to_string()
    }
}

/// Wait until zoom input settles before re-rasterizing an SVG or PDF page. The
/// timer is driven by `request_repaint_after`, so the app stays idle when not
/// zooming.
const RERENDER_DEBOUNCE: Duration = Duration::from_millis(180);

fn main() -> eframe::Result {
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Peji",
        options,
        Box::new(move |cc| Ok(Box::new(PejiApp::new(path, cc)))),
    )
}

#[derive(Default)]
struct CommandBar {
    open: bool,
    input: String,
    error: Option<String>,
    focus_requested: bool,
}

impl CommandBar {
    fn activate(&mut self) {
        self.open = true;
        self.input.clear();
        self.error = None;
        self.focus_requested = true;
    }

    fn close(&mut self) {
        self.open = false;
        self.input.clear();
        self.error = None;
        self.focus_requested = false;
    }
}

struct StatusMessage {
    text: String,
    expires_at: Instant,
}

struct LoadedImage {
    texture: egui::TextureHandle,
    /// CPU pixels backing the current texture, used to crop OCR selections.
    pixels: Arc<DecodedImage>,
    /// Logical document size in `DocSpace`.
    size: DocSize,
    /// Pixel dimensions of the texture currently uploaded to the GPU.
    pixel_width: u32,
    pixel_height: u32,
    /// Present for SVG documents so they can be re-rasterized on zoom.
    svg: Option<Arc<SvgDocument>>,
    /// Present for PDF documents so pages can be re-rendered on zoom/page change.
    pdf: Option<Arc<PdfSource>>,
    /// Whether this page/document has a native vector text layer (as opposed
    /// to OCR spans injected into `TextSelection`).
    native_text_layer: bool,
    /// Friendly notice such as a pixel-limit warning.
    notice: Option<String>,
}

enum JobOutcome {
    Document {
        image: DecodedImage,
        size: DocSize,
        svg: Option<Arc<SvgDocument>>,
        pdf: Option<Arc<PdfSource>>,
        text_spans: Vec<TextSpan>,
        notice: Option<String>,
    },
    Rerender {
        image: DecodedImage,
        size: DocSize,
        notice: Option<String>,
        reset_viewport: bool,
        text_spans: Option<Vec<TextSpan>>,
    },
}

struct LoadResult {
    id: u64,
    path: PathBuf,
    outcome: Result<JobOutcome, String>,
}

/// Decodes documents and rasterizes SVGs on worker threads so the UI thread
/// never blocks on heavy decoding or vector rendering. Completion requests one
/// repaint; there is no per-frame polling repaint while idle.
struct ImageLoader {
    next_id: u64,
    sender: Sender<LoadResult>,
    receiver: Receiver<LoadResult>,
}

impl ImageLoader {
    fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            next_id: 0,
            sender,
            receiver,
        }
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn request_document(&mut self, path: PathBuf, ctx: &egui::Context) -> u64 {
        let id = self.next_id();
        let sender = self.sender.clone();
        let repaint_ctx = ctx.clone();

        std::thread::spawn(move || {
            let outcome = load_document(&path);
            let _ = sender.send(LoadResult { id, path, outcome });
            repaint_ctx.request_repaint();
        });
        id
    }

    fn request_svg_rerender(
        &mut self,
        path: PathBuf,
        document: Arc<SvgDocument>,
        scale: f64,
        ctx: &egui::Context,
    ) -> u64 {
        let id = self.next_id();
        let sender = self.sender.clone();
        let repaint_ctx = ctx.clone();

        std::thread::spawn(move || {
            let size = document.size();
            let outcome = render_svg_document(&document, scale)
                .map(|render| JobOutcome::Rerender {
                    image: render.image,
                    size,
                    notice: render.notice,
                    reset_viewport: false,
                    text_spans: None,
                })
                .map_err(|error| error.to_string());
            let _ = sender.send(LoadResult { id, path, outcome });
            repaint_ctx.request_repaint();
        });
        id
    }

    fn request_pdf_render(
        &mut self,
        path: PathBuf,
        source: Arc<PdfSource>,
        page: usize,
        scale: f64,
        reset_viewport: bool,
        ctx: &egui::Context,
    ) -> u64 {
        let id = self.next_id();
        let sender = self.sender.clone();
        let repaint_ctx = ctx.clone();

        std::thread::spawn(move || {
            let outcome = render_pdf_page(&source, page, scale)
                .map(|render| {
                    // Text geometry only changes on page change; zoom re-renders
                    // reuse the DocSpace spans already cached in the UI state.
                    let text_spans = reset_viewport
                        .then(|| extract_pdf_page_text(&source, page).unwrap_or_default());
                    JobOutcome::Rerender {
                        image: render.image,
                        size: render.size,
                        notice: render.notice,
                        reset_viewport,
                        text_spans,
                    }
                })
                .map_err(|error| error.to_string());
            let _ = sender.send(LoadResult { id, path, outcome });
            repaint_ctx.request_repaint();
        });
        id
    }

    fn drain_completed(&mut self) -> Vec<LoadResult> {
        self.receiver.try_iter().collect()
    }
}

fn load_document(path: &Path) -> Result<JobOutcome, String> {
    if is_svg_path(path) {
        let (document, render) =
            load_svg_document(path, INITIAL_SVG_SCALE).map_err(|error| error.to_string())?;
        let size = document.size();
        let text_spans = document.text_spans().to_vec();
        Ok(JobOutcome::Document {
            image: render.image,
            size,
            svg: Some(document),
            pdf: None,
            text_spans,
            notice: render.notice,
        })
    } else if is_pdf_path(path) {
        let (source, render) =
            load_pdf_document(path, INITIAL_PDF_SCALE).map_err(|error| error.to_string())?;
        let text_spans = extract_pdf_page_text(&source, 1).unwrap_or_default();
        Ok(JobOutcome::Document {
            image: render.image,
            size: render.size,
            svg: None,
            pdf: Some(source),
            text_spans,
            notice: render.notice,
        })
    } else {
        let image = load_raster(path).map_err(|error| error.to_string())?;
        let size = DocSize::new(f64::from(image.width), f64::from(image.height));
        Ok(JobOutcome::Document {
            image,
            size,
            svg: None,
            pdf: None,
            text_spans: Vec::new(),
            notice: None,
        })
    }
}

struct PejiApp {
    playlist: Playlist,
    image: Option<LoadedImage>,
    error: Option<String>,
    viewport: Option<Viewport>,
    loader: ImageLoader,
    command_bar: CommandBar,
    pending_commands: Vec<Command>,
    pending_document_id: Option<u64>,
    pending_rerender_id: Option<u64>,
    page_change_pending: bool,
    pdf_page: Option<PageCursor>,
    last_rerender_scale: Option<f64>,
    rerender_due: Option<Instant>,
    text_selection: TextSelection,
    selection_drag_anchor: Option<DocPoint>,
    ocr_drag_rect: Option<DocRect>,
    ocr: Option<OcrService>,
    ocr_worker: OcrWorker,
    pending_ocr_request: Option<u64>,
    pending_ocr_commands: Vec<OcrCommand>,
    metadata_loader: MetadataLoader,
    pending_metadata_id: Option<u64>,
    metadata: Option<FileMetadata>,
    metadata_error: Option<String>,
    metadata_panel_open: bool,
    metadata_gps_revealed: bool,
    pending_meta_commands: Vec<MetaCommand>,
    pending_config_commands: Vec<ConfigCommand>,
    config_path: Option<PathBuf>,
    config: LoadedConfig,
    config_warning: Option<String>,
    metadata_editor: Option<MetadataEditor>,
    metadata_undo_history: HashMap<PathBuf, Vec<UndoRecord>>,
    writeback_manager: WritebackManager,
    writeback_worker: WritebackWorker,
    pending_writeback_job: Option<u64>,
    status: Option<StatusMessage>,
}

impl PejiApp {
    fn new(path: Option<PathBuf>, cc: &eframe::CreationContext<'_>) -> Self {
        fonts::install_cjk_font(&cc.egui_ctx);

        let mut playlist = Playlist::default();
        let mut loader = ImageLoader::new();
        let mut metadata_loader = MetadataLoader::new();
        let mut pending_document_id = None;
        let mut pending_metadata_id = None;

        if let Some(path) = path {
            let entries = scan_directory(&path);
            playlist = Playlist::new(entries, Some(&path));
            pending_metadata_id = Some(metadata_loader.request(path.clone(), &cc.egui_ctx));
            pending_document_id = Some(loader.request_document(path, &cc.egui_ctx));
        }

        let ocr = platform::ocr_paths().map(OcrService::with_builtin_registry);
        let config_path = platform::config_file();
        let (config, config_error) = match &config_path {
            Some(path) => match load_config(path) {
                Ok(config) => (config, None),
                Err(error) => (LoadedConfig::default(), Some(error)),
            },
            None => (LoadedConfig::default(), None),
        };
        let writeback_backup_enabled = config.metadata.backup;
        let mut config_warning = None;
        if let Some(error) = config_error {
            let message = format!("Config error: {error} (using defaults)");
            eprintln!("[peji] {message}");
            config_warning = Some(message);
        }
        if let Some(summary) = config.conflict_summary() {
            eprintln!("[peji] {summary}");
            config_warning = Some(match config_warning {
                Some(previous) => format!("{previous}; {summary}"),
                None => summary,
            });
        }

        Self {
            playlist,
            image: None,
            error: None,
            viewport: None,
            loader,
            command_bar: CommandBar::default(),
            pending_commands: Vec::new(),
            pending_document_id,
            pending_rerender_id: None,
            page_change_pending: false,
            pdf_page: None,
            last_rerender_scale: None,
            rerender_due: None,
            text_selection: TextSelection::new(),
            selection_drag_anchor: None,
            ocr_drag_rect: None,
            ocr,
            ocr_worker: OcrWorker::new(),
            pending_ocr_request: None,
            pending_ocr_commands: Vec::new(),
            metadata_loader,
            pending_metadata_id,
            metadata: None,
            metadata_error: None,
            metadata_panel_open: false,
            metadata_gps_revealed: false,
            pending_meta_commands: Vec::new(),
            pending_config_commands: Vec::new(),
            config_path,
            config,
            config_warning,
            metadata_editor: None,
            metadata_undo_history: HashMap::new(),
            writeback_manager: WritebackManager::new(writeback_backup_enabled),
            writeback_worker: WritebackWorker::new(),
            pending_writeback_job: None,
            status: None,
        }
    }

    fn set_status(&mut self, text: impl Into<String>, ctx: &egui::Context) {
        self.set_status_with_duration(text, ctx, STATUS_MESSAGE_DURATION);
    }

    fn set_status_with_duration(
        &mut self,
        text: impl Into<String>,
        ctx: &egui::Context,
        duration: Duration,
    ) {
        self.status = Some(StatusMessage {
            text: text.into(),
            expires_at: Instant::now() + duration,
        });
        ctx.request_repaint_after(duration);
    }

    fn poll_loader(&mut self, ctx: &egui::Context) {
        for result in self.loader.drain_completed() {
            if self.pending_document_id == Some(result.id) {
                self.pending_document_id = None;
                self.accept_document_result(result, ctx);
            } else if self.pending_rerender_id == Some(result.id) {
                self.pending_rerender_id = None;
                self.accept_rerender_result(result, ctx);
            }
        }
    }

    fn poll_metadata_loader(&mut self) {
        for result in self.metadata_loader.drain() {
            if self.pending_metadata_id != Some(result.id) {
                continue;
            }
            self.pending_metadata_id = None;
            let path = result.path;
            if self.playlist.current_path() != Some(path.as_path()) {
                continue;
            }
            match result.outcome {
                Ok(metadata) => {
                    let mut stack = Vec::new();
                    if let Some(mut old) = self.metadata_editor.take() {
                        stack.extend(old.take_undo_stack());
                    }
                    if let Some(history) = self.metadata_undo_history.remove(&path) {
                        stack.extend(history);
                    }
                    let mut editor = MetadataEditor::new(&path, metadata.xmp.as_ref());
                    editor.restore_undo_stack(stack);
                    self.metadata_editor = Some(editor);
                    self.metadata = Some(metadata);
                    self.metadata_error = None;
                }
                Err(error) => {
                    self.metadata_editor = None;
                    self.metadata = None;
                    self.metadata_error = Some(error);
                }
            }
        }
    }

    fn poll_writeback_worker(&mut self, ctx: &egui::Context) {
        for result in self.writeback_worker.drain() {
            if self.pending_writeback_job != Some(result.id) {
                continue;
            }
            self.pending_writeback_job = None;
            match result.outcome {
                Ok(OperationOutcome::Writeback(outcome)) => {
                    let backup = outcome
                        .backup_path
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "disabled by config".to_string());
                    let diff = outcome.diff.summary();
                    let diff_text = if diff.is_empty() {
                        "(no field changes)".to_string()
                    } else {
                        diff
                    };
                    eprintln!(
                        "[peji] writeback complete: {} size {} -> {} bytes pixel_sha256 {} backup {}",
                        outcome.target_path.display(),
                        outcome.size_before,
                        outcome.size_after,
                        outcome.pixel_hash_after,
                        backup
                    );
                    self.set_status_with_duration(
                        format!(
                            "Writeback complete: {} ({} → {} bytes; pixel sha256 {} unchanged; backup: {}). {}",
                            outcome.target_path.display(),
                            outcome.size_before,
                            outcome.size_after,
                            outcome.pixel_hash_after,
                            backup,
                            diff_text
                        ),
                        ctx,
                        Duration::from_secs(10),
                    );
                    if self.playlist.current_path() == Some(outcome.target_path.as_path()) {
                        self.refresh_current_metadata(ctx);
                    }
                }
                Ok(OperationOutcome::Restore(outcome)) => {
                    self.set_status_with_duration(
                        format!(
                            "Restore complete: {} from {} ({} bytes; pixel sha256 {})",
                            outcome.target_path.display(),
                            outcome.backup_path.display(),
                            outcome.size_after,
                            outcome.pixel_hash
                        ),
                        ctx,
                        Duration::from_secs(10),
                    );
                    if self.playlist.current_path() == Some(outcome.target_path.as_path()) {
                        self.refresh_current_metadata(ctx);
                    }
                }
                Ok(OperationOutcome::RemoveSidecar(outcome)) => {
                    self.set_status_with_duration(
                        format!("Removed XMP sidecar: {}", outcome.sidecar_path.display()),
                        ctx,
                        Duration::from_secs(8),
                    );
                    self.refresh_current_metadata(ctx);
                }
                Err(error) => {
                    self.set_status_with_duration(
                        format!("Metadata {} failed: {error}", result.kind.label()),
                        ctx,
                        Duration::from_secs(12),
                    );
                }
            }
        }
    }

    fn refresh_current_metadata(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.playlist.current_path().map(Path::to_path_buf) {
            self.pending_metadata_id = Some(self.metadata_loader.request(path, ctx));
        }
    }

    fn poll_ocr_worker(&mut self, ctx: &egui::Context) {
        for result in self.ocr_worker.drain() {
            if self.pending_ocr_request != Some(result.id) {
                continue;
            }
            self.pending_ocr_request = None;
            self.apply_ocr_result(result, ctx);
        }
    }

    fn apply_ocr_result(&mut self, result: OcrJobResult, ctx: &egui::Context) {
        match result.outcome {
            Ok(success) => {
                if success.spans.is_empty() {
                    self.text_selection.set_spans(Vec::new());
                    self.set_status("No text recognized in the selected region.", ctx);
                    return;
                }
                let line_count = success.spans.len();
                self.text_selection.set_spans(success.spans);
                let rect = result.selection_rect;
                self.text_selection.select_box(
                    DocPoint::new(rect.x, rect.y),
                    DocPoint::new(rect.x + rect.width, rect.y + rect.height),
                );
                self.set_status(
                    format!("OCR: recognized {line_count} line(s) in {:.0} ms", success.elapsed_ms),
                    ctx,
                );
            }
            Err(error) => {
                self.text_selection.clear();
                let message = match error {
                    OcrError::Disabled => {
                        "OCR is disabled; run /ocr on to enable text selection.".to_string()
                    }
                    other => other.to_string(),
                };
                self.set_status(message, ctx);
            }
        }
    }

    fn start_ocr_request(&mut self, selection: DocRect, ctx: &egui::Context) {
        let Some(service) = self.ocr.clone() else {
            self.set_status(
                "OCR is unavailable: config directory not found on this platform",
                ctx,
            );
            return;
        };
        let Some(image) = self.image.as_ref() else {
            return;
        };
        let crop = match crop_doc_region(
            &image.pixels.rgba,
            image.pixel_width,
            image.pixel_height,
            image.size,
            selection,
        ) {
            Ok(Some(crop)) => crop,
            Ok(None) => {
                self.text_selection.clear();
                return;
            }
            Err(error) => {
                self.set_status(error.to_string(), ctx);
                return;
            }
        };
        self.text_selection.clear();
        self.pending_ocr_request = None;
        let id = self.ocr_worker.request(service, crop, ctx);
        self.pending_ocr_request = Some(id);
        self.set_status_with_duration(
            "OCR: recognizing selected region...",
            ctx,
            Duration::from_secs(60),
        );
    }

    fn accept_document_result(&mut self, result: LoadResult, ctx: &egui::Context) {
        match result.outcome {
            Ok(JobOutcome::Document {
                image,
                size,
                svg,
                pdf,
                text_spans,
                notice,
            }) => {
                let page_cursor = pdf
                    .as_ref()
                    .and_then(|source| PageCursor::new(source.page_count()));
                let color_image = to_color_image(&image);
                let pixel_width = image.width;
                let pixel_height = image.height;
                let pixels = Arc::new(image);
                let native_text_layer = !text_spans.is_empty();
                let name = format!("peji-image-{}-{}", result.id, result.path.to_string_lossy());
                let texture = ctx.load_texture(name, color_image, egui::TextureOptions::LINEAR);
                self.image = Some(LoadedImage {
                    texture,
                    pixels,
                    size,
                    pixel_width,
                    pixel_height,
                    svg,
                    pdf,
                    native_text_layer,
                    notice,
                });
                self.pdf_page = page_cursor;
                self.text_selection.set_spans(text_spans);
                self.selection_drag_anchor = None;
                self.ocr_drag_rect = None;
                self.pending_ocr_request = None;
                self.status = None;
                self.viewport = None;
                self.error = None;
                self.pending_rerender_id = None;
                self.page_change_pending = false;
                self.last_rerender_scale = None;
                self.rerender_due = None;
            }
            Ok(JobOutcome::Rerender { .. }) => {}
            Err(message) => {
                self.image = None;
                self.viewport = None;
                self.error = Some(message);
                self.pdf_page = None;
                self.text_selection.set_spans(Vec::new());
                self.selection_drag_anchor = None;
                self.ocr_drag_rect = None;
                self.pending_ocr_request = None;
                self.status = None;
                self.pending_rerender_id = None;
                self.page_change_pending = false;
                self.last_rerender_scale = None;
                self.rerender_due = None;
            }
        }
    }

    fn accept_rerender_result(&mut self, result: LoadResult, ctx: &egui::Context) {
        match result.outcome {
            Ok(JobOutcome::Rerender {
                image,
                size,
                notice,
                reset_viewport,
                text_spans,
            }) => {
                let mut reset = false;
                if let Some(loaded) = self
                    .image
                    .as_mut()
                    .filter(|loaded| loaded.svg.is_some() || loaded.pdf.is_some())
                {
                    let color_image = to_color_image(&image);
                    let pixel_width = image.width;
                    let pixel_height = image.height;
                    let name = format!(
                        "peji-render-{}-{}x{}",
                        result.id, image.width, image.height
                    );
                    let texture = ctx.load_texture(name, color_image, egui::TextureOptions::LINEAR);
                    loaded.texture = texture;
                    loaded.pixels = Arc::new(image);
                    loaded.size = size;
                    loaded.pixel_width = pixel_width;
                    loaded.pixel_height = pixel_height;
                    loaded.notice = notice;
                    reset = reset_viewport;
                }
                if let Some(spans) = text_spans {
                    let has_native_text = !spans.is_empty();
                    if let Some(loaded) = self.image.as_mut() {
                        loaded.native_text_layer = has_native_text;
                    }
                    self.text_selection.set_spans(spans);
                    self.selection_drag_anchor = None;
                    self.ocr_drag_rect = None;
                    self.pending_ocr_request = None;
                    self.status = None;
                }
                self.page_change_pending = false;
                if reset {
                    self.viewport = None;
                    self.last_rerender_scale = None;
                    self.rerender_due = None;
                }
            }
            Ok(JobOutcome::Document { .. }) => {}
            Err(message) => {
                if let Some(loaded) = self
                    .image
                    .as_mut()
                    .filter(|loaded| loaded.svg.is_some() || loaded.pdf.is_some())
                {
                    let kind = if loaded.pdf.is_some() { "PDF" } else { "SVG" };
                    loaded.notice = Some(format!("{kind} re-render failed: {message}"));
                }
                self.page_change_pending = false;
            }
        }
    }

    fn load_current(&mut self, ctx: &egui::Context) {
        self.image = None;
        self.viewport = None;
        self.error = None;
        self.pdf_page = None;
        self.pending_rerender_id = None;
        self.page_change_pending = false;
        self.last_rerender_scale = None;
        self.rerender_due = None;
        self.text_selection.clear();
        self.selection_drag_anchor = None;
        self.ocr_drag_rect = None;
        self.pending_ocr_request = None;
        if let Some(mut editor) = self.metadata_editor.take() {
            let stack = editor.take_undo_stack();
            if !stack.is_empty() {
                self.metadata_undo_history.insert(editor.path.clone(), stack);
            }
        }
        self.metadata = None;
        self.metadata_error = None;
        self.pending_metadata_id = None;
        self.writeback_manager.cancel_pending();
        // Privacy default: switching files re-masks exact GPS coordinates even
        // if the previous file had them revealed. The panel open state itself
        // intentionally persists across files.
        self.metadata_gps_revealed = false;
        self.status = None;
        if let Some(path) = self.playlist.current_path().map(Path::to_path_buf) {
            self.pending_metadata_id = Some(self.metadata_loader.request(path.clone(), ctx));
            self.pending_document_id = Some(self.loader.request_document(path, ctx));
        }
    }

    /// Re-rasterize an SVG or PDF page after zoom input settles.
    ///
    /// Strategy: render at `max(1, viewport_scale * pixels_per_point)` device
    /// pixels per `DocSpace` unit, which keeps the texture at least 1:1 when
    /// zoomed in and never shrinks the base 1x render when zoomed out. Whenever
    /// that target changes we reset a short debounce timer; zooming/panning
    /// keeps the old texture sharp enough for immediate feedback, and once the
    /// timer fires we spawn a background render only if the target contains
    /// more pixels than the texture currently on screen. Both SVG and PDF use
    /// the shared pixel budget in `render_plan`, and results carry job ids so
    /// stale renders finishing after a newer request are discarded.
    fn update_rerender(&mut self, ctx: &egui::Context, doc_size: DocSize) {
        if self.page_change_pending {
            return;
        }
        let Some(image) = self.image.as_ref() else {
            return;
        };
        let svg = image.svg.clone();
        let pdf = image.pdf.clone();
        if svg.is_none() && pdf.is_none() {
            self.last_rerender_scale = None;
            self.rerender_due = None;
            return;
        }
        let current_width = image.pixel_width;
        let current_height = image.pixel_height;
        let Some(viewport) = self.viewport else {
            return;
        };

        let pixels_per_point = f64::from(ctx.pixels_per_point());
        let effective_scale = (viewport.scale() * pixels_per_point).max(1.0);
        let Ok(plan) = plan_render(doc_size, effective_scale) else {
            return;
        };
        let current_pixels = u64::from(current_width) * u64::from(current_height);
        let target_pixels = u64::from(plan.width) * u64::from(plan.height);
        let needs_upgrade = target_pixels > current_pixels;

        if self.last_rerender_scale != Some(effective_scale) {
            self.last_rerender_scale = Some(effective_scale);
            self.rerender_due = needs_upgrade.then(|| Instant::now() + RERENDER_DEBOUNCE);
        }

        let Some(due) = self.rerender_due else {
            return;
        };
        let now = Instant::now();
        if now < due {
            ctx.request_repaint_after(due - now);
            return;
        }
        self.rerender_due = None;
        if !needs_upgrade {
            return;
        }

        let path = self
            .playlist
            .current_path()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let id = if let Some(document) = svg {
            self.loader
                .request_svg_rerender(path, document, effective_scale, ctx)
        } else if let Some(source) = pdf {
            let page = self
                .pdf_page
                .map(|cursor| cursor.current_page())
                .unwrap_or(1);
            self.loader
                .request_pdf_render(path, source, page, effective_scale, false, ctx)
        } else {
            return;
        };
        self.pending_rerender_id = Some(id);
    }

    fn request_current_pdf_page(&mut self, ctx: &egui::Context) {
        let Some(source) = self.image.as_ref().and_then(|image| image.pdf.clone()) else {
            return;
        };
        let page = self
            .pdf_page
            .map(|cursor| cursor.current_page())
            .unwrap_or(1);
        let path = self
            .playlist
            .current_path()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let id = self.loader.request_pdf_render(
            path,
            source,
            page,
            INITIAL_PDF_SCALE,
            true,
            ctx,
        );
        self.pending_rerender_id = Some(id);
        self.page_change_pending = true;
        self.last_rerender_scale = None;
        self.rerender_due = None;
        self.text_selection.clear();
        self.selection_drag_anchor = None;
        self.ocr_drag_rect = None;
        self.pending_ocr_request = None;
        self.status = None;
    }

    fn has_pending_metadata_edit(&self) -> bool {
        self.metadata_editor
            .as_ref()
            .is_some_and(MetadataEditor::has_pending)
    }

    fn ensure_no_pending_metadata_edit(&mut self, ctx: &egui::Context) -> bool {
        if self.pending_writeback_job.is_some() {
            self.set_status_with_duration(
                "Metadata writeback is still running; wait for it to finish",
                ctx,
                Duration::from_secs(6),
            );
            return false;
        }
        if self.has_pending_metadata_edit() {
            self.set_status_with_duration(
                "Unsaved metadata changes: run /meta apply or /meta discard before leaving this file",
                ctx,
                Duration::from_secs(6),
            );
            return false;
        }
        true
    }

    fn advance_page_or_file(&mut self, forward: bool, ctx: &egui::Context) {
        let mut moved_page = false;
        if let Some(cursor) = self.pdf_page.as_mut()
            && cursor.is_multipage()
            && (if forward {
                cursor.next_page()
            } else {
                cursor.previous_page()
            })
        {
            moved_page = true;
        }
        if moved_page {
            self.request_current_pdf_page(ctx);
            return;
        }
        if !self.ensure_no_pending_metadata_edit(ctx) {
            return;
        }
        let moved_file = if forward {
            self.playlist.next_image()
        } else {
            self.playlist.previous_image()
        };
        if moved_file {
            self.load_current(ctx);
        }
    }

    fn go_to_pdf_page(&mut self, page: usize, ctx: &egui::Context) {
        let changed = self
            .pdf_page
            .as_mut()
            .is_some_and(|cursor| cursor.go_to(page));
        if changed {
            self.request_current_pdf_page(ctx);
        }
    }

    fn apply_command(&mut self, command: Command, view_size: DocSize, ctx: &egui::Context) {
        match command {
            Command::Quit => {
                if self.ensure_no_pending_metadata_edit(ctx) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            Command::Next => {
                if self.ensure_no_pending_metadata_edit(ctx) && self.playlist.next_image() {
                    self.load_current(ctx);
                }
            }
            Command::Previous => {
                if self.ensure_no_pending_metadata_edit(ctx) && self.playlist.previous_image() {
                    self.load_current(ctx);
                }
            }
            Command::NextPage => self.advance_page_or_file(true, ctx),
            Command::PreviousPage => self.advance_page_or_file(false, ctx),
            Command::GoToPage { page } => self.go_to_pdf_page(page, ctx),
            Command::CopySelection => {
                let text = self.text_selection.selected_text().to_owned();
                if text.is_empty() {
                    self.set_status("No text selected to copy", ctx);
                } else {
                    let count = text.chars().count();
                    ctx.copy_text(text);
                    self.set_status(format!("Copied {count} characters"), ctx);
                }
            }
            Command::ClearSelection => {
                self.text_selection.clear();
                self.selection_drag_anchor = None;
                self.ocr_drag_rect = None;
                self.pending_ocr_request = None;
                self.status = None;
            }
            Command::SelectText { anchor, cursor } => {
                self.text_selection.select_box(anchor, cursor);
            }
            Command::Zoom { .. }
            | Command::ActualSize
            | Command::ZoomTo { .. }
            | Command::FitToWindow
            | Command::Rotate { .. }
            | Command::Pan { .. } => {
                if let (Some(image), Some(viewport)) = (&self.image, &mut self.viewport) {
                    viewport.apply_command(command, image.size, view_size);
                }
            }
        }
    }

    fn apply_ocr_command(&mut self, command: OcrCommand, ctx: &egui::Context) {
        let is_list = matches!(command, OcrCommand::List);
        let is_off = matches!(command, OcrCommand::Off);
        let invalidates_pending = !is_list;
        let result = match &self.ocr {
            Some(service) => service.run_command(command).map_err(|error| error.to_string()),
            None => Err("OCR config directory is unavailable on this platform".to_string()),
        };
        if invalidates_pending {
            self.pending_ocr_request = None;
            self.ocr_drag_rect = None;
        }
        if is_off && result.is_ok() {
            let clear_ocr_spans = self
                .image
                .as_ref()
                .is_some_and(|image| !image.native_text_layer && image.svg.is_none());
            if clear_ocr_spans {
                self.text_selection.set_spans(Vec::new());
            }
        }
        match result {
            Ok(message) => {
                if is_list {
                    self.set_status_with_duration(message, ctx, Duration::from_secs(10));
                } else {
                    self.set_status(message, ctx);
                }
            }
            Err(error) => self.set_status(error, ctx),
        }
    }

    fn metadata_unavailable_message(&self) -> String {
        match &self.metadata_error {
            Some(error) => format!("Metadata unavailable: {error}"),
            None => "Metadata is still loading".to_string(),
        }
    }

    fn handle_meta_edit_action<F>(&mut self, action: F, ctx: &egui::Context)
    where
        F: FnOnce(&mut MetadataEditor) -> Result<MetadataPatch, MetadataEditError>,
    {
        self.writeback_manager.cancel_pending();
        let result = match self.metadata_editor.as_mut() {
            Some(editor) => action(editor),
            None => {
                let message = self.metadata_unavailable_message();
                self.set_status(message, ctx);
                return;
            }
        };
        match result {
            Ok(patch) => {
                if patch.is_empty() {
                    self.set_status("No pending metadata changes", ctx);
                } else {
                    let summary = patch.summary();
                    self.set_status_with_duration(
                        format!(
                            "Pending metadata change: {summary} (use /meta diff, /meta apply or /meta discard)"
                        ),
                        ctx,
                        Duration::from_secs(6),
                    );
                }
            }
            Err(error) => self.set_status(format!("Metadata edit failed: {error}"), ctx),
        }
    }

    fn apply_meta_patch(&mut self, dry_run: bool, ctx: &egui::Context) {
        self.writeback_manager.cancel_pending();
        let result = match self.metadata_editor.as_mut() {
            Some(editor) => editor.apply(dry_run),
            None => {
                let message = self.metadata_unavailable_message();
                self.set_status(message, ctx);
                return;
            }
        };
        match result {
            Ok(outcome) => {
                let summary = outcome.patch.summary();
                if outcome.dry_run {
                    eprintln!(
                        "[peji] /meta apply --dry-run -> {}",
                        outcome.sidecar_path.display()
                    );
                    eprintln!("{}", outcome.content);
                    self.set_status_with_duration(
                        format!(
                            "Dry run (not written): {summary}\nFull XMP sidecar content printed to log ({} bytes)",
                            outcome.content.len()
                        ),
                        ctx,
                        Duration::from_secs(10),
                    );
                } else {
                    let xmp = self
                        .metadata_editor
                        .as_ref()
                        .and_then(|editor| editor.staged.to_xmp_info(MetadataSource::Sidecar));
                    if let Some(metadata) = self.metadata.as_mut() {
                        metadata.xmp = xmp;
                    }
                    self.set_status_with_duration(
                        format!(
                            "Applied metadata to {}: {summary}",
                            outcome.sidecar_path.display()
                        ),
                        ctx,
                        Duration::from_secs(8),
                    );
                }
            }
            Err(error) => self.set_status(format!("Metadata apply failed: {error}"), ctx),
        }
    }

    fn undo_meta_patch(&mut self, ctx: &egui::Context) {
        self.writeback_manager.cancel_pending();
        let result = match self.metadata_editor.as_mut() {
            Some(editor) => editor.undo(),
            None => {
                let message = self.metadata_unavailable_message();
                self.set_status(message, ctx);
                return;
            }
        };
        match result {
            Ok(outcome) => {
                let source = if outcome.restored_sidecar {
                    MetadataSource::Sidecar
                } else {
                    MetadataSource::Embedded
                };
                if let Some(metadata) = self.metadata.as_mut() {
                    metadata.xmp = outcome.fields.to_xmp_info(source);
                }
                self.set_status(
                    format!("Undid last metadata apply on {}", outcome.sidecar_path.display()),
                    ctx,
                );
            }
            Err(error) => self.set_status(format!("Metadata undo failed: {error}"), ctx),
        }
    }

    fn request_writeback(&mut self, dry_run: bool, ctx: &egui::Context) {
        if self.pending_writeback_job.is_some() {
            self.set_status("A metadata operation is already running", ctx);
            return;
        }
        if self.has_pending_metadata_edit() {
            self.set_status_with_duration(
                "Unsaved sidecar changes: run /meta apply or /meta discard before writeback",
                ctx,
                Duration::from_secs(6),
            );
            return;
        }
        let Some(path) = self.playlist.current_path().map(Path::to_path_buf) else {
            self.set_status("No file selected", ctx);
            return;
        };
        if dry_run {
            match self.writeback_manager.preview_writeback(&path) {
                Ok(preview) => {
                    eprintln!(
                        "[peji] /meta writeback --dry-run -> {}",
                        preview.plan.target_path.display()
                    );
                    eprintln!("{}", preview.plan.summary());
                    eprintln!("{}", preview.embedded_xmp);
                    self.set_status_with_duration(
                        format!(
                            "Writeback dry run (not written):\n{}\nEmbedded XMP preview printed to log ({} bytes)",
                            preview.plan.summary(),
                            preview.embedded_xmp.len()
                        ),
                        ctx,
                        Duration::from_secs(12),
                    );
                }
                Err(error) => self.set_status_with_duration(
                    format!("Writeback request failed: {error}"),
                    ctx,
                    Duration::from_secs(10),
                ),
            }
            return;
        }
        match self.writeback_manager.request_writeback(&path) {
            Ok(plan) => self.set_status_with_duration(
                format!(
                    "{}\nNot written yet. Run /meta writeback confirm to proceed, or /meta writeback cancel to abort.",
                    plan.summary()
                ),
                ctx,
                Duration::from_secs(15),
            ),
            Err(error) => self.set_status_with_duration(
                format!("Writeback request failed: {error}"),
                ctx,
                Duration::from_secs(10),
            ),
        }
    }

    fn confirm_writeback(&mut self, ctx: &egui::Context) {
        if self.has_pending_metadata_edit() {
            self.set_status_with_duration(
                "Unsaved sidecar changes: run /meta apply or /meta discard before writeback",
                ctx,
                Duration::from_secs(6),
            );
            return;
        }
        if self.pending_writeback_job.is_some() {
            self.set_status("Metadata writeback is already running", ctx);
            return;
        }
        match self.writeback_manager.take_pending_for(OperationKind::Writeback) {
            Ok(operation) => {
                let id = self.writeback_worker.request(operation, ctx);
                self.pending_writeback_job = Some(id);
                self.set_status_with_duration(
                    "Writeback confirmed: writing temporary file, validating pixels and metadata...",
                    ctx,
                    Duration::from_secs(30),
                );
            }
            Err(error) => self.set_status_with_duration(
                format!("Writeback confirmation failed: {error}"),
                ctx,
                Duration::from_secs(10),
            ),
        }
    }

    fn cancel_writeback(&mut self, ctx: &egui::Context) {
        if self.writeback_manager.cancel_kind(OperationKind::Writeback) {
            self.set_status("Writeback cancelled; original file unchanged", ctx);
        } else {
            self.set_status("No pending writeback confirmation", ctx);
        }
    }

    fn request_restore(&mut self, dry_run: bool, ctx: &egui::Context) {
        if self.pending_writeback_job.is_some() {
            self.set_status("A metadata operation is already running", ctx);
            return;
        }
        let Some(path) = self.playlist.current_path().map(Path::to_path_buf) else {
            self.set_status("No file selected", ctx);
            return;
        };
        if dry_run {
            match self.writeback_manager.preview_restore(&path) {
                Ok(plan) => {
                    eprintln!(
                        "[peji] /meta restore --dry-run -> {}",
                        plan.target_path.display()
                    );
                    eprintln!("{}", plan.summary());
                    self.set_status_with_duration(
                        format!("Restore dry run (not written):\n{}", plan.summary()),
                        ctx,
                        Duration::from_secs(10),
                    );
                }
                Err(error) => self.set_status_with_duration(
                    format!("Restore request failed: {error}"),
                    ctx,
                    Duration::from_secs(10),
                ),
            }
            return;
        }
        match self.writeback_manager.request_restore(&path) {
            Ok(plan) => self.set_status_with_duration(
                format!(
                    "{}\nNot restored yet. Run /meta restore confirm to proceed, or /meta restore cancel to abort.",
                    plan.summary()
                ),
                ctx,
                Duration::from_secs(15),
            ),
            Err(error) => self.set_status_with_duration(
                format!("Restore request failed: {error}"),
                ctx,
                Duration::from_secs(10),
            ),
        }
    }

    fn confirm_restore(&mut self, ctx: &egui::Context) {
        if self.pending_writeback_job.is_some() {
            self.set_status("A metadata operation is already running", ctx);
            return;
        }
        match self.writeback_manager.take_pending_for(OperationKind::Restore) {
            Ok(operation) => {
                let id = self.writeback_worker.request(operation, ctx);
                self.pending_writeback_job = Some(id);
                self.set_status_with_duration(
                    "Restore confirmed: validating backup and replacing original atomically...",
                    ctx,
                    Duration::from_secs(30),
                );
            }
            Err(error) => self.set_status_with_duration(
                format!("Restore confirmation failed: {error}"),
                ctx,
                Duration::from_secs(10),
            ),
        }
    }

    fn cancel_restore(&mut self, ctx: &egui::Context) {
        if self.writeback_manager.cancel_kind(OperationKind::Restore) {
            self.set_status("Restore cancelled; original file unchanged", ctx);
        } else {
            self.set_status("No pending restore confirmation", ctx);
        }
    }

    fn request_remove_sidecar(&mut self, dry_run: bool, ctx: &egui::Context) {
        if self.pending_writeback_job.is_some() {
            self.set_status("A metadata operation is already running", ctx);
            return;
        }
        let Some(path) = self.playlist.current_path().map(Path::to_path_buf) else {
            self.set_status("No file selected", ctx);
            return;
        };
        if dry_run {
            match self.writeback_manager.preview_remove_sidecar(&path) {
                Ok(plan) => {
                    eprintln!(
                        "[peji] /meta sidecar remove --dry-run -> {}",
                        plan.sidecar_path.display()
                    );
                    eprintln!("{}", plan.summary());
                    self.set_status_with_duration(
                        format!("Sidecar remove dry run (not deleted):\n{}", plan.summary()),
                        ctx,
                        Duration::from_secs(10),
                    );
                }
                Err(error) => self.set_status_with_duration(
                    format!("Sidecar remove request failed: {error}"),
                    ctx,
                    Duration::from_secs(10),
                ),
            }
            return;
        }
        match self.writeback_manager.request_remove_sidecar(&path) {
            Ok(plan) => self.set_status_with_duration(
                format!(
                    "{}\nNot removed yet. Run /meta sidecar remove confirm to proceed, or /meta sidecar remove cancel to abort.",
                    plan.summary()
                ),
                ctx,
                Duration::from_secs(15),
            ),
            Err(error) => self.set_status_with_duration(
                format!("Sidecar remove request failed: {error}"),
                ctx,
                Duration::from_secs(10),
            ),
        }
    }

    fn confirm_remove_sidecar(&mut self, ctx: &egui::Context) {
        if self.pending_writeback_job.is_some() {
            self.set_status("A metadata operation is already running", ctx);
            return;
        }
        match self
            .writeback_manager
            .take_pending_for(OperationKind::RemoveSidecar)
        {
            Ok(operation) => {
                let id = self.writeback_worker.request(operation, ctx);
                self.pending_writeback_job = Some(id);
                self.set_status_with_duration(
                    "Removing XMP sidecar...",
                    ctx,
                    Duration::from_secs(30),
                );
            }
            Err(error) => self.set_status_with_duration(
                format!("Sidecar remove confirmation failed: {error}"),
                ctx,
                Duration::from_secs(10),
            ),
        }
    }

    fn cancel_remove_sidecar(&mut self, ctx: &egui::Context) {
        if self
            .writeback_manager
            .cancel_kind(OperationKind::RemoveSidecar)
        {
            self.set_status("Sidecar removal cancelled; sidecar unchanged", ctx);
        } else {
            self.set_status("No pending sidecar removal confirmation", ctx);
        }
    }

    fn apply_meta_command(&mut self, command: MetaCommand, ctx: &egui::Context) {
        match command {
            MetaCommand::Toggle => {
                self.metadata_panel_open = !self.metadata_panel_open;
            }
            MetaCommand::ToggleGps => {
                self.metadata_gps_revealed = !self.metadata_gps_revealed;
                let message = if self.metadata_gps_revealed {
                    "GPS coordinates shown (run /meta gps again to hide)"
                } else {
                    "GPS coordinates hidden"
                };
                self.set_status(message, ctx);
            }
            MetaCommand::Copy => {
                if let Some(metadata) = &self.metadata {
                    let text = metadata.to_copy_text(self.metadata_gps_revealed);
                    let count = text.chars().count();
                    ctx.copy_text(text);
                    self.set_status(format!("Copied metadata ({count} characters)"), ctx);
                } else if let Some(error) = &self.metadata_error {
                    self.set_status(format!("Metadata unavailable: {error}"), ctx);
                } else {
                    self.set_status("Metadata is still loading", ctx);
                }
            }
            MetaCommand::Set { field, value } => {
                self.handle_meta_edit_action(|editor| editor.set_text(field, value), ctx);
            }
            MetaCommand::SetRating(rating) => {
                self.handle_meta_edit_action(|editor| editor.set_rating(rating), ctx);
            }
            MetaCommand::TagAdd(tag) => {
                self.handle_meta_edit_action(|editor| editor.add_tag(&tag), ctx);
            }
            MetaCommand::TagRemove(tag) => {
                self.handle_meta_edit_action(|editor| editor.remove_tag(&tag), ctx);
            }
            MetaCommand::Unset(field) => {
                self.handle_meta_edit_action(|editor| editor.unset(field), ctx);
            }
            MetaCommand::Diff => {
                let lines = self
                    .metadata_editor
                    .as_ref()
                    .map(MetadataEditor::diff_lines)
                    .unwrap_or_default();
                if self.metadata_editor.is_none() {
                    let message = self.metadata_unavailable_message();
                    self.set_status(message, ctx);
                } else if lines.is_empty() {
                    self.set_status("No pending metadata changes", ctx);
                } else {
                    self.set_status_with_duration(
                        format!("Pending metadata diff:\n{}", lines.join("\n")),
                        ctx,
                        Duration::from_secs(10),
                    );
                }
            }
            MetaCommand::Apply { dry_run } => self.apply_meta_patch(dry_run, ctx),
            MetaCommand::Discard => {
                self.writeback_manager.cancel_pending();
                match self.metadata_editor.as_mut() {
                    Some(editor) => {
                        if editor.has_pending() {
                            editor.discard();
                            self.set_status("Discarded pending metadata changes", ctx);
                        } else {
                            self.set_status("No pending metadata changes", ctx);
                        }
                    }
                    None => {
                        let message = self.metadata_unavailable_message();
                        self.set_status(message, ctx);
                    }
                }
            }
            MetaCommand::Undo => self.undo_meta_patch(ctx),
            MetaCommand::Writeback { dry_run } => self.request_writeback(dry_run, ctx),
            MetaCommand::WritebackConfirm => self.confirm_writeback(ctx),
            MetaCommand::WritebackCancel => self.cancel_writeback(ctx),
            MetaCommand::Restore { dry_run } => self.request_restore(dry_run, ctx),
            MetaCommand::RestoreConfirm => self.confirm_restore(ctx),
            MetaCommand::RestoreCancel => self.cancel_restore(ctx),
            MetaCommand::SidecarRemove { dry_run } => self.request_remove_sidecar(dry_run, ctx),
            MetaCommand::SidecarRemoveConfirm => self.confirm_remove_sidecar(ctx),
            MetaCommand::SidecarRemoveCancel => self.cancel_remove_sidecar(ctx),
        }
    }

    fn handle_command_bar_input(&mut self, ui: &mut egui::Ui) {
        if self.command_bar.open {
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.command_bar.close();
                return;
            }
            if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                let input = self.command_bar.input.clone();
                match parse_command_bar_with_aliases(&input, &self.config.aliases) {
                    Ok(CommandBarCommand::Core(command)) => {
                        self.command_bar.close();
                        self.pending_commands.push(command);
                    }
                    Ok(CommandBarCommand::Ocr(command)) => {
                        self.command_bar.close();
                        self.pending_ocr_commands.push(command);
                    }
                    Ok(CommandBarCommand::Meta(command)) => {
                        self.command_bar.close();
                        self.pending_meta_commands.push(command);
                    }
                    Ok(CommandBarCommand::Config(command)) => {
                        self.command_bar.close();
                        self.pending_config_commands.push(command);
                    }
                    Err(error) => {
                        self.command_bar.error = Some(error.to_string());
                        self.command_bar.focus_requested = true;
                    }
                }
            }
        } else {
            let bindings = self
                .config
                .keybindings
                .bindings_for(Action::CommandBar)
                .to_vec();
            let mut triggered_by_text = false;
            ui.input_mut(|input| {
                let mut matched = false;
                input.events.retain(|event| {
                    let is_match = matches!(
                        event,
                        egui::Event::Text(text)
                            if bindings.iter().any(|binding| binding_matches_text(binding, text))
                    );
                    if is_match {
                        matched = true;
                    }
                    !is_match
                });
                triggered_by_text = matched;
            });
            let mut triggered_by_key = false;
            if !triggered_by_text {
                for binding in &bindings {
                    if (binding.ctrl || binding.shift || binding.alt)
                        && let Some(key) = egui_key_for(binding.key)
                        && ui.input_mut(|input| {
                            input.consume_key(egui_modifiers_for(binding), key)
                        })
                    {
                        triggered_by_key = true;
                        break;
                    }
                }
            }
            if triggered_by_text || triggered_by_key {
                self.command_bar.activate();
            }
        }
    }

    fn apply_config_command(&mut self, command: ConfigCommand, ctx: &egui::Context) {
        match command {
            ConfigCommand::Path => {
                let message = match &self.config_path {
                    Some(path) => format!("Config file: {}", path.display()),
                    None => "Config directory is unavailable on this platform".to_string(),
                };
                self.set_status_with_duration(message, ctx, Duration::from_secs(8));
            }
            ConfigCommand::Show => {
                let text = self.config.show_text(self.config_path.as_deref());
                self.set_status_with_duration(text, ctx, Duration::from_secs(15));
            }
            ConfigCommand::Init => match &self.config_path {
                Some(path) => match write_default_config(path) {
                    Ok(()) => self.set_status_with_duration(
                        format!(
                            "Created default config: {} (edit it then run /reload)",
                            path.display()
                        ),
                        ctx,
                        Duration::from_secs(10),
                    ),
                    Err(error) => self.set_status_with_duration(
                        format!("Config init failed: {error}"),
                        ctx,
                        Duration::from_secs(10),
                    ),
                },
                None => self.set_status(
                    "Config directory is unavailable on this platform",
                    ctx,
                ),
            },
            ConfigCommand::Reload => self.reload_config(ctx),
        }
    }

    fn reload_config(&mut self, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.set_status("Config directory is unavailable on this platform", ctx);
            return;
        };
        match load_config(&path) {
            Ok(config) => {
                let summary = config.conflict_summary();
                self.config = config;
                self.config_warning = summary.clone();
                if let Some(summary) = summary {
                    eprintln!("[peji] {summary}");
                    self.set_status_with_duration(
                        format!("Config reloaded with conflicts: {summary}"),
                        ctx,
                        Duration::from_secs(15),
                    );
                } else {
                    self.set_status("Config reloaded", ctx);
                }
            }
            Err(error) => {
                let message = format!("Config reload failed: {error} (keeping previous config)");
                eprintln!("[peji] {message}");
                self.config_warning = Some(message.clone());
                self.set_status_with_duration(message, ctx, Duration::from_secs(15));
            }
        }
    }

    fn draw_command_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("peji_command_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("/");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.command_bar.input)
                        .desired_width(f32::INFINITY)
                        .hint_text(COMMAND_HINT),
                );
                if self.command_bar.focus_requested {
                    response.request_focus();
                    self.command_bar.focus_requested = false;
                }
            });
            if let Some(error) = &self.command_bar.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });
    }

    fn handle_shortcuts(&mut self, ui: &mut egui::Ui) {
        let mut triggered_actions = Vec::new();
        // egui-winit turns Ctrl/Cmd+C into `Event::Copy` before key events;
        // also check the key shortcut directly for integrators that don't.
        let copy_event = ui.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Copy))
        });
        let binding_table: Vec<(Action, Vec<KeyBinding>)> = Action::ALL
            .into_iter()
            .map(|action| {
                (
                    action,
                    self.config.keybindings.bindings_for(action).to_vec(),
                )
            })
            .collect();
        for (action, bindings) in binding_table {
            let mut triggered = false;
            for binding in &bindings {
                if action == Action::Copy
                    && copy_event
                    && binding.ctrl
                    && !binding.shift
                    && !binding.alt
                    && binding.key == KeyCode::Char('C')
                {
                    triggered = true;
                }
                if let Some(key) = egui_key_for(binding.key)
                    && ui.input_mut(|input| {
                        input.consume_key(egui_modifiers_for(binding), key)
                    })
                {
                    triggered = true;
                }
            }
            if triggered {
                triggered_actions.push(action);
            }
        }
        let center = ui.ctx().content_rect();
        let anchor = ViewPoint::new(
            f64::from(center.width() / 2.0),
            f64::from(center.height() / 2.0),
        );
        for action in triggered_actions {
            match action {
                Action::CommandBar => {}
                Action::ZoomIn => self.pending_commands.push(Command::Zoom {
                    factor: 1.25,
                    anchor,
                }),
                Action::ZoomOut => self.pending_commands.push(Command::Zoom {
                    factor: 1.0 / 1.25,
                    anchor,
                }),
                Action::ClearSelection if self.metadata_panel_open => {
                    self.metadata_panel_open = false;
                }
                _ => {
                    if let Some(command) = action.to_command() {
                        self.pending_commands.push(command);
                    }
                }
            }
        }
    }

    fn draw_central_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            let view_rect = ui.available_rect_before_wrap();
            let valid_view = view_rect.width() > 0.0 && view_rect.height() > 0.0;
            let view_size = DocSize::new(
                f64::from(view_rect.width().max(0.0)),
                f64::from(view_rect.height().max(0.0)),
            );
            let image_size = self.image.as_ref().map(|image| image.size);
            let mut selection_finished = false;
            let mut pending_ocr_selection: Option<DocRect> = None;

            if let Some(size) = image_size
                && valid_view
            {
                let viewport = self.viewport.get_or_insert_with(|| {
                    let mut viewport = Viewport::new();
                    viewport.fit(size, view_size);
                    viewport
                });
                let doc_to_view = viewport.output(size, view_size).doc_to_view;
                let ocr_enabled = self.ocr.as_ref().is_some_and(|service| service.enabled());
                let (is_svg, is_pdf, has_native_text) = self
                    .image
                    .as_ref()
                    .map(|image| {
                        (
                            image.svg.is_some(),
                            image.pdf.is_some(),
                            image.native_text_layer,
                        )
                    })
                    .unwrap_or((false, false, false));
                // SVG and PDF pages with a native text layer always prefer
                // native vector selection. OCR only handles raster images and
                // scanned PDF pages without a text layer.
                let native_selection = is_svg || (is_pdf && has_native_text);
                let ocr_eligible = !is_svg && (!is_pdf || !has_native_text);
                let ocr_box_mode = ocr_eligible && ocr_enabled;
                let scanned_pdf_hint_mode = is_pdf && !has_native_text && !ocr_enabled;
                let selection_mode = native_selection || ocr_box_mode || scanned_pdf_hint_mode;

                let response = ui.interact(
                    view_rect,
                    ui.scope_id().with("viewport"),
                    egui::Sense::click_and_drag(),
                );

                if response.double_clicked_by(egui::PointerButton::Primary) {
                    self.pending_commands.push(Command::FitToWindow);
                }

                if response.dragged_by(egui::PointerButton::Middle) {
                    let delta = response.drag_delta();
                    if delta != egui::Vec2::ZERO {
                        self.pending_commands.push(Command::Pan {
                            dx: f64::from(delta.x),
                            dy: f64::from(delta.y),
                        });
                    }
                }

                if selection_mode {
                    if response.drag_started_by(egui::PointerButton::Primary) {
                        let start = ui
                            .input(|input| input.pointer.press_origin())
                            .or_else(|| response.interact_pointer_pos());
                        if let Some(start) = start
                            && let Some(doc_point) =
                                pointer_to_doc(view_rect, doc_to_view, start)
                        {
                            self.selection_drag_anchor = Some(doc_point);
                            if ocr_box_mode {
                                self.ocr_drag_rect = Some(DocRect::new(
                                    doc_point.x, doc_point.y, 0.0, 0.0,
                                ));
                                self.pending_ocr_request = None;
                                self.text_selection.clear();
                            } else {
                                self.pending_commands.push(Command::SelectText {
                                    anchor: doc_point,
                                    cursor: doc_point,
                                });
                            }
                        }
                    }

                    if response.dragged_by(egui::PointerButton::Primary)
                        && let Some(anchor) = self.selection_drag_anchor
                        && let Some(pointer) = response.interact_pointer_pos()
                        && let Some(cursor) = pointer_to_doc(view_rect, doc_to_view, pointer)
                    {
                        if ocr_box_mode {
                            self.ocr_drag_rect = Some(normalized_doc_rect(anchor, cursor));
                        } else {
                            self.pending_commands
                                .push(Command::SelectText { anchor, cursor });
                        }
                    }

                    if response.drag_stopped_by(egui::PointerButton::Primary) {
                        let anchor = self.selection_drag_anchor.take();
                        let pointer = response.interact_pointer_pos().or_else(|| {
                            ui.input(|input| input.pointer.interact_pos())
                        });
                        let cursor = pointer
                            .and_then(|pointer| pointer_to_doc(view_rect, doc_to_view, pointer));
                        if ocr_box_mode {
                            self.ocr_drag_rect = None;
                            if let (Some(anchor), Some(cursor)) = (anchor, cursor) {
                                let rect = normalized_doc_rect(anchor, cursor);
                                if rect.width > 0.0 && rect.height > 0.0 {
                                    pending_ocr_selection = Some(rect);
                                }
                            }
                        } else {
                            if let (Some(anchor), Some(cursor)) = (anchor, cursor) {
                                self.pending_commands
                                    .push(Command::SelectText { anchor, cursor });
                            }
                            selection_finished = true;
                        }
                    }
                } else if response.dragged_by(egui::PointerButton::Primary) {
                    let delta = response.drag_delta();
                    if delta != egui::Vec2::ZERO {
                        self.pending_commands.push(Command::Pan {
                            dx: f64::from(delta.x),
                            dy: f64::from(delta.y),
                        });
                    }
                }

                if response.hovered() {
                    // Read raw wheel events instead of egui's smoothed scroll delta:
                    // smoothing needs extra repaint frames, which this reactive shell
                    // does not request while idle.
                    let zoom_log = ui.input(|input| {
                        input
                            .raw
                            .events
                            .iter()
                            .filter_map(|event| match event {
                                egui::Event::MouseWheel { unit, delta, .. } => {
                                    let d = if delta.y != 0.0 { delta.y } else { delta.x };
                                    Some(match unit {
                                        egui::MouseWheelUnit::Line => f64::from(d) * 0.15,
                                        egui::MouseWheelUnit::Point => f64::from(d) * 0.002,
                                        egui::MouseWheelUnit::Page => f64::from(d) * 0.5,
                                    })
                                }
                                _ => None,
                            })
                            .sum::<f64>()
                    });
                    if zoom_log != 0.0 {
                        let pointer = response.hover_pos().unwrap_or(view_rect.center());
                        let anchor = ViewPoint::new(
                            f64::from(pointer.x - view_rect.min.x),
                            f64::from(pointer.y - view_rect.min.y),
                        );
                        self.pending_commands.push(Command::Zoom {
                            factor: zoom_log.exp(),
                            anchor,
                        });
                    }
                }
            }

            let commands = std::mem::take(&mut self.pending_commands);
            for command in commands {
                self.apply_command(command, view_size, ui.ctx());
            }
            let ocr_commands = std::mem::take(&mut self.pending_ocr_commands);
            for command in ocr_commands {
                self.apply_ocr_command(command, ui.ctx());
            }
            let meta_commands = std::mem::take(&mut self.pending_meta_commands);
            for command in meta_commands {
                self.apply_meta_command(command, ui.ctx());
            }
            if let Some(rect) = pending_ocr_selection {
                self.start_ocr_request(rect, ui.ctx());
            }

            let ocr_enabled = self.ocr.as_ref().is_some_and(|service| service.enabled());
            if selection_finished
                && self.text_selection.selected_count() == 0
                && !self.text_selection.has_text_layer()
                && let Some(hint) = self
                    .image
                    .as_ref()
                    .and_then(|image| empty_selection_hint(image, ocr_enabled))
            {
                self.set_status(hint, ui.ctx());
            }

            if valid_view && let Some(size) = self.image.as_ref().map(|image| image.size) {
                if self.viewport.is_none() {
                    let mut viewport = Viewport::new();
                    viewport.fit(size, view_size);
                    self.viewport = Some(viewport);
                }
                self.update_rerender(ui.ctx(), size);
            }

            if let Some(image) = &self.image {
                if valid_view {
                    let size = image.size;
                    let viewport = self.viewport.get_or_insert_with(|| {
                        let mut viewport = Viewport::new();
                        viewport.fit(size, view_size);
                        viewport
                    });
                    let output = viewport.output(size, view_size);
                    draw_image(
                        ui,
                        &image.texture,
                        view_rect.min,
                        size,
                        output.doc_to_view,
                        output.draw_rect,
                    );
                    let boxes = self.text_selection.selected_boxes();
                    if !boxes.is_empty() {
                        draw_selection_overlay(ui, view_rect.min, output.doc_to_view, &boxes);
                    }
                    if let Some(rect) = self.ocr_drag_rect {
                        draw_drag_box(ui, view_rect.min, output.doc_to_view, rect);
                    }
                }
            } else if let Some(message) = &self.error {
                let color = ui.visuals().error_fg_color;
                ui.centered_and_justified(|ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(message.as_str()).color(color)).wrap(),
                    );
                });
            } else if self.playlist.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("Open an image: peji <path>");
                });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label("Loading...");
                });
            }
        });
    }

    fn draw_metadata_panel(&mut self, ui: &egui::Ui) {
        if !self.metadata_panel_open {
            return;
        }
        // Floating semi-transparent overlay anchored on the right; it does
        // not participate in the central panel layout, so the image viewport
        // is never resized or squeezed. Esc (handled in shortcuts) closes it.
        let base_fill = ui.visuals().window_fill;
        let overlay_fill = egui::Color32::from_rgba_unmultiplied(
            base_fill.r(),
            base_fill.g(),
            base_fill.b(),
            232,
        );
        let max_height = (ui.ctx().content_rect().height() - 116.0).max(160.0);
        let pending_diffs = self
            .metadata_editor
            .as_ref()
            .map(MetadataEditor::diff_lines)
            .unwrap_or_default();
        let pending_sidecar = self
            .metadata_editor
            .as_ref()
            .map(|editor| editor.sidecar_path.clone());
        let pending_confirmation = self.writeback_manager.pending().map(|pending| {
            let hint = match pending.kind() {
                OperationKind::Writeback => "/meta writeback confirm | /meta writeback cancel",
                OperationKind::Restore => "/meta restore confirm | /meta restore cancel",
                OperationKind::RemoveSidecar => {
                    "/meta sidecar remove confirm | /meta sidecar remove cancel"
                }
            };
            (pending.kind().label(), hint, pending.summary())
        });
        let mut close_requested = false;
        egui::Area::new(egui::Id::unique("peji_metadata_panel"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, 92.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style())
                    .fill(overlay_fill)
                    .show(ui, |ui| {
                        ui.set_width(360.0);
                        ui.horizontal(|ui| {
                            ui.strong("Metadata");
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("×").clicked() {
                                        close_requested = true;
                                    }
                                },
                            );
                        });
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .id_salt("peji_metadata_scroll")
                            .max_height(max_height)
                            // Keep a stable viewport height: switching files
                            // briefly shows "Reading metadata..." and the
                            // panel must grow back once the new data arrives.
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_max_width(340.0);
                                if let Some(error) = &self.metadata_error {
                                    ui.colored_label(
                                        ui.visuals().error_fg_color,
                                        format!("Metadata unavailable: {error}"),
                                    );
                                    return;
                                }
                                let Some(metadata) = &self.metadata else {
                                    ui.label("Reading metadata...");
                                    return;
                                };
                                let sections = metadata.sections(self.metadata_gps_revealed);
                                for (section_index, section) in sections.iter().enumerate() {
                                    if section_index > 0 {
                                        ui.add_space(8.0);
                                    }
                                    ui.label(egui::RichText::new(&section.title).strong());
                                    for field in &section.fields {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            ui.label(
                                                egui::RichText::new(format!("{}:", field.label))
                                                    .strong(),
                                            );
                                            let value = if section.title == "Warnings" {
                                                egui::RichText::new(&field.value)
                                                    .color(ui.visuals().warn_fg_color)
                                            } else {
                                                egui::RichText::new(&field.value)
                                            };
                                            ui.add(egui::Label::new(value).wrap());
                                        });
                                    }
                                }
                                if !pending_diffs.is_empty() {
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new("Pending changes")
                                            .strong()
                                            .color(ui.visuals().warn_fg_color),
                                    );
                                    for line in &pending_diffs {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(line)
                                                    .color(ui.visuals().warn_fg_color),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    if let Some(path) = &pending_sidecar {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(format!(
                                                    "Sidecar: {}",
                                                    path.display()
                                                ))
                                                .small(),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    ui.label(
                                        egui::RichText::new(
                                            "Run /meta diff, /meta apply or /meta discard",
                                        )
                                        .small(),
                                    );
                                }
                                if let Some((kind, hint, summary)) = &pending_confirmation {
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new(format!("Pending {kind} confirmation"))
                                            .strong()
                                            .color(ui.visuals().warn_fg_color),
                                    );
                                    for line in summary.lines() {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(line)
                                                    .color(ui.visuals().warn_fg_color),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    ui.label(egui::RichText::new(*hint).small());
                                }
                            });
                    });
            });
        if close_requested {
            self.metadata_panel_open = false;
        }
    }

    fn draw_location_overlay(&self, ui: &egui::Ui) {
        let Some((index, total)) = self.playlist.position() else {
            return;
        };
        // CJK filename glyphs come from the system CJK fallback registered at
        // startup (see `fonts::install_cjk_font`); egui's Latin defaults remain.
        let file_name = self
            .playlist
            .current_path()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let notice = self
            .image
            .as_ref()
            .and_then(|image| image.notice.as_deref());
        let page_label = self
            .pdf_page
            .map(|cursor| format!("Page {} / {}", cursor.current_page(), cursor.total()));
        let status = self.status.as_ref().map(|status| status.text.as_str());
        let config_warning = self.config_warning.as_deref();

        egui::Area::new(egui::Id::unique("peji_location"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, 8.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(format!("{index} / {total}"));
                    ui.label(file_name);
                    if let Some(page_label) = page_label {
                        ui.label(page_label);
                    }
                    if let Some(notice) = notice {
                        ui.set_max_width(360.0);
                        ui.label(egui::RichText::new(notice).color(ui.visuals().warn_fg_color));
                    }
                    if let Some(status) = status {
                        ui.set_max_width(360.0);
                        ui.label(
                            egui::RichText::new(status)
                                .small()
                                .color(ui.visuals().warn_fg_color),
                        );
                    }
                    if let Some(warning) = config_warning {
                        ui.set_max_width(420.0);
                        ui.label(
                            egui::RichText::new(warning)
                                .small()
                                .color(ui.visuals().error_fg_color),
                        );
                    }
                });
            });
    }
}

fn scan_directory(path: &Path) -> Vec<PathBuf> {
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let directory = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|entry_path| entry_path.is_file())
        .collect()
}

fn to_color_image(decoded: &DecodedImage) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied(
        [decoded.width as usize, decoded.height as usize],
        &decoded.rgba,
    )
}

impl eframe::App for PejiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self
            .status
            .as_ref()
            .is_some_and(|status| Instant::now() >= status.expires_at)
        {
            self.status = None;
        }
        self.poll_loader(&ctx);
        self.poll_ocr_worker(&ctx);
        self.poll_metadata_loader();
        self.poll_writeback_worker(&ctx);

        self.handle_command_bar_input(ui);
        let config_commands = std::mem::take(&mut self.pending_config_commands);
        for command in config_commands {
            self.apply_config_command(command, &ctx);
        }
        if self.command_bar.open {
            self.draw_command_bar(ui);
        }
        if !self.command_bar.open {
            self.handle_shortcuts(ui);
        }

        self.draw_central_panel(ui);
        self.draw_metadata_panel(ui);
        self.draw_location_overlay(ui);
    }
}

/// Status hint shown after an empty drag selection on a document that offers
/// text selection. SVG graphics-only files, scanned PDFs with OCR off, and
/// missing OCR schemes each get a distinct message.
fn empty_selection_hint(image: &LoadedImage, ocr_enabled: bool) -> Option<&'static str> {
    if image.pdf.is_some() {
        if ocr_enabled {
            return Some(
                "No selectable text on this page (scanned PDF?); select a region to run OCR.",
            );
        }
        return Some("OCR is disabled; run /ocr on to recognize text on scanned PDFs.");
    }
    let svg = image.svg.as_ref()?;
    if !svg.has_text_nodes() {
        Some("No selectable text in this SVG (graphics-only file).")
    } else if svg.has_unselectable_text() {
        Some("This SVG's text layout is not selectable (textPath/stroke-only text).")
    } else {
        Some("No selectable text found in this SVG.")
    }
}

fn normalized_doc_rect(anchor: DocPoint, cursor: DocPoint) -> DocRect {
    let x0 = anchor.x.min(cursor.x);
    let y0 = anchor.y.min(cursor.y);
    DocRect::new(
        x0,
        y0,
        (anchor.x - cursor.x).abs(),
        (anchor.y - cursor.y).abs(),
    )
}

fn draw_drag_box(
    ui: &egui::Ui,
    origin: egui::Pos2,
    doc_to_view: DocToViewMatrix,
    rect: DocRect,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let corners = [
        DocPoint::new(rect.x, rect.y),
        DocPoint::new(rect.x + rect.width, rect.y),
        DocPoint::new(rect.x + rect.width, rect.y + rect.height),
        DocPoint::new(rect.x, rect.y + rect.height),
    ];
    let points: Vec<egui::Pos2> = corners
        .into_iter()
        .map(|corner| {
            let view_point = doc_to_view.doc_to_view(corner);
            origin + egui::vec2(view_point.x as f32, view_point.y as f32)
        })
        .collect();
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        egui::Color32::from_rgba_unmultiplied(64, 132, 244, 32),
        egui::Stroke::new(1.5, egui::Color32::from_rgb(64, 132, 244)),
    ));
}

fn pointer_to_doc(
    view_rect: egui::Rect,
    doc_to_view: DocToViewMatrix,
    pointer: egui::Pos2,
) -> Option<DocPoint> {
    let view_point = ViewPoint::new(
        f64::from(pointer.x - view_rect.min.x),
        f64::from(pointer.y - view_rect.min.y),
    );
    view_to_doc(&doc_to_view, view_point)
}

fn draw_selection_overlay(
    ui: &egui::Ui,
    origin: egui::Pos2,
    doc_to_view: DocToViewMatrix,
    boxes: &[DocRect],
) {
    let highlight = egui::Color32::from_rgba_unmultiplied(64, 132, 244, 96);
    for rect in boxes {
        let corners = [
            DocPoint::new(rect.x, rect.y),
            DocPoint::new(rect.x + rect.width, rect.y),
            DocPoint::new(rect.x + rect.width, rect.y + rect.height),
            DocPoint::new(rect.x, rect.y + rect.height),
        ];
        let points: Vec<egui::Pos2> = corners
            .into_iter()
            .map(|corner| {
                let view_point = doc_to_view.doc_to_view(corner);
                origin + egui::vec2(view_point.x as f32, view_point.y as f32)
            })
            .collect();
        ui.painter().add(egui::Shape::convex_polygon(
            points,
            highlight,
            egui::Stroke::NONE,
        ));
    }
}

fn draw_image(
    ui: &egui::Ui,
    texture: &egui::TextureHandle,
    origin: egui::Pos2,
    size: DocSize,
    doc_to_view: DocToViewMatrix,
    draw_rect: peji_core::ViewRect,
) {
    let screen_rect = egui::Rect::from_min_size(
        origin + egui::vec2(draw_rect.x as f32, draw_rect.y as f32),
        egui::vec2(draw_rect.width as f32, draw_rect.height as f32),
    );
    if !ui.clip_rect().intersects(screen_rect) {
        return;
    }

    let corners = [
        (DocPoint::new(0.0, 0.0), egui::pos2(0.0, 0.0)),
        (DocPoint::new(size.width, 0.0), egui::pos2(1.0, 0.0)),
        (DocPoint::new(size.width, size.height), egui::pos2(1.0, 1.0)),
        (DocPoint::new(0.0, size.height), egui::pos2(0.0, 1.0)),
    ];

    let mut mesh = egui::Mesh::with_texture(texture.id());
    for (doc_point, uv) in corners {
        let view_point = doc_to_view.doc_to_view(doc_point);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: origin + egui::vec2(view_point.x as f32, view_point.y as f32),
            uv,
            color: egui::Color32::WHITE,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    ui.painter().add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
mod command_bar_tests {
    use super::*;

    #[test]
    fn slash_text_event_triggers_command_bar_and_colon_does_not() {
        assert!(is_command_bar_trigger_event(&egui::Event::Text(
            "/".to_owned()
        )));
        assert!(!is_command_bar_trigger_event(&egui::Event::Text(
            ":".to_owned()
        )));
        assert!(!is_command_bar_trigger_event(&egui::Event::Text(
            "//".to_owned()
        )));
        assert!(!is_command_bar_trigger_event(&egui::Event::Key {
            key: egui::Key::Slash,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }));
    }
}
