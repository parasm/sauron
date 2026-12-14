//! Pushed views: full-screen-in-the-Eye lists such as Clipboard History, Snippets,
//! Switch Windows or Search Files. The launcher keeps a stack of them; Esc pops.
//!
//! A view owns its data/backends and produces rows, an optional detail pane and
//! actions; the shared renderer below draws them in Sauron's style.

use egui::{
    Align2, Color32, FontFamily, FontId, Id, Rect, Sense, Stroke, StrokeKind, TextureHandle, Ui, pos2, vec2,
};

pub mod ai;
pub mod clipboard;
pub mod close_apps;
pub mod files;
pub mod output;
pub mod performance;
pub mod prompts;
pub mod snippets;
pub mod windows;

use crate::app::title_job;
use crate::theme::{Palette, SEMIBOLD, alpha, lerp};
use crate::ui_kit::{hint_ltr, keycaps_rtl};

pub const ROW_H: f32 = 44.0;
pub const FOOTER_H: f32 = 34.0;

#[derive(Clone)]
pub enum RowIcon {
    None,
    Glyph(String, Color32),
    Texture(TextureHandle),
    Swatch(Color32),
}

#[derive(Clone)]
pub struct Row {
    pub title: String,
    pub subtitle: String,
    pub accessory: String,
    pub icon: RowIcon,
    pub highlights: Vec<u32>,
    /// Section header drawn above this row when it differs from the previous row's.
    pub section: Option<String>,
}

impl Row {
    pub fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), subtitle: String::new(), accessory: String::new(), icon: RowIcon::None, highlights: Vec::new(), section: None }
    }
}

pub enum DetailBody {
    Text(String),
    Mono(String),
    Image { texture: TextureHandle, size: egui::Vec2 },
    Color(Color32),
    /// A conversation, newest at the bottom (older messages scroll off the top).
    Transcript(Vec<TranscriptMsg>),
}

pub struct TranscriptMsg {
    /// Written by the user (drawn right-aligned in the selection colour).
    pub mine: bool,
    pub label: String,
    pub text: String,
}

pub struct Detail {
    pub body: DetailBody,
    pub metadata: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct ViewAction {
    pub label: String,
    pub destructive: bool,
}

impl ViewAction {
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), destructive: false }
    }
    pub fn destructive(label: impl Into<String>) -> Self {
        Self { label: label.into(), destructive: true }
    }
}

/// What the launcher should do after a view action ran.
pub enum Outcome {
    Stay,
    /// Show a toast and stay.
    Toast(String),
    /// Close the Eye (e.g. after pasting into another app).
    Hide,
    /// Close the Eye after a short toast (e.g. "Copied").
    HideWithToast(String),
    /// Open another view on top.
    Push(Box<dyn View>),
    /// Replace the search text.
    SetQuery(String),
    /// Ask the launcher to change its own state, then pop this view.
    App(AppCmd),
}

/// Launcher-level changes a view can request.
pub enum AppCmd {
    SetAlias { item: String, alias: Option<String> },
    SetItemHotkey { item: String, title: String, keys: Option<String> },
    /// Open Settings on a tab (the view stays underneath).
    OpenSettings(Option<String>),
    /// Run a script command with collected arguments.
    RunScriptWith { id: String, args: Vec<String> },
    /// Render a snippet (positional argument values) and paste it into the previous window, or copy it.
    PasteSnippet { id: u64, args: Vec<String>, paste: bool },
    /// Close every process in a plan (from Close Background Apps).
    RunKillPlan(sauron_gaming::processes::KillPlan),
    /// Add an executable to / remove it from the gaming whitelist (the view stays open).
    GamingWhitelist { exe: String, keep: bool },
}

/// A key press delivered to a view that records shortcuts.
pub enum KeyCapture {
    /// A usable global shortcut, e.g. "Ctrl+Alt+K".
    Spec(String),
    /// Backspace/Delete: remove the shortcut.
    Clear,
    /// A bare key that can't be a global shortcut.
    Invalid,
}

/// Context handed to views each frame.
pub struct ViewCtx<'a> {
    pub egui: &'a egui::Context,
    /// The window that was in front before Sauron opened (paste / window-management target).
    pub prev_foreground: Option<isize>,
    /// Current search-bar text (views that use the bar as a composer read it on Enter).
    pub query: &'a str,
}

