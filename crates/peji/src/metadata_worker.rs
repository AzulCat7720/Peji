//! Background metadata reader.
//!
//! EXIF/XMP/IPTC parsing and file scanning run on a worker thread so corrupt
//! or oversized metadata blocks can never block the UI. Results carry job ids
//! and the originating path so stale responses after fast file switching are
//! discarded by the app shell.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui;
use peji_core::{FileMetadata, read_metadata};

pub struct MetadataJobResult {
    pub id: u64,
    pub path: PathBuf,
    pub outcome: Result<FileMetadata, String>,
}

pub struct MetadataLoader {
    next_id: u64,
    sender: Sender<MetadataJobResult>,
    receiver: Receiver<MetadataJobResult>,
}

impl MetadataLoader {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            next_id: 0,
            sender,
            receiver,
        }
    }

    pub fn request(&mut self, path: PathBuf, ctx: &egui::Context) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let sender = self.sender.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let outcome = read_metadata(&path).map_err(|error| error.to_string());
            let _ = sender.send(MetadataJobResult { id, path, outcome });
            repaint.request_repaint();
        });
        id
    }

    pub fn drain(&mut self) -> Vec<MetadataJobResult> {
        self.receiver.try_iter().collect()
    }
}
