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

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use core_types::{Command, DocPoint, DocRect, DocSize, DocToViewMatrix, TextSpan, ViewPoint};
use eframe::egui;
use image_source::{DecodedImage, load_raster, load_raster_thumbnail};
use metadata_worker::MetadataLoader;
use ocr_worker::{OcrJobResult, OcrJobTarget, OcrWorker};
use pdf_source::{
    INITIAL_PDF_SCALE, PdfSource, extract_pdf_page_text, is_pdf_path, load_pdf_document,
    render_pdf_page, render_pdf_thumbnail,
};
use peji_core::{
    Action, CommandBarCommand, CommandHistory, CommandLineEditor, CompletionSession,
    ConfigCommand, ContextMenuAction, ContextMenuState, EdgeReveal, FileMetadata, GeneralSettings,
    HelpCommand, HistoryNavigator, KeyBinding, KeyCode, LoadedConfig, MAX_HISTORY_LIMIT,
    MAX_THUMBNAIL_CACHE_LIMIT, MIN_HISTORY_LIMIT, MIN_THUMBNAIL_CACHE_LIMIT, MetaCommand,
    MetadataEditError, MetadataEditor, MetadataPatch, MetadataSource, ModifierTapTracker,
    NavigationCommand, OcrCommand, OcrError, OcrPageStage, OcrPlanStatus, OcrService, OcrUseOutcome,
    OperationKind, OperationOutcome, PageCursor, PageOcrDecision, Playlist, TextSelection,
    ThemeColor, ThemeMode, ThumbnailCache, ToolbarMode, UndoRecord, Viewport, WritebackManager,
    completion_candidates, context_menu_items, crop_doc_region, format_size, help_overview,
    help_topic, is_tier1_path, page_ocr_decision,
    load_config, parse_command_bar_with_aliases, parse_hex_color, remove_alias,
    reset_all_keybindings, reset_keybinding, resolve_dropped_paths, save_alias, set_history_limit,
    set_keybinding, set_metadata_backup, set_theme_color, set_theme_mode,
    set_thumbnail_cache_limit, set_thumbnails, set_toolbar_mode, thumbnail_load_range, view_to_doc,
    visible_thumbnail_range, write_default_config,
};
use render_plan::plan_render;
use svg_source::{
    INITIAL_SVG_SCALE, SvgDocument, is_svg_path, load_svg_document, rasterize_svg_bytes,
    render_svg_document, render_svg_thumbnail,
};
use writeback_worker::WritebackWorker;

const STATUS_MESSAGE_DURATION: Duration = Duration::from_secs(3);
const STATUS_FADE_DURATION: Duration = Duration::from_millis(450);
const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(530);
const MINIMAL_HINT_DURATION: Duration = Duration::from_millis(2200);
const EDGE_REVEAL_FADE_DURATION: Duration = Duration::from_millis(160);
const EDGE_TRIGGER_TOP_BAND: f32 = 58.0;
const EDGE_TRIGGER_BOTTOM_BAND: f32 = 26.0;
const THUMBNAIL_MAX_SIZE: u32 = 96;
const THUMBNAIL_DISPLAY_SIZE: f32 = 56.0;
const THUMBNAIL_ITEM_PITCH: f32 = 62.0;
const THUMBNAIL_STRIP_HEIGHT: f32 = 78.0;
const THUMBNAIL_OVERSCAN: usize = 4;
const MAX_CONCURRENT_THUMBNAIL_JOBS: usize = 4;
const EMBEDDED_LOGO_SVG: &[u8] = include_bytes!("../../../assets/LOGO/Peji_logo.svg");
const APP_TITLE: &str = concat!("Peji ", env!("CARGO_PKG_VERSION"));

fn rasterize_embedded_logo(size: u32) -> Option<DecodedImage> {
    rasterize_svg_bytes(EMBEDDED_LOGO_SVG, size, size).ok()
}

fn load_window_icon() -> Option<egui::IconData> {
    // 128x128 keeps the X11 _NET_WM_ICON property well below the core
    // protocol maximum request size while remaining crisp on HiDPI decals.
    rasterize_embedded_logo(128).map(|decoded| egui::IconData {
        rgba: decoded.rgba,
        width: decoded.width,
        height: decoded.height,
    })
}

fn accent_color(color: ThemeColor) -> egui::Color32 {
    egui::Color32::from_rgb(color.r, color.g, color.b)
}

fn accent_overlay_color(color: ThemeColor, alpha: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r, color.g, color.b, alpha)
}

fn contrast_text_color(color: ThemeColor) -> egui::Color32 {
    // Perceived luminance (Rec. 601) decides between dark and light text.
    let luminance = 0.299 * f32::from(color.r)
        + 0.587 * f32::from(color.g)
        + 0.114 * f32::from(color.b);
    if luminance > 165.0 {
        egui::Color32::from_rgb(16, 18, 22)
    } else {
        egui::Color32::WHITE
    }
}

/// Apply the persisted theme mode and accent color to egui's dark/light styles.
/// Both styles are updated so switching to "follow system" keeps the accent.
fn apply_theme_to_context(ctx: &egui::Context, general: &GeneralSettings) {
    let preference = match general.theme_mode {
        ThemeMode::Dark => egui::ThemePreference::Dark,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::System => egui::ThemePreference::System,
    };
    ctx.set_theme(preference);
    let accent = accent_color(general.theme_color);
    let contrast = contrast_text_color(general.theme_color);
    let selection_fill = accent_overlay_color(general.theme_color, 170);
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            let visuals = &mut style.visuals;
            visuals.selection.bg_fill = selection_fill;
            visuals.selection.stroke = egui::Stroke::new(1.0, contrast);
            visuals.hyperlink_color = accent;
            visuals.slider_trailing_fill = true;
            visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, accent);
            visuals.widgets.active.bg_stroke = egui::Stroke::new(1.5, accent);
            visuals.widgets.active.bg_fill = accent;
            visuals.widgets.active.weak_bg_fill = accent;
            visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, accent);
        });
    }
    ctx.request_repaint();
}

fn fade_alpha(message: &StatusMessage, now: Instant) -> f32 {
    if now >= message.fade_start {
        let remaining = message.expires_at.saturating_duration_since(now).as_secs_f32();
        let total = message.fade_duration.as_secs_f32().max(f32::EPSILON);
        (remaining / total).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn with_alpha(color: egui::Color32, alpha: f32) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        (alpha * f32::from(u8::MAX)).round() as u8,
    )
}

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
        KeyCode::Alt => return None,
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