pub trait View {
    fn title(&self) -> String;
    fn placeholder(&self) -> String {
        "Search…".into()
    }
    /// Called every frame; recompute rows when the query or backend data changed.
    fn update(&mut self, ctx: &ViewCtx, query: &str);
    fn rows(&self) -> &[Row];
    fn detail(&mut self, _ctx: &ViewCtx, _index: usize) -> Option<Detail> {
        None
    }
    fn has_detail(&self) -> bool {
        false
    }
    /// `[0]` runs on Enter, `[1]` on Ctrl+Enter; all are listed under Ctrl+K.
    fn actions(&self, index: usize) -> Vec<ViewAction>;
    fn run(&mut self, ctx: &ViewCtx, index: usize, action: usize) -> Outcome;
    /// Shown when there are no rows.
    fn empty_text(&self) -> String {
        "Nothing here yet".into()
    }
    /// Views that record shortcuts get raw key presses instead of list navigation
    /// (global hotkeys are suspended while they're open).
    fn captures_keys(&self) -> bool {
        false
    }
    fn key_captured(&mut self, _key: KeyCapture) -> Outcome {
        Outcome::Stay
    }
    /// A row the view wants selected (e.g. the chat that just started streaming).
    fn take_selection_request(&mut self) -> Option<usize> {
        None
    }
    /// For the launcher to reach a concrete view on the stack (e.g. to deliver script output).
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }
}

/// Per-view selection state kept by the launcher.
#[derive(Default)]
pub struct ViewState {
    pub selected: usize,
    pub scroll: usize,
    pub action_panel: Option<usize>,
    pub last_query: Option<String>,
}

impl ViewState {
    pub fn select(&mut self, i: usize, page: usize) {
        self.selected = i;
        if i < self.scroll {
            self.scroll = i;
        } else if i >= self.scroll + page {
            self.scroll = i + 1 - page;
        }
    }
}

/// Things the renderer observed that the launcher must act on.
#[derive(Default)]
pub struct DrawEvents {
    pub run: Option<(usize, usize)>,
    pub kept_rects: Vec<Rect>,
}

