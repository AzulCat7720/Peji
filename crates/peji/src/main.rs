mod image_source;

use std::path::PathBuf;

use core_types::{Command, DocPoint, DocSize, DocToViewMatrix, ViewPoint};
use eframe::egui;
use image_source::{DecodedImage, load_raster};
use peji_core::Viewport;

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

enum AppState {
    Placeholder,
    Image {
        texture: egui::TextureHandle,
        size: DocSize,
        viewport: Option<Viewport>,
    },
    Error(String),
}

struct PejiApp {
    state: AppState,
}

impl PejiApp {
    fn new(path: Option<PathBuf>, cc: &eframe::CreationContext<'_>) -> Self {
        let state = match path {
            None => AppState::Placeholder,
            Some(path) => match load_raster(&path) {
                Ok(decoded) => {
                    let size = DocSize::new(f64::from(decoded.width), f64::from(decoded.height));
                    let color_image = to_color_image(&decoded);
                    let name = path.to_string_lossy().into_owned();
                    let texture =
                        cc.egui_ctx
                            .load_texture(name, color_image, egui::TextureOptions::LINEAR);
                    AppState::Image {
                        texture,
                        size,
                        viewport: None,
                    }
                }
                Err(error) => AppState::Error(error.to_string()),
            },
        };
        Self { state }
    }
}

fn to_color_image(decoded: &DecodedImage) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied(
        [decoded.width as usize, decoded.height as usize],
        &decoded.rgba,
    )
}

impl eframe::App for PejiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            let view_rect = ui.available_rect_before_wrap();
            match &mut self.state {
                AppState::Placeholder => {
                    ui.centered_and_justified(|ui| {
                        ui.label("Open an image: peji <path>");
                    });
                }
                AppState::Error(message) => {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            egui::RichText::new(message.as_str())
                                .color(ui.visuals().error_fg_color),
                        );
                    });
                }
                AppState::Image {
                    texture,
                    size,
                    viewport,
                } => {
                    if view_rect.width() <= 0.0 || view_rect.height() <= 0.0 {
                        return;
                    }
                    let view_size =
                        DocSize::new(f64::from(view_rect.width()), f64::from(view_rect.height()));
                    let viewport = viewport.get_or_insert_with(|| {
                        let mut viewport = Viewport::new();
                        viewport.fit(*size, view_size);
                        viewport
                    });

                    let response = ui.interact(
                        view_rect,
                        ui.scope_id().with("viewport"),
                        egui::Sense::click_and_drag(),
                    );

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
                    });

                    if response.double_clicked_by(egui::PointerButton::Primary) {
                        commands.push(Command::FitToWindow);
                    }

                    if response.dragged_by(egui::PointerButton::Primary) {
                        let delta = response.drag_delta();
                        if delta != egui::Vec2::ZERO {
                            commands.push(Command::Pan {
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
                            commands.push(Command::Zoom {
                                factor: zoom_log.exp(),
                                anchor,
                            });
                        }
                    }

                    for command in commands {
                        viewport.apply_command(command, *size, view_size);
                    }

                    let output = viewport.output(*size, view_size);
                    draw_image(
                        ui,
                        texture,
                        view_rect.min,
                        *size,
                        output.doc_to_view,
                        output.draw_rect,
                    );
                }
            }
        });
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
