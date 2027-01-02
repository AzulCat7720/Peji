mod fonts;
mod image_source;
mod pdf_source;
mod platform;
mod render_plan;
mod svg_source;
mod tool_resolver;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use core_types::{Command, DocPoint, DocSize, DocToViewMatrix, ViewPoint};
use eframe::egui;
use image_source::{DecodedImage, load_raster};
use pdf_source::{
    INITIAL_PDF_SCALE, PdfSource, is_pdf_path, load_pdf_document, render_pdf_page,
};
use peji_core::{PageCursor, Playlist, Viewport, parse_command};
use render_plan::plan_render;
use svg_source::{
    INITIAL_SVG_SCALE, SvgDocument, is_svg_path, load_svg_document, render_svg_document,
};

const COMMAND_HINT: &str = "next | prev | zoom <factor> | page <number> | fit | rot | quit";

/// The command bar opens on the typed `/` character, not on a physical key.
///
/// Matching the text event keeps Shift-layout `/` combinations and the keypad
/// `/` working consistently across platforms and keyboard layouts.
fn is_command_bar_trigger_event(event: &egui::Event) -> bool {
    matches!(event, egui::Event::Text(text) if text == "/")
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

struct LoadedImage {
    texture: egui::TextureHandle,
    /// Logical document size in `DocSpace`.
    size: DocSize,
    /// Pixel dimensions of the texture currently uploaded to the GPU.
    pixel_width: u32,
    pixel_height: u32,
    /// Present for SVG documents so they can be re-rasterized on zoom.
    svg: Option<Arc<SvgDocument>>,
    /// Present for PDF documents so pages can be re-rendered on zoom/page change.
    pdf: Option<Arc<PdfSource>>,
    /// Friendly notice such as a pixel-limit warning.
    notice: Option<String>,
}

enum JobOutcome {
    Document {
        image: DecodedImage,
        size: DocSize,
        svg: Option<Arc<SvgDocument>>,
        pdf: Option<Arc<PdfSource>>,
        notice: Option<String>,
    },
    Rerender {
        image: DecodedImage,
        size: DocSize,
        notice: Option<String>,
        reset_viewport: bool,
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
                .map(|render| JobOutcome::Rerender {
                    image: render.image,
                    size: render.size,
                    notice: render.notice,
                    reset_viewport,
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
        Ok(JobOutcome::Document {
            image: render.image,
            size,
            svg: Some(document),
            pdf: None,
            notice: render.notice,
        })
    } else if is_pdf_path(path) {
        let (source, render) =
            load_pdf_document(path, INITIAL_PDF_SCALE).map_err(|error| error.to_string())?;
        Ok(JobOutcome::Document {
            image: render.image,
            size: render.size,
            svg: None,
            pdf: Some(source),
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
}

impl PejiApp {
    fn new(path: Option<PathBuf>, cc: &eframe::CreationContext<'_>) -> Self {
        fonts::install_cjk_font(&cc.egui_ctx);

        let mut playlist = Playlist::default();
        let mut loader = ImageLoader::new();
        let mut pending_document_id = None;

        if let Some(path) = path {
            let entries = scan_directory(&path);
            playlist = Playlist::new(entries, Some(&path));
            pending_document_id = Some(loader.request_document(path, &cc.egui_ctx));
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

    fn accept_document_result(&mut self, result: LoadResult, ctx: &egui::Context) {
        match result.outcome {
            Ok(JobOutcome::Document {
                image,
                size,
                svg,
                pdf,
                notice,
            }) => {
                let page_cursor = pdf
                    .as_ref()
                    .and_then(|source| PageCursor::new(source.page_count()));
                let color_image = to_color_image(&image);
                let name = format!("peji-image-{}-{}", result.id, result.path.to_string_lossy());
                let texture = ctx.load_texture(name, color_image, egui::TextureOptions::LINEAR);
                self.image = Some(LoadedImage {
                    texture,
                    size,
                    pixel_width: image.width,
                    pixel_height: image.height,
                    svg,
                    pdf,
                    notice,
                });
                self.pdf_page = page_cursor;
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
            }) => {
                let mut reset = false;
                if let Some(loaded) = self
                    .image
                    .as_mut()
                    .filter(|loaded| loaded.svg.is_some() || loaded.pdf.is_some())
                {
                    let color_image = to_color_image(&image);
                    let name = format!(
                        "peji-render-{}-{}x{}",
                        result.id, image.width, image.height
                    );
                    let texture = ctx.load_texture(name, color_image, egui::TextureOptions::LINEAR);
                    loaded.texture = texture;
                    loaded.size = size;
                    loaded.pixel_width = image.width;
                    loaded.pixel_height = image.height;
                    loaded.notice = notice;
                    reset = reset_viewport;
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
        if let Some(path) = self.playlist.current_path().map(Path::to_path_buf) {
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
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Command::Next => {
                if self.playlist.next_image() {
                    self.load_current(ctx);
                }
            }
            Command::Previous => {
                if self.playlist.previous_image() {
                    self.load_current(ctx);
                }
            }
            Command::NextPage => self.advance_page_or_file(true, ctx),
            Command::PreviousPage => self.advance_page_or_file(false, ctx),
            Command::GoToPage { page } => self.go_to_pdf_page(page, ctx),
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

    fn handle_command_bar_input(&mut self, ui: &mut egui::Ui) {
        if self.command_bar.open {
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.command_bar.close();
                return;
            }
            if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                let input = self.command_bar.input.clone();
                match parse_command(&input) {
                    Ok(command) => {
                        self.command_bar.close();
                        self.pending_commands.push(command);
                    }
                    Err(error) => {
                        self.command_bar.error = Some(error.to_string());
                        self.command_bar.focus_requested = true;
                    }
                }
            }
        } else {
            let slash_pressed = ui.input(|input| {
                input.events.iter().any(is_command_bar_trigger_event)
            });
            if slash_pressed {
                // Consume the character so it is not inserted into the freshly
                // focused command field.
                ui.input_mut(|input| {
                    input
                        .events
                        .retain(|event| !is_command_bar_trigger_event(event));
                });
                self.command_bar.activate();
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
        let mut commands = Vec::new();
        ui.input(|input| {
            if input.key_pressed(egui::Key::Num0) {
                commands.push(Command::FitToWindow);
            }
            if input.key_pressed(egui::Key::Num1) {
                commands.push(Command::ActualSize);
            }
            if input.key_pressed(egui::Key::R) {
                commands.push(Command::Rotate { degrees: 90.0 });
            }
            if input.key_pressed(egui::Key::ArrowRight)
                || input.key_pressed(egui::Key::Space)
                || input.key_pressed(egui::Key::PageDown)
            {
                commands.push(Command::NextPage);
            }
            if input.key_pressed(egui::Key::ArrowLeft) || input.key_pressed(egui::Key::PageUp) {
                commands.push(Command::PreviousPage);
            }
        });
        self.pending_commands.extend(commands);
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

            if let Some(size) = image_size
                && valid_view
            {
                if self.viewport.is_none() {
                    let mut viewport = Viewport::new();
                    viewport.fit(size, view_size);
                    self.viewport = Some(viewport);
                }

                let response = ui.interact(
                    view_rect,
                    ui.scope_id().with("viewport"),
                    egui::Sense::click_and_drag(),
                );

                if response.double_clicked_by(egui::PointerButton::Primary) {
                    self.pending_commands.push(Command::FitToWindow);
                }

                if response.dragged_by(egui::PointerButton::Primary) {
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
        self.poll_loader(&ctx);

        self.handle_command_bar_input(ui);
        if self.command_bar.open {
            self.draw_command_bar(ui);
        }
        if !self.command_bar.open {
            self.handle_shortcuts(ui);
        }

        self.draw_central_panel(ui);
        self.draw_location_overlay(ui);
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
