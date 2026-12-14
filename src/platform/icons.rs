//! Shell-icon worker: extracts icons for paths on a COM (STA) thread and hands
//! back `ColorImage`s for the UI to upload. Drops its thread when dropped.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

pub struct IconWorker {
    tx: Sender<(String, PathBuf, u32)>,
    rx: Receiver<(String, egui::ColorImage)>,
    pending: HashSet<String>,
}

impl IconWorker {
    pub fn spawn(ctx: egui::Context) -> Self {
        let (tx, jobs) = channel::<(String, PathBuf, u32)>();
        let (done, rx) = channel();
        let _ = std::thread::Builder::new().name("sauron-icons".into()).spawn(move || {
            let _com = super::ComGuard::init();
            while let Ok((key, path, size)) = jobs.recv() {
                if let Some((w, h, rgba)) = sauron_files::icon_rgba(&path, size) {
                    let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    if done.send((key, img)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        });
        Self { tx, rx, pending: HashSet::new() }
    }

    /// Queues an icon lookup once per key.
    pub fn request(&mut self, key: &str, path: &Path, size: u32) {
        if self.pending.insert(key.to_owned()) {
            let _ = self.tx.send((key.to_owned(), path.to_path_buf(), size));
        }
    }

    pub fn drain(&mut self, mut f: impl FnMut(String, egui::ColorImage)) {
        while let Ok((key, img)) = self.rx.try_recv() {
            f(key, img);
        }
    }
}
