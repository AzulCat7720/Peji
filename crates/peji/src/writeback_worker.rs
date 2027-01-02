//! Background worker for confirmed metadata writeback / restore / sidecar
//! removal. Decoding, pixel hashing and fsync never run on the UI thread.

use std::sync::mpsc::{self, Receiver, Sender};

use eframe::egui;
use peji_core::{
    OperationKind, OperationOutcome, PendingOperation, WritebackError, execute_operation,
};

pub struct WritebackJobResult {
    pub id: u64,
    pub kind: OperationKind,
    pub outcome: Result<OperationOutcome, WritebackError>,
}

pub struct WritebackWorker {
    next_id: u64,
    sender: Sender<WritebackJobResult>,
    receiver: Receiver<WritebackJobResult>,
}

impl WritebackWorker {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            next_id: 0,
            sender,
            receiver,
        }
    }

    pub fn request(&mut self, operation: PendingOperation, ctx: &egui::Context) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let kind = operation.kind();
        let sender = self.sender.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let outcome = execute_operation(operation);
            let _ = sender.send(WritebackJobResult { id, kind, outcome });
            repaint.request_repaint();
        });
        id
    }

    pub fn drain(&mut self) -> Vec<WritebackJobResult> {
        self.receiver.try_iter().collect()
    }
}
