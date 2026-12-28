//! Clipboard History: everything copied, searchable, with a preview pane.
//! Enter pastes into the window that was in front before Sauron opened.

use std::collections::HashMap;
use std::time::Duration;

use egui::{Color32, TextureHandle, TextureOptions};
use sauron_clipboard::{ClipEntry, ClipKind, ClipboardHistory, PasteOptions, parse_color};

use super::{Detail, DetailBody, Notice, Outcome, Row, RowIcon, View, ViewAction, ViewCtx, ago, tile};
use crate::theme::{Palette, lerp};

pub struct ClipboardView {
    history: ClipboardHistory,
    filter: Option<ClipKind>,
    entries: Vec<ClipEntry>,
    rows: Vec<Row>,
    seen_gen: Option<u64>,
    last_query: Option<String>,
    thumbs: HashMap<u64, TextureHandle>,
    /// Full-size image for the selected entry (id, texture, size).
    image: Option<(u64, TextureHandle, egui::Vec2)>,
    palette: Palette,
}

impl ClipboardView {
    pub fn new(history: ClipboardHistory, palette: Palette) -> Self {
        Self {
            history,
            filter: None,
            entries: Vec::new(),
            rows: Vec::new(),
            seen_gen: None,
            last_query: None,
            thumbs: HashMap::new(),
            image: None,
            palette,
        }
    }

    fn rebuild(&mut self, ctx: &ViewCtx, query: &str) {
        self.entries = self.history.search(query, self.filter, 300);
        let p = self.palette;
        let mut rows = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            let mut r = Row::new(e.title.clone().unwrap_or_else(|| e.preview.clone()));
            if r.title.trim().is_empty() {
                r.title = match e.kind {
                    ClipKind::Image => e.image.as_ref().map(|m| format!("Image {}×{}", m.width, m.height)).unwrap_or_else(|| "Image".into()),
                    ClipKind::Files => format!("{} file{}", e.files.len(), if e.files.len() == 1 { "" } else { "s" }),
                    _ => "(empty)".into(),
                };
            }
            r.subtitle = e.source_app.clone().unwrap_or_default();
            r.accessory = format!("{}{}", if e.pinned { "📌 " } else { "" }, ago(e.copied_at));
            r.icon = match e.kind {
                ClipKind::Image => match self.thumbs.get(&e.id) {
                    Some(t) => RowIcon::Texture(t.clone()),
                    None => match self.history.thumbnail_rgba(e.id) {
                        Some((w, h, rgba)) => {
                            let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                            let t = ctx.egui.load_texture(format!("clip-thumb-{}", e.id), img, TextureOptions::LINEAR);
                            self.thumbs.insert(e.id, t.clone());
                            RowIcon::Texture(t)
                        }
                        None => RowIcon::Glyph("🖼".into(), tile(&p)),
                    },
                },
                ClipKind::Color => match parse_color(&e.preview) {
                    Some([r_, g, b, a]) => RowIcon::Swatch(Color32::from_rgba_unmultiplied(r_, g, b, a)),
                    None => RowIcon::Glyph("🎨".into(), tile(&p)),
                },
                ClipKind::Link => RowIcon::Glyph("🔗".into(), tile(&p)),
                ClipKind::Email => RowIcon::Glyph("✉".into(), tile(&p)),
                ClipKind::Files => RowIcon::Glyph("📄".into(), lerp(p.eye_deep, p.accent, 0.4)),
                ClipKind::Text => RowIcon::Glyph("📝".into(), tile(&p)),
            };
            rows.push(r);
        }
        self.rows = rows;
        // Drop cached thumbnails for entries that are gone.
        let live: std::collections::HashSet<u64> = self.entries.iter().map(|e| e.id).collect();
        self.thumbs.retain(|id, _| live.contains(id));
    }

    fn filter_label(kind: Option<ClipKind>) -> &'static str {
        match kind {
            None => "All",
            Some(ClipKind::Text) => "Text",
            Some(ClipKind::Link) => "Links",
            Some(ClipKind::Email) => "Emails",
            Some(ClipKind::Color) => "Colors",
            Some(ClipKind::Image) => "Images",
            Some(ClipKind::Files) => "Files",
        }
    }

    const FILTERS: [Option<ClipKind>; 6] =
        [None, Some(ClipKind::Text), Some(ClipKind::Link), Some(ClipKind::Image), Some(ClipKind::Files), Some(ClipKind::Color)];
}

impl View for ClipboardView {
    fn title(&self) -> String {
        match self.filter {
            None => "Clipboard History".into(),
            Some(k) => format!("Clipboard · {}", Self::filter_label(Some(k))),
        }
    }

    fn placeholder(&self) -> String {
        "Search your clipboard…".into()
    }

