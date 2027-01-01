mod image_source;

use std::path::PathBuf;

use core_types::{DocPoint, DocSize, fit_to_view};
use eframe::egui;
use image_source::{DecodedImage, load_raster};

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
                    AppState::Image { texture, size }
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
            match &self.state {
                AppState::Placeholder => {
                    ui.centered_and_justified(|ui| {
                        ui.label("Open an image: peji <path>");
                    });
                }
                AppState::Error(message) => {
                    ui.centered_and_justified(|ui| {
                        ui.label(egui::RichText::new(message).color(ui.visuals().error_fg_color));
                    });
                }
                AppState::Image { texture, size } => {
                    if view_rect.width() <= 0.0 || view_rect.height() <= 0.0 {
                        return;
                    }
                    let fit = fit_to_view(
                        *size,
                        f64::from(view_rect.width()),
                        f64::from(view_rect.height()),
                    );
                    let min = fit.doc_to_view.doc_to_view(DocPoint::new(0.0, 0.0));
                    let max = fit
                        .doc_to_view
                        .doc_to_view(DocPoint::new(size.width, size.height));
                    let image_rect = egui::Rect::from_min_max(
                        egui::pos2(
                            view_rect.min.x + min.x as f32,
                            view_rect.min.y + min.y as f32,
                        ),
                        egui::pos2(
                            view_rect.min.x + max.x as f32,
                            view_rect.min.y + max.y as f32,
                        ),
                    );
                    ui.painter().image(
                        texture.id(),
                        image_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
            }
        });
    }
}
