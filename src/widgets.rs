//! Cards shown under the Eye when the search is empty: Now Playing and System stats.

use std::collections::VecDeque;

use egui::epaint::PathShape;
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align, Color32, CornerRadius, FontFamily, FontId, Id, Image, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind,
    TextureHandle, Ui, Vec2, pos2, vec2,
};

use crate::config::Widgets;
use crate::platform::media::{MediaCmd, MediaState};
use crate::platform::stats::{HISTORY, StatsSnapshot};
use crate::platform::wording::per_os;
use crate::theme::{Palette, SEMIBOLD, alpha, lerp};

pub const CARD_H: f32 = 96.0;
const GAP: f32 = 12.0;

/// Positions of the visible cards, centred under the Eye.
pub fn layout(cfg: &Widgets, center_x: f32, top: f32, width: f32) -> (Option<Rect>, Option<Rect>) {
    let media = cfg.media;
    let stats = cfg.stats && (cfg.cpu || cfg.ram || cfg.gpu);
    let card = |x: f32, w: f32| Rect::from_min_size(pos2(x, top), vec2(w, CARD_H));
    let left = center_x - width / 2.0;
    match (media, stats) {
        (true, true) => {
            let stats_w = 228.0;
            (Some(card(left, width - stats_w - GAP)), Some(card(left + width - stats_w, stats_w)))
        }
        (true, false) => (Some(card(center_x - 220.0, 440.0)), None),
        (false, true) => (None, Some(card(center_x - 160.0, 320.0))),
        (false, false) => (None, None),
    }
}

fn card_bg(painter: &Painter, p: &Palette, rect: Rect) {
    painter.rect_filled(rect.expand(6.0), 20.0, alpha(p.bg_void, 0.35));
    painter.rect_filled(rect, 14.0, p.surface_panel);
    painter.rect_stroke(rect, 14.0, Stroke::new(1.0, p.border_subtle), StrokeKind::Inside);
}

fn one_line(text: &str, font: FontId, color: Color32, max_w: f32) -> LayoutJob {
    let mut job = LayoutJob { wrap: TextWrapping::truncate_at_width(max_w), ..Default::default() };
    job.append(text, 0.0, TextFormat { font_id: font, color, valign: Align::Center, ..Default::default() });
    job
}