/// Draws `view` into `panel` (list on the left, detail on the right when the view has one).
#[allow(clippy::too_many_arguments)]
pub fn draw(
    ui: &mut Ui,
    p: &Palette,
    view: &mut dyn View,
    ctx: &ViewCtx,
    st: &mut ViewState,
    panel: Rect,
    page: usize,
    interactive: bool,
    pointer_moved: bool,
) -> DrawEvents {
    let mut ev = DrawEvents { kept_rects: vec![panel], ..Default::default() };
    let painter = ui.painter().with_clip_rect(panel.expand(1.0));
    painter.rect_filled(panel, 16.0, p.surface_panel);
    painter.rect_stroke(panel, 16.0, Stroke::new(1.0, p.border_subtle), StrokeKind::Inside);

    let body = Rect::from_min_max(panel.min, pos2(panel.right(), panel.bottom() - FOOTER_H));
    let list_w = if view.has_detail() { (panel.width() * 0.42).max(260.0) } else { panel.width() };
    let list = Rect::from_min_size(body.min, vec2(list_w, body.height()));
    let n = view.rows().len();

    if n == 0 {
        painter.text(body.center(), Align2::CENTER_CENTER, view.empty_text(), FontId::proportional(14.0), p.text_muted);
    }

    let mut hovered = None;
    let mut y = list.top() + 5.0;
    let mut prev_section: Option<String> = st.scroll.checked_sub(1).and_then(|i| view.rows().get(i)).and_then(|r| r.section.clone());
    for idx in st.scroll..n {
        let row_data = &view.rows()[idx];
        if row_data.section.is_some() && row_data.section != prev_section {
            if y + 22.0 + ROW_H > list.bottom() {
                break;
            }
            let s = row_data.section.clone().unwrap_or_default();
            painter.text(pos2(list.left() + 16.0, y + 11.0), Align2::LEFT_CENTER, s.to_uppercase(), FontId::new(10.5, FontFamily::Name(SEMIBOLD.into())), p.text_muted);
            y += 22.0;
        }
        prev_section = row_data.section.clone();
        if y + ROW_H > list.bottom() + 1.0 || idx >= st.scroll + page + 2 {
            break;
        }
        let row = Rect::from_min_size(pos2(list.left() + 6.0, y), vec2(list.width() - 12.0, ROW_H));
        y += ROW_H;
        if interactive && st.action_panel.is_none() {
            let resp = ui.interact(row, Id::unique(("sauron-view-row", idx)), Sense::click());
            if resp.hovered() && pointer_moved {
                hovered = Some(idx);
            }
            if resp.clicked() {
                st.selected = idx;
                ev.run = Some((idx, 0));
            }
        }
        if idx == st.selected {
            painter.rect_filled(row, 10.0, p.surface_selected);
            painter.rect_filled(Rect::from_center_size(pos2(row.left() + 3.0, row.center().y), vec2(3.0, 20.0)), 2.0, p.accent);
        }
        let icon_rect = Rect::from_center_size(pos2(row.left() + 28.0, row.center().y), vec2(26.0, 26.0));
        draw_icon(&painter, p, &row_data.icon, &row_data.title, icon_rect);
        let acc_x = if row_data.accessory.is_empty() {
            row.right() - 10.0
        } else {
            let g = painter.layout_no_wrap(row_data.accessory.clone(), FontId::proportional(12.0), p.text_muted);
            let x = row.right() - 14.0 - g.size().x;
            painter.galley(pos2(x, row.center().y - g.size().y / 2.0), g, p.text_muted);
            x
        };
        let text_left = icon_rect.right() + 12.0;
        let max_w = (acc_x - 14.0 - text_left).max(40.0);
        let job = title_job(&row_data.title, &row_data.highlights, FontId::proportional(14.5), p.text_primary, p.accent, &row_data.subtitle, p.text_muted, max_w);
        let g = painter.layout_job(job);
        painter.galley(pos2(text_left, row.center().y - g.size().y / 2.0), g, p.text_primary);
    }
    if let Some(i) = hovered {
        st.select(i, page);
    }

    // Detail pane
    if view.has_detail() && n > 0 {
        let detail_rect = Rect::from_min_max(pos2(list.right() + 1.0, body.top() + 10.0), pos2(body.right() - 12.0, body.bottom() - 8.0));
        painter.line_segment([pos2(list.right(), body.top() + 10.0), pos2(list.right(), body.bottom() - 8.0)], Stroke::new(1.0, p.border_subtle));
        if let Some(detail) = view.detail(ctx, st.selected.min(n - 1)) {
            draw_detail(ui, &painter, p, &detail, detail_rect.shrink2(vec2(14.0, 4.0)));
        }
    }

    // Footer
    let fy = panel.bottom() - FOOTER_H;
    painter.line_segment([pos2(panel.left() + 1.0, fy), pos2(panel.right() - 1.0, fy)], Stroke::new(1.0, p.border_subtle));
    let cy = fy + FOOTER_H / 2.0;
    let mut x = panel.left() + 16.0;
    painter.text(pos2(x, cy), Align2::LEFT_CENTER, view.title(), FontId::new(12.0, FontFamily::Name(SEMIBOLD.into())), p.text_secondary);
    x += painter.layout_no_wrap(view.title(), FontId::new(12.0, FontFamily::Name(SEMIBOLD.into())), p.text_secondary).size().x + 18.0;
    if n > 0 {
        let actions = view.actions(st.selected.min(n - 1));
        if let Some(a0) = actions.first() {
            x = hint_ltr(&painter, p, x, cy, &["↵"], &a0.label) + 16.0;
        }
        if let Some(a1) = actions.get(1) {
            hint_ltr(&painter, p, x, cy, &["Ctrl", "↵"], &a1.label);
        }
    }
    let left = keycaps_rtl(&painter, p, pos2(panel.right() - 14.0, cy), &["Ctrl", "K"]);
    let g = painter.layout_no_wrap("Actions".to_owned(), FontId::proportional(12.0), p.text_muted);
    painter.galley(pos2(left - 6.0 - g.size().x, cy - g.size().y / 2.0), g, p.text_muted);

    // Action panel
    if let Some(sel) = st.action_panel
        && n > 0
    {
        let actions = view.actions(st.selected.min(n - 1));
        let w = 300.0;
        let h = actions.len() as f32 * 34.0 + 16.0;
        let rect = Rect::from_min_size(pos2(panel.right() - w - 10.0, fy - h - 6.0), vec2(w, h));
        let painter = ui.painter().clone();
        painter.rect_filled(rect.expand(8.0), 18.0, alpha(p.bg_void, 0.45));
        painter.rect_filled(rect, 12.0, p.surface_bar);
        painter.rect_stroke(rect, 12.0, Stroke::new(1.0, p.border_glow), StrokeKind::Inside);
        for (i, a) in actions.iter().enumerate() {
            let r = Rect::from_min_size(pos2(rect.left() + 6.0, rect.top() + 8.0 + i as f32 * 34.0), vec2(w - 12.0, 32.0));
            if interactive && ui.interact(r, Id::unique(("sauron-view-action", i)), Sense::click()).clicked() {
                ev.run = Some((st.selected, i));
                st.action_panel = None;
            }
            if i == sel {
                painter.rect_filled(r, 8.0, p.surface_selected);
            }
            let col = if a.destructive { p.danger } else { p.text_primary };
            painter.text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, &a.label, FontId::proportional(14.0), col);
            let keys: &[&str] = match i {
                0 => &["↵"],
                1 => &["Ctrl", "↵"],
                _ => &[],
            };
            if !keys.is_empty() {
                keycaps_rtl(&painter, p, pos2(r.right() - 10.0, r.center().y), keys);
            }
        }
        ev.kept_rects.push(rect);
    }
    ev
}