/// Reverse translation used by the settings key recorder.
fn key_code_from_egui(key: egui::Key) -> Option<KeyCode> {
    Some(match key {
        egui::Key::A => KeyCode::Char('A'),
        egui::Key::B => KeyCode::Char('B'),
        egui::Key::C => KeyCode::Char('C'),
        egui::Key::D => KeyCode::Char('D'),
        egui::Key::E => KeyCode::Char('E'),
        egui::Key::F => KeyCode::Char('F'),
        egui::Key::G => KeyCode::Char('G'),
        egui::Key::H => KeyCode::Char('H'),
        egui::Key::I => KeyCode::Char('I'),
        egui::Key::J => KeyCode::Char('J'),
        egui::Key::K => KeyCode::Char('K'),
        egui::Key::L => KeyCode::Char('L'),
        egui::Key::M => KeyCode::Char('M'),
        egui::Key::N => KeyCode::Char('N'),
        egui::Key::O => KeyCode::Char('O'),
        egui::Key::P => KeyCode::Char('P'),
        egui::Key::Q => KeyCode::Char('Q'),
        egui::Key::R => KeyCode::Char('R'),
        egui::Key::S => KeyCode::Char('S'),
        egui::Key::T => KeyCode::Char('T'),
        egui::Key::U => KeyCode::Char('U'),
        egui::Key::V => KeyCode::Char('V'),
        egui::Key::W => KeyCode::Char('W'),
        egui::Key::X => KeyCode::Char('X'),
        egui::Key::Y => KeyCode::Char('Y'),
        egui::Key::Z => KeyCode::Char('Z'),
        egui::Key::Num0 => KeyCode::Char('0'),
        egui::Key::Num1 => KeyCode::Char('1'),
        egui::Key::Num2 => KeyCode::Char('2'),
        egui::Key::Num3 => KeyCode::Char('3'),
        egui::Key::Num4 => KeyCode::Char('4'),
        egui::Key::Num5 => KeyCode::Char('5'),
        egui::Key::Num6 => KeyCode::Char('6'),
        egui::Key::Num7 => KeyCode::Char('7'),
        egui::Key::Num8 => KeyCode::Char('8'),
        egui::Key::Num9 => KeyCode::Char('9'),
        egui::Key::Plus => KeyCode::Char('+'),
        egui::Key::Minus => KeyCode::Char('-'),
        egui::Key::Slash => KeyCode::Char('/'),
        egui::Key::Comma => KeyCode::Char(','),
        egui::Key::Period => KeyCode::Char('.'),
        egui::Key::Semicolon => KeyCode::Char(';'),
        egui::Key::Quote => KeyCode::Char('\''),
        egui::Key::Equals => KeyCode::Char('='),
        egui::Key::Backtick => KeyCode::Char('`'),
        egui::Key::OpenBracket => KeyCode::Char('['),
        egui::Key::CloseBracket => KeyCode::Char(']'),
        egui::Key::Backslash => KeyCode::Char('\\'),
        egui::Key::Colon => KeyCode::Char(':'),
        egui::Key::Pipe => KeyCode::Char('|'),
        egui::Key::Questionmark => KeyCode::Char('?'),
        egui::Key::Exclamationmark => KeyCode::Char('!'),
        egui::Key::OpenCurlyBracket => KeyCode::Char('{'),
        egui::Key::CloseCurlyBracket => KeyCode::Char('}'),
        egui::Key::AltLeft | egui::Key::AltRight => KeyCode::Alt,
        egui::Key::Enter => KeyCode::Enter,
        egui::Key::Escape => KeyCode::Escape,
        egui::Key::Tab => KeyCode::Tab,
        egui::Key::Backspace => KeyCode::Backspace,
        egui::Key::Delete => KeyCode::Delete,
        egui::Key::Insert => KeyCode::Insert,
        egui::Key::Home => KeyCode::Home,
        egui::Key::End => KeyCode::End,
        egui::Key::PageUp => KeyCode::PageUp,
        egui::Key::PageDown => KeyCode::PageDown,
        egui::Key::ArrowUp => KeyCode::Up,
        egui::Key::ArrowDown => KeyCode::Down,
        egui::Key::ArrowLeft => KeyCode::Left,
        egui::Key::ArrowRight => KeyCode::Right,
        egui::Key::Space => KeyCode::Space,
        egui::Key::F1 => KeyCode::F1,
        egui::Key::F2 => KeyCode::F2,
        egui::Key::F3 => KeyCode::F3,
        egui::Key::F4 => KeyCode::F4,
        egui::Key::F5 => KeyCode::F5,
        egui::Key::F6 => KeyCode::F6,
        egui::Key::F7 => KeyCode::F7,
        egui::Key::F8 => KeyCode::F8,
        egui::Key::F9 => KeyCode::F9,
        egui::Key::F10 => KeyCode::F10,
        egui::Key::F11 => KeyCode::F11,
        egui::Key::F12 => KeyCode::F12,
        _ => return None,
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
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_TITLE)
        .with_inner_size([900.0, 640.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(move |cc| Ok(Box::new(PejiApp::new(path, cc)))),
    )
}

struct CommandBar {
    open: bool,
    editor: CommandLineEditor,
    error: Option<String>,
    completion: Option<CompletionSession>,
    history_nav: HistoryNavigator,
    blink_epoch: Option<Instant>,
}

impl Default for CommandBar {
    fn default() -> Self {
        Self {
            open: false,
            editor: CommandLineEditor::new(),
            error: None,
            completion: None,
            history_nav: HistoryNavigator::default(),
            blink_epoch: None,
        }
    }
}

impl CommandBar {
    fn activate(&mut self) {
        self.open = true;
        self.editor.clear();
        self.error = None;
        self.completion = None;
        self.history_nav.reset();
        self.blink_epoch = Some(Instant::now());
    }

    fn close(&mut self) {
        self.open = false;
        self.editor.clear();
        self.error = None;
        self.completion = None;
        self.history_nav.reset();
        self.blink_epoch = None;
    }

    fn touched(&mut self) {
        self.blink_epoch = Some(Instant::now());
    }

    fn clear_completion_and_error(&mut self) {
        self.completion = None;
        self.error = None;
    }
}

struct StatusMessage {
    text: String,
    expires_at: Instant,
    fade_start: Instant,
    fade_duration: Duration,
    error: bool,
}

enum ThumbnailEntry {
    Ready(egui::TextureHandle),
    Failed,
}

struct ThumbnailResult {
    id: u64,
    generation: u64,
    path: PathBuf,
    outcome: Result<DecodedImage, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsSection {
    #[default]
    General,
    Appearance,
    Ocr,
    Keybindings,
    Aliases,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarButton {
    OpenFile,
    PrevFile,
    NextFile,
    ZoomIn,
    ZoomOut,
    FitToWindow,
    ActualSize,
    Rotate,
    OcrToggle,
    MetadataToggle,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarIcon {
    OpenFile,
    PrevFile,
    NextFile,
    ZoomIn,
    ZoomOut,
    FitToWindow,
    ActualSize,
    Rotate,
    Ocr,
    Metadata,
    Settings,
}

#[derive(Debug, Clone)]
struct AliasEditRow {
    original: String,
    alias: String,
    target: String,
}

enum OcrUiAction {
    Download(String),
    Use(String),
    Cancel(String),
    AskDelete(String),
    ConfirmDelete(String),
    CancelDelete,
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

fn generate_thumbnail(path: &Path, max_size: u32) -> Result<DecodedImage, String> {
    if is_svg_path(path) {
        render_svg_thumbnail(path, max_size).map_err(|error| error.to_string())
    } else if is_pdf_path(path) {
        render_pdf_thumbnail(path, max_size).map_err(|error| error.to_string())
    } else {
        load_raster_thumbnail(path, max_size).map_err(|error| error.to_string())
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
    pending_page_ocr_request: Option<u64>,
    page_ocr_cancel: Option<Arc<AtomicBool>>,
    pending_ocr_commands: Vec<OcrCommand>,
    metadata_loader: MetadataLoader,
    pending_metadata_id: Option<u64>,
    metadata: Option<FileMetadata>,
    metadata_error: Option<String>,
    metadata_panel_open: bool,
    metadata_gps_revealed: bool,
    pending_meta_commands: Vec<MetaCommand>,
    pending_config_commands: Vec<ConfigCommand>,
    history: CommandHistory,
    history_path: Option<PathBuf>,
    help_panel: Option<String>,
    settings_open: bool,
    settings_section: SettingsSection,
    settings_history_draft: usize,
    settings_recording_action: Option<Action>,
    settings_alias_rows: Vec<AliasEditRow>,
    settings_alias_new_name: String,
    settings_alias_new_target: String,
    settings_error: Option<String>,
    settings_pending_delete_plan: Option<String>,
    settings_ocr_was_downloading: bool,
    settings_theme_color_draft: String,
    settings_modifier_tap: ModifierTapTracker,
    config_path: Option<PathBuf>,
    config: LoadedConfig,
    config_warning: Option<String>,
    metadata_editor: Option<MetadataEditor>,
    metadata_undo_history: HashMap<PathBuf, Vec<UndoRecord>>,
    writeback_manager: WritebackManager,
    writeback_worker: WritebackWorker,
    pending_writeback_job: Option<u64>,
    status: Option<StatusMessage>,
    location_hint: Option<StatusMessage>,
    toolbar_mode: ToolbarMode,
    toolbar_reveal: EdgeReveal,
    toggle_tap: ModifierTapTracker,
    last_frame_at: Instant,
    logo_texture: Option<egui::TextureHandle>,
    is_fullscreen: bool,
    context_menu_open: bool,
    settings_thumbnail_limit_draft: usize,
    thumbnail_cache: ThumbnailCache<PathBuf, ThumbnailEntry>,
    thumbnail_tx: Sender<ThumbnailResult>,
    thumbnail_rx: Receiver<ThumbnailResult>,
    thumbnail_inflight: HashSet<(u64, PathBuf)>,
    thumbnail_generation: u64,
    next_thumbnail_job_id: u64,
    thumbnail_scroll_to_current: bool,
    thumbnail_viewport_width: f32,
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
        let history_path = platform::history_file();
        let mut history = match &history_path {
            Some(path) => match CommandHistory::load_from(path) {
                Ok(history) => history,
                Err(error) => {
                    eprintln!(
                        "[peji] failed to read history '{}': {error}",
                        path.display()
                    );
                    CommandHistory::default()
                }
            },
            None => CommandHistory::default(),
        };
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
        history.set_limit(config.general.history_limit);
        apply_theme_to_context(&cc.egui_ctx, &config.general);
        let logo_texture = rasterize_embedded_logo(192).map(|decoded| {
            cc.egui_ctx.load_texture(
                "peji-about-logo",
                to_color_image(&decoded),
                egui::TextureOptions::LINEAR,
            )
        });
        let toolbar_mode = config.general.toolbar_mode;
        let settings_theme_color_draft = config.general.theme_color.to_hex();
        let settings_thumbnail_limit_draft = config.general.thumbnail_cache_limit;
        let thumbnail_cache = ThumbnailCache::new(config.general.thumbnail_cache_limit);
        let (thumbnail_tx, thumbnail_rx) = mpsc::channel();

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
            pending_page_ocr_request: None,
            page_ocr_cancel: None,
            pending_ocr_commands: Vec::new(),
            metadata_loader,
            pending_metadata_id,
            metadata: None,
            metadata_error: None,
            metadata_panel_open: false,
            metadata_gps_revealed: false,
            pending_meta_commands: Vec::new(),
            pending_config_commands: Vec::new(),
            history,
            history_path,
            help_panel: None,
            settings_open: false,
            settings_section: SettingsSection::General,
            settings_history_draft: config.general.history_limit,
            settings_recording_action: None,
            settings_alias_rows: Vec::new(),
            settings_alias_new_name: String::new(),
            settings_alias_new_target: String::new(),
            settings_error: None,
            settings_pending_delete_plan: None,
            settings_ocr_was_downloading: false,
            settings_theme_color_draft,
            settings_modifier_tap: ModifierTapTracker::new(),
            config_path,
            config,
            config_warning,
            metadata_editor: None,
            metadata_undo_history: HashMap::new(),
            writeback_manager: WritebackManager::new(writeback_backup_enabled),
            writeback_worker: WritebackWorker::new(),
            pending_writeback_job: None,
            status: None,
            location_hint: None,
            toolbar_mode,
            toolbar_reveal: EdgeReveal::new(),
            toggle_tap: ModifierTapTracker::new(),
            last_frame_at: Instant::now(),
            logo_texture,
            is_fullscreen: false,
            context_menu_open: false,
            settings_thumbnail_limit_draft,
            thumbnail_cache,
            thumbnail_tx,
            thumbnail_rx,
            thumbnail_inflight: HashSet::new(),
            thumbnail_generation: 0,
            next_thumbnail_job_id: 0,
            thumbnail_scroll_to_current: true,
            thumbnail_viewport_width: 0.0,
        }
    }

    fn set_location_hint(&mut self, text: String, ctx: &egui::Context) {
        let now = Instant::now();
        let expires_at = now + MINIMAL_HINT_DURATION;
        let fade_start = expires_at - STATUS_FADE_DURATION;
        self.location_hint = Some(StatusMessage {
            text,
            expires_at,
            fade_start,
            fade_duration: STATUS_FADE_DURATION,
            error: false,
        });
        ctx.request_repaint();
        ctx.request_repaint_after(fade_start - now);
    }

    fn show_location_hint(&mut self, ctx: &egui::Context) {
        let Some((index, total)) = self.playlist.position() else {
            return;
        };
        let file_name = self
            .playlist
            .current_path()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut text = format!("{index} / {total} · {file_name}");
        if let Some(cursor) = self.pdf_page {
            text.push_str(&format!(" · Page {} / {}", cursor.current_page(), cursor.total()));
        }
        self.set_location_hint(text, ctx);
    }

    fn set_status(&mut self, text: impl Into<String>, ctx: &egui::Context) {
        self.set_status_with_duration(text, ctx, STATUS_MESSAGE_DURATION);
    }

    fn set_status_error(&mut self, text: impl Into<String>, ctx: &egui::Context) {
        self.set_status_inner(text.into(), ctx, STATUS_MESSAGE_DURATION, true);
    }

    fn set_status_with_duration(
        &mut self,
        text: impl Into<String>,
        ctx: &egui::Context,
        duration: Duration,
    ) {
        self.set_status_inner(text.into(), ctx, duration, false);
    }

    fn set_status_inner(
        &mut self,
        text: String,
        ctx: &egui::Context,
        duration: Duration,
        error: bool,
    ) {
        let now = Instant::now();
        let expires_at = now + duration;
        let fade_duration = STATUS_FADE_DURATION.min(duration);
        let fade_start = expires_at - fade_duration;
        self.status = Some(StatusMessage {
            text,
            expires_at,
            fade_start,
            fade_duration,
            error,
        });
        ctx.request_repaint();
        if fade_start > now {
            ctx.request_repaint_after(fade_start - now);
        } else {
            ctx.request_repaint_after(Duration::from_millis(50).min(duration));
        }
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
        for update in self.ocr_worker.drain_progress() {
            if self.pending_page_ocr_request != Some(update.id) {
                continue;
            }
            let text = match update.progress.stage {
                OcrPageStage::Detecting => format!(
                    "OCR 整页识别中：分块 {}/{}",
                    update.progress.completed, update.progress.total
                ),
                OcrPageStage::Recognizing => format!(
                    "OCR 整页识别中：识别行 {}/{}",
                    update.progress.completed, update.progress.total
                ),
            };
            self.set_status_with_duration(text, ctx, Duration::from_secs(300));
        }
        for result in self.ocr_worker.drain() {
            let selection_match = self.pending_ocr_request == Some(result.id);
            let page_match = self.pending_page_ocr_request == Some(result.id);
            if !selection_match && !page_match {
                continue;
            }
            if selection_match {
                self.pending_ocr_request = None;
            }
            if page_match {
                self.pending_page_ocr_request = None;
                self.page_ocr_cancel = None;
            }
            self.apply_ocr_result(result, ctx);
        }
    }

    fn apply_ocr_result(&mut self, result: OcrJobResult, ctx: &egui::Context) {
        let is_page = matches!(result.target, OcrJobTarget::Page(_));
        match result.outcome {
            Ok(success) => {
                if success.spans.is_empty() {
                    self.text_selection.set_spans(Vec::new());
                    let message = if is_page {
                        "No text recognized on this page."
                    } else {
                        "No text recognized in the selected region."
                    };
                    self.set_status(message, ctx);
                    return;
                }
                let line_count = success.spans.len();
                self.text_selection.set_spans(success.spans);
                let rect = match result.target {
                    OcrJobTarget::Selection(rect) | OcrJobTarget::Page(rect) => rect,
                };
                self.text_selection.select_box(
                    DocPoint::new(rect.x, rect.y),
                    DocPoint::new(rect.x + rect.width, rect.y + rect.height),
                );
                let message = if is_page {
                    format!(
                        "OCR: recognized {line_count} line(s) in {:.2}s",
                        success.elapsed_ms / 1000.0
                    )
                } else {
                    format!(
                        "OCR: recognized {line_count} line(s) in {:.0} ms",
                        success.elapsed_ms
                    )
                };
                self.set_status(message, ctx);
            }
            Err(error) => {
                if matches!(error, OcrError::PageCancelled) {
                    self.set_status("OCR 整页识别已取消", ctx);
                    return;
                }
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

    fn cancel_page_ocr(&mut self, ctx: &egui::Context) {
        if let Some(cancel) = &self.page_ocr_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if self.pending_page_ocr_request.is_some() {
            self.set_status_with_duration(
                "OCR 整页识别中：正在取消...",
                ctx,
                Duration::from_secs(30),
            );
        }
    }

    fn reset_page_ocr_state(&mut self) {
        if let Some(cancel) = &self.page_ocr_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.pending_page_ocr_request = None;
        self.page_ocr_cancel = None;
    }

    fn start_page_ocr(&mut self, ctx: &egui::Context) {
        if self.pending_page_ocr_request.is_some() {
            self.cancel_page_ocr(ctx);
            return;
        }
        let Some(service) = self.ocr.clone() else {
            self.set_status(
                "OCR is unavailable: config directory not found on this platform",
                ctx,
            );
            return;
        };
        if !service.enabled() {
            self.set_status_error("OCR 未启用，请先运行 /ocr on", ctx);
            return;
        }
        let Some(image) = self.image.as_ref() else {
            self.set_status_error("No document is open", ctx);
            return;
        };
        match page_ocr_decision(
            image.svg.is_some(),
            image.pdf.is_some(),
            image.native_text_layer,
        ) {
            PageOcrDecision::HasNativeTextLayer => {
                self.set_status(
                    "当前页面已有原生文本层，优先使用原生选字（未运行整页 OCR）",
                    ctx,
                );
                return;
            }
            PageOcrDecision::SvgUnsupported => {
                self.set_status(
                    "当前 SVG 暂无原生文本层，整页 OCR 仅支持位图或扫描版 PDF",
                    ctx,
                );
                return;
            }
            PageOcrDecision::Eligible => {}
        }
        let pixels = Arc::clone(&image.pixels);
        let doc_size = image.size;
        self.text_selection.set_spans(Vec::new());
        self.selection_drag_anchor = None;
        self.ocr_drag_rect = None;
        self.pending_ocr_request = None;
        let (id, cancel) =
            self.ocr_worker
                .request_page(service, pixels, doc_size, ctx);
        self.pending_page_ocr_request = Some(id);
        self.page_ocr_cancel = Some(cancel);
        self.set_status_with_duration(
            "OCR 整页识别中：准备分块...",
            ctx,
            Duration::from_secs(300),
        );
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
        if self.pending_page_ocr_request.is_some() {
            self.cancel_page_ocr(ctx);
            self.pending_page_ocr_request = None;
            self.page_ocr_cancel = None;
        }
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
                self.reset_page_ocr_state();
                self.viewport = None;
                self.error = None;
                self.pending_rerender_id = None;
                self.page_change_pending = false;
                self.last_rerender_scale = None;
                self.rerender_due = None;
                self.show_location_hint(ctx);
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
                self.reset_page_ocr_state();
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
                    self.reset_page_ocr_state();
                }
                self.page_change_pending = false;
                if reset {
                    self.viewport = None;
                    self.last_rerender_scale = None;
                    self.rerender_due = None;
                    self.show_location_hint(ctx);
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
        self.reset_page_ocr_state();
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
        self.thumbnail_scroll_to_current = true;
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

    fn playlist_summary(&self) -> Option<String> {
        let (index, total) = self.playlist.position()?;
        let name = self
            .playlist
            .current_path()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some(format!("{index} / {total} {name}"))
    }

    fn record_history(&mut self, command: &str) {
        if !self.history.record(command) {
            return;
        }
        if let Some(path) = &self.history_path
            && let Err(error) = self.history.save_to(path)
        {
            eprintln!(
                "[peji] failed to save history '{}': {error}",
                path.display()
            );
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
                if self.ensure_no_pending_metadata_edit(ctx) {
                    if self.playlist.next_image() {
                        self.load_current(ctx);
                        if let Some(summary) = self.playlist_summary() {
                            self.set_status(summary, ctx);
                        }
                    } else if let Some(summary) = self.playlist_summary() {
                        self.set_status(format!("Already at last file: {summary}"), ctx);
                    } else {
                        self.set_status_error("No files in the directory", ctx);
                    }
                }
            }
            Command::Previous => {
                if self.ensure_no_pending_metadata_edit(ctx) {
                    if self.playlist.previous_image() {
                        self.load_current(ctx);
                        if let Some(summary) = self.playlist_summary() {
                            self.set_status(summary, ctx);
                        }
                    } else if let Some(summary) = self.playlist_summary() {
                        self.set_status(format!("Already at first file: {summary}"), ctx);
                    } else {
                        self.set_status_error("No files in the directory", ctx);
                    }
                }
            }
            Command::NextPage => self.advance_page_or_file(true, ctx),
            Command::PreviousPage => self.advance_page_or_file(false, ctx),
            Command::GoToPage { page } => {
                if self.pdf_page.is_some() {
                    self.go_to_pdf_page(page, ctx);
                    if let Some(cursor) = self.pdf_page {
                        self.set_status(
                            format!("Page {} / {}", cursor.current_page(), cursor.total()),
                            ctx,
                        );
                    }
                } else {
                    self.set_status_error("No PDF document is open", ctx);
                }
            }
            Command::CopySelection => {
                let text = self.text_selection.selected_text().to_owned();
                if text.is_empty() {
                    self.set_status_error("No text selected to copy", ctx);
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
                let feedback = if let (Some(image), Some(viewport)) =
                    (&self.image, &mut self.viewport)
                {
                    if viewport.apply_command(command, image.size, view_size) {
                        Some((viewport.scale(), viewport.rotation().degrees()))
                    } else {
                        None
                    }
                } else {
                    None
                };
                match command {
                    Command::ZoomTo { .. } => {
                        if let Some((scale, _)) = feedback {
                            self.set_status(format!("Zoom: {:.0}%", scale * 100.0), ctx);
                        } else {
                            self.set_status_error("No document is open", ctx);
                        }
                    }
                    Command::ActualSize => {
                        if let Some((scale, _)) = feedback {
                            self.set_status(
                                format!("Zoom: {:.0}% (actual size)", scale * 100.0),
                                ctx,
                            );
                        } else {
                            self.set_status_error("No document is open", ctx);
                        }
                    }
                    Command::FitToWindow => {
                        if let Some((scale, _)) = feedback {
                            self.set_status(
                                format!("Zoom: {:.0}% (fit to window)", scale * 100.0),
                                ctx,
                            );
                        } else {
                            self.set_status_error("No document is open", ctx);
                        }
                    }
                    Command::Rotate { .. } => {
                        if let Some((_, degrees)) = feedback {
                            self.set_status(format!("Rotation: {degrees:.0}°"), ctx);
                        } else {
                            self.set_status_error("No document is open", ctx);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn dispatch_action(&mut self, action: Action, ctx: &egui::Context) {
        let center = ctx.content_rect();
        let anchor = ViewPoint::new(
            f64::from(center.width() / 2.0),
            f64::from(center.height() / 2.0),
        );
        match action {
            Action::CommandBar => self.command_bar.activate(),
            Action::Settings => self.open_settings(),
            Action::ToggleToolbar => self.toggle_toolbar_mode(ctx),
            Action::ToggleFullscreen => self.toggle_fullscreen(ctx),
            Action::OcrPage => self.start_page_ocr(ctx),
            Action::ZoomIn => self.pending_commands.push(Command::Zoom {
                factor: 1.25,
                anchor,
            }),
            Action::ZoomOut => self.pending_commands.push(Command::Zoom {
                factor: 1.0 / 1.25,
                anchor,
            }),
            Action::ClearSelection if self.pending_page_ocr_request.is_some() => {
                self.cancel_page_ocr(ctx);
            }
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

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.is_fullscreen = !self.is_fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.is_fullscreen));
        self.set_status(
            format!(
                "全屏：{}",
                if self.is_fullscreen { "开启" } else { "关闭" }
            ),
            ctx,
        );
        ctx.request_repaint();
    }

    fn toggle_toolbar_mode(&mut self, ctx: &egui::Context) {
        let mode = self.toolbar_mode.toggled();
        self.toolbar_mode = mode;
        self.config.general.toolbar_mode = mode;
        self.toolbar_reveal.reset();
        self.settings_error = None;
        if let Some(path) = self.config_path.clone() {
            match set_toolbar_mode(&path, mode) {
                Ok(config) => self.apply_loaded_config(config, ctx),
                Err(error) => self.settings_error = Some(error.to_string()),
            }
        }
        self.set_status(format!("界面模式：{}", mode.label()), ctx);
        ctx.request_repaint();
    }

    fn apply_context_menu_action(&mut self, action: ContextMenuAction, ctx: &egui::Context) {
        match action {
            ContextMenuAction::CopySelection => self.dispatch_action(Action::Copy, ctx),
            ContextMenuAction::OcrSelection => {
                let Some(rect) = self.text_selection.selection_rect() else {
                    self.set_status_error("请先在图片上选择 OCR 区域", ctx);
                    return;
                };
                if !self.ocr.as_ref().is_some_and(|service| service.enabled()) {
                    self.set_status_error("OCR 未启用，请先运行 /ocr on", ctx);
                    return;
                }
                self.start_ocr_request(rect, ctx);
            }
            ContextMenuAction::OcrPage => {
                if !self.ocr.as_ref().is_some_and(|service| service.enabled()) {
                    self.set_status_error("OCR 未启用，请先运行 /ocr on", ctx);
                    return;
                }
                self.start_page_ocr(ctx);
            }
            ContextMenuAction::Metadata => {
                self.apply_meta_command(MetaCommand::Toggle, ctx);
            }
            ContextMenuAction::FitToWindow => self.dispatch_action(Action::FitToWindow, ctx),
            ContextMenuAction::ActualSize => self.dispatch_action(Action::ActualSize, ctx),
            ContextMenuAction::Rotate => self.dispatch_action(Action::Rotate, ctx),
            ContextMenuAction::ToggleFullscreen => {
                self.dispatch_action(Action::ToggleFullscreen, ctx);
            }
            ContextMenuAction::Settings => self.dispatch_action(Action::Settings, ctx),
        }
    }

    fn apply_ocr_command(&mut self, command: OcrCommand, ctx: &egui::Context) {
        if matches!(command, OcrCommand::Page) {
            self.start_page_ocr(ctx);
            return;
        }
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
            self.reset_page_ocr_state();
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
            self.process_command_bar_events(ui);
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

    fn process_command_bar_events(&mut self, ui: &mut egui::Ui) {
        let events = ui.input(|input| input.events.clone());
        for event in events {
            match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    let ctrl = modifiers.command || modifiers.ctrl;
                    let shift = modifiers.shift;
                    if ctrl {
                        match key {
                            egui::Key::A => {
                                self.command_bar.editor.home();
                                self.command_bar.clear_completion_and_error();
                                self.command_bar.history_nav.reset();
                                self.command_bar.touched();
                            }
                            egui::Key::E => {
                                self.command_bar.editor.end();
                                self.command_bar.clear_completion_and_error();
                                self.command_bar.history_nav.reset();
                                self.command_bar.touched();
                            }
                            egui::Key::U => {
                                self.command_bar.editor.kill_to_start();
                                self.command_bar.clear_completion_and_error();
                                self.command_bar.history_nav.reset();
                                self.command_bar.touched();
                            }
                            egui::Key::K => {
                                self.command_bar.editor.kill_to_end();
                                self.command_bar.clear_completion_and_error();
                                self.command_bar.history_nav.reset();
                                self.command_bar.touched();
                            }
                            egui::Key::W => {
                                self.command_bar.editor.delete_word_before();
                                self.command_bar.clear_completion_and_error();
                                self.command_bar.history_nav.reset();
                                self.command_bar.touched();
                            }
                            _ => {}
                        }
                        continue;
                    }
                    match key {
                        egui::Key::Escape => {
                            if self.command_bar.completion.is_some() {
                                self.command_bar.completion = None;
                                self.command_bar.error = None;
                            } else {
                                self.command_bar.close();
                            }
                            self.command_bar.touched();
                        }
                        egui::Key::Enter => {
                            let ctx = ui.ctx().clone();
                            self.submit_command_bar(&ctx);
                        }
                        egui::Key::Tab => {
                            self.tab_complete(shift);
                        }
                        egui::Key::Backspace => {
                            self.command_bar.editor.backspace();
                            self.command_bar.clear_completion_and_error();
                            self.command_bar.history_nav.reset();
                            self.command_bar.touched();
                        }
                        egui::Key::Delete => {
                            self.command_bar.editor.delete_forward();
                            self.command_bar.clear_completion_and_error();
                            self.command_bar.history_nav.reset();
                            self.command_bar.touched();
                        }
                        egui::Key::ArrowLeft => {
                            self.command_bar.editor.move_left();
                            self.command_bar.completion = None;
                            self.command_bar.history_nav.reset();
                            self.command_bar.touched();
                        }
                        egui::Key::ArrowRight => {
                            self.command_bar.editor.move_right();
                            self.command_bar.completion = None;
                            self.command_bar.history_nav.reset();
                            self.command_bar.touched();
                        }
                        egui::Key::Home => {
                            self.command_bar.editor.home();
                            self.command_bar.completion = None;
                            self.command_bar.history_nav.reset();
                            self.command_bar.touched();
                        }
                        egui::Key::End => {
                            self.command_bar.editor.end();
                            self.command_bar.completion = None;
                            self.command_bar.history_nav.reset();
                            self.command_bar.touched();
                        }
                        egui::Key::ArrowUp => {
                            if self.command_bar.completion.is_some() {
                                if let Some(text) = self
                                    .command_bar
                                    .completion
                                    .as_mut()
                                    .and_then(CompletionSession::select_previous)
                                    .map(str::to_string)
                                {
                                    self.command_bar.editor.set_text(text);
                                }
                            } else {
                                let current = self.command_bar.editor.text().to_string();
                                if let Some(entry) =
                                    self.command_bar.history_nav.previous(&self.history, &current)
                                {
                                    self.command_bar.editor.set_text(entry);
                                }
                            }
                            self.command_bar.error = None;
                            self.command_bar.touched();
                        }
                        egui::Key::ArrowDown => {
                            if self.command_bar.completion.is_some() {
                                if let Some(text) = self
                                    .command_bar
                                    .completion
                                    .as_mut()
                                    .and_then(CompletionSession::select_next)
                                    .map(str::to_string)
                                {
                                    self.command_bar.editor.set_text(text);
                                }
                            } else if let Some(entry) =
                                self.command_bar.history_nav.next(&self.history)
                            {
                                self.command_bar.editor.set_text(entry);
                            }
                            self.command_bar.error = None;
                            self.command_bar.touched();
                        }
                        _ => {}
                    }
                }
                egui::Event::Text(text) if !text.is_empty() => {
                    self.command_bar.editor.insert(&text);
                    self.command_bar.clear_completion_and_error();
                    self.command_bar.history_nav.reset();
                    self.command_bar.touched();
                }
                egui::Event::Paste(text) if !text.is_empty() => {
                    self.command_bar.editor.insert(&text);
                    self.command_bar.clear_completion_and_error();
                    self.command_bar.history_nav.reset();
                    self.command_bar.touched();
                }
                _ => {}
            }
        }
        ui.input_mut(|input| {
            input.events.retain(|event| {
                !matches!(
                    event,
                    egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::Paste(_)
                )
            });
        });
    }

    fn tab_complete(&mut self, reverse: bool) {
        if self.command_bar.completion.is_some() {
            let selected = self
                .command_bar
                .completion
                .as_mut()
                .and_then(|session| {
                    if reverse {
                        session.select_previous()
                    } else {
                        session.select_next()
                    }
                })
                .map(str::to_string);
            if let Some(text) = selected {
                self.command_bar.editor.set_text(text);
            }
        } else {
            let candidates = completion_candidates(self.command_bar.editor.text());
            if let Some(session) = CompletionSession::new(candidates) {
                if let Some(text) = session.current().map(str::to_string) {
                    self.command_bar.editor.set_text(text);
                }
                self.command_bar.completion = Some(session);
            }
        }
        self.command_bar.error = None;
        self.command_bar.touched();
    }

    fn submit_command_bar(&mut self, ctx: &egui::Context) {
        let input = self.command_bar.editor.text().trim().to_string();
        if input.is_empty() {
            self.command_bar.close();
            return;
        }
        match parse_command_bar_with_aliases(&input, &self.config.aliases) {
            Ok(command) => {
                self.command_bar.close();
                self.record_history(&input);
                match command {
                    CommandBarCommand::Core(command) => self.pending_commands.push(command),
                    CommandBarCommand::Ocr(command) => self.pending_ocr_commands.push(command),
                    CommandBarCommand::Meta(command) => self.pending_meta_commands.push(command),
                    CommandBarCommand::Config(command) => {
                        self.pending_config_commands.push(command);
                    }
                    CommandBarCommand::Help(command) => self.apply_help_command(command, ctx),
                    CommandBarCommand::Navigation(command) => {
                        self.apply_navigation_command(command, ctx);
                    }
                }
            }
            Err(error) => {
                self.command_bar.error = Some(error.to_string());
                self.command_bar.completion = None;
                self.command_bar.touched();
            }
        }
    }

    fn apply_help_command(&mut self, command: HelpCommand, ctx: &egui::Context) {
        match command {
            HelpCommand::Overview => {
                self.help_panel = Some(help_overview());
            }
            HelpCommand::Topic(topic) => match help_topic(&topic) {
                Some(text) => self.help_panel = Some(text),
                None => self.set_status_error(
                    format!("unknown command: {topic} (run /help for the list)"),
                    ctx,
                ),
            },
        }
    }

    fn apply_navigation_command(&mut self, command: NavigationCommand, ctx: &egui::Context) {
        match command {
            NavigationCommand::GotoFile { index } => {
                if self.playlist.is_empty() {
                    self.set_status_error("No files in the directory", ctx);
                    return;
                }
                if !self.ensure_no_pending_metadata_edit(ctx) {
                    return;
                }
                let previous = self.playlist.current_index();
                let Some(selected) = self.playlist.go_to(index) else {
                    self.set_status_error("No files in the directory", ctx);
                    return;
                };
                if previous != Some(selected) {
                    self.load_current(ctx);
                }
                if let Some(summary) = self.playlist_summary() {
                    self.set_status(summary, ctx);
                }
            }
            NavigationCommand::Open { path } => self.open_path(&path, ctx),
        }
    }

    fn open_path(&mut self, raw_path: &str, ctx: &egui::Context) {
        let raw = raw_path.trim();
        if raw.is_empty() {
            self.set_status_error("Open failed: path is empty", ctx);
            return;
        }
        let requested = PathBuf::from(raw);
        let path = if requested.is_absolute() {
            requested
        } else {
            self.playlist
                .current_path()
                .and_then(Path::parent)
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(|parent| parent.join(&requested))
                .unwrap_or(requested)
        };
        if !path.is_file() {
            self.set_status_error(
                format!("Open failed: file not found: {}", path.display()),
                ctx,
            );
            return;
        }
        if !is_tier1_path(&path) {
            self.set_status_error(
                format!("Open failed: unsupported file type: {}", path.display()),
                ctx,
            );
            return;
        }
        if !self.ensure_no_pending_metadata_edit(ctx) {
            return;
        }
        self.open_file_with_playlist(path, ctx);
    }

    fn open_file_with_playlist(&mut self, path: PathBuf, ctx: &egui::Context) {
        let previous_dir = self
            .playlist
            .current_path()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let new_dir = path.parent().map(Path::to_path_buf);
        let entries = scan_directory(&path);
        self.playlist = Playlist::new(entries, Some(&path));
        if previous_dir != new_dir {
            self.reset_thumbnail_state();
        }
        self.thumbnail_scroll_to_current = true;
        self.load_current(ctx);
        let summary = self
            .playlist_summary()
            .unwrap_or_else(|| path.display().to_string());
        self.set_status(format!("Opened: {summary}"), ctx);
    }

    fn reset_thumbnail_state(&mut self) {
        self.thumbnail_generation = self.thumbnail_generation.wrapping_add(1);
        self.thumbnail_cache.clear();
        self.thumbnail_inflight.clear();
        self.thumbnail_scroll_to_current = true;
    }

    fn handle_dropped_paths(&mut self, paths: &[PathBuf], ctx: &egui::Context) {
        match resolve_dropped_paths(paths) {
            Ok(open) => {
                if !self.ensure_no_pending_metadata_edit(ctx) {
                    return;
                }
                self.open_file_with_playlist(open.path, ctx);
            }
            Err(error) => {
                self.set_status_error(format!("拖拽打开失败：{error}"), ctx);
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
            ConfigCommand::Settings => self.open_settings(),
        }
    }

    fn open_settings(&mut self) {
        self.command_bar.close();
        self.help_panel = None;
        self.settings_open = true;
        self.settings_recording_action = None;
        self.settings_modifier_tap.cancel();
        self.settings_error = None;
        self.settings_pending_delete_plan = None;
        self.settings_history_draft = self.config.general.history_limit;
        self.settings_theme_color_draft = self.config.general.theme_color.to_hex();
        self.settings_thumbnail_limit_draft = self.config.general.thumbnail_cache_limit;
        self.sync_alias_rows();
    }

    fn sync_alias_rows(&mut self) {
        self.settings_alias_rows = self
            .config
            .aliases
            .entries()
            .map(|(alias, target)| AliasEditRow {
                original: alias.to_string(),
                alias: alias.to_string(),
                target: target.to_string(),
            })
            .collect();
    }

    fn apply_loaded_config(&mut self, config: LoadedConfig, ctx: &egui::Context) {
        let history_limit = config.general.history_limit;
        let toolbar_mode = config.general.toolbar_mode;
        let theme_color_draft = config.general.theme_color.to_hex();
        let thumbnail_cache_limit = config.general.thumbnail_cache_limit;
        let summary = config.conflict_summary();
        let mode_changed = self.toolbar_mode != toolbar_mode;
        self.config = config;
        self.config_warning = summary;
        self.writeback_manager
            .set_backup_enabled(self.config.metadata.backup);
        self.history.set_limit(history_limit);
        if let Some(path) = &self.history_path {
            let _ = self.history.save_to(path);
        }
        self.toolbar_mode = toolbar_mode;
        if mode_changed {
            self.toolbar_reveal.reset();
        }
        self.thumbnail_cache.set_capacity(thumbnail_cache_limit);
        self.settings_theme_color_draft = theme_color_draft;
        self.settings_thumbnail_limit_draft = thumbnail_cache_limit;
        apply_theme_to_context(ctx, &self.config.general);
        if self.settings_open {
            self.settings_history_draft = history_limit;
            self.sync_alias_rows();
        }
    }

    fn sync_config_from_disk(&mut self, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        match load_config(&path) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
            }
            Err(error) => {
                self.settings_error = Some(format!("Config reload failed: {error}"));
                self.set_status_error(format!("Config reload failed: {error}"), ctx);
            }
        }
    }

    fn reload_config(&mut self, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.set_status("Config directory is unavailable on this platform", ctx);
            return;
        };
        match load_config(&path) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                let summary = self.config.conflict_summary();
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

    fn settings_apply_metadata_backup(&mut self, backup: bool, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            return;
        };
        match set_metadata_backup(&path, backup) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.writeback_manager.set_backup_enabled(backup);
                self.settings_error = None;
                self.set_status(format!("已保存：metadata.backup = {backup}"), ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_apply_history_limit(&mut self, limit: usize, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            self.settings_history_draft = self.config.general.history_limit;
            return;
        };
        match set_history_limit(&path, limit) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("已保存：history_limit = {limit}"), ctx);
            }
            Err(error) => {
                self.settings_error = Some(error.to_string());
                self.settings_history_draft = self.config.general.history_limit;
            }
        }
    }

    fn settings_apply_toolbar_mode(&mut self, mode: ToolbarMode, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.toolbar_mode = mode;
            self.config.general.toolbar_mode = mode;
            self.toolbar_reveal.reset();
            ctx.request_repaint();
            return;
        };
        match set_toolbar_mode(&path, mode) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("已保存：toolbar_mode = {}", mode.as_str()), ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_apply_theme_mode(&mut self, mode: ThemeMode, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.config.general.theme_mode = mode;
            apply_theme_to_context(ctx, &self.config.general);
            return;
        };
        match set_theme_mode(&path, mode) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("已保存：theme_mode = {}", mode.as_str()), ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_apply_theme_color(&mut self, color: ThemeColor, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.config.general.theme_color = color;
            self.settings_theme_color_draft = color.to_hex();
            apply_theme_to_context(ctx, &self.config.general);
            return;
        };
        match set_theme_color(&path, color) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("已保存：theme_color = {}", color.to_hex()), ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_apply_thumbnails(&mut self, enabled: bool, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.config.general.thumbnails = enabled;
            ctx.request_repaint();
            return;
        };
        match set_thumbnails(&path, enabled) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("已保存：thumbnails = {enabled}"), ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_apply_thumbnail_limit(&mut self, limit: usize, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            self.settings_thumbnail_limit_draft = self.config.general.thumbnail_cache_limit;
            return;
        };
        match set_thumbnail_cache_limit(&path, limit) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("已保存：thumbnail_cache_limit = {limit}"), ctx);
            }
            Err(error) => {
                self.settings_error = Some(error.to_string());
                self.settings_thumbnail_limit_draft = self.config.general.thumbnail_cache_limit;
            }
        }
    }

    fn settings_record_binding(
        &mut self,
        action: Action,
        binding: KeyBinding,
        ctx: &egui::Context,
    ) {
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            return;
        };
        match set_keybinding(&path, &self.config, action, binding) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("键位已保存：{} = {}", action.name(), binding), ctx);
            }
            Err(error) => {
                self.settings_error = Some(format!("未保存：{error}"));
            }
        }
    }

    fn settings_reset_binding(&mut self, action: Action, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            return;
        };
        match reset_keybinding(&path, action) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_recording_action = None;
                self.settings_error = None;
                self.set_status(format!("已恢复默认键位：{}", action.name()), ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_reset_all_bindings(&mut self, ctx: &egui::Context) {
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            return;
        };
        match reset_all_keybindings(&path) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_recording_action = None;
                self.settings_error = None;
                self.set_status("已恢复全部默认键位", ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_save_alias_row(&mut self, index: usize, ctx: &egui::Context) {
        let Some(row) = self.settings_alias_rows.get(index).cloned() else {
            return;
        };
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            return;
        };
        match save_alias(&path, Some(&row.original), &row.alias, &row.target) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status("命令别名已保存", ctx);
            }
            Err(error) => self.settings_error = Some(format!("未保存：{error}")),
        }
    }

    fn settings_delete_alias_row(&mut self, index: usize, ctx: &egui::Context) {
        let Some(row) = self.settings_alias_rows.get(index).cloned() else {
            return;
        };
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            return;
        };
        match remove_alias(&path, &row.original) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_error = None;
                self.set_status(format!("已删除别名：{}", row.original), ctx);
            }
            Err(error) => self.settings_error = Some(error.to_string()),
        }
    }

    fn settings_add_alias(&mut self, ctx: &egui::Context) {
        let alias = self.settings_alias_new_name.trim().to_string();
        let target = self.settings_alias_new_target.trim().to_string();
        let Some(path) = self.config_path.clone() else {
            self.settings_error = Some("配置目录不可用".to_string());
            return;
        };
        match save_alias(&path, None, &alias, &target) {
            Ok(config) => {
                self.apply_loaded_config(config, ctx);
                self.settings_alias_new_name.clear();
                self.settings_alias_new_target.clear();
                self.settings_error = None;
                self.set_status("命令别名已添加", ctx);
            }
            Err(error) => self.settings_error = Some(format!("未添加：{error}")),
        }
    }

    fn settings_apply_ocr_action(
        &mut self,
        action: OcrUiAction,
        service: &OcrService,
        ctx: &egui::Context,
    ) {
        match action {
            OcrUiAction::Download(plan_id) => match service.download_plan(&plan_id) {
                Ok(outcome) => {
                    self.settings_error = None;
                    let message = match outcome {
                        OcrUseOutcome::DownloadStarted { plan_name, .. } => {
                            format!("开始下载 OCR 方案：{plan_name}")
                        }
                        OcrUseOutcome::AlreadyDownloading { plan_name, .. } => {
                            format!("OCR 方案正在下载：{plan_name}")
                        }
                        OcrUseOutcome::Selected { plan_name, .. } => {
                            format!("OCR 当前方案：{plan_name}")
                        }
                    };
                    self.set_status(message, ctx);
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                Err(error) => self.settings_error = Some(error.to_string()),
            },
            OcrUiAction::Use(plan_id) => match service.use_plan(&plan_id) {
                Ok(outcome) => {
                    self.sync_config_from_disk(ctx);
                    self.settings_error = None;
                    let message = match outcome {
                        OcrUseOutcome::Selected { plan_name, .. } => {
                            format!("OCR 当前方案：{plan_name}")
                        }
                        OcrUseOutcome::DownloadStarted { plan_name, .. } => {
                            format!("开始下载 OCR 方案：{plan_name}")
                        }
                        OcrUseOutcome::AlreadyDownloading { plan_name, .. } => {
                            format!("OCR 方案正在下载：{plan_name}")
                        }
                    };
                    self.set_status(message, ctx);
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                Err(error) => self.settings_error = Some(error.to_string()),
            },
            OcrUiAction::Cancel(plan_id) => match service.cancel_download(&plan_id) {
                Ok(message) => {
                    self.settings_error = None;
                    self.set_status(message, ctx);
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                Err(error) => self.settings_error = Some(error.to_string()),
            },
            OcrUiAction::AskDelete(plan_id) => {
                self.settings_pending_delete_plan = Some(plan_id);
                self.settings_error = None;
            }
            OcrUiAction::CancelDelete => {
                self.settings_pending_delete_plan = None;
            }
            OcrUiAction::ConfirmDelete(plan_id) => match service.remove_plan(&plan_id) {
                Ok(message) => {
                    self.settings_pending_delete_plan = None;
                    self.sync_config_from_disk(ctx);
                    self.settings_error = None;
                    self.set_status(message, ctx);
                }
                Err(error) => self.settings_error = Some(error.to_string()),
            },
        }
    }

    fn process_settings_events(&mut self, ui: &mut egui::Ui) {
        if let Some(action) = self.settings_recording_action {
            let events = ui.input(|input| input.events.clone());
            let mut captured = None;
            let mut cancelled = false;
            for event in events {
                match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } => {
                        if key == egui::Key::Escape
                            && !modifiers.ctrl
                            && !modifiers.command
                            && !modifiers.alt
                        {
                            cancelled = true;
                            break;
                        }
                        if matches!(key, egui::Key::AltLeft | egui::Key::AltRight) {
                            // Could become a standalone Alt tap or the start of
                            // Alt+key; wait for the release/next key to decide.
                            self.settings_modifier_tap.key_down();
                            continue;
                        }
                        self.settings_modifier_tap.other_input();
                        if let Some(code) = key_code_from_egui(key) {
                            let ctrl = modifiers.command || modifiers.ctrl;
                            captured =
                                Some(KeyBinding::new(code, ctrl, modifiers.shift, modifiers.alt));
                            break;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::AltLeft | egui::Key::AltRight,
                        pressed: false,
                        ..
                    } => {
                        if self.settings_modifier_tap.key_up() {
                            captured = Some(KeyBinding::new(KeyCode::Alt, false, false, false));
                            break;
                        }
                    }
                    egui::Event::ModifiersChanged(modifiers) => {
                        if modifiers.alt {
                            self.settings_modifier_tap.key_down();
                        } else if self.settings_modifier_tap.is_down()
                            && self.settings_modifier_tap.key_up()
                        {
                            captured = Some(KeyBinding::new(KeyCode::Alt, false, false, false));
                            break;
                        }
                    }
                    egui::Event::Copy => {
                        self.settings_modifier_tap.other_input();
                        captured = Some(KeyBinding::new(KeyCode::Char('C'), true, false, false));
                        break;
                    }
                    egui::Event::Text(_)
                    | egui::Event::Paste(_)
                    | egui::Event::PointerButton { pressed: true, .. } => {
                        self.settings_modifier_tap.other_input();
                    }
                    _ => {}
                }
            }
            if cancelled || captured.is_some() {
                ui.input_mut(|input| {
                    input.events.retain(|event| {
                        !matches!(
                            event,
                            egui::Event::Key { .. }
                                | egui::Event::Text(_)
                                | egui::Event::Paste(_)
                                | egui::Event::ModifiersChanged(_)
                        )
                    });
                });
                self.settings_recording_action = None;
                self.settings_modifier_tap.cancel();
                if cancelled {
                    self.settings_error = None;
                } else if let Some(binding) = captured {
                    let ctx = ui.ctx().clone();
                    self.settings_record_binding(action, binding, &ctx);
                }
            }
            return;
        }
        if ui.input_mut(|input| {
            input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
        }) {
            self.settings_open = false;
            self.settings_recording_action = None;
            self.settings_modifier_tap.cancel();
            self.settings_pending_delete_plan = None;
            self.settings_error = None;
        }
    }

    fn draw_settings_general(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("通用");
        ui.label("设置修改会立即写入 config.toml 并同步当前会话，无需 /reload。");
        ui.add_space(8.0);
        let mut backup = self.config.metadata.backup;
        if ui
            .checkbox(&mut backup, "元数据写回前创建 .peji-backup 备份")
            .changed()
        {
            self.settings_apply_metadata_backup(backup, ctx);
        }
        ui.add_space(4.0);
        let mut thumbnails = self.config.general.thumbnails;
        if ui
            .checkbox(&mut thumbnails, "工具栏模式显示缩略图条")
            .changed()
        {
            self.settings_apply_thumbnails(thumbnails, ctx);
        }
        ui.add_space(8.0);
        ui.label("命令栏历史上限");
        let response = ui.add(
            egui::Slider::new(
                &mut self.settings_history_draft,
                MIN_HISTORY_LIMIT..=MAX_HISTORY_LIMIT,
            )
            .text("条"),
        );
        if (response.drag_stopped() || (response.changed() && !response.dragged()))
            && self.settings_history_draft != self.config.general.history_limit
        {
            let limit = self.settings_history_draft;
            self.settings_apply_history_limit(limit, ctx);
        }
        ui.add_space(8.0);
        ui.label("缩略图内存缓存上限（不写磁盘）");
        let response = ui.add(
            egui::Slider::new(
                &mut self.settings_thumbnail_limit_draft,
                MIN_THUMBNAIL_CACHE_LIMIT..=MAX_THUMBNAIL_CACHE_LIMIT,
            )
            .text("张"),
        );
        if (response.drag_stopped() || (response.changed() && !response.dragged()))
            && self.settings_thumbnail_limit_draft != self.config.general.thumbnail_cache_limit
        {
            let limit = self.settings_thumbnail_limit_draft;
            self.settings_apply_thumbnail_limit(limit, ctx);
        }
        if let Some(path) = &self.config_path {
            ui.add_space(10.0);
            ui.label(egui::RichText::new("配置文件").strong());
            ui.monospace(path.display().to_string());
        }
        if let Some(error) = &self.settings_error {
            ui.add_space(6.0);
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn draw_settings_appearance(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("外观");
        ui.label("主题与界面模式修改会立即写入 config.toml 并应用到当前窗口。");
        ui.add_space(8.0);

        ui.label(egui::RichText::new("界面模式").strong());
        ui.horizontal(|ui| {
            for mode in [ToolbarMode::Minimal, ToolbarMode::Toolbar] {
                if ui
                    .selectable_label(self.toolbar_mode == mode, mode.label())
                    .clicked()
                    && self.toolbar_mode != mode
                {
                    self.settings_apply_toolbar_mode(mode, ctx);
                }
            }
        });
        let toggle_hint = self
            .config
            .keybindings
            .bindings_for(Action::ToggleToolbar)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let toggle_hint = if toggle_hint.is_empty() {
            "(未绑定)".to_string()
        } else {
            toggle_hint.join(" / ")
        };
        ui.label(
            egui::RichText::new(format!(
                "极简模式仅显示图片与短暂提示，鼠标移到窗口顶部或底部边缘时临时浮现工具栏。切换快捷键：{toggle_hint}（单独按下并释放）"
            ))
            .small(),
        );
        ui.add_space(10.0);

        ui.label(egui::RichText::new("主题模式").strong());
        ui.horizontal(|ui| {
            for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
                if ui
                    .selectable_label(self.config.general.theme_mode == mode, mode.label())
                    .clicked()
                    && self.config.general.theme_mode != mode
                {
                    self.settings_apply_theme_mode(mode, ctx);
                }
            }
        });
        ui.add_space(10.0);

        ui.label(egui::RichText::new("主题色").strong());
        let accent = accent_color(self.config.general.theme_color);
        let mut rgb = self.config.general.theme_color.rgb();
        ui.horizontal(|ui| {
            ui.label("颜色选择器");
            let response = ui.color_edit_button_srgb(&mut rgb);
            if response.changed() {
                let color = ThemeColor::new(rgb[0], rgb[1], rgb[2]);
                if color != self.config.general.theme_color {
                    self.settings_apply_theme_color(color, ctx);
                }
            }
            ui.label(egui::RichText::new(self.config.general.theme_color.to_hex()).color(accent).monospace());
        });
        ui.horizontal(|ui| {
            ui.label("十六进制");
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.settings_theme_color_draft)
                    .desired_width(120.0)
                    .hint_text("#RRGGBB"),
            );
            let submitted = response.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui.button("应用").clicked() || submitted {
                match parse_hex_color(&self.settings_theme_color_draft) {
                    Ok(color) => self.settings_apply_theme_color(color, ctx),
                    Err(error) => {
                        self.settings_error = Some(error);
                    }
                }
            }
            if ui.button("恢复默认").clicked() {
                self.settings_apply_theme_color(ThemeColor::DEFAULT, ctx);
            }
        });
        ui.label(
            egui::RichText::new("应用到工具栏选中态、命令栏提示符、选区高亮、设置控件和状态栏关键信息。")
                .small(),
        );
        if let Some(error) = &self.settings_error {
            ui.add_space(6.0);
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn draw_settings_ocr(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("OCR");
        let Some(service) = self.ocr.clone() else {
            ui.label("OCR 在当前平台不可用（无法确定配置目录）");
            return;
        };
        let mut enabled = service.enabled();
        if ui.checkbox(&mut enabled, "启用 OCR（总开关）").changed() {
            match service.set_enabled(enabled) {
                Ok(()) => {
                    self.sync_config_from_disk(ctx);
                    self.settings_error = None;
                }
                Err(error) => self.settings_error = Some(error.to_string()),
            }
        }
        ui.add_space(6.0);
        let listings = service.list_statuses_for_settings();
        let any_downloading = listings
            .iter()
            .any(|item| matches!(item.status, OcrPlanStatus::Downloading { .. }));
        let pending_delete = self.settings_pending_delete_plan.clone();
        let mut actions = Vec::new();
        if !enabled {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "OCR 已关闭：开启后可下载/切换方案。",
            );
        }
        for item in &listings {
            let plan = &item.plan;
            ui.group(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&plan.name);
                    ui.monospace(format!("({})", plan.id));
                    ui.label(format!("语言: {}", plan.languages.join(", ")));
                    ui.label(format!("体积: {}", format_size(plan.total_size_bytes())));
                });
                if let Some(reason) = &plan.unavailable_reason {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("不可用: {reason}"),
                    );
                }
                match &item.status {
                    OcrPlanStatus::NotDownloaded => {
                        ui.horizontal(|ui| {
                            ui.label("状态: 未下载");
                            if plan.is_available() && enabled && ui.button("下载").clicked() {
                                actions.push(OcrUiAction::Download(plan.id.clone()));
                            }
                        });
                    }
                    OcrPlanStatus::Downloading {
                        downloaded_bytes,
                        total_bytes,
                    } => {
                        let fraction = if *total_bytes == 0 {
                            0.0
                        } else {
                            (*downloaded_bytes).min(*total_bytes) as f32 / *total_bytes as f32
                        };
                        let percent = fraction * 100.0;
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::ProgressBar::new(fraction)
                                    .desired_width(280.0)
                                    .text(format!(
                                        "下载中 {percent:.0}% ({}/{})",
                                        format_size(*downloaded_bytes),
                                        format_size(*total_bytes)
                                    )),
                            );
                            if ui.button("取消").clicked() {
                                actions.push(OcrUiAction::Cancel(plan.id.clone()));
                            }
                        });
                    }
                    OcrPlanStatus::Ready => {
                        ui.horizontal(|ui| {
                            ui.label("状态: 已就绪");
                            if item.current {
                                ui.label(
                                    egui::RichText::new("当前方案")
                                        .strong()
                                        .color(ui.visuals().selection.bg_fill),
                                );
                            } else if ui.button("设为当前").clicked() {
                                actions.push(OcrUiAction::Use(plan.id.clone()));
                            }
                            if ui.button("删除").clicked() {
                                actions.push(OcrUiAction::AskDelete(plan.id.clone()));
                            }
                        });
                    }
                    OcrPlanStatus::ChecksumFailed => {
                        ui.horizontal(|ui| {
                            ui.colored_label(ui.visuals().error_fg_color, "状态: 校验失败");
                            if plan.is_available() && enabled && ui.button("重新下载").clicked() {
                                actions.push(OcrUiAction::Download(plan.id.clone()));
                            }
                        });
                    }
                }
                if let Some(error) = &item.last_error {
                    ui.colored_label(ui.visuals().error_fg_color, format!("上次错误: {error}"));
                }
                if pending_delete.as_deref() == Some(plan.id.as_str()) {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("确认删除 {} 的已下载模型文件？", plan.name),
                        );
                        if ui.button("确认删除").clicked() {
                            actions.push(OcrUiAction::ConfirmDelete(plan.id.clone()));
                        }
                        if ui.button("取消").clicked() {
                            actions.push(OcrUiAction::CancelDelete);
                        }
                    });
                }
            });
            ui.add_space(4.0);
        }
        if let Some(error) = &self.settings_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if self.settings_ocr_was_downloading && !any_downloading {
            self.sync_config_from_disk(ctx);
        }
        self.settings_ocr_was_downloading = any_downloading;
        if any_downloading {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        for action in actions {
            self.settings_apply_ocr_action(action, &service, ctx);
        }
    }

    fn draw_settings_keybindings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("键位");
        ui.label("点击“录制”后按下组合键即捕获；Esc 取消录制；冲突会立即提示并拒绝保存。");
        if let Some(action) = self.settings_recording_action {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "正在录制 {}：请按下组合键（Esc 取消）",
                    action.name()
                ),
            );
        }
        if let Some(error) = &self.settings_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(6.0);
        let mut record_action = None;
        let mut reset_action = None;
        let mut reset_all = false;
        for action in Action::ALL {
            ui.horizontal(|ui| {
                ui.set_min_width(600.0);
                ui.monospace(format!("{:<16}", action.name()));
                let bindings = self.config.keybindings.bindings_for(action);
                let value = if bindings.is_empty() {
                    "(未绑定)".to_string()
                } else {
                    bindings
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                ui.label(format!(
                    "{value} ({})",
                    self.config.keybindings.source(action).label()
                ));
                let recording = self.settings_recording_action == Some(action);
                if ui
                    .button(if recording { "录制中..." } else { "录制" })
                    .clicked()
                {
                    record_action = Some(action);
                }
                if ui.small_button("恢复默认").clicked() {
                    reset_action = Some(action);
                }
            });
        }
        ui.add_space(6.0);
        if ui.button("全部恢复默认").clicked() {
            reset_all = true;
        }
        if let Some(action) = record_action {
            self.settings_recording_action = Some(action);
            self.settings_modifier_tap.cancel();
            self.settings_error = None;
        }
        if let Some(action) = reset_action {
            self.settings_reset_binding(action, ctx);
        }
        if reset_all {
            self.settings_reset_all_bindings(ctx);
        }
    }

    fn draw_settings_aliases(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("命令别名");
        ui.label("别名可指向内置命令，目标可带参数（如 meta copy）；修改即时保存到 config.toml。");
        if let Some(error) = &self.settings_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(6.0);
        let mut save_row = None;
        let mut delete_row = None;
        let mut add_alias = false;
        for (index, row) in self.settings_alias_rows.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut row.alias)
                        .desired_width(110.0)
                        .hint_text("别名"),
                );
                ui.label("=");
                ui.add(
                    egui::TextEdit::singleline(&mut row.target)
                        .desired_width(260.0)
                        .hint_text("目标命令"),
                );
                if ui.button("保存").clicked() {
                    save_row = Some(index);
                }
                if ui.small_button("删除").clicked() {
                    delete_row = Some(index);
                }
            });
        }
        if self.settings_alias_rows.is_empty() {
            ui.label(egui::RichText::new("(暂无命令别名)").weak());
        }
        ui.add_space(6.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_alias_new_name)
                    .desired_width(110.0)
                    .hint_text("新别名"),
            );
            ui.label("=");
            ui.add(
                egui::TextEdit::singleline(&mut self.settings_alias_new_target)
                    .desired_width(260.0)
                    .hint_text("目标命令，如 quit"),
            );
            if ui.button("添加").clicked() {
                add_alias = true;
            }
        });
        if let Some(index) = save_row {
            self.settings_save_alias_row(index, ctx);
        }
        if let Some(index) = delete_row {
            self.settings_delete_alias_row(index, ctx);
        }
        if add_alias {
            self.settings_add_alias(ctx);
        }
    }

    fn draw_settings_about(&mut self, ui: &mut egui::Ui) {
        ui.heading("关于");
        ui.horizontal(|ui| {
            if let Some(texture) = &self.logo_texture {
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(245, 247, 250))
                    .corner_radius(18.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                            texture.id(),
                            egui::vec2(96.0, 96.0),
                        )));
                    });
            }
            ui.vertical(|ui| {
                ui.heading(format!("Peji {}", env!("CARGO_PKG_VERSION")));
                ui.label("面向 Windows + Linux + macOS 的轻量 Rust 图片查看器。");
                ui.horizontal(|ui| {
                    ui.label("仓库:");
                    ui.hyperlink_to(
                        "https://github.com/AzulCat7720/Peji",
                        "https://github.com/AzulCat7720/Peji",
                    );
                });
            });
        });
        ui.add_space(6.0);
        ui.add_space(10.0);
        ui.label(egui::RichText::new("许可证清单").strong());
        for (name, license) in [
            ("Peji", "GPL-3.0-only"),
            ("egui / eframe", "MIT OR Apache-2.0"),
            ("resvg", "Apache-2.0 OR MIT"),
            ("pdfium-render", "MIT OR Apache-2.0"),
            ("PDFium (external dynamic library)", "BSD-3-Clause"),
            ("image", "MIT OR Apache-2.0"),
            ("rten", "MIT OR Apache-2.0"),
            ("serde / toml / toml_edit", "MIT OR Apache-2.0"),
            ("ureq / sha2 / flate2 / roxmltree", "MIT OR Apache-2.0"),
            ("imagesize", "MIT"),
            ("kamadak-exif", "BSD-2-Clause"),
            ("PP-OCRv6 Tiny models & dictionary", "Apache-2.0 (PaddlePaddle / PaddleOCR)"),
        ] {
            ui.horizontal(|ui| {
                ui.monospace(format!("{name:<42}"));
                ui.label(license);
            });
        }
    }

    fn draw_settings(&mut self, ui: &egui::Ui) {
        if !self.settings_open {
            return;
        }
        let ctx = ui.ctx().clone();
        let mut open = true;
        let mut close_requested = false;
        egui::Window::new("设置")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([860.0, 560.0])
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(&ctx, |ui| {
                ui.set_min_size(egui::vec2(840.0, 520.0));
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(130.0);
                        for (section, label) in [
                            (SettingsSection::General, "通用"),
                            (SettingsSection::Appearance, "外观"),
                            (SettingsSection::Ocr, "OCR"),
                            (SettingsSection::Keybindings, "键位"),
                            (SettingsSection::Aliases, "命令别名"),
                            (SettingsSection::About, "关于"),
                        ] {
                            if ui
                                .selectable_label(self.settings_section == section, label)
                                .clicked()
                                && self.settings_section != section
                            {
                                self.settings_section = section;
                                self.settings_recording_action = None;
                                self.settings_error = None;
                            }
                        }
                        ui.add_space(16.0);
                        if ui.button("关闭 (Esc)").clicked() {
                            close_requested = true;
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.set_width(660.0);
                        ui.set_min_height(520.0);
                        egui::ScrollArea::vertical()
                            .id_salt("peji_settings_scroll")
                            .max_height(520.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| match self.settings_section {
                                SettingsSection::General => {
                                    self.draw_settings_general(ui, &ctx);
                                }
                                SettingsSection::Appearance => {
                                    self.draw_settings_appearance(ui, &ctx);
                                }
                                SettingsSection::Ocr => self.draw_settings_ocr(ui, &ctx),
                                SettingsSection::Keybindings => {
                                    self.draw_settings_keybindings(ui, &ctx);
                                }
                                SettingsSection::Aliases => self.draw_settings_aliases(ui, &ctx),
                                SettingsSection::About => self.draw_settings_about(ui),
                            });
                    });
                });
            });
        if !open || close_requested {
            self.settings_open = false;
            self.settings_recording_action = None;
            self.settings_pending_delete_plan = None;
            self.settings_error = None;
        }
    }

    fn draw_command_bar(&mut self, ui: &mut egui::Ui) {
        let accent = accent_color(self.config.general.theme_color);
        let blink_elapsed = self
            .command_bar
            .blink_epoch
            .map(|epoch| epoch.elapsed())
            .unwrap_or_default();
        let interval_ms = CURSOR_BLINK_INTERVAL.as_millis() as u64;
        let elapsed_ms = blink_elapsed.as_millis() as u64;
        let cursor_visible = (elapsed_ms / interval_ms) % 2 == 0;
        let next_blink_ms = interval_ms - (elapsed_ms % interval_ms);
        ui.ctx()
            .request_repaint_after(Duration::from_millis(next_blink_ms.max(1)));

        egui::Panel::bottom("peji_command_bar").show(ui, |ui| {
            let panel_fill = ui.visuals().extreme_bg_color;
            if let Some(session) = &self.command_bar.completion {
                egui::Frame::NONE
                    .fill(panel_fill)
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(150.0)
                            .show(ui, |ui| {
                                for (index, candidate) in
                                    session.candidates().iter().enumerate()
                                {
                                    let selected = index == session.selected();
                                    let fill = if selected {
                                        ui.visuals().selection.bg_fill
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    egui::Frame::NONE
                                        .fill(fill)
                                        .inner_margin(egui::Margin::symmetric(6, 2))
                                        .show(ui, |ui| {
                                            let marker = if selected { "▸ " } else { "  " };
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{marker}{candidate}"
                                                ))
                                                .monospace(),
                                            );
                                        });
                                }
                            });
                    });
            }

            egui::Frame::NONE
                .fill(panel_fill)
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    let font_id = egui::TextStyle::Monospace.resolve(ui.style());
                    let text = self.command_bar.editor.text();
                    let cursor = self.command_bar.editor.cursor();
                    let before = &text[..cursor];
                    let after = &text[cursor..];
                    let normal = egui::TextFormat {
                        font_id: font_id.clone(),
                        color: ui.visuals().text_color(),
                        ..Default::default()
                    };
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        "/ ",
                        0.0,
                        egui::TextFormat {
                            font_id: font_id.clone(),
                            color: accent,
                            background: accent_overlay_color(
                                self.config.general.theme_color,
                                40,
                            ),
                            ..Default::default()
                        },
                    );
                    job.append(before, 0.0, normal.clone());
                    let cursor_color = if cursor_visible {
                        accent
                    } else {
                        egui::Color32::TRANSPARENT
                    };
                    job.append(
                        "▌",
                        0.0,
                        egui::TextFormat {
                            font_id: font_id.clone(),
                            color: cursor_color,
                            ..Default::default()
                        },
                    );
                    if text.is_empty() {
                        job.append(
                            " type /help for commands · Tab completes · ↑↓ history",
                            0.0,
                            egui::TextFormat {
                                font_id,
                                color: ui.visuals().weak_text_color(),
                                ..Default::default()
                            },
                        );
                    } else {
                        job.append(after, 0.0, normal);
                    }
                    ui.add(egui::Label::new(job));
                });

            if let Some(error) = &self.command_bar.error {
                egui::Frame::NONE
                    .fill(panel_fill)
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(error)
                                    .monospace()
                                    .color(ui.visuals().error_fg_color),
                            )
                            .wrap(),
                        );
                    });
            }
        });
    }

    fn shortcut_hint(&self, action: Action) -> String {
        let bindings = self.config.keybindings.bindings_for(action);
        if bindings.is_empty() {
            "(未绑定)".to_string()
        } else {
            bindings
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" / ")
        }
    }

    fn draw_toolbar_contents(&mut self, ui: &mut egui::Ui) {
        let theme_color = self.config.general.theme_color;
        let accent = accent_color(theme_color);
        let ocr_enabled = self.ocr.as_ref().is_some_and(|service| service.enabled());
        let metadata_open = self.metadata_panel_open;
        let buttons: Vec<(ToolbarButton, ToolbarIcon, String, bool)> = vec![
            (
                ToolbarButton::OpenFile,
                ToolbarIcon::OpenFile,
                "打开文件 (/open <路径>)".to_string(),
                false,
            ),
            (
                ToolbarButton::PrevFile,
                ToolbarIcon::PrevFile,
                format!("上一张 ({})", self.shortcut_hint(Action::PrevFile)),
                false,
            ),
            (
                ToolbarButton::NextFile,
                ToolbarIcon::NextFile,
                format!("下一张 ({})", self.shortcut_hint(Action::NextFile)),
                false,
            ),
            (
                ToolbarButton::ZoomIn,
                ToolbarIcon::ZoomIn,
                format!("放大 ({})", self.shortcut_hint(Action::ZoomIn)),
                false,
            ),
            (
                ToolbarButton::ZoomOut,
                ToolbarIcon::ZoomOut,
                format!("缩小 ({})", self.shortcut_hint(Action::ZoomOut)),
                false,
            ),
            (
                ToolbarButton::FitToWindow,
                ToolbarIcon::FitToWindow,
                format!("适应窗口 ({})", self.shortcut_hint(Action::FitToWindow)),
                false,
            ),
            (
                ToolbarButton::ActualSize,
                ToolbarIcon::ActualSize,
                format!("实际大小 ({})", self.shortcut_hint(Action::ActualSize)),
                false,
            ),
            (
                ToolbarButton::Rotate,
                ToolbarIcon::Rotate,
                format!("旋转 ({})", self.shortcut_hint(Action::Rotate)),
                false,
            ),
            (
                ToolbarButton::OcrToggle,
                ToolbarIcon::Ocr,
                format!(
                    "OCR 开关：{} (/ocr {})",
                    if ocr_enabled { "已启用" } else { "已关闭" },
                    if ocr_enabled { "off" } else { "on" }
                ),
                ocr_enabled,
            ),
            (
                ToolbarButton::MetadataToggle,
                ToolbarIcon::Metadata,
                "元数据面板 (/meta)".to_string(),
                metadata_open,
            ),
            (
                ToolbarButton::Settings,
                ToolbarIcon::Settings,
                format!("设置 ({})", self.shortcut_hint(Action::Settings)),
                false,
            ),
        ];
        let mut clicked = None;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(3.0, 0.0);
            for (button, icon, tooltip, selected) in &buttons {
                if toolbar_icon_button(ui, *icon, *selected, theme_color, accent, tooltip).clicked()
                {
                    clicked = Some(*button);
                }
            }
        });
        if let Some(button) = clicked {
            let ctx = ui.ctx().clone();
            self.handle_toolbar_button(button, &ctx);
        }
    }

    fn handle_toolbar_button(&mut self, button: ToolbarButton, ctx: &egui::Context) {
        match button {
            ToolbarButton::OpenFile => {
                self.command_bar.activate();
                self.command_bar.editor.set_text("/open ");
                self.command_bar.touched();
                ctx.request_repaint();
            }
            ToolbarButton::PrevFile => self.dispatch_action(Action::PrevFile, ctx),
            ToolbarButton::NextFile => self.dispatch_action(Action::NextFile, ctx),
            ToolbarButton::ZoomIn => self.dispatch_action(Action::ZoomIn, ctx),
            ToolbarButton::ZoomOut => self.dispatch_action(Action::ZoomOut, ctx),
            ToolbarButton::FitToWindow => self.dispatch_action(Action::FitToWindow, ctx),
            ToolbarButton::ActualSize => self.dispatch_action(Action::ActualSize, ctx),
            ToolbarButton::Rotate => self.dispatch_action(Action::Rotate, ctx),
            ToolbarButton::OcrToggle => {
                let enabled = self.ocr.as_ref().is_some_and(|service| service.enabled());
                self.apply_ocr_command(
                    if enabled { OcrCommand::Off } else { OcrCommand::On },
                    ctx,
                );
            }
            ToolbarButton::MetadataToggle => {
                self.apply_meta_command(MetaCommand::Toggle, ctx);
            }
            ToolbarButton::Settings => self.dispatch_action(Action::Settings, ctx),
        }
    }

    fn draw_top_toolbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("peji_toolbar").show(ui, |ui| {
            egui::Frame::NONE
                .fill(ui.visuals().panel_fill)
                .inner_margin(egui::Margin::symmetric(10, 5))
                .show(ui, |ui| {
                    self.draw_toolbar_contents(ui);
                });
        });
    }

    fn poll_thumbnails(&mut self, ctx: &egui::Context) {
        let results: Vec<ThumbnailResult> = self.thumbnail_rx.try_iter().collect();
        for result in results {
            self.thumbnail_inflight
                .remove(&(result.generation, result.path.clone()));
            if result.generation != self.thumbnail_generation {
                continue;
            }
            let entry = match result.outcome {
                Ok(image) => ThumbnailEntry::Ready(ctx.load_texture(
                    format!("peji-thumb-{}-{}", result.id, result.path.display()),
                    to_color_image(&image),
                    egui::TextureOptions::LINEAR,
                )),
                Err(_) => ThumbnailEntry::Failed,
            };
            self.thumbnail_cache.insert(result.path, entry);
            ctx.request_repaint();
        }
    }

    fn request_thumbnail_jobs(&mut self, range: Range<usize>, ctx: &egui::Context) {
        let paths: Vec<PathBuf> = range
            .filter_map(|index| self.playlist.files().get(index).cloned())
            .collect();
        for path in paths {
            if self.thumbnail_inflight.len() >= MAX_CONCURRENT_THUMBNAIL_JOBS {
                break;
            }
            let key = (self.thumbnail_generation, path.clone());
            if self.thumbnail_cache.contains_key(&path) || self.thumbnail_inflight.contains(&key) {
                continue;
            }
            let job_id = self.next_thumbnail_job_id;
            self.next_thumbnail_job_id = self.next_thumbnail_job_id.wrapping_add(1);
            let generation = self.thumbnail_generation;
            let sender = self.thumbnail_tx.clone();
            let repaint_ctx = ctx.clone();
            self.thumbnail_inflight.insert(key);
            let result_path = path.clone();
            std::thread::spawn(move || {
                let outcome = generate_thumbnail(&path, THUMBNAIL_MAX_SIZE);
                let _ = sender.send(ThumbnailResult {
                    id: job_id,
                    generation,
                    path: result_path,
                    outcome,
                });
                repaint_ctx.request_repaint();
            });
        }
    }

    fn draw_thumbnail_strip(&mut self, ui: &mut egui::Ui) {
        let total = self.playlist.len();
        if total == 0 {
            return;
        }
        let accent = accent_color(self.config.general.theme_color);
        let current_index = self.playlist.current_index();
        let mut clicked: Option<usize> = None;
        let mut scroll_x = 0.0_f32;
        let mut viewport_width = self.thumbnail_viewport_width;

        let scroll_override = if self.thumbnail_scroll_to_current {
            self.thumbnail_scroll_to_current = false;
            current_index.map(|index| {
                let viewport = self.thumbnail_viewport_width.max(1.0);
                let target_center =
                    index as f32 * THUMBNAIL_ITEM_PITCH - (viewport - THUMBNAIL_DISPLAY_SIZE) * 0.5;
                target_center.max(0.0)
            })
        } else {
            None
        };

        {
            let files = self.playlist.files();
            let cache = &mut self.thumbnail_cache;
            let mut scroll_area = egui::ScrollArea::horizontal()
                .id_salt("peji_thumbnail_strip")
                .auto_shrink([false, true])
                .max_height(THUMBNAIL_STRIP_HEIGHT);
            if let Some(offset) = scroll_override {
                scroll_area = scroll_area.horizontal_scroll_offset(offset);
            }
            egui::Panel::bottom("peji_thumbnail_strip").show(ui, |ui| {
                egui::Frame::NONE
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::symmetric(4, 4))
                    .show(ui, |ui| {
                        let output = scroll_area.show_viewport(ui, |ui, viewport| {
                            let content_width = 8.0 + total as f32 * THUMBNAIL_ITEM_PITCH;
                            let content_height = THUMBNAIL_STRIP_HEIGHT - 14.0;
                            let (content_rect, _) = ui.allocate_exact_size(
                                egui::vec2(
                                    content_width.max(viewport.width()).max(1.0),
                                    content_height.max(1.0),
                                ),
                                egui::Sense::hover(),
                            );
                            let range = visible_thumbnail_range(
                                total,
                                viewport.min.x,
                                viewport.width(),
                                THUMBNAIL_ITEM_PITCH,
                                THUMBNAIL_OVERSCAN,
                            );
                            for index in range {
                                let Some(path) = files.get(index) else {
                                    continue;
                                };
                                let item_size = egui::vec2(
                                    THUMBNAIL_DISPLAY_SIZE,
                                    THUMBNAIL_DISPLAY_SIZE,
                                );
                                let item_pos = content_rect.min
                                    + egui::vec2(
                                        4.0 + index as f32 * THUMBNAIL_ITEM_PITCH,
                                        (content_rect.height() - THUMBNAIL_DISPLAY_SIZE) * 0.5,
                                    );
                                let item_rect = egui::Rect::from_min_size(item_pos, item_size);
                                let response = ui.interact(
                                    item_rect.expand(2.0),
                                    ui.scope_id().with(("peji_thumbnail", index)),
                                    egui::Sense::click(),
                                );
                                let painter = ui.painter();
                                painter.rect_filled(
                                    item_rect,
                                    egui::CornerRadius::same(6),
                                    ui.visuals().extreme_bg_color,
                                );
                                match cache.get(path) {
                                    Some(ThumbnailEntry::Ready(texture)) => {
                                        let tex_size = texture.resolution_vec2();
                                        let scale = (THUMBNAIL_DISPLAY_SIZE / tex_size.x.max(1.0))
                                            .min(
                                                THUMBNAIL_DISPLAY_SIZE
                                                    / tex_size.y.max(1.0),
                                            );
                                        let draw_size = (tex_size * scale).max(egui::vec2(1.0, 1.0));
                                        let image_rect = egui::Rect::from_center_size(
                                            item_rect.center(),
                                            draw_size,
                                        );
                                        painter.image(
                                            texture.id(),
                                            image_rect,
                                            egui::Rect::from_min_max(
                                                egui::pos2(0.0, 0.0),
                                                egui::pos2(1.0, 1.0),
                                            ),
                                            egui::Color32::WHITE,
                                        );
                                    }
                                    Some(ThumbnailEntry::Failed) => {
                                        paint_thumbnail_placeholder(
                                            painter,
                                            item_rect,
                                            true,
                                            ui.visuals().weak_text_color(),
                                        );
                                    }
                                    None => {
                                        paint_thumbnail_placeholder(
                                            painter,
                                            item_rect,
                                            false,
                                            ui.visuals().weak_text_color(),
                                        );
                                    }
                                }
                                let is_current = current_index == Some(index);
                                if is_current {
                                    painter.rect_stroke(
                                        item_rect.expand(2.0),
                                        egui::CornerRadius::same(7),
                                        egui::Stroke::new(2.5, accent),
                                        egui::StrokeKind::Inside,
                                    );
                                } else if response.hovered() {
                                    painter.rect_stroke(
                                        item_rect.expand(2.0),
                                        egui::CornerRadius::same(7),
                                        egui::Stroke::new(1.0, accent),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                if response.clicked() {
                                    clicked = Some(index);
                                }
                                let file_name = path
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                response.on_hover_text(format!(
                                    "{} / {} · {file_name}",
                                    index + 1,
                                    total
                                ));
                            }
                        });
                        scroll_x = output.state.clamped_offset().x;
                        viewport_width = output.inner_rect.width();
                    });
            });
        }
        self.thumbnail_viewport_width = viewport_width;
        if let Some(index) = clicked
            && self.ensure_no_pending_metadata_edit(ui.ctx())
            && self.playlist.go_to(index + 1).is_some()
        {
            self.load_current(ui.ctx());
            if let Some(summary) = self.playlist_summary() {
                self.set_status(summary, ui.ctx());
            }
        }
        let range = thumbnail_load_range(
            total,
            scroll_x,
            viewport_width,
            THUMBNAIL_ITEM_PITCH,
            THUMBNAIL_OVERSCAN,
            self.config.general.thumbnail_cache_limit,
        );
        self.request_thumbnail_jobs(range, ui.ctx());
    }

    fn draw_status_bar(&self, ui: &mut egui::Ui) {
        let accent = accent_color(self.config.general.theme_color);
        egui::Panel::bottom("peji_status_bar").show(ui, |ui| {
            egui::Frame::NONE
                .fill(ui.visuals().panel_fill)
                .inner_margin(egui::Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let file_name = self
                            .playlist
                            .current_path()
                            .and_then(Path::file_name)
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "(未打开文件)".to_string());
                        ui.label(egui::RichText::new(file_name).strong());
                        if let Some((index, total)) = self.playlist.position() {
                            ui.separator();
                            ui.label(
                                egui::RichText::new(format!("{index} / {total}"))
                                    .color(accent)
                                    .strong(),
                            );
                        }
                        if let Some(cursor) = self.pdf_page {
                            ui.separator();
                            ui.label(format!(
                                "Page {} / {}",
                                cursor.current_page(),
                                cursor.total()
                            ));
                        }
                        ui.separator();
                        let zoom = self
                            .viewport
                            .as_ref()
                            .map(|viewport| format!("{:.0}%", viewport.scale() * 100.0))
                            .unwrap_or_else(|| "--%".to_string());
                        ui.label(
                            egui::RichText::new(format!("缩放 {zoom}"))
                                .color(accent)
                                .strong(),
                        );
                        if let Some(service) = &self.ocr {
                            let settings = service.settings();
                            if settings.enabled {
                                ui.separator();
                                let plan_label = settings
                                    .current_plan
                                    .as_deref()
                                    .map(|id| {
                                        service
                                            .registry()
                                            .plans()
                                            .iter()
                                            .find(|plan| plan.id == id)
                                            .map(|plan| plan.name.clone())
                                            .unwrap_or_else(|| id.to_string())
                                    })
                                    .unwrap_or_else(|| "未选择方案".to_string());
                                ui.label(
                                    egui::RichText::new(format!("OCR: {plan_label}"))
                                        .color(accent)
                                        .strong(),
                                );
                            }
                        }
                    });
                });
        });
    }

    fn update_minimal_reveal(&mut self, ctx: &egui::Context, dt: Duration) {
        if self.toolbar_mode.is_toolbar() {
            self.toolbar_reveal.reset();
            return;
        }
        let rect = ctx.content_rect();
        let near_edge = ctx.input(|input| input.pointer.hover_pos()).is_some_and(|pointer| {
            pointer.y <= rect.top() + EDGE_TRIGGER_TOP_BAND
                || pointer.y >= rect.bottom() - EDGE_TRIGGER_BOTTOM_BAND
        });
        self.toolbar_reveal.update(
            near_edge,
            dt.min(Duration::from_millis(100)),
            EDGE_REVEAL_FADE_DURATION,
        );
        if self.toolbar_reveal.is_animating(near_edge) {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn draw_minimal_edge_toolbar(&mut self, ui: &mut egui::Ui) {
        if self.toolbar_mode.is_toolbar() {
            return;
        }
        let alpha = self.toolbar_reveal.alpha();
        if alpha <= 0.001 {
            return;
        }
        let ctx = ui.ctx().clone();
        egui::Area::new(egui::Id::unique("peji_minimal_edge_toolbar"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 6.0))
            .show(&ctx, |ui| {
                ui.multiply_opacity(alpha);
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        self.draw_toolbar_contents(ui);
                    });
            });
    }

    fn draw_help_panel(&mut self, ui: &egui::Ui) {
        let Some(text) = self.help_panel.as_deref() else {
            return;
        };
        let mut close_requested = false;
        let max_height = (ui.ctx().content_rect().height() - 180.0).max(180.0);
        egui::Area::new(egui::Id::unique("peji_help_panel"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 72.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(560.0);
                    ui.horizontal(|ui| {
                        ui.strong("Help");
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if ui.small_button("×").clicked() {
                                    close_requested = true;
                                }
                                ui.label(egui::RichText::new("Esc closes").small());
                            },
                        );
                    });
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(max_height)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(text).monospace()).wrap(),
                            );
                        });
                });
            });
        if close_requested {
            self.help_panel = None;
        }
    }

    fn handle_shortcuts(&mut self, ui: &mut egui::Ui) {
        if self.help_panel.is_some()
            && ui.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
            })
        {
            self.help_panel = None;
            return;
        }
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

        // Standalone modifier binding (default `Alt` for toggle_toolbar):
        // trigger only on a press-and-release that was not part of a chord.
        let alt_tap_enabled = binding_table.iter().any(|(action, bindings)| {
            *action == Action::ToggleToolbar
                && bindings.iter().any(|binding| {
                    binding.key == KeyCode::Alt && !binding.ctrl && !binding.shift && !binding.alt
                })
        });
        if alt_tap_enabled {
            let events = ui.input(|input| input.events.clone());
            let mut toggled = false;
            for event in events {
                match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } => {
                        if matches!(key, egui::Key::AltLeft | egui::Key::AltRight)
                            && !modifiers.ctrl
                            && !modifiers.command
                            && !modifiers.shift
                        {
                            self.toggle_tap.key_down();
                        } else {
                            if modifiers.alt {
                                self.toggle_tap.key_down();
                            }
                            self.toggle_tap.other_input();
                        }
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: true,
                        ..
                    } => {
                        if !matches!(key, egui::Key::AltLeft | egui::Key::AltRight) {
                            self.toggle_tap.other_input();
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::AltLeft | egui::Key::AltRight,
                        pressed: false,
                        ..
                    } => {
                        if self.toggle_tap.key_up() {
                            toggled = true;
                        }
                    }
                    egui::Event::ModifiersChanged(modifiers) => {
                        if modifiers.alt {
                            self.toggle_tap.key_down();
                        } else if self.toggle_tap.is_down() && self.toggle_tap.key_up() {
                            toggled = true;
                        }
                    }
                    egui::Event::Text(_)
                    | egui::Event::Paste(_)
                    | egui::Event::PointerButton { pressed: true, .. }
                    | egui::Event::MouseWheel { .. }
                    | egui::Event::Copy => self.toggle_tap.other_input(),
                    egui::Event::WindowFocused(false) => self.toggle_tap.cancel(),
                    _ => {}
                }
            }
            if toggled {
                triggered_actions.push(Action::ToggleToolbar);
            }
        } else {
            self.toggle_tap.cancel();
        }

        for (action, bindings) in binding_table {
            if action == Action::ClearSelection
                && self.context_menu_open
                && ui.input(|input| input.key_pressed(egui::Key::Escape))
            {
                // Let the open context menu consume Escape to close itself.
                continue;
            }
            let mut triggered = false;
            for binding in &bindings {
                if action == Action::ToggleToolbar
                    && alt_tap_enabled
                    && binding.key == KeyCode::Alt
                    && !binding.ctrl
                    && !binding.shift
                    && !binding.alt
                {
                    continue;
                }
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
        for action in triggered_actions {
            let ctx = ui.ctx().clone();
            self.dispatch_action(action, &ctx);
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
            let mut pending_context_action: Option<ContextMenuAction> = None;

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
                // scanned PDF pages without a text layer. Once OCR spans exist,
                // primary drag selects that text layer instead of drawing a new
                // OCR box (a new box can still be OCR'd via the context menu).
                let native_selection = is_svg || (is_pdf && has_native_text);
                let ocr_eligible = !is_svg && (!is_pdf || !has_native_text);
                let ocr_has_text_layer = ocr_eligible && self.text_selection.has_text_layer();
                let ocr_box_mode = ocr_eligible && ocr_enabled && !ocr_has_text_layer;
                let ocr_text_select_mode =
                    ocr_eligible && ocr_enabled && ocr_has_text_layer;
                let scanned_pdf_hint_mode = is_pdf && !has_native_text && !ocr_enabled;
                let selection_mode = native_selection
                    || ocr_box_mode
                    || ocr_text_select_mode
                    || scanned_pdf_hint_mode;

                let response = ui.interact(
                    view_rect,
                    ui.scope_id().with("viewport"),
                    egui::Sense::click_and_drag(),
                );

                let menu_state = ContextMenuState {
                    has_selection: self.text_selection.selection_rect().is_some(),
                    ocr_enabled: self.ocr.as_ref().is_some_and(|service| service.enabled()),
                };
                let menu_entries: Vec<(peji_core::ContextMenuItem, String)> =
                    context_menu_items(menu_state)
                        .into_iter()
                        .map(|item| {
                            let shortcut = match item.action {
                                ContextMenuAction::CopySelection => {
                                    self.shortcut_hint(Action::Copy)
                                }
                                ContextMenuAction::OcrSelection => "/ocr".to_string(),
                                ContextMenuAction::OcrPage => {
                                    self.shortcut_hint(Action::OcrPage)
                                }
                                ContextMenuAction::Metadata => "/meta".to_string(),
                                ContextMenuAction::FitToWindow => {
                                    self.shortcut_hint(Action::FitToWindow)
                                }
                                ContextMenuAction::ActualSize => {
                                    self.shortcut_hint(Action::ActualSize)
                                }
                                ContextMenuAction::Rotate => self.shortcut_hint(Action::Rotate),
                                ContextMenuAction::ToggleFullscreen => {
                                    self.shortcut_hint(Action::ToggleFullscreen)
                                }
                                ContextMenuAction::Settings => self.shortcut_hint(Action::Settings),
                            };
                            (item, shortcut)
                        })
                        .collect();
                response.context_menu(|ui| {
                    ui.set_min_width(260.0);
                    for (item, shortcut) in &menu_entries {
                        let mut label = item.action.label().to_string();
                        if let Some(reason) = item.disabled_reason {
                            label.push_str(&format!("（{reason}）"));
                        }
                        let button = egui::Button::new(label).shortcut_text(shortcut.clone());
                        if ui.add_enabled(item.enabled, button).clicked() {
                            pending_context_action = Some(item.action);
                            ui.close();
                        }
                    }
                });
                self.context_menu_open = response.context_menu_opened();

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
            if let Some(action) = pending_context_action {
                self.apply_context_menu_action(action, ui.ctx());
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
                    let accent = accent_overlay_color(self.config.general.theme_color, 255);
                    let boxes = self.text_selection.selected_boxes();
                    if !boxes.is_empty() {
                        draw_selection_overlay(
                            ui,
                            view_rect.min,
                            output.doc_to_view,
                            &boxes,
                            accent_overlay_color(self.config.general.theme_color, 96),
                        );
                    }
                    if let Some(rect) = self.ocr_drag_rect {
                        draw_drag_box(
                            ui,
                            view_rect.min,
                            output.doc_to_view,
                            rect,
                            accent,
                        );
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
        if self.toolbar_mode.is_minimal() {
            return;
        }
        let notice = self
            .image
            .as_ref()
            .and_then(|image| image.notice.as_deref());
        let status_display = self.status.as_ref().map(|status| {
            let now = Instant::now();
            let alpha = fade_alpha(status, now);
            let base = if status.error {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().strong_text_color()
            };
            (status.text.as_str(), with_alpha(base, alpha))
        });
        let config_warning = self.config_warning.as_deref();
        if notice.is_none() && status_display.is_none() && config_warning.is_none() {
            return;
        }

        egui::Area::new(egui::Id::unique("peji_toolbar_notices"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, 48.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    if let Some(notice) = notice {
                        ui.set_max_width(360.0);
                        ui.label(egui::RichText::new(notice).color(ui.visuals().warn_fg_color));
                    }
                    if let Some((status, color)) = status_display {
                        ui.set_max_width(360.0);
                        ui.label(egui::RichText::new(status).small().color(color));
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

    fn draw_drop_hover_border(&self, ctx: &egui::Context) {
        let rect = ctx.content_rect();
        let color = accent_color(self.config.general.theme_color);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("peji_drop_hover_border"),
        ));
        painter.rect_filled(rect, egui::CornerRadius::ZERO, with_alpha(color, 0.08));
        painter.rect_stroke(
            rect.shrink(4.0),
            egui::CornerRadius::same(6),
            egui::Stroke::new(4.0, color),
            egui::StrokeKind::Inside,
        );
        let label = "松开以打开文件";
        let label_offset = if self.toolbar_mode.is_toolbar() {
            84.0
        } else {
            34.0
        };
        let label_rect = egui::Rect::from_center_size(
            egui::pos2(rect.center().x, rect.top() + label_offset),
            egui::vec2(196.0, 34.0),
        );
        painter.rect_filled(
            label_rect,
            egui::CornerRadius::same(17),
            ctx.global_style().visuals.window_fill,
        );
        painter.rect_stroke(
            label_rect,
            egui::CornerRadius::same(17),
            egui::Stroke::new(1.5, color),
            egui::StrokeKind::Inside,
        );
        painter.text(
            label_rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(15.0),
            color,
        );
    }

    fn draw_minimal_overlays(&self, ui: &egui::Ui) {
        if self.toolbar_mode.is_toolbar() {
            return;
        }
        let now = Instant::now();
        let location_display = self.location_hint.as_ref().and_then(|hint| {
            if now >= hint.expires_at {
                return None;
            }
            let alpha = fade_alpha(hint, now);
            (alpha > 0.01).then(|| {
                (
                    hint.text.as_str(),
                    with_alpha(ui.visuals().strong_text_color(), alpha),
                )
            })
        });
        let status_display = self.status.as_ref().and_then(|status| {
            if now >= status.expires_at {
                return None;
            }
            let alpha = fade_alpha(status, now);
            let base = if status.error {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().strong_text_color()
            };
            (alpha > 0.01).then(|| (status.text.as_str(), with_alpha(base, alpha)))
        });
        let notice = self
            .image
            .as_ref()
            .and_then(|image| image.notice.as_deref());
        let config_warning = self.config_warning.as_deref();
        if location_display.is_none()
            && status_display.is_none()
            && notice.is_none()
            && config_warning.is_none()
        {
            return;
        }
        egui::Area::new(egui::Id::unique("peji_minimal_hints"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(12.0, -12.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    if let Some((text, color)) = location_display {
                        ui.label(egui::RichText::new(text).color(color));
                    }
                    if let Some((status, color)) = status_display {
                        ui.set_max_width(420.0);
                        ui.label(egui::RichText::new(status).small().color(color));
                    }
                    if let Some(notice) = notice {
                        ui.set_max_width(420.0);
                        ui.label(egui::RichText::new(notice).color(ui.visuals().warn_fg_color));
                    }
                    if let Some(warning) = config_warning {
                        ui.set_max_width(460.0);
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

fn toolbar_icon_button(
    ui: &mut egui::Ui,
    icon: ToolbarIcon,
    selected: bool,
    theme_color: ThemeColor,
    accent: egui::Color32,
    tooltip: &str,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(32.0, 28.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = egui::CornerRadius::same(6);
        if selected {
            painter.rect_filled(rect, radius, accent);
        } else if response.hovered() {
            painter.rect_filled(
                rect,
                radius,
                accent_overlay_color(theme_color, 38),
            );
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.0, accent),
                egui::StrokeKind::Inside,
            );
        } else if response.has_focus() {
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.0, accent),
                egui::StrokeKind::Inside,
            );
        }
        let icon_color = if selected {
            contrast_text_color(theme_color)
        } else {
            ui.visuals().text_color()
        };
        paint_toolbar_icon(ui.painter(), rect, icon, icon_color);
    }
    response.on_hover_text(tooltip)
}

fn paint_toolbar_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    icon: ToolbarIcon,
    color: egui::Color32,
) {
    let center = rect.center();
    let stroke = egui::Stroke::new(1.7, color);
    let line = |from: (f32, f32), to: (f32, f32)| {
        painter.line_segment(
            [
                center + egui::vec2(from.0, from.1),
                center + egui::vec2(to.0, to.1),
            ],
            stroke,
        );
    };
    let polyline = |points: &[(f32, f32)]| {
        let points: Vec<egui::Pos2> = points
            .iter()
            .map(|(x, y)| center + egui::vec2(*x, *y))
            .collect();
        painter.add(egui::Shape::line(points, stroke));
    };
    match icon {
        ToolbarIcon::OpenFile => {
            polyline(&[
                (-8.0, -6.0),
                (-3.0, -6.0),
                (-1.0, -3.0),
                (8.0, -3.0),
                (8.0, 6.0),
                (-8.0, 6.0),
                (-8.0, -6.0),
            ]);
            line((0.0, -1.0), (0.0, 4.0));
            line((-2.5, 1.5), (0.0, 4.0));
            line((2.5, 1.5), (0.0, 4.0));
        }
        ToolbarIcon::PrevFile => {
            line((6.0, 0.0), (-6.0, 0.0));
            line((-2.0, -5.0), (-7.0, 0.0));
            line((-2.0, 5.0), (-7.0, 0.0));
        }
        ToolbarIcon::NextFile => {
            line((-6.0, 0.0), (6.0, 0.0));
            line((2.0, -5.0), (7.0, 0.0));
            line((2.0, 5.0), (7.0, 0.0));
        }
        ToolbarIcon::ZoomIn | ToolbarIcon::ZoomOut => {
            painter.circle_stroke(center + egui::vec2(-2.0, -2.0), 5.2, stroke);
            line((1.8, 1.8), (7.5, 7.5));
            line((-5.5, -2.0), (1.5, -2.0));
            if icon == ToolbarIcon::ZoomIn {
                line((-2.0, -5.5), (-2.0, 1.5));
            }
        }
        ToolbarIcon::FitToWindow => {
            for (x, y, dx, dy) in [
                (-7.0, -7.0, 4.0, 0.0),
                (-7.0, -7.0, 0.0, 4.0),
                (7.0, -7.0, -4.0, 0.0),
                (7.0, -7.0, 0.0, 4.0),
                (-7.0, 7.0, 4.0, 0.0),
                (-7.0, 7.0, 0.0, -4.0),
                (7.0, 7.0, -4.0, 0.0),
                (7.0, 7.0, 0.0, -4.0),
            ] {
                line((x, y), (x + dx, y + dy));
            }
        }
        ToolbarIcon::ActualSize => {
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                "1:1",
                egui::FontId::proportional(10.0),
                color,
            );
        }
        ToolbarIcon::Rotate => {
            let mut points = Vec::new();
            let start = -0.8_f32;
            let end = 4.6_f32;
            let steps = 18;
            for index in 0..=steps {
                let t = index as f32 / steps as f32;
                let angle = start + (end - start) * t;
                points.push(center + egui::vec2(angle.cos() * 6.2, angle.sin() * 6.2));
            }
            painter.add(egui::Shape::line(points, stroke));
            let tip = center + egui::vec2(end.cos() * 6.2, end.sin() * 6.2);
            let tangent = egui::vec2(-end.sin(), end.cos());
            let normal = egui::vec2(end.cos(), end.sin());
            painter.line_segment([tip, tip - tangent * 3.4 + normal * 2.4], stroke);
            painter.line_segment([tip, tip - tangent * 3.4 - normal * 2.4], stroke);
        }
        ToolbarIcon::Ocr => {
            for (x0, y0, x1, y1) in [
                (-8.0, -4.0, -8.0, -7.0),
                (-8.0, -7.0, -5.0, -7.0),
                (8.0, -4.0, 8.0, -7.0),
                (8.0, -7.0, 5.0, -7.0),
                (-8.0, 4.0, -8.0, 7.0),
                (-8.0, 7.0, -5.0, 7.0),
                (8.0, 4.0, 8.0, 7.0),
                (8.0, 7.0, 5.0, 7.0),
            ] {
                line((x0, y0), (x1, y1));
            }
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                "T",
                egui::FontId::proportional(11.0),
                color,
            );
        }
        ToolbarIcon::Metadata => {
            painter.circle_stroke(center, 7.0, stroke);
            line((0.0, -3.5), (0.0, -2.6));
            line((0.0, -0.6), (0.0, 3.8));
        }
        ToolbarIcon::Settings => {
            painter.circle_stroke(center, 2.8, stroke);
            for index in 0..8 {
                let angle = index as f32 * std::f32::consts::TAU / 8.0;
                let direction = egui::vec2(angle.cos(), angle.sin());
                painter.line_segment(
                    [center + direction * 4.6, center + direction * 7.0],
                    stroke,
                );
            }
        }
    }
}

fn paint_thumbnail_placeholder(
    painter: &egui::Painter,
    rect: egui::Rect,
    failed: bool,
    color: egui::Color32,
) {
    let stroke = egui::Stroke::new(1.5, color);
    let inner = rect.shrink(12.0);
    painter.rect_stroke(
        inner,
        egui::CornerRadius::same(4),
        stroke,
        egui::StrokeKind::Inside,
    );
    let base_y = inner.bottom() - 6.0;
    let peak_left = egui::pos2(inner.left() + 4.0, base_y);
    let peak_mid = egui::pos2(inner.center().x - 2.0, inner.top() + inner.height() * 0.35);
    let peak_right = egui::pos2(inner.right() - 4.0, base_y);
    painter.add(egui::Shape::line(
        vec![peak_left, peak_mid, egui::pos2(inner.center().x + 2.0, base_y - 5.0), peak_right],
        stroke,
    ));
    painter.circle_stroke(
        egui::pos2(inner.right() - 7.0, inner.top() + 7.0),
        2.0,
        stroke,
    );
    if failed {
        painter.line_segment(
            [
                egui::pos2(rect.left() + 8.0, rect.bottom() - 8.0),
                egui::pos2(rect.right() - 8.0, rect.top() + 8.0),
            ],
            egui::Stroke::new(2.0, color),
        );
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
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_frame_at);
        self.last_frame_at = now;
        if let Some(status) = &self.status {
            if now >= status.expires_at {
                self.status = None;
            } else if now < status.fade_start {
                ctx.request_repaint_after(status.fade_start - now);
            } else {
                let remaining = status.expires_at - now;
                ctx.request_repaint_after(remaining.min(Duration::from_millis(50)));
            }
        }
        if let Some(hint) = &self.location_hint {
            if now >= hint.expires_at {
                self.location_hint = None;
            } else if now < hint.fade_start {
                ctx.request_repaint_after(hint.fade_start - now);
            } else {
                let remaining = hint.expires_at - now;
                ctx.request_repaint_after(remaining.min(Duration::from_millis(50)));
            }
        }
        self.poll_loader(&ctx);
        self.poll_ocr_worker(&ctx);
        self.poll_metadata_loader();
        self.poll_writeback_worker(&ctx);
        self.poll_thumbnails(&ctx);

        let dropped_paths: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        let drop_hovering = ctx.input(|input| !input.raw.hovered_files.is_empty());
        if !dropped_paths.is_empty() {
            self.handle_dropped_paths(&dropped_paths, &ctx);
        }

        if !self.settings_open {
            self.handle_command_bar_input(ui);
        }
        let config_commands = std::mem::take(&mut self.pending_config_commands);
        for command in config_commands {
            self.apply_config_command(command, &ctx);
        }
        if self.settings_open {
            self.command_bar.close();
            self.process_settings_events(ui);
        } else if !self.command_bar.open {
            self.handle_shortcuts(ui);
        }

        if self.toolbar_mode.is_toolbar() {
            self.draw_top_toolbar(ui);
            self.draw_status_bar(ui);
            if self.config.general.thumbnails {
                self.draw_thumbnail_strip(ui);
            }
        } else {
            self.update_minimal_reveal(&ctx, dt);
        }
        if self.command_bar.open {
            self.draw_command_bar(ui);
        }

        self.draw_central_panel(ui);
        if self.toolbar_mode.is_minimal() {
            self.draw_minimal_edge_toolbar(ui);
            self.draw_minimal_overlays(ui);
        }
        self.draw_metadata_panel(ui);
        self.draw_help_panel(ui);
        self.draw_settings(ui);
        self.draw_location_overlay(ui);
        if drop_hovering {
            self.draw_drop_hover_border(&ctx);
        }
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
    accent: egui::Color32,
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
    let fill = egui::Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 32);
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        fill,
        egui::Stroke::new(1.5, accent),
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
    highlight: egui::Color32,
) {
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

    #[test]
    fn embedded_logo_rasterizes_to_window_icon_and_about_texture() {
        let decoded = rasterize_embedded_logo(64).expect("embedded logo must rasterize");
        assert_eq!((decoded.width, decoded.height), (64, 64));
        assert_eq!(decoded.rgba.len(), 64 * 64 * 4);
        assert!(decoded.rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
        let icon = load_window_icon().expect("window icon must build");
        assert_eq!((icon.width, icon.height), (128, 128));
        assert_eq!(icon.rgba.len(), 128 * 128 * 4);
    }

    #[test]
    fn alt_key_chord_detection_uses_tracker() {
        let mut tracker = ModifierTapTracker::new();
        tracker.key_down();
        assert!(tracker.key_up());
        tracker.key_down();
        tracker.other_input();
        assert!(!tracker.key_up());
    }
}