/// Draws Now Playing; returns commands for the media worker.
#[allow(clippy::too_many_arguments)]
pub fn media_card(
    ui: &Ui,
    rect: Rect,
    p: &Palette,
    m: &MediaState,
    art: Option<&TextureHandle>,
    opacity: f32,
    interactive: bool,
) -> Vec<MediaCmd> {
    let mut cmds = Vec::new();
    let mut painter = ui.painter().clone();
    painter.multiply_opacity(opacity);
    card_bg(&painter, p, rect);

    // Album art (or a glowing placeholder).
    let art_rect = Rect::from_min_size(rect.min + vec2(14.0, 16.0), vec2(64.0, 64.0));
    match art {
        Some(tex) => {
            Image::new((tex.id(), art_rect.size()))
                .corner_radius(CornerRadius::same(10))
                .tint(alpha(Color32::WHITE, opacity))
                .paint_at(ui, art_rect);
        }
        None => {
            painter.rect_filled(art_rect, 10.0, lerp(p.eye_deep, p.eye_base, 0.6));
            painter.circle_filled(art_rect.center(), 20.0, alpha(p.eye_iris_mid, 0.35));
            painter.text(art_rect.center(), egui::Align2::CENTER_CENTER, "♪", FontId::proportional(26.0), p.eye_core_hot);
        }
    }

    let x0 = art_rect.right() + 14.0;
    let text_w = rect.right() - 14.0 - x0;
    let (title, sub) = if m.has_session {
        let title = if m.title.is_empty() { "Unknown title".to_owned() } else { m.title.clone() };
        let sub = match (m.artist.is_empty(), m.app.is_empty()) {
            (false, false) => format!("{} · {}", m.artist, m.app),
            (false, true) => m.artist.clone(),
            (true, false) => m.app.clone(),
            (true, true) => String::new(),
        };
        (title, sub)
    } else {
        ("Nothing playing".to_owned(), per_os!(win: "Play something in Spotify, a browser or any player", mac: "Play something in Spotify or Music").to_owned())
    };
    let g = painter.layout_job(one_line(&title, FontId::new(14.5, FontFamily::Name(SEMIBOLD.into())), p.text_primary, text_w));
    painter.galley(pos2(x0, rect.top() + 15.0), g, p.text_primary);
    let g = painter.layout_job(one_line(&sub, FontId::proportional(12.0), p.text_secondary, text_w));
    painter.galley(pos2(x0, rect.top() + 36.0), g, p.text_secondary);

    // Transport controls.
    let cy = rect.top() + 70.0;
    let button = |id: &str, center: Pos2, radius: f32| -> (bool, bool) {
        let r = Rect::from_center_size(center, Vec2::splat(radius * 2.0 + 4.0));
        if !interactive {
            return (false, false);
        }
        let resp = ui.interact(r, Id::unique(("sauron-media", id)), Sense::click());
        (resp.hovered(), resp.clicked())
    };

    let prev_c = pos2(x0 + 12.0, cy);
    let play_c = pos2(x0 + 46.0, cy);
    let next_c = pos2(x0 + 80.0, cy);
    let (prev_h, prev_click) = button("prev", prev_c, 12.0);
    let (play_h, play_click) = button("play", play_c, 15.0);
    let (next_h, next_click) = button("next", next_c, 12.0);

    if prev_h {
        painter.circle_filled(prev_c, 14.0, p.surface_selected);
    }
    if next_h {
        painter.circle_filled(next_c, 14.0, p.surface_selected);
    }
    let icon = p.text_primary;
    skip_icon(&painter, prev_c, icon, false);
    skip_icon(&painter, next_c, icon, true);
    painter.circle_filled(play_c, 16.0, if play_h { p.accent_soft } else { p.accent });
    if m.playing {
        for dx in [-4.5, 1.5] {
            painter.rect_filled(Rect::from_min_size(pos2(play_c.x + dx, play_c.y - 6.0), vec2(3.0, 12.0)), 1.0, p.bg_void);
        }
    } else {
        let pts = vec![play_c + vec2(-4.0, -7.0), play_c + vec2(-4.0, 7.0), play_c + vec2(7.0, 0.0)];
        painter.add(Shape::convex_polygon(pts, p.bg_void, Stroke::NONE));
    }
    if prev_click {
        cmds.push(MediaCmd::Prev);
    }
    if next_click {
        cmds.push(MediaCmd::Next);
    }
    if play_click {
        cmds.push(MediaCmd::PlayPause);
    }

    // Volume: speaker (mute toggle) + slider + percentage.
    let spk_c = pos2(x0 + 118.0, cy);
    let (spk_h, spk_click) = button("mute", spk_c, 11.0);
    if spk_h && !m.no_volume {
        painter.circle_filled(spk_c, 13.0, p.surface_selected);
    }
    let speaker_col = if m.no_volume { alpha(p.text_muted, 0.4) } else if m.muted { p.text_muted } else { p.text_secondary };
    speaker_icon(&painter, spk_c, speaker_col, m.muted, m.volume);
    if spk_click && !m.no_volume {
        cmds.push(MediaCmd::ToggleMute);
    }

    let pct_w = 34.0;
    let rail = Rect::from_min_max(pos2(x0 + 136.0, cy - 2.0), pos2(rect.right() - 14.0 - pct_w - 8.0, cy + 2.0));
    let level = if m.muted { 0.0 } else { m.volume.clamp(0.0, 1.0) };
    let mut knob_big = false;
    if m.no_volume {
        painter.rect_filled(rail, 2.0, alpha(p.surface_hover, 0.5));
        return cmds;
    }
    if interactive && rail.width() > 20.0 {
        let resp = ui.interact(rail.expand2(vec2(6.0, 9.0)), Id::unique("sauron-volume"), Sense::click_and_drag());
        knob_big = resp.hovered() || resp.dragged();
        if (resp.dragged() || resp.clicked())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let v = ((pos.x - rail.left()) / rail.width()).clamp(0.0, 1.0);
            cmds.push(MediaCmd::SetVolume(v));
        }
    }
    painter.rect_filled(rail, 2.0, p.surface_hover);
    let filled = Rect::from_min_max(rail.min, pos2(rail.left() + rail.width() * level, rail.max.y));
    painter.rect_filled(filled, 2.0, p.accent);
    painter.circle_filled(pos2(filled.right(), cy), if knob_big { 6.5 } else { 4.5 }, p.accent_soft);
    let pct = painter.layout_no_wrap(format!("{}%", (level * 100.0).round() as i32), FontId::proportional(12.0), p.text_muted);
    painter.galley(pos2(rect.right() - 14.0 - pct.size().x, cy - pct.size().y / 2.0), pct, p.text_muted);

    cmds
}

fn skip_icon(painter: &Painter, c: Pos2, col: Color32, forward: bool) {
    let s = if forward { 1.0 } else { -1.0 };
    let tri = vec![c + vec2(-4.5 * s, -5.5), c + vec2(-4.5 * s, 5.5), c + vec2(3.0 * s, 0.0)];
    let tri = if forward { tri } else { vec![tri[1], tri[0], tri[2]] };
    painter.add(Shape::convex_polygon(tri, col, Stroke::NONE));
    let bar_x = c.x + 3.5 * s;
    painter.rect_filled(Rect::from_min_max(pos2(bar_x.min(bar_x + 2.0 * s), c.y - 5.5), pos2(bar_x.max(bar_x + 2.0 * s), c.y + 5.5)), 0.5, col);
}

