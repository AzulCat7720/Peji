use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native("Peji", options, Box::new(|_cc| Ok(Box::new(PejiApp))))
}

struct PejiApp;

impl eframe::App for PejiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Peji");
            ui.label("v0.1 skeleton");
        });
    }
}
