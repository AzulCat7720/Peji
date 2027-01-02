//! Background OCR worker: crops are inferred off the UI thread and mapped
//! back into `DocSpace` before results return to the shell.

use std::sync::mpsc::{self, Receiver, Sender};

use core_types::{DocRect, TextSpan};
use eframe::egui;
use peji_core::{
    CroppedOcrRegion, OcrError, OcrImageRegion, OcrService, map_region_spans_to_doc_space,
};

pub struct OcrSuccess {
    pub spans: Vec<TextSpan>,
    pub elapsed_ms: f64,
}

pub struct OcrJobResult {
    pub id: u64,
    pub selection_rect: DocRect,
    pub outcome: Result<OcrSuccess, OcrError>,
}

pub struct OcrWorker {
    next_id: u64,
    sender: Sender<OcrJobResult>,
    receiver: Receiver<OcrJobResult>,
}

impl OcrWorker {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            next_id: 0,
            sender,
            receiver,
        }
    }

    pub fn request(
        &mut self,
        service: OcrService,
        crop: CroppedOcrRegion,
        ctx: &egui::Context,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let selection_rect = crop.selection_rect;
        let sender = self.sender.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let outcome = {
                let region = OcrImageRegion {
                    width: crop.width,
                    height: crop.height,
                    rgba: &crop.rgba,
                };
                service
                    .recognize_current_region(&region)
                    .map(|recognition| {
                        let spans = map_region_spans_to_doc_space(
                            recognition.spans,
                            crop.origin,
                            crop.scale_x,
                            crop.scale_y,
                        );
                        OcrSuccess {
                            spans,
                            elapsed_ms: recognition.elapsed_ms,
                        }
                    })
            };
            let _ = sender.send(OcrJobResult {
                id,
                selection_rect,
                outcome,
            });
            repaint.request_repaint();
        });
        id
    }

    pub fn drain(&mut self) -> Vec<OcrJobResult> {
        self.receiver.try_iter().collect()
    }
}