fn speaker_icon(painter: &Painter, c: Pos2, col: Color32, muted: bool, volume: f32) {
    painter.rect_filled(Rect::from_min_max(c + vec2(-7.0, -2.5), c + vec2(-4.0, 2.5)), 0.5, col);
    let cone = vec![c + vec2(-4.0, -2.5), c + vec2(0.5, -6.0), c + vec2(0.5, 6.0), c + vec2(-4.0, 2.5)];
    painter.add(Shape::convex_polygon(cone, col, Stroke::NONE));
    let stroke = Stroke::new(1.4, col);
    if muted {
        painter.line_segment([c + vec2(3.0, -3.0), c + vec2(8.0, 3.0)], stroke);
        painter.line_segment([c + vec2(3.0, 3.0), c + vec2(8.0, -3.0)], stroke);
    } else {
        let waves = if volume < 0.01 { 0 } else if volume < 0.5 { 1 } else { 2 };
        for i in 0..waves {
            let r = 4.0 + i as f32 * 3.5;
            let pts: Vec<Pos2> = (0..=8)
                .map(|k| {
                    let a = -0.8 + 1.6 * k as f32 / 8.0;
                    c + vec2(1.0 + r * a.cos(), r * a.sin())
                })
                .collect();
            painter.add(PathShape::line(pts, stroke));
        }
    }
}

/// CPU / memory / GPU sparklines.
pub fn stats_card(ui: &Ui, rect: Rect, p: &Palette, s: &StatsSnapshot, cfg: &Widgets, opacity: f32) {
    let mut painter = ui.painter().clone();
    painter.multiply_opacity(opacity);
    card_bg(&painter, p, rect);

    let mut rows: Vec<(&str, &VecDeque<f32>, Color32, String)> = Vec::new();
    let last = |q: &VecDeque<f32>| q.back().copied().unwrap_or(0.0);
    if cfg.cpu {
        rows.push(("CPU", &s.cpu, p.accent, format!("{:.0}%", last(&s.cpu))));
    }
    if cfg.ram {
        let label = if s.ram_total_gb > 0.0 { format!("{:.0}%", last(&s.ram)) } else { "…".into() };
        rows.push(("RAM", &s.ram, p.eye_iris_bright, label));
    }
    if cfg.gpu {
        let label = if s.gpu_available { format!("{:.0}%", last(&s.gpu)) } else { "n/a".into() };
        rows.push(("GPU", &s.gpu, p.ok, label));
    }
    if rows.is_empty() {
        return;
    }
    let inner = rect.shrink2(vec2(14.0, 10.0));
    let row_h = inner.height() / rows.len() as f32;
    for (i, (label, series, color, value)) in rows.into_iter().enumerate() {
        let row = Rect::from_min_size(pos2(inner.left(), inner.top() + i as f32 * row_h), vec2(inner.width(), row_h));
        let lg = painter.layout_no_wrap(label.to_owned(), FontId::new(11.0, FontFamily::Name(SEMIBOLD.into())), p.text_muted);
        painter.galley(pos2(row.left(), row.center().y - lg.size().y / 2.0), lg, p.text_muted);
        let vg = painter.layout_no_wrap(value, FontId::proportional(12.5), p.text_primary);
        painter.galley(pos2(row.right() - vg.size().x, row.center().y - vg.size().y / 2.0), vg, p.text_primary);
        let chart = Rect::from_min_max(pos2(row.left() + 36.0, row.top() + 4.0), pos2(row.right() - 44.0, row.bottom() - 4.0));
        sparkline(&painter, chart, series, color);
    }
}

fn sparkline(painter: &Painter, rect: Rect, series: &VecDeque<f32>, color: Color32) {
    painter.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, alpha(color, 0.18)));
    if series.len() < 2 {
        return;
    }
    let step = rect.width() / (HISTORY - 1) as f32;
    let start = rect.right() - step * (series.len() - 1) as f32;
    let pts: Vec<Pos2> =
        series.iter().enumerate().map(|(i, v)| pos2(start + i as f32 * step, rect.bottom() - rect.height() * v / 100.0)).collect();
    // Soft fill under the line.
    let mut mesh = egui::Mesh::default();
    let top = alpha(color, 0.28);
    let bottom = alpha(color, 0.02);
    for (i, pt) in pts.iter().enumerate() {
        mesh.colored_vertex(*pt, top);
        mesh.colored_vertex(pos2(pt.x, rect.bottom()), bottom);
        if i > 0 {
            let b = (i as u32) * 2;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    painter.add(Shape::mesh(mesh));
    painter.add(PathShape::line(pts, Stroke::new(1.5, color)));
}
