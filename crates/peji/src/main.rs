mod fonts;
mod image_source;
mod platform;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use core_types::{Command, DocPoint, DocSize, DocToViewMatrix, ViewPoint};
use eframe::egui;
use image_source::{DecodedImage, load_raster};
use peji_core::{Playlist, Viewport, parse_command};

const COMMAND_HINT: &str = "next | prev | zoom <factor> | fit | rot | quit";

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
    size: DocSize,
}

struct LoadResult {
    id: u64,
    path: PathBuf,
    result: Result<DecodedImage, String>,
}

/// Decodes images on a worker thread so the UI thread never blocks on heavy
/// raster decoding. Completion requests one repaint; there is no per-frame
/// polling repaint while idle.
struct ImageLoader {
    next_id: u64,
    pending_id: Option<u64>,
    sender: Sender<LoadResult>,
    receiver: Receiver<LoadResult>,
}

impl ImageLoader {
    fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            next_id: 0,
            pending_id: None,
            sender,
            receiver,
        }
    }

    fn request(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.next_id += 1;
        let id = self.next_id;
        self.pending_id = Some(id);
        let sender = self.sender.clone();
        let repaint_ctx = ctx.clone();

        std::thread::spawn(move || {
            let result = load_raster(&path).map_err(|error| error.to_string());
            let _ = sender.send(LoadResult { id, path, result });
            repaint_ctx.request_repaint();
        });
    }

    fn take_completed(&mut self) -> Option<LoadResult> {
        let mut completed = None;
        while let Ok(result) = self.receiver.try_recv() {
            if self.pending_id == Some(result.id) {
                self.pending_id = None;
                completed = Some(result);
            }
        }
        completed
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
}

impl PejiApp {
    fn new(path: Option<PathBuf>, cc: &eframe::CreationContext<'_>) -> Self {
        fonts::install_cjk_font(&cc.egui_ctx);

        let mut playlist = Playlist::default();
        let mut loader = ImageLoader::new();

        if let Some(path) = path {
            let entries = scan_directory(&path);
            playlist = Playlist::new(entries, Some(&path));
            loader.request(path, &cc.egui_ctx);
        }

        Self {
            playlist,
            image: None,
            error: None,
            viewport: None,
            loader,
            command_bar: CommandBar::default(),
            pending_commands: Vec::new(),
        }
    }

    fn poll_loader(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.loader.take_completed() {
            self.accept_load_result(result, ctx);
        }
    }

    fn accept_load_result(&mut self, result: LoadResult, ctx: &egui::Context) {
        match result.result {
            Ok(decoded) => {
                let size = DocSize::new(f64::from(decoded.width), f64::from(decoded.height));
                let color_image = to_color_image(&decoded);
                let name = format!("peji-image-{}-{}", result.id, result.path.to_string_lossy());
                let texture =
                    ctx.load_texture(name, color_image, egui::TextureOptions::LINEAR);
                self.image = Some(LoadedImage { texture, size });
                self.viewport = None;
                self.error = None;
            }
            Err(message) => {
                self.image = None;
                self.viewport = None;
                self.error = Some(message);
            }
        }
    }

    fn load_current(&mut self, ctx: &egui::Context) {
        self.image = None;
        self.viewport = None;
        self.error = None;
        if let Some(path) = self.playlist.current_path().map(Path::to_path_buf) {
            self.loader.request(path, ctx);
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
            let colon_pressed = ui.input(|input| {
                input.key_pressed(egui::Key::Colon)
                    || input
                        .events
                        .iter()
                        .any(|event| matches!(event, egui::Event::Text(text) if text == ":"))
            });
            if colon_pressed {
                // Consume the character so it is not inserted into the freshly
                // focused command field.
                ui.input_mut(|input| {
                    input.events.retain(
                        |event| !matches!(event, egui::Event::Text(text) if text == ":"),
                    );
                });
                self.command_bar.activate();
            }
        }
    }

    fn draw_command_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("peji_command_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(":");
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
            if input.key_pressed(egui::Key::ArrowRight) || input.key_pressed(egui::Key::Space) {
                commands.push(Command::Next);
            }
            if input.key_pressed(egui::Key::ArrowLeft) {
                commands.push(Command::Previous);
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
                ui.centered_and_justified(|ui| {
                    ui.label(
                        egui::RichText::new(message.as_str())
                            .color(ui.visuals().error_fg_color),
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

        egui::Area::new(egui::Id::unique("peji_location"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-8.0, 8.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(format!("{index} / {total}"));
                    ui.label(file_name);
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