pub fn draw_icon(painter: &egui::Painter, p: &Palette, icon: &RowIcon, title: &str, rect: Rect) {
    match icon {
        RowIcon::Texture(t) => {
            painter.image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        RowIcon::Glyph(g, bg) => {
            painter.rect_filled(rect, 7.0, *bg);
            painter.text(rect.center(), Align2::CENTER_CENTER, g, FontId::proportional(14.0), p.text_primary);
        }
        RowIcon::Swatch(c) => {
            painter.rect_filled(rect.shrink(2.0), 6.0, *c);
            painter.rect_stroke(rect.shrink(2.0), 6.0, Stroke::new(1.0, p.border_glow), StrokeKind::Inside);
        }
        RowIcon::None => {
            painter.rect_filled(rect, 7.0, lerp(p.eye_base, p.eye_iris_mid, 0.35));
            let letter: String = title.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            painter.text(rect.center(), Align2::CENTER_CENTER, letter, FontId::new(13.0, FontFamily::Name(SEMIBOLD.into())), p.text_primary);
        }
    }
}

fn draw_detail(ui: &Ui, painter: &egui::Painter, p: &Palette, d: &Detail, rect: Rect) {
    let meta_h = if d.metadata.is_empty() { 0.0 } else { d.metadata.len() as f32 * 22.0 + 14.0 };
    let body = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - meta_h));
    let body_painter = painter.with_clip_rect(body);
    match &d.body {
        DetailBody::Text(t) | DetailBody::Mono(t) => {
            let font = if matches!(d.body, DetailBody::Mono(_)) { FontId::monospace(12.5) } else { FontId::proportional(13.5) };
            let shown: String = t.chars().take(4000).collect();
            let g = body_painter.layout(shown, font, p.text_primary, body.width());
            body_painter.galley(body.min, g, p.text_primary);
        }
        DetailBody::Image { texture, size } => {
            let scale = (body.width() / size.x).min(body.height() / size.y).min(1.0);
            let r = Rect::from_center_size(body.center(), *size * scale);
            egui::Image::new((texture.id(), r.size())).corner_radius(8).paint_at(ui, r);
        }
        DetailBody::Color(c) => {
            let r = Rect::from_center_size(body.center(), vec2(body.width().min(220.0), body.height().min(140.0)));
            body_painter.rect_filled(r, 12.0, *c);
            body_painter.rect_stroke(r, 12.0, Stroke::new(1.0, p.border_glow), StrokeKind::Inside);
        }
        DetailBody::Transcript(msgs) => {
            // Bottom-anchored: the newest message is always visible.
            let wrap = body.width() - 20.0;
            let mut y = body.bottom() - 4.0;
            for m in msgs.iter().rev() {
                let shown: String = m.text.chars().take(6000).collect();
                let color = if m.mine { p.text_primary } else { p.text_primary };
                let g = body_painter.layout(shown, FontId::proportional(13.0), color, wrap);
                let bubble_h = g.size().y + 12.0;
                let top = y - bubble_h;
                let bubble = if m.mine {
                    Rect::from_min_max(pos2(body.right() - g.size().x - 20.0, top), pos2(body.right(), y))
                } else {
                    Rect::from_min_max(pos2(body.left(), top), pos2(body.left() + g.size().x + 20.0, y))
                };
                let fill = if m.mine { lerp(p.surface_selected, p.accent, 0.10) } else { p.surface_hover };
                body_painter.rect_filled(bubble, 10.0, fill);
                body_painter.galley(pos2(bubble.left() + 10.0, bubble.top() + 6.0), g, color);
                let label_y = top - 9.0;
                let lg = body_painter.layout_no_wrap(m.label.clone(), FontId::new(10.5, FontFamily::Name(SEMIBOLD.into())), p.text_muted);
                let lx = if m.mine { bubble.right() - lg.size().x - 4.0 } else { bubble.left() + 4.0 };
                body_painter.galley(pos2(lx, label_y - lg.size().y / 2.0), lg, p.text_muted);
                y = top - 26.0;
                if y < body.top() {
                    break;
                }
            }
        }
    }
    if !d.metadata.is_empty() {
        let top = rect.bottom() - meta_h + 6.0;
        painter.line_segment([pos2(rect.left(), top), pos2(rect.right(), top)], Stroke::new(1.0, p.border_subtle));
        for (i, (k, v)) in d.metadata.iter().enumerate() {
            let cy = top + 16.0 + i as f32 * 22.0;
            painter.text(pos2(rect.left(), cy), Align2::LEFT_CENTER, k, FontId::proportional(12.0), p.text_muted);
            let g = painter.layout_job(crate::app::title_job(v, &[], FontId::proportional(12.0), p.text_secondary, p.text_secondary, "", p.text_muted, rect.width() * 0.62));
            painter.galley(pos2(rect.right() - g.size().x, cy - g.size().y / 2.0), g, p.text_secondary);
        }
    }
}

