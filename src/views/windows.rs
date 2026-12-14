//! Switch Windows: every window Alt+Tab would show, most recent first, fuzzy-searchable
//! by title or app. Enter brings it to the front; Ctrl+K offers close / minimize / layouts.

use std::collections::HashMap;

use egui::{TextureHandle, TextureOptions};
use sauron_desktop::{Layout, LayoutOptions, WindowInfo};

use super::{Fuzzy, Outcome, Row, RowIcon, View, ViewAction, ViewCtx, tile};
use crate::theme::Palette;

/// Layouts offered on a window from the action panel.
const QUICK_LAYOUTS: [Layout; 6] = [Layout::LeftHalf, Layout::RightHalf, Layout::Maximize, Layout::Center, Layout::NextDisplay, Layout::Restore];

pub struct WindowsView {
    windows: Vec<WindowInfo>,
    /// Indices into `windows` in display order.
    order: Vec<usize>,
    rows: Vec<Row>,
    icons: HashMap<isize, Option<TextureHandle>>,
    fuzzy: Fuzzy,
    last_query: Option<String>,
    layout_opts: LayoutOptions,
    palette: Palette,
}

impl WindowsView {
    pub fn new(own_hwnd: Option<isize>, gap: i32, cycle: bool, palette: Palette) -> Self {
        let windows = sauron_desktop::list_windows(own_hwnd);
        log::debug!("switch windows: {} windows", windows.len());
        Self {
            windows,
            order: Vec::new(),
            rows: Vec::new(),
            icons: HashMap::new(),
            fuzzy: Fuzzy::new(),
            last_query: None,
            layout_opts: LayoutOptions { gap, cycle },
            palette,
        }
    }

    fn selected(&self, index: usize) -> Option<&WindowInfo> {
        self.order.get(index).and_then(|i| self.windows.get(*i))
    }

    fn rebuild(&mut self, ctx: &ViewCtx, query: &str) {
        let q = query.trim();
        let mut ranked: Vec<(usize, u32, Vec<u32>)> = Vec::new();
        if q.is_empty() {
            ranked = (0..self.windows.len()).map(|i| (i, 0, Vec::new())).collect();
        } else {
            let pattern = Fuzzy::pattern(q);
            for (i, w) in self.windows.iter().enumerate() {
                let title = self.fuzzy.score(&pattern, &w.title);
                let app = self.fuzzy.score(&pattern, &w.app_name).map(|(s, _)| (s, Vec::new()));
                let best = match (title, app) {
                    (Some(t), Some(a)) => Some(if a.0 > t.0 { a } else { t }),
                    (t, a) => t.or(a),
                };
                if let Some((score, hl)) = best {
                    // Keep MRU as a tie-breaker.
                    ranked.push((i, score + (self.windows.len() - i) as u32, hl));
                }
            }
            ranked.sort_by(|a, b| b.1.cmp(&a.1));
        }
        self.order = ranked.iter().map(|(i, _, _)| *i).collect();
        let p = self.palette;
        self.rows = ranked
            .into_iter()
            .map(|(i, _, hl)| {
                let w = &self.windows[i];
                let mut r = Row::new(w.title.clone());
                r.highlights = hl;
                r.subtitle = w.app_name.clone();
                r.accessory = match (w.on_current_desktop, w.is_minimized) {
                    (false, _) => "other desktop".into(),
                    (true, true) => "minimized".into(),
                    _ => String::new(),
                };
                let icon = self.icons.entry(w.hwnd).or_insert_with(|| {
                    sauron_desktop::window_icon_rgba(w.hwnd, 32).map(|(iw, ih, rgba)| {
                        let img = egui::ColorImage::from_rgba_unmultiplied([iw as usize, ih as usize], &rgba);
                        ctx.egui.load_texture(format!("win-icon-{}", w.hwnd), img, TextureOptions::LINEAR)
                    })
                });
                r.icon = match icon {
                    Some(t) => RowIcon::Texture(t.clone()),
                    None => RowIcon::Glyph("▣".into(), tile(&p)),
                };
                r
            })
            .collect();
    }
}

impl View for WindowsView {
    fn title(&self) -> String {
        "Switch Windows".into()
    }

    fn placeholder(&self) -> String {
        "Search open windows…".into()
    }

    fn update(&mut self, ctx: &ViewCtx, query: &str) {
        if self.last_query.as_deref() != Some(query) {
            self.last_query = Some(query.to_owned());
            self.rebuild(ctx, query);
        }
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn actions(&self, index: usize) -> Vec<ViewAction> {
        if self.selected(index).is_none() {
            return Vec::new();
        }
        let mut v = vec![ViewAction::new("Switch To"), ViewAction::new("Close Window"), ViewAction::new("Minimize"), ViewAction::new("Maximize / Restore")];
        v.extend(QUICK_LAYOUTS.iter().map(|l| ViewAction::new(l.title())));
        v
    }

    fn run(&mut self, _ctx: &ViewCtx, index: usize, action: usize) -> Outcome {
        let Some(w) = self.selected(index).cloned() else { return Outcome::Stay };
        let fail = |what: &str, e: sauron_desktop::Error| Outcome::Toast(format!("Couldn't {what}: {e}"));
        match action {
            0 => match sauron_desktop::activate(w.hwnd) {
                Ok(()) => Outcome::Hide,
                Err(e) => fail("switch to that window", e),
            },
            1 => match sauron_desktop::close(w.hwnd) {
                Ok(()) => Outcome::HideWithToast(format!("Closing {}", w.app_name)),
                Err(e) => fail("close it", e),
            },
            2 => match sauron_desktop::minimize(w.hwnd) {
                Ok(()) => {
                    self.last_query = None; // refresh the "minimized" tag
                    Outcome::Stay
                }
                Err(e) => fail("minimize it", e),
            },
            3 => match sauron_desktop::toggle_maximize(w.hwnd) {
                Ok(()) => Outcome::Hide,
                Err(e) => fail("maximize it", e),
            },
            n => match QUICK_LAYOUTS.get(n - 4) {
                Some(layout) => match sauron_desktop::apply_layout(w.hwnd, *layout, &self.layout_opts) {
                    Ok(()) => Outcome::Hide,
                    Err(e) => fail("move it", e),
                },
                None => Outcome::Stay,
            },
        }
    }

    fn empty_text(&self) -> String {
        if self.windows.is_empty() { "No open windows".into() } else { "No windows match".into() }
    }
}
