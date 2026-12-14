//! Search Files: names from Sauron's own index of your user folders, with recent
//! files when the bar is empty and a details pane.

use std::collections::HashMap;

use egui::{TextureHandle, TextureOptions};
use sauron_files::{FileHit, FileIndex};

use super::{Detail, DetailBody, Outcome, Row, RowIcon, View, ViewAction, ViewCtx, ago, tile};
use crate::platform::{icons::IconWorker, shell};
use crate::theme::{Palette, lerp};

pub struct FilesView {
    index: FileIndex,
    hits: Vec<FileHit>,
    rows: Vec<Row>,
    seen: Option<(u64, String)>,
    icons: IconWorker,
    textures: HashMap<String, TextureHandle>,
    palette: Palette,
}

impl FilesView {
    pub fn new(index: FileIndex, ctx: &egui::Context, palette: Palette) -> Self {
        Self { index, hits: Vec::new(), rows: Vec::new(), seen: None, icons: IconWorker::spawn(ctx.clone()), textures: HashMap::new(), palette }
    }

    fn rebuild(&mut self, query: &str) {
        let q = query.trim();
        self.hits = if q.is_empty() { self.index.recent(25) } else { self.index.search(q, 60) };
        self.refresh_rows(q.is_empty());
    }

    fn refresh_rows(&mut self, recent: bool) {
        let p = self.palette;
        let mut rows = Vec::with_capacity(self.hits.len());
        for h in &self.hits {
            let key = h.path.to_string_lossy().to_string();
            let mut r = Row::new(h.name.clone());
            r.highlights = h.highlights.clone();
            r.subtitle = h.parent_display.clone();
            r.accessory = if h.is_dir {
                "folder".into()
            } else {
                match (h.size, h.modified) {
                    (Some(s), _) if !recent => human_size(s),
                    (_, Some(m)) => ago(m),
                    _ => String::new(),
                }
            };
            r.section = recent.then(|| "Recent".to_owned());
            r.icon = match self.textures.get(&key) {
                Some(t) => RowIcon::Texture(t.clone()),
                None => {
                    self.icons.request(&key, &h.path, 32);
                    RowIcon::Glyph(if h.is_dir { "📁" } else { "📄" }.into(), if h.is_dir { lerp(p.eye_deep, p.accent, 0.35) } else { tile(&p) })
                }
            };
            rows.push(r);
        }
        self.rows = rows;
    }

    fn hit(&self, index: usize) -> Option<&FileHit> {
        self.hits.get(index)
    }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[i]) }
}

/// Opens Windows Terminal (or cmd) in `dir`.
pub fn open_terminal(dir: &std::path::Path) {
    let wt = std::env::var_os("LOCALAPPDATA").map(|l| std::path::PathBuf::from(l).join("Microsoft\\WindowsApps\\wt.exe"));
    let dir_s = dir.to_string_lossy().to_string();
    match wt.filter(|p| p.exists()) {
        Some(_) => shell::execute("open", "wt.exe".into(), Some(format!("-d \"{dir_s}\"")), std::time::Duration::ZERO),
        None => shell::execute("open", "cmd.exe".into(), Some(format!("/K cd /d \"{dir_s}\"")), std::time::Duration::ZERO),
    }
}

impl View for FilesView {
    fn title(&self) -> String {
        "Search Files".into()
    }

    fn placeholder(&self) -> String {
        "Search files and folders by name…".into()
    }

    fn update(&mut self, ctx: &ViewCtx, query: &str) {
        let mut uploaded = false;
        self.icons.drain(|key, img| {
            self.textures.insert(key.clone(), ctx.egui.load_texture(format!("file-icon-{key}"), img, TextureOptions::LINEAR));
            uploaded = true;
        });
        let generation = self.index.generation();
        let key = (generation, query.to_owned());
        if self.seen.as_ref() != Some(&key) {
            self.seen = Some(key);
            self.rebuild(query);
        } else if uploaded {
            self.refresh_rows(query.trim().is_empty());
        }
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn has_detail(&self) -> bool {
        true
    }

    fn detail(&mut self, _ctx: &ViewCtx, index: usize) -> Option<Detail> {
        let h = self.hit(index)?;
        let mut metadata = vec![("Location".to_owned(), h.parent_display.clone())];
        if let Some(s) = h.size.filter(|_| !h.is_dir) {
            metadata.push(("Size".into(), human_size(s)));
        }
        if let Some(m) = h.modified {
            metadata.push(("Modified".into(), ago(m)));
        }
        if !h.is_dir && let Some(ext) = h.path.extension().and_then(|e| e.to_str()) {
            metadata.push(("Type".into(), ext.to_uppercase()));
        }
        Some(Detail { body: DetailBody::Mono(h.path.display().to_string()), metadata })
    }

    fn actions(&self, index: usize) -> Vec<ViewAction> {
        match self.hit(index) {
            Some(h) => {
                let mut v = vec![ViewAction::new("Open"), ViewAction::new("Show in Explorer"), ViewAction::new("Copy Path")];
                v.push(ViewAction::new(if h.is_dir { "Open in Terminal" } else { "Open Terminal Here" }));
                v.push(ViewAction::new("Copy Name"));
                v
            }
            None => Vec::new(),
        }
    }

    fn run(&mut self, _ctx: &ViewCtx, index: usize, action: usize) -> Outcome {
        let Some(h) = self.hit(index).cloned() else { return Outcome::Stay };
        let path = h.path.to_string_lossy().to_string();
        match action {
            0 => {
                shell::open(&path);
                Outcome::Hide
            }
            1 => {
                shell::reveal(&path);
                Outcome::Hide
            }
            2 => copy(path, "Path copied"),
            3 => {
                let dir = if h.is_dir { h.path.clone() } else { h.path.parent().map(|p| p.to_path_buf()).unwrap_or(h.path.clone()) };
                open_terminal(&dir);
                Outcome::Hide
            }
            _ => copy(h.name.clone(), "Name copied"),
        }
    }

    fn empty_text(&self) -> String {
        let st = self.index.status();
        if st.indexing && st.entries == 0 {
            "Indexing your files… results appear as soon as the scan finishes".into()
        } else if self.seen.as_ref().is_some_and(|(_, q)| q.trim().is_empty()) {
            "No recent files yet. Type to search by name.".into()
        } else {
            format!("No matches among {} indexed files", st.entries)
        }
    }
}

fn copy(text: String, msg: &str) -> Outcome {
    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
        Ok(()) => Outcome::HideWithToast(msg.into()),
        Err(e) => Outcome::Toast(format!("Clipboard error: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::human_size;

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    }
}