/// Fuzzy matching for views (same matcher as the root search).
pub struct Fuzzy {
    matcher: nucleo_matcher::Matcher,
    buf: Vec<char>,
    idx: Vec<u32>,
}

impl Fuzzy {
    pub fn new() -> Self {
        Self { matcher: nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT), buf: Vec::new(), idx: Vec::new() }
    }

    pub fn pattern(query: &str) -> nucleo_matcher::pattern::Pattern {
        use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
        Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart)
    }

    /// Score and sorted char-index highlights of `text` against `pattern`.
    pub fn score(&mut self, pattern: &nucleo_matcher::pattern::Pattern, text: &str) -> Option<(u32, Vec<u32>)> {
        self.idx.clear();
        let s = pattern.indices(nucleo_matcher::Utf32Str::new(text, &mut self.buf), &mut self.matcher, &mut self.idx)?;
        let mut hl = self.idx.clone();
        hl.sort_unstable();
        hl.dedup();
        Some((s, hl))
    }
}

/// Human "2m ago" style ages for accessories.
pub fn ago(t: std::time::SystemTime) -> String {
    let secs = std::time::SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86_399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

/// Tile colour for a glyph icon in a view.
pub fn tile(p: &Palette) -> Color32 {
    lerp(p.eye_base, p.eye_iris_mid, 0.45)
}

#[cfg(test)]
mod tests {
    use super::ago;
    use std::time::{Duration, SystemTime};

    #[test]
    fn ages() {
        let now = SystemTime::now();
        assert_eq!(ago(now), "now");
        assert_eq!(ago(now - Duration::from_secs(300)), "5m ago");
        assert_eq!(ago(now - Duration::from_secs(7200)), "2h ago");
        assert_eq!(ago(now - Duration::from_secs(3 * 86_400)), "3d ago");
    }
}
