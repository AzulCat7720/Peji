//! Background OCR worker: selected regions and whole-page tiled OCR are
//! inferred off the UI thread and mapped back into `DocSpace` before results
//! return to the shell.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use core_types::{DocRect, DocSize, TextSpan};
use eframe::egui;
use peji_core::{
    CroppedOcrRegion, OcrError, OcrImageRegion, OcrPageProgress, OcrService,
    map_region_spans_to_doc_space,
};

use crate::image_source::DecodedImage;

pub struct OcrSuccess {
    pub spans: Vec<TextSpan>,
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OcrJobTarget {
    Selection(DocRect),
    Page(DocRect),
}

pub struct OcrJobResult {
    pub id: u64,
    pub target: OcrJobTarget,
    pub outcome: Result<OcrSuccess, OcrError>,
}

pub struct OcrProgressUpdate {
    pub id: u64,
    pub progress: OcrPageProgress,
}

pub struct OcrWorker {
    next_id: u64,
    sender: Sender<OcrJobResult>,
    receiver: Receiver<OcrJobResult>,
    progress_sender: Sender<OcrProgressUpdate>,
    progress_receiver: Receiver<OcrProgressUpdate>,
}

impl OcrWorker {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        let (progress_sender, progress_receiver) = mpsc::channel();
        Self {
            next_id: 0,
            sender,
            receiver,
            progress_sender,
            progress_receiver,
        }
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn request(
        &mut self,
        service: OcrService,
        crop: CroppedOcrRegion,
        ctx: &egui::Context,
    ) -> u64 {
        let id = self.next_id();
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
                target: OcrJobTarget::Selection(selection_rect),
                outcome,
            });
            repaint.request_repaint();
        });
        id
    }

    /// Run whole-page OCR on the current document pixels. The full decoded
    /// image is shared via `Arc` (never copied as a whole); `peji-core` only
    /// allocates one tile crop at a time.
    pub fn request_page(
        &mut self,
        service: OcrService,
        pixels: Arc<DecodedImage>,
        doc_size: DocSize,
        ctx: &egui::Context,
    ) -> (u64, Arc<AtomicBool>) {
        let id = self.next_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel);
        let sender = self.sender.clone();
        let progress_sender = self.progress_sender.clone();
        let repaint = ctx.clone();
        let page_rect = DocRect::new(0.0, 0.0, doc_size.width, doc_size.height);
        std::thread::spawn(move || {
            let region = OcrImageRegion {
                width: pixels.width,
                height: pixels.height,
                rgba: &pixels.rgba,
            };
            let mut on_progress = |progress: OcrPageProgress| {
                let _ = progress_sender.send(OcrProgressUpdate { id, progress });
                repaint.request_repaint();
            };
            let cancelled = || cancel_thread.load(Ordering::Relaxed);
            let outcome = service
                .recognize_current_page(&region, doc_size, &mut on_progress, &cancelled)
                .map(|recognition| OcrSuccess {
                    spans: recognition.spans,
                    elapsed_ms: recognition.elapsed_ms,
                });
            let _ = sender.send(OcrJobResult {
                id,
                target: OcrJobTarget::Page(page_rect),
                outcome,
            });
            repaint.request_repaint();
        });
        (id, cancel)
    }

    pub fn drain(&mut self) -> Vec<OcrJobResult> {
        self.receiver.try_iter().collect()
    }

    pub fn drain_progress(&mut self) -> Vec<OcrProgressUpdate> {
        self.progress_receiver.try_iter().collect()
    }
}
