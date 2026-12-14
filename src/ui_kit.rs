//! Small drawing helpers shared by the launcher, widgets and settings.

use egui::{FontFamily, FontId, Painter, Pos2, Rect, RichText, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::theme::{Palette, SEMIBOLD};

/// One keycap with its left edge at `left`, vertically centred on `cy`.
pub fn keycap(painter: &Painter, p: &Palette, left: f32, cy: f32, key: &str) -> Rect {
    let g = painter.layout_no_wrap(key.to_owned(), FontId::proportional(11.5), p.text_secondary);
    let w = (g.size().x + 12.0).max(20.0);
    let r = Rect::from_min_size(pos2(left, cy - 10.0), vec2(w, 20.0));
    painter.rect_filled(r, 5.0, p.surface_hover);
    painter.rect_stroke(r, 5.0, Stroke::new(1.0, p.border_subtle), StrokeKind::Inside);
    painter.galley(pos2(r.center().x - g.size().x / 2.0, cy - g.size().y / 2.0), g, p.text_secondary);
    r
}

fn keycap_width(painter: &Painter, key: &str) -> f32 {
    (painter.layout_no_wrap(key.to_owned(), FontId::proportional(11.5), egui::Color32::WHITE).size().x + 12.0).max(20.0)
}

/// Keycaps laid out right-to-left ending at `right_center.x`; returns the left edge.
pub fn keycaps_rtl<S: AsRef<str>>(painter: &Painter, p: &Palette, right_center: Pos2, keys: &[S]) -> f32 {
    let widths: Vec<f32> = keys.iter().map(|k| keycap_width(painter, k.as_ref())).collect();
    let total: f32 = widths.iter().sum::<f32>() + 4.0 * keys.len().saturating_sub(1) as f32;
    let mut x = right_center.x - total;
    let left = x;
    for (k, w) in keys.iter().zip(widths) {
        keycap(painter, p, x, right_center.y, k.as_ref());
        x += w + 4.0;
    }
    left
}

/// Keycaps left-to-right from `x`; returns the right edge.
pub fn keycaps_ltr<S: AsRef<str>>(painter: &Painter, p: &Palette, mut x: f32, cy: f32, keys: &[S]) -> f32 {
    for k in keys {
        x = keycap(painter, p, x, cy, k.as_ref()).right() + 4.0;
    }
    x - 4.0
}

/// Keycaps then a muted label, left-to-right from `x`; returns the right edge.
pub fn hint_ltr(painter: &Painter, p: &Palette, x: f32, cy: f32, keys: &[&str], label: &str) -> f32 {
    let x = keycaps_ltr(painter, p, x, cy, keys) + 6.0;
    let g = painter.layout_no_wrap(label.to_owned(), FontId::proportional(12.0), p.text_muted);
    let w = g.size().x;
    painter.galley(pos2(x, cy - g.size().y / 2.0), g, p.text_muted);
    x + w
}

/// Uppercase section heading used in Settings.
pub fn section(ui: &mut Ui, p: &Palette, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title.to_uppercase()).family(FontFamily::Name(SEMIBOLD.into())).size(11.5).color(p.accent_soft));
    ui.add_space(2.0);
}