    fn update(&mut self, ctx: &ViewCtx, query: &str) {
        let generation = self.history.generation();
        if self.seen_gen != Some(generation) || self.last_query.as_deref() != Some(query) {
            self.seen_gen = Some(generation);
            self.last_query = Some(query.to_owned());
            self.rebuild(ctx, query);
        }
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn has_detail(&self) -> bool {
        true
    }

    fn detail(&mut self, ctx: &ViewCtx, index: usize) -> Option<Detail> {
        let e = self.entries.get(index)?;
        let mut metadata = vec![("Type".to_owned(), Self::filter_label(Some(e.kind)).trim_end_matches('s').to_owned())];
        if let Some(app) = &e.source_app {
            metadata.push(("From".into(), app.clone()));
        }
        metadata.push(("Copied".into(), ago(e.copied_at)));
        let body = match e.kind {
            ClipKind::Image => {
                if self.image.as_ref().is_none_or(|(id, _, _)| *id != e.id) {
                    self.image = self.history.image_rgba(e.id).ok().map(|(w, h, rgba)| {
                        let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                        let t = ctx.egui.load_texture(format!("clip-image-{}", e.id), img, TextureOptions::LINEAR);
                        (e.id, t, egui::vec2(w as f32, h as f32))
                    });
                }
                if let Some(m) = &e.image {
                    metadata.push(("Size".into(), format!("{} × {} px", m.width, m.height)));
                }
                match &self.image {
                    Some((_, t, size)) => DetailBody::Image { texture: t.clone(), size: *size },
                    None => DetailBody::Text("Couldn't load this image.".into()),
                }
            }
            ClipKind::Color => {
                metadata.push(("Value".into(), e.preview.clone()));
                match parse_color(&e.preview) {
                    Some([r, g, b, a]) => DetailBody::Color(Color32::from_rgba_unmultiplied(r, g, b, a)),
                    None => DetailBody::Text(e.preview.clone()),
                }
            }
            ClipKind::Files => DetailBody::Mono(e.files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")),
            _ => {
                metadata.push(("Characters".into(), format!("{}{}", e.char_count, if e.truncated { " (truncated)" } else { "" })));
                let text = if e.char_count > e.text.as_ref().map_or(0, |t| t.chars().count()) {
                    self.history.full_text(e.id).or_else(|| e.text.clone())
                } else {
                    e.text.clone()
                };
                DetailBody::Text(text.unwrap_or_else(|| e.preview.clone()))
            }
        };
        Some(Detail { body, metadata })
    }

    fn actions(&self, index: usize) -> Vec<ViewAction> {
        let mut v = Vec::new();
        if let Some(e) = self.entries.get(index) {
            v.push(ViewAction::new("Paste"));
            v.push(ViewAction::new("Copy"));
            if e.kind.is_text() {
                v.push(ViewAction::new("Paste as Plain Text"));
            }
            v.push(ViewAction::new(if e.pinned { "Unpin" } else { "Pin" }));
            v.push(ViewAction::destructive("Delete"));
        }
        for f in Self::FILTERS {
            if f != self.filter {
                v.push(ViewAction::new(format!("Show {}", Self::filter_label(f))));
            }
        }
        v.push(ViewAction::destructive("Delete Last Hour"));
        v.push(ViewAction::destructive("Delete All (keep pinned)"));
        v
    }

    fn run(&mut self, ctx: &ViewCtx, index: usize, action: usize) -> Outcome {
        let labels: Vec<String> = self.actions(index).into_iter().map(|a| a.label).collect();
        let Some(label) = labels.get(action) else { return Outcome::Stay };
        let entry = self.entries.get(index).cloned();
        match (label.as_str(), entry) {
            ("Paste", Some(e)) | ("Paste as Plain Text", Some(e)) => {
                let plain = label == "Paste as Plain Text";
                match self.history.paste(e.id, PasteOptions { plain_text: plain, target_window: ctx.prev_foreground }) {
                    Ok(()) => Outcome::Hide,
                    #[cfg(target_os = "macos")]
                    Err(err @ sauron_clipboard::Error::PasteNotAllowed) => Outcome::NotAllowed(format!("Couldn't paste: {err}")),
                    Err(err) => Outcome::Toast(format!("Couldn't paste: {err}")),
                }
            }
            ("Copy", Some(e)) => match self.history.copy(e.id) {
                Ok(()) => Outcome::HideWithToast("Copied".into()),
                Err(err) => Outcome::Toast(format!("Couldn't copy: {err}")),
            },
            ("Pin", Some(e)) | ("Unpin", Some(e)) => {
                let _ = self.history.pin(e.id, !e.pinned);
                Outcome::Stay
            }
            ("Delete", Some(e)) => {
                let _ = self.history.delete(e.id);
                Outcome::Toast("Deleted".into())
            }
            ("Delete Last Hour", _) => {
                let n = self.history.delete_recent(Duration::from_secs(3600));
                Outcome::Toast(format!("Deleted {n} entr{}", if n == 1 { "y" } else { "ies" }))
            }
            ("Delete All (keep pinned)", _) => {
                self.history.clear(true);
                Outcome::Toast("Clipboard history cleared".into())
            }
            (l, _) if l.starts_with("Show ") => {
                self.filter = Self::FILTERS.into_iter().find(|f| format!("Show {}", Self::filter_label(*f)) == l).flatten();
                self.seen_gen = None;
                Outcome::Stay
            }
            _ => Outcome::Stay,
        }
    }

    fn notice(&self) -> Option<Notice> {
        self.history.notice().map(|text| Notice { text, buttons: Vec::new() })
    }

    fn empty_text(&self) -> String {
        match (self.filter, self.last_query.as_deref().unwrap_or("")) {
            (_, q) if !q.is_empty() => "No clipboard entries match".into(),
            (None, _) => "Nothing copied yet. Copy something and it will show up here.".into(),
            (Some(k), _) => format!("No {} in your clipboard history", Self::filter_label(Some(k)).to_lowercase()),
        }
    }
}
