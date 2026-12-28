//! The Settings panel (Ctrl+, inside Sauron, or the configurable global shortcut).
//! Everything applies live and is saved to config.toml automatically.

use std::collections::HashMap;

use egui::color_picker::{Alpha, color_edit_button_srgba};
use egui::epaint::PathShape;
use egui::{
    Align2, Color32, FontFamily, FontId, Id, Rect, RichText, ScrollArea, Sense, Shape, Slider, Stroke, StrokeKind, Ui,
    UiBuilder, pos2, vec2,
};

use crate::config::{Config, Shortcuts};
use crate::hotkey::{HotkeyAction, display_keys};
use crate::platform::paths;
use crate::platform::wording::{self, ENTER_KEY, PRIMARY_KEY, per_os};
use crate::theme::{self, GROUPS, Palette, SEMIBOLD, alpha, lerp, parse_hex, to_hex};
use crate::ui_kit::{keycaps_ltr, section};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Appearance,
    Shortcuts,
    Quicklinks,
    Snippets,
    Automations,
    Gaming,
    Features,
    Widgets,
    General,
}

impl Tab {
    const ALL: [Tab; 9] = [Tab::Appearance, Tab::Shortcuts, Tab::Quicklinks, Tab::Snippets, Tab::Automations, Tab::Gaming, Tab::Features, Tab::Widgets, Tab::General];

    pub fn from_name(name: &str) -> Tab {
        Tab::ALL.into_iter().find(|t| t.label().eq_ignore_ascii_case(name)).unwrap_or(Tab::Appearance)
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Appearance => "Appearance",
            Tab::Shortcuts => "Shortcuts",
            Tab::Quicklinks => "Quicklinks",
            Tab::Snippets => "Snippets",
            Tab::Automations => "Automations",
            Tab::Gaming => "Gaming",
            Tab::Features => "Features",
            Tab::Widgets => "Widgets",
            Tab::General => "General",
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Tab::Appearance => "🎨",
            Tab::Shortcuts => "⌨",
            Tab::Quicklinks => "🔗",
            Tab::Snippets => "✂",
            Tab::Automations => "⚡",
            Tab::Gaming => "🎮",
            Tab::Features => per_os!(win: "🧩", mac: "🔧"),
            Tab::Widgets => "📊",
            Tab::General => "⚙",
        }
    }
}

pub struct SettingsUi {
    pub tab: Tab,
    /// Shortcut currently being recorded (global hotkeys are suspended meanwhile).
    pub recording: Option<HotkeyAction>,
    pub errors: HashMap<HotkeyAction, String>,
    /// Per-item hotkey registration problems (item id → message).
    pub item_errors: HashMap<String, String>,
    /// Transient message under the shortcut list (e.g. "add a modifier").
    pub notice: Option<String>,
    /// Snippet store handed over by the app (None until it opened).
    pub snippets: Option<sauron_snippets::store::SnippetStore>,
    /// Automation store handed over by the app.
    pub automations: Option<crate::automation::Store>,
    wf_selected: Option<String>,
    wf_draft: Option<crate::automation::Workflow>,
    wf_notice: Option<String>,
    snip_selected: Option<u64>,
    snip_name: String,
    snip_keyword: String,
    snip_tags: String,
    snip_text: String,
    snip_notice: Option<String>,
    /// API key being typed (never persisted here; saved to Credential Manager on Save).
    ai_key_input: String,
    /// Cached `has_key` per provider so the UI doesn't hit Credential Manager every frame.
    ai_key_cache: Option<(String, bool)>,
    ai_key_notice: Option<String>,
    /// A key is being saved or removed.
    ai_key_busy: bool,
    /// Whether macOS lets Sauron use Accessibility, and when that was last checked.
    #[cfg(target_os = "macos")]
    accessibility: Option<(std::time::Instant, bool)>,
    #[cfg(target_os = "macos")]
    asked_for_accessibility: bool,
}

#[derive(Default)]
pub struct Changes {
    pub theme: bool,
    pub shortcuts: bool,
    pub widgets: bool,
    pub autostart: bool,
    pub taskbar: bool,
    pub quicklinks: bool,
    /// Clipboard / snippets / files / scripts / windows / AI settings changed.
    pub features: bool,
    /// Feature settings changed that shouldn't take effect half finished: while the user types a
    /// folder, or drags the slider that says how much of the clipboard history to keep.
    pub typed: bool,
    /// The user is still typing or dragging one of those.
    pub typing: bool,
    /// Save this provider's API key, or remove it (`None`). The app answers through
    /// [`SettingsUi::ai_key_done`].
    pub ai_key: Option<(String, Option<String>)>,
    /// "Test connection" was clicked.
    pub ai_test: bool,
    /// Automations were added/edited/removed (root items need a rebuild).
    pub automations: bool,
    /// Gaming settings changed (whitelist, night mode, mouse profile).
    pub gaming: bool,
    /// "Run now" on an automation.
    pub run_workflow: Option<String>,
    pub other: bool,
    pub start_recording: Option<HotkeyAction>,
    pub close: bool,
    pub open_config: bool,
    pub open_folder: bool,
}

impl Changes {
    /// Takes note of a control whose value is only applied once the user is done with it.
    fn when_done(&mut self, edit: Edit) {
        self.typed |= edit.changed;
        self.typing |= edit.busy;
    }

    pub fn needs_save(&self) -> bool {
        self.theme || self.shortcuts || self.widgets || self.autostart || self.taskbar || self.quicklinks || self.features || self.typed || self.gaming || self.other
    }
}

impl SettingsUi {
    pub fn new() -> Self {
        Self {
            tab: Tab::Appearance,
            recording: None,
            errors: HashMap::new(),
            item_errors: HashMap::new(),
            notice: None,
            snippets: None,
            automations: None,
            wf_selected: None,
            wf_draft: None,
            wf_notice: None,
            snip_selected: None,
            snip_name: String::new(),
            snip_keyword: String::new(),
            snip_tags: String::new(),
            snip_text: String::new(),
            snip_notice: None,
            ai_key_input: String::new(),
            ai_key_cache: None,
            ai_key_notice: None,
            ai_key_busy: false,
            #[cfg(target_os = "macos")]
            accessibility: None,
            #[cfg(target_os = "macos")]
            asked_for_accessibility: false,
        }
    }

    /// An API key was saved (`saved`) or removed, or that failed.
    pub fn ai_key_done(&mut self, provider: String, saved: bool, result: &Result<(), String>) {
        self.ai_key_busy = false;
        self.ai_key_notice = Some(match (result, saved) {
            (Ok(()), true) => {
                self.ai_key_input.clear();
                "Key saved".into()
            }
            (Ok(()), false) => "Key removed".into(),
            (Err(e), true) => format!("Couldn't save the key: {e}"),
            (Err(e), false) => format!("Couldn't remove the key: {e}"),
        });
        // After a failure, find out what is stored now.
        self.ai_key_cache = result.is_ok().then_some((provider, saved));
    }

    pub fn draw(&mut self, ui: &mut Ui, rect: Rect, cfg: &mut Config, p: &Palette) -> Changes {
        let mut ch = Changes::default();
        let painter = ui.painter().clone();
        for (grow, a) in [(14.0, 0.10), (8.0, 0.18), (3.0, 0.28)] {
            painter.rect_filled(rect.expand(grow), 18.0 + grow, alpha(p.bg_void, a));
        }
        // Opaque, so busy wallpapers never bleed through the settings text.
        painter.rect_filled(rect, 18.0, alpha(p.surface_panel, 1.0));
        painter.rect_stroke(rect, 18.0, Stroke::new(1.0, p.border_glow), StrokeKind::Inside);

        // Header
        let hy = rect.top() + 30.0;
        let tile = Rect::from_center_size(pos2(rect.left() + 38.0, hy), vec2(28.0, 28.0));
        painter.rect_filled(tile, 8.0, lerp(p.eye_deep, p.accent, 0.55));
        painter.text(tile.center(), Align2::CENTER_CENTER, "👁", FontId::proportional(15.0), p.text_primary);
        painter.text(pos2(tile.right() + 12.0, hy), Align2::LEFT_CENTER, "Settings", FontId::new(19.0, FontFamily::Name(SEMIBOLD.into())), p.text_primary);
        let close = Rect::from_min_max(pos2(rect.right() - 128.0, hy - 13.0), pos2(rect.right() - 16.0, hy + 13.0));
        let close_resp = ui.interact(close, Id::unique("sauron-settings-close"), Sense::click());
        let close_col = if close_resp.hovered() { p.text_primary } else { p.text_muted };
        let x = keycaps_ltr(&painter, p, close.left() + 10.0, hy, &["Esc"]);
        painter.text(pos2(x + 8.0, hy), Align2::LEFT_CENTER, "Close", FontId::proportional(12.5), close_col);
        if close_resp.clicked() {
            ch.close = true;
        }
        painter.line_segment([pos2(rect.left() + 1.0, rect.top() + 60.0), pos2(rect.right() - 1.0, rect.top() + 60.0)], Stroke::new(1.0, p.border_subtle));

        // Tabs
        let nav = Rect::from_min_max(pos2(rect.left() + 14.0, rect.top() + 72.0), pos2(rect.left() + 180.0, rect.bottom() - 14.0));
        for (i, tab) in Tab::ALL.iter().enumerate() {
            let r = Rect::from_min_size(pos2(nav.left(), nav.top() + i as f32 * 40.0), vec2(nav.width(), 34.0));
            let resp = ui.interact(r, Id::unique(("sauron-settings-tab", i)), Sense::click());
            if *tab == self.tab {
                painter.rect_filled(r, 9.0, p.surface_selected);
                painter.rect_filled(Rect::from_center_size(pos2(r.left() + 3.0, r.center().y), vec2(3.0, 18.0)), 2.0, p.accent);
            } else if resp.hovered() {
                painter.rect_filled(r, 9.0, p.surface_hover);
            }
            painter.text(pos2(r.left() + 22.0, r.center().y), Align2::CENTER_CENTER, tab.glyph(), FontId::proportional(14.0), p.text_secondary);
            painter.text(pos2(r.left() + 40.0, r.center().y), Align2::LEFT_CENTER, tab.label(), FontId::proportional(14.0), p.text_primary);
            if resp.clicked() {
                self.tab = *tab;
            }
        }
        painter.text(pos2(nav.left() + 8.0, nav.bottom() - 8.0), Align2::LEFT_BOTTOM, "Changes save automatically", FontId::proportional(11.5), p.text_muted);
        painter.line_segment([pos2(nav.right() + 8.0, nav.top()), pos2(nav.right() + 8.0, nav.bottom())], Stroke::new(1.0, p.border_subtle));

        // Content
        let content = Rect::from_min_max(pos2(nav.right() + 22.0, rect.top() + 68.0), pos2(rect.right() - 16.0, rect.bottom() - 12.0));
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
            ui.set_clip_rect(content.expand(2.0));
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(content.width() - 16.0);
                match self.tab {
                    Tab::Appearance => self.appearance(ui, cfg, p, &mut ch),
                    Tab::Shortcuts => self.shortcuts(ui, cfg, p, &mut ch),
                    Tab::Quicklinks => self.quicklinks(ui, cfg, p, &mut ch),
                    Tab::Snippets => self.snippets(ui, p),
                    Tab::Automations => self.automations(ui, p, &mut ch),
                    Tab::Gaming => self.gaming(ui, cfg, p, &mut ch),
                    Tab::Features => self.features(ui, cfg, p, &mut ch),
                    Tab::Widgets => self.widgets(ui, cfg, p, &mut ch),
                    Tab::General => self.general(ui, cfg, p, &mut ch),
                }
                ui.add_space(12.0);
            });
        });
        ch
    }

    fn appearance(&mut self, ui: &mut Ui, cfg: &mut Config, p: &Palette, ch: &mut Changes) {
        section(ui, p, "Colour schemes");
        let presets = theme::presets();
        let gap = 10.0;
        let card_w = ((ui.available_width() - 2.0 * gap) / 3.0).floor();
        for row in presets.chunks(3) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for preset in row {
                    let (r, resp) = ui.allocate_exact_size(vec2(card_w, 64.0), Sense::click());
                    let selected = cfg.theme == preset.theme;
                    let pal = Palette::from_config(&preset.theme);
                    let painter = ui.painter();
                    let fill = if resp.hovered() { p.surface_hover } else { lerp(p.surface_panel, p.surface_hover, 0.5) };
                    painter.rect_filled(r, 11.0, fill);
                    let border = if selected { Stroke::new(1.5, p.accent) } else { Stroke::new(1.0, p.border_subtle) };
                    painter.rect_stroke(r, 11.0, border, StrokeKind::Inside);
                    mini_eye(painter, pos2(r.left() + 32.0, r.center().y), &pal);
                    let tx = r.left() + 62.0;
                    let name = painter.layout_no_wrap(preset.name.to_owned(), FontId::new(13.0, FontFamily::Name(SEMIBOLD.into())), p.text_primary);
                    painter.galley(pos2(tx, r.top() + 14.0), name, p.text_primary);
                    let blurb = painter.layout(preset.blurb.to_owned(), FontId::proportional(11.0), p.text_muted, r.right() - tx - 8.0);
                    painter.galley(pos2(tx, r.top() + 33.0), blurb, p.text_muted);
                    if resp.clicked() && !selected {
                        cfg.theme = preset.theme.clone();
                        ch.theme = true;
                    }
                }
            });
        }

        section(ui, p, "The Eye");
        ch.other |= ui.checkbox(&mut cfg.eye.animate, "Animate flames, sparks and breathing").changed();
        ch.other |= ui.checkbox(&mut cfg.eye.follow_cursor, "Pupil follows your cursor and selection").changed();
        ch.other |= ui.checkbox(&mut cfg.eye.sparks, "Rising sparks").changed();
        ch.other |= ui.add(Slider::new(&mut cfg.eye.intensity, 0.2..=1.5).text("Glow intensity")).changed();

        section(ui, p, "Custom colours");
        ui.horizontal(|ui| {
            ui.label(RichText::new("Fine-tune any colour; the Eye updates live.").size(12.5).color(p.text_secondary));
            if ui.button("Reset to Midnight Steel").clicked() {
                cfg.theme = theme::ThemeConfig::default();
                ch.theme = true;
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Copy theme").on_hover_text("Copies this colour scheme as TOML to share").clicked() {
                self.notice = Some(match theme::export_theme(&cfg.theme).and_then(|t| arboard::Clipboard::new().and_then(|mut c| c.set_text(t)).map_err(|e| e.to_string())) {
                    Ok(()) => "Theme copied to the clipboard".into(),
                    Err(e) => format!("Couldn't copy the theme: {e}"),
                });
            }
            if ui.button("Paste theme").on_hover_text("Applies a theme copied from Sauron (or a [theme] TOML block)").clicked() {
                let text = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                self.notice = Some(match theme::import_theme(&text) {
                    Ok(t) => {
                        cfg.theme = t;
                        ch.theme = true;
                        "Theme applied".into()
                    }
                    Err(e) => e,
                });
            }
            if let Some(n) = &self.notice {
                ui.label(RichText::new(n).size(12.0).color(p.text_muted));
            }
        });
        let mut entries: HashMap<&'static str, &mut String> = cfg.theme.entries_mut().into_iter().collect();
        for (group, names) in GROUPS {
            ui.add_space(4.0);
            ui.label(RichText::new(*group).size(12.5).color(p.text_secondary));
            egui::Grid::new(("sauron-colours", *group)).num_columns(2).spacing(vec2(24.0, 6.0)).show(ui, |ui| {
                for (i, name) in names.iter().enumerate() {
                    if let Some(value) = entries.get_mut(name) {
                        let mut c = parse_hex(value).unwrap_or(Color32::BLACK);
                        ui.horizontal(|ui| {
                            if color_edit_button_srgba(ui, &mut c, Alpha::OnlyBlend).changed() {
                                **value = to_hex(c);
                                ch.theme = true;
                            }
                            ui.label(RichText::new(pretty(name)).size(12.5).color(p.text_primary));
                        });
                    }
                    if i % 2 == 1 {
                        ui.end_row();
                    }
                }
            });
        }
    }

    fn shortcuts(&mut self, ui: &mut Ui, cfg: &mut Config, p: &Palette, ch: &mut Changes) {
        section(ui, p, "Global shortcuts");
        ui.label(
            RichText::new(per_os!(
                win: "Work anywhere in Windows, even while the Eye is closed. Click a shortcut, then press the new keys (Backspace clears).",
                mac: "Work in every app, even while the Eye is closed. Click a shortcut, then press the new keys (Delete clears).",
            ))
                .size(12.5)
                .color(p.text_secondary),
        );
        ui.add_space(4.0);
        for action in HotkeyAction::ALL {
            let spec = action.spec(&cfg.shortcuts).to_owned();
            let recording = self.recording == Some(action);
            ui.horizontal(|ui| {
                let (label_r, _) = ui.allocate_exact_size(vec2(160.0, 30.0), Sense::hover());
                ui.painter().text(label_r.left_center(), Align2::LEFT_CENTER, action.label(), FontId::proportional(13.5), p.text_primary);

                let (r, resp) = ui.allocate_exact_size(vec2(250.0, 30.0), Sense::click());
                let painter = ui.painter();
                let fill = if recording {
                    lerp(p.surface_hover, p.accent, 0.12)
                } else if resp.hovered() {
                    lerp(p.surface_hover, p.surface_selected, 0.6)
                } else {
                    p.surface_hover
                };
                painter.rect_filled(r, 8.0, fill);
                let stroke = if recording { Stroke::new(1.5, p.accent) } else { Stroke::new(1.0, p.border_subtle) };
                painter.rect_stroke(r, 8.0, stroke, StrokeKind::Inside);
                if recording {
                    painter.text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, "Press keys…  (Esc cancels)", FontId::proportional(12.5), p.accent_soft);
                } else if spec.trim().is_empty() {
                    painter.text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, "Not set", FontId::proportional(12.5), p.text_muted);
                } else {
                    keycaps_ltr(painter, p, r.left() + 8.0, r.center().y, &display_keys(&spec));
                }
                if resp.clicked() {
                    ch.start_recording = Some(action);
                }
                if !spec.is_empty() && !recording && ui.small_button("✕").on_hover_text("Clear").clicked() {
                    action.spec_mut(&mut cfg.shortcuts).clear();
                    ch.shortcuts = true;
                }
            });
            if let Some(err) = self.errors.get(&action) {
                ui.label(RichText::new(format!("⚠ {err}")).size(12.0).color(p.warn));
            }
        }
        if let Some(n) = &self.notice {
            ui.label(RichText::new(n).size(12.0).color(p.warn));
        }
        ui.add_space(4.0);
        if ui.button("Restore default shortcuts").clicked() {
            cfg.shortcuts = Shortcuts::default();
            ch.shortcuts = true;
        }

        section(ui, p, "Command hotkeys");
        if cfg.item_hotkeys.is_empty() {
            ui.label(
                RichText::new(wording::keys("Give any app, command or quicklink its own shortcut: select it in Sauron, press Ctrl+K → Set Hotkey…"))
                    .size(12.5)
                    .color(p.text_secondary),
            );
        }
        let mut remove = None;
        for (id, hk) in &cfg.item_hotkeys {
            ui.horizontal(|ui| {
                let (label_r, _) = ui.allocate_exact_size(vec2(160.0, 28.0), Sense::hover());
                let title = crate::app::title_job(&hk.title, &[], FontId::proportional(13.5), p.text_primary, p.text_primary, "", p.text_muted, 155.0);
                let g = ui.painter().layout_job(title);
                ui.painter().galley(pos2(label_r.left(), label_r.center().y - g.size().y / 2.0), g, p.text_primary);
                let (r, _) = ui.allocate_exact_size(vec2(250.0, 28.0), Sense::hover());
                ui.painter().rect_filled(r, 8.0, p.surface_hover);
                keycaps_ltr(ui.painter(), p, r.left() + 8.0, r.center().y, &display_keys(&hk.keys));
                if ui.small_button("✕").on_hover_text("Remove").clicked() {
                    remove = Some(id.clone());
                }
            });
            if let Some(err) = self.item_errors.get(id) {
                ui.label(RichText::new(format!("⚠ {err}")).size(12.0).color(p.warn));
            }
        }
        if let Some(id) = remove {
            cfg.item_hotkeys.remove(&id);
            ch.shortcuts = true;
        }

        section(ui, p, "Inside Sauron");
        key_table(ui, p, &[
            (&[PRIMARY_KEY, ","], "Settings"),
            (&[PRIMARY_KEY, "K"], "All actions for the selection"),
            (&[ENTER_KEY], "Open the selected result"),
            (&[PRIMARY_KEY, ENTER_KEY], per_os!(win: "Secondary action (e.g. run as admin)", mac: "Secondary action (e.g. show in Finder)")),
            (&["Tab"], "Autocomplete / start a quicklink search"),
            (&["↑", "↓"], per_os!(win: "Move (also Ctrl+N / Ctrl+P)", mac: "Move (also ⌃N / ⌃P)")),
            (&["Esc"], "Close, or go back"),
        ]);
    }

    fn quicklinks(&mut self, ui: &mut Ui, cfg: &mut Config, p: &Palette, ch: &mut Changes) {
        section(ui, p, "Quicklinks");
        ui.label(
            RichText::new("Type the alias, a space and your text: “yt lord of the rings”. {query} in the URL is replaced with your text; links without it just open. Fallbacks appear under every search.")
                .size(12.5)
                .color(p.text_secondary),
        );
        ui.add_space(4.0);
        let mut remove = None;
        let width = ui.available_width();
        for (i, ql) in cfg.quicklinks.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ch.quicklinks |= ui.add(egui::TextEdit::singleline(&mut ql.name).hint_text("Name").desired_width(120.0)).changed();
                let mut alias = ql.alias.clone().unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut alias).hint_text("alias").desired_width(60.0)).changed() {
                    let a = alias.trim().to_lowercase().replace(' ', "");
                    ql.alias = (!a.is_empty()).then_some(a);
                    ch.quicklinks = true;
                }
                let url_w = (width - 120.0 - 60.0 - 130.0).max(120.0);
                ch.quicklinks |= ui.add(egui::TextEdit::singleline(&mut ql.url).hint_text("https://…{query}").desired_width(url_w)).changed();
                let alias = ql.alias.clone().unwrap_or_default();
                let mut fallback = !alias.is_empty() && cfg.fallbacks.contains(&alias);
                let enabled = !alias.is_empty() && ql.url.contains("{query}");
                if ui.add_enabled(enabled, egui::Checkbox::new(&mut fallback, "Fallback")).on_hover_text("Offer “Search … for …” under every search").changed() {
                    cfg.fallbacks.retain(|a| *a != alias);
                    if fallback {
                        cfg.fallbacks.push(alias.clone());
                    }
                    ch.quicklinks = true;
                }
                if ui.small_button("✕").on_hover_text("Delete").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            let removed = cfg.quicklinks.remove(i);
            if let Some(a) = removed.alias {
                cfg.fallbacks.retain(|f| *f != a);
            }
            ch.quicklinks = true;
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("+ Add quicklink").clicked() {
                cfg.quicklinks.push(crate::config::Quicklink { name: "New quicklink".into(), alias: None, url: "https://www.example.com/search?q={query}".into() });
                ch.quicklinks = true;
            }
            if ui.button("Restore defaults").clicked() {
                let def = Config::default();
                cfg.quicklinks = def.quicklinks;
                cfg.fallbacks = def.fallbacks;
                ch.quicklinks = true;
            }
        });
    }

    fn snippets(&mut self, ui: &mut Ui, p: &Palette) {
        use sauron_snippets::store::SnippetDraft;
        let Some(store) = self.snippets.clone() else {
            section(ui, p, "Snippets");
            ui.label(RichText::new("The snippet store couldn't be opened (see the log).").size(12.5).color(p.warn));
            return;
        };
        section(ui, p, "Snippets");
        ui.label(
            RichText::new("Reusable text. Give one a keyword (e.g. ;sig) and it expands wherever you type. Placeholders: {clipboard} {date} {time} {cursor} {argument name=\"x\"} {snippet name=\"…\"} and more.")
                .size(12.5)
                .color(p.text_secondary),
        );
        ui.add_space(4.0);
        let all = store.all();
        ui.horizontal_top(|ui| {
            // Left: list
            ui.vertical(|ui| {
                ui.set_width(200.0);
                if ui.button("+ New snippet").clicked() {
                    self.snip_selected = None;
                    self.snip_name.clear();
                    self.snip_keyword.clear();
                    self.snip_tags.clear();
                    self.snip_text.clear();
                    self.snip_notice = None;
                }
                egui::ScrollArea::vertical().max_height(260.0).id_salt("sauron-snippet-list").show(ui, |ui| {
                    for s in &all {
                        let label = match &s.keyword {
                            Some(k) => format!("{}  ·  {k}", s.name),
                            None => s.name.clone(),
                        };
                        if ui.selectable_label(self.snip_selected == Some(s.id), label).clicked() {
                            self.snip_selected = Some(s.id);
                            self.snip_name = s.name.clone();
                            self.snip_keyword = s.keyword.clone().unwrap_or_default();
                            self.snip_tags = s.tags.join(", ");
                            self.snip_text = s.text.clone();
                            self.snip_notice = None;
                        }
                    }
                    if all.is_empty() {
                        ui.label(RichText::new("No snippets yet").size(12.0).color(p.text_muted));
                    }
                });
            });
            ui.add_space(12.0);
            // Right: editor
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Name").size(13.0).color(p.text_primary));
                    ui.add(egui::TextEdit::singleline(&mut self.snip_name).desired_width(220.0));
                    ui.label(RichText::new("Keyword").size(13.0).color(p.text_primary));
                    ui.add(egui::TextEdit::singleline(&mut self.snip_keyword).hint_text(";sig").desired_width(90.0));
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Tags").size(13.0).color(p.text_primary));
                    ui.add(egui::TextEdit::singleline(&mut self.snip_tags).hint_text("mail, work").desired_width(220.0));
                });
                ui.add(egui::TextEdit::multiline(&mut self.snip_text).desired_rows(6).desired_width(f32::INFINITY).font(FontId::monospace(12.5)).hint_text("Snippet text… {cursor} marks where the caret ends up"));
                ui.horizontal(|ui| {
                    let can_save = !self.snip_name.trim().is_empty() && !self.snip_text.is_empty();
                    if ui.add_enabled(can_save, egui::Button::new(if self.snip_selected.is_some() { "Save" } else { "Create" })).clicked() {
                        let mut draft = SnippetDraft::new(self.snip_name.trim(), self.snip_text.clone())
                            .tags(self.snip_tags.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from));
                        if !self.snip_keyword.trim().is_empty() {
                            draft = draft.keyword(self.snip_keyword.trim());
                        }
                        let result = match self.snip_selected {
                            Some(id) => store.update(id, draft).map(|s| s.id),
                            None => store.create(draft).map(|s| s.id),
                        };
                        self.snip_notice = Some(match result {
                            Ok(id) => {
                                self.snip_selected = Some(id);
                                "Saved".into()
                            }
                            Err(e) => format!("{e}"),
                        });
                    }
                    if let Some(id) = self.snip_selected
                        && ui.button("Delete").clicked()
                    {
                        let _ = store.delete(id);
                        self.snip_selected = None;
                        self.snip_name.clear();
                        self.snip_keyword.clear();
                        self.snip_tags.clear();
                        self.snip_text.clear();
                        self.snip_notice = Some("Deleted".into());
                    }
                    if ui.button("Import from clipboard").on_hover_text("Raycast snippet JSON export").clicked() {
                        let text = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                        self.snip_notice = Some(match store.import_raycast_json(&text) {
                            Ok(r) => format!("Imported {} (skipped {} duplicates, {} invalid)", r.imported, r.skipped_duplicates, r.skipped_invalid),
                            Err(e) => format!("Import failed: {e}"),
                        });
                    }
                    if ui.button("Export to clipboard").clicked() {
                        self.snip_notice = Some(match arboard::Clipboard::new().and_then(|mut c| c.set_text(store.export_json())) {
                            Ok(()) => "Exported as JSON to the clipboard".into(),
                            Err(e) => format!("Clipboard error: {e}"),
                        });
                    }
                });
                if let Some(n) = &self.snip_notice {
                    ui.label(RichText::new(n).size(12.0).color(p.text_muted));
                }
            });
        });
    }

    fn automations(&mut self, ui: &mut Ui, p: &Palette, ch: &mut Changes) {
        use crate::automation::{Step, Trigger, Workflow, model::DAY_NAMES};
        let Some(store) = self.automations.clone() else {
            section(ui, p, "Automations");
            ui.label(RichText::new("Automations aren't available (see the log).").size(12.5).color(p.warn));
            return;
        };
        section(ui, p, "Automations");
        ui.label(
            RichText::new(wording::keys("A trigger and a list of steps, like Shortcuts. Every automation is also a command in the Eye (give it an alias or hotkey with Ctrl+K). Drag the ⋮⋮ handle to reorder steps."))
                .size(12.5)
                .color(p.text_secondary),
        );
        ui.add_space(4.0);
        let all = store.all();
        if self.wf_selected.is_none()
            && let Some(first) = all.first()
        {
            self.wf_selected = Some(first.id.clone());
        }
        // Keep the draft in sync with the selection.
        if let Some(id) = &self.wf_selected
            && self.wf_draft.as_ref().map(|d| &d.id) != Some(id)
        {
            self.wf_draft = all.iter().find(|w| &w.id == id).cloned();
        }
        let before = self.wf_draft.clone();
        let right_w = (ui.available_width() - 210.0 - 28.0).max(300.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(210.0);
                ui.horizontal(|ui| {
                    if ui.button("+ New").clicked() {
                        let w = Workflow::new("New automation");
                        self.wf_selected = Some(w.id.clone());
                        self.wf_draft = Some(w.clone());
                        store.update(w);
                        ch.automations = true;
                    }
                    if let Some(d) = self.wf_draft.clone() {
                        if ui.button("Duplicate").clicked() {
                            let mut c = d.clone();
                            c.id = crate::automation::model::new_id();
                            c.name = format!("{} copy", c.name);
                            c.last_run = None;
                            c.last_result = None;
                            self.wf_selected = Some(c.id.clone());
                            self.wf_draft = Some(c.clone());
                            store.update(c);
                            ch.automations = true;
                        }
                        if ui.button("Delete").clicked() {
                            store.set_all(all.iter().filter(|w| w.id != d.id).cloned().collect());
                            self.wf_selected = None;
                            self.wf_draft = None;
                            ch.automations = true;
                        }
                    }
                });
                egui::ScrollArea::vertical().max_height(300.0).id_salt("sauron-wf-list").show(ui, |ui| {
                    for w in &all {
                        let label = format!("{} {}\n{}", w.icon, w.name, w.trigger.describe());
                        let text = RichText::new(label).size(12.5).color(if w.enabled { p.text_primary } else { p.text_muted });
                        if ui.selectable_label(self.wf_selected.as_deref() == Some(w.id.as_str()), text).clicked() {
                            self.wf_selected = Some(w.id.clone());
                            self.wf_draft = Some(w.clone());
                        }
                    }
                    if all.is_empty() {
                        ui.label(RichText::new("No automations yet").size(12.0).color(p.text_muted));
                    }
                });
            });
            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.set_max_width(right_w);
                ui.spacing_mut().slider_width = 80.0;
                let Some(d) = self.wf_draft.as_mut() else {
                    ui.label(RichText::new("Pick an automation on the left, or create one.").size(12.5).color(p.text_muted));
                    return;
                };
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut d.icon).desired_width(36.0)).on_hover_text("Emoji");
                    ui.add(egui::TextEdit::singleline(&mut d.name).desired_width(200.0).hint_text("Name"));
                    ui.checkbox(&mut d.enabled, "Enabled");
                    ui.checkbox(&mut d.confirm, "Confirm before running").on_hover_text(format!("Press {ENTER_KEY} twice in the Eye"));
                    if ui.button("▶ Run now").clicked() {
                        ch.run_workflow = Some(d.id.clone());
                    }
                });
                if let Some(r) = &d.last_result {
                    ui.label(RichText::new(format!("Last run: {r}")).size(11.5).color(p.text_muted));
                }
                ui.add_space(6.0);
                ui.label(RichText::new("TRIGGER").family(FontFamily::Name(SEMIBOLD.into())).size(11.0).color(p.accent_soft));
                ui.horizontal_wrapped(|ui| {
                    egui::ComboBox::from_id_salt("sauron-wf-trigger").selected_text(d.trigger.label()).show_ui(ui, |ui| {
                        for label in Trigger::ALL {
                            if ui.selectable_label(d.trigger.label() == label, label).clicked() && d.trigger.label() != label {
                                d.trigger = Trigger::from_label(label);
                            }
                        }
                    });
                    match &mut d.trigger {
                        Trigger::AtTime { time, days } => {
                            ui.add(egui::TextEdit::singleline(time).desired_width(54.0)).on_hover_text("HH:MM, 24-hour");
                            for (i, name) in DAY_NAMES.iter().enumerate() {
                                let mut on = days.contains(&(i as u8));
                                if ui.toggle_value(&mut on, *name).changed() {
                                    if on {
                                        days.push(i as u8);
                                    } else {
                                        days.retain(|x| *x != i as u8);
                                    }
                                    days.sort_unstable();
                                }
                            }
                        }
                        Trigger::Every { minutes } => {
                            ui.add(egui::DragValue::new(minutes).range(1..=1440).suffix(" min"));
                        }
                        Trigger::AppStarts { exe } | Trigger::AppQuits { exe } => {
                            ui.add(egui::TextEdit::singleline(exe).desired_width(160.0).hint_text(per_os!(win: "steam.exe", mac: "Steam")));
                        }
                        Trigger::Manual | Trigger::SauronStarts | Trigger::Fullscreen => {}
                    }
                });
                ui.add_space(6.0);
                ui.label(RichText::new("STEPS").family(FontFamily::Name(SEMIBOLD.into())).size(11.0).color(p.accent_soft));
                let list_id = egui::Id::unique(("sauron-wf-steps", d.id.as_str()));
                steps_editor(ui, p, &mut d.steps, list_id, right_w);
                add_step_menu(ui, &mut d.steps, list_id);
                if d.steps.is_empty() {
                    ui.label(RichText::new("No steps yet: add one above.").size(12.0).color(p.text_muted));
                }
            });
        });
        if self.wf_draft != before
            && let Some(d) = &self.wf_draft
        {
            store.update(d.clone());
            ch.automations = true;
        }
        if let Some(n) = &self.wf_notice {
            ui.label(RichText::new(n).size(12.0).color(p.text_muted));
        }
        let _ = Step::Stop; // keep the import used when the palette changes
    }

    fn features(&mut self, ui: &mut Ui, cfg: &mut Config, p: &Palette, ch: &mut Changes) {
        use crate::config::ExpansionMode;
        let note = |ui: &mut Ui, text: &str| {
            ui.label(RichText::new(text).size(12.0).color(p.text_muted));
        };

        section(ui, p, "Clipboard history");
        ch.features |= ui.checkbox(&mut cfg.clipboard.enabled, "Record what you copy (text, images, files, colours)").changed();
        note(ui, per_os!(win: "Stored encrypted on this PC only. Password managers are skipped automatically.", mac: "Stored encrypted on this Mac only. Password managers are skipped automatically."));
        ui.add_enabled_ui(cfg.clipboard.enabled, |ui| {
            // On the way to 90 lies 9, which would delete most of the history.
            ch.when_done(patient_slider(ui, Slider::new(&mut cfg.clipboard.keep_days, 0..=365).text("Keep for days (0 = forever)")));
            ch.when_done(patient_slider(ui, Slider::new(&mut cfg.clipboard.max_entries, 100..=5000).text("Max entries")));
            ch.when_done(lines_editor(ui, p, per_os!(win: "Never record from these apps (one .exe per line)", mac: "Never record from these apps (one name per line)"), &mut cfg.clipboard.excluded_apps));
        });

        section(ui, p, "Snippets");
        ch.features |= ui.checkbox(&mut cfg.snippets.expansion, "Expand snippet keywords as you type, in any app").changed();
        ui.add_enabled_ui(cfg.snippets.expansion, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Expand").size(13.0).color(p.text_primary));
                for (mode, label) in [
                    (ExpansionMode::Immediately, "immediately"),
                    (ExpansionMode::AfterDelimiterKeep, "after a space (kept)"),
                    (ExpansionMode::AfterDelimiterDiscard, "after a space (removed)"),
                ] {
                    if ui.selectable_label(cfg.snippets.mode == mode, label).clicked() && cfg.snippets.mode != mode {
                        cfg.snippets.mode = mode;
                        ch.features = true;
                    }
                }
            });
            ch.features |= ui.checkbox(&mut cfg.snippets.expand_within_words, "Also expand in the middle of a word").changed();
            ch.when_done(lines_editor(ui, p, per_os!(win: "Don't expand in these apps (one .exe per line)", mac: "Don't expand in these apps (one name per line)"), &mut cfg.snippets.disabled_apps));
        });

        section(ui, p, "File search");
        ch.features |= ui.checkbox(&mut cfg.files.enabled, "Index your files for Search Files").changed();
        ui.add_enabled_ui(cfg.files.enabled, |ui| {
            ch.features |= ui.checkbox(&mut cfg.files.in_root_search, "Show matching files in the main search too").changed();
            #[cfg(target_os = "macos")]
            {
                let mut on = cfg.files.protected_folders == Some(true);
                if ui
                    .checkbox(&mut on, "Also search Desktop, Documents, Downloads and iCloud Drive")
                    .on_hover_text("macOS asks you once for each of these folders. Sauron only reads file names there.")
                    .changed()
                {
                    cfg.files.protected_folders = Some(on);
                    ch.features = true;
                }
            }
            ch.features |= ui.checkbox(&mut cfg.files.include_hidden, "Include hidden files").changed();
            ch.features |= ui.checkbox(&mut cfg.files.respect_ignore_files, "Honour .gitignore / .ignore / .sauronignore").changed();
            ch.when_done(lines_editor(ui, p, "Folders to index (one per line; empty = your user folder)", &mut cfg.files.roots));
            ch.when_done(lines_editor(ui, p, "Extra ignore patterns (e.g. *.log, build/**)", &mut cfg.files.extra_ignores));
        });

        section(ui, p, "Script commands");
        ch.features |= ui.checkbox(&mut cfg.scripts.enabled, per_os!(win: "Run .ps1 / .bat / .py / .js scripts as commands", mac: "Run .sh / .py / .js / .rb / .swift / .applescript scripts as commands")).changed();
        note(ui, "Raycast-style metadata comments (@raycast.title, @raycast.mode …) turn any script into a command.");
        ui.add_enabled_ui(cfg.scripts.enabled, |ui| {
            ch.when_done(lines_editor(ui, p, per_os!(win: "Script folders (one per line; empty = Sauron\\scripts in the data folder)", mac: "Script folders (one per line; empty = the scripts folder in the data folder)"), &mut cfg.scripts.dirs));
            if ui.button("Open scripts folder").clicked() {
                let dir = paths::data_dir().join("scripts");
                let _ = std::fs::create_dir_all(&dir);
                crate::platform::shell::open(&dir.to_string_lossy());
            }
        });

        section(ui, p, "Window management");
        ch.features |= ui.add(Slider::new(&mut cfg.windows.gap, 0..=32).text("Gap between windows (px)")).changed();
        ch.features |= ui.checkbox(&mut cfg.windows.cycle_halves, "Pressing Left/Right Half again cycles ½ → ⅔ → ⅓").changed();

        section(ui, p, "AI (bring your own key)");
        ch.features |= ui.checkbox(&mut cfg.ai.enabled, "Enable Quick AI, AI Chat and AI commands").changed();
        note(ui, per_os!(
            win: "Requests go straight from this PC to the provider you choose. Keys are kept in Windows Credential Manager, never in config files.",
            mac: "Requests go straight from this Mac to the provider you choose. Keys are kept in your Keychain, never in config files.",
        ));
        ui.add_enabled_ui(cfg.ai.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Provider").size(13.0).color(p.text_primary));
                for (id, label) in [("anthropic", "Anthropic"), ("openai", "OpenAI"), ("openrouter", "OpenRouter"), ("ollama", "Ollama (local)")] {
                    if ui.selectable_label(cfg.ai.provider == id, label).clicked() && cfg.ai.provider != id {
                        cfg.ai.provider = id.to_owned();
                        ch.features = true;
                    }
                }
            });
            let provider = cfg.ai.provider.clone();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Model").size(13.0).color(p.text_primary));
                let mut model = cfg.ai.models.get(&provider).cloned().unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut model).hint_text("provider default").desired_width(260.0)).changed() {
                    if model.trim().is_empty() {
                        cfg.ai.models.remove(&provider);
                    } else {
                        cfg.ai.models.insert(provider.clone(), model.trim().to_owned());
                    }
                    ch.features = true;
                }
            });
            if provider == "ollama" {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Ollama URL").size(13.0).color(p.text_primary));
                    ch.features |= ui.add(egui::TextEdit::singleline(&mut cfg.ai.ollama_url).desired_width(260.0)).changed();
                });
            } else {
                if self.ai_key_cache.as_ref().map(|(id, _)| id) != Some(&provider) {
                    self.ai_key_cache = Some((provider.clone(), sauron_ai::secrets::has_key(&provider)));
                }
                let has_key = self.ai_key_cache.as_ref().is_some_and(|(_, k)| *k);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("API key").size(13.0).color(p.text_primary));
                    let hint = if has_key { per_os!(win: "saved in Windows Credential Manager; paste a new one to replace it", mac: "saved in your Keychain; paste a new one to replace it") } else { "paste your key" };
                    ui.add(egui::TextEdit::singleline(&mut self.ai_key_input).password(true).hint_text(hint).desired_width(300.0));
                    let key = self.ai_key_input.trim();
                    if ui.add_enabled(!key.is_empty() && !self.ai_key_busy, egui::Button::new("Save")).clicked() {
                        ch.ai_key = Some((provider.clone(), Some(key.to_owned())));
                    }
                    if has_key && ui.add_enabled(!self.ai_key_busy, egui::Button::new("Remove")).clicked() {
                        ch.ai_key = Some((provider.clone(), None));
                    }
                    if ch.ai_key.is_some() {
                        self.ai_key_busy = true;
                        self.ai_key_notice = None;
                    }
                });
                let status = if has_key { "Key: saved ✓" } else { "Key: not set. Get one from the provider's console, paste it above and press Save." };
                note(ui, status);
            }
            ui.horizontal(|ui| {
                if ui.button("Test connection").on_hover_text("Checks the key and model without spending tokens").clicked() {
                    ch.ai_test = true;
                }
                if let Some(n) = &self.ai_key_notice {
                    ui.label(RichText::new(n).size(12.0).color(p.text_muted));
                }
            });
            ch.features |= ui.add(Slider::new(&mut cfg.ai.max_tokens, 256..=8192).text("Max response tokens")).changed();
            ch.features |= ui.checkbox(&mut cfg.ai.copy_quick_answers, "Copy Quick AI answers to the clipboard").changed();
        });
    }

    fn gaming(&mut self, ui: &mut Ui, cfg: &mut Config, p: &Palette, ch: &mut Changes) {
        let g = &mut cfg.gaming;
        section(ui, p, "Close background apps");
        ui.label(
            RichText::new(per_os!(
                win: "The “Close Background Apps” command (and automation step) closes every app that isn't on this list. \
                 Windows itself, drivers, the shell and Sauron are always protected.",
                mac: "The “Close Background Apps” command (and automation step) quits every app that isn't on this list, \
                 the polite way: apps with unsaved work can still ask. macOS itself, Finder, menu bar apps and Sauron are always protected.",
            ))
            .size(12.5)
            .color(p.text_secondary),
        );
        ch.gaming |= lines_editor(ui, p, per_os!(win: "Always keep (one per line: steam.exe, discord.exe, or a path like C:\\Games\\**)", mac: "Always keep (one per line: Steam, Discord, or a path like /Applications/Games/**)"), &mut g.whitelist).changed;
        ch.gaming |= ui.checkbox(&mut g.keep_foreground, "Never close the app in front").changed();
        ch.gaming |= ui.checkbox(&mut g.only_background, "Only close apps without a visible window").changed();

        section(ui, p, "Night mode");
        ui.label(
            RichText::new(per_os!(
                win: "“Night Mode” dims and warms every screen (gamma), no matter what the monitor supports. Windows won't go below 50% this way, and warmth uses some of that range; for darker, add hardware brightness below.",
                mac: "“Night Mode” dims and warms every screen (gamma), no matter what the monitor supports, on top of Night Shift if you use it.",
            ))
                .size(12.5)
                .color(p.text_secondary),
        );
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = 160.0;
            ui.label(RichText::new("Brightness").size(12.5).color(p.text_secondary));
            ch.gaming |= ui.add(egui::Slider::new(&mut g.night_brightness, crate::gaming::MIN_NIGHT_BRIGHTNESS..=100).suffix("%")).changed();
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = 160.0;
            ui.label(RichText::new("Warmth").size(12.5).color(p.text_secondary));
            ch.gaming |= ui.add(egui::Slider::new(&mut g.night_warmth, 0..=100).suffix("%")).changed();
        });
        ch.gaming |= ui.checkbox(&mut g.night_hardware, per_os!(win: "Also lower the hardware brightness (laptop panel, DDC/CI monitors)", mac: "Also lower the brightness of the built-in display")).changed();
        ui.add_enabled_ui(g.night_hardware, |ui| {
            ui.indent("sauron-night-hw", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = 160.0;
                    ui.label(RichText::new("Hardware brightness").size(12.5).color(p.text_secondary));
                    ch.gaming |= ui.add(egui::Slider::new(&mut g.night_hardware_percent, 0..=100).suffix("%")).changed();
                });
            });
        });

        section(ui, p, "Mouse");
        ui.label(
            RichText::new(per_os!(
                win: "“Mouse: Gaming Profile” applies this; “Mouse: Restore” puts your usual settings back. Speed 10 with precision off is raw 1:1 input. Hardware DPI can only be changed in your mouse's own software.",
                mac: "“Mouse: Gaming Profile” applies this; “Mouse: Restore” puts your usual settings back. Hardware DPI can only be changed in your mouse's own software.",
            ))
                .size(12.5)
                .color(p.text_secondary),
        );
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = 160.0;
            ui.label(RichText::new("Pointer speed").size(12.5).color(p.text_secondary));
            ch.gaming |= ui.add(egui::Slider::new(&mut g.mouse_speed, 1..=20)).changed();
        });
        ch.gaming |= ui.checkbox(&mut g.mouse_acceleration, per_os!(win: "Enhance pointer precision (acceleration)", mac: "Pointer acceleration")).changed();

        #[cfg(target_os = "macos")]
        {
            section(ui, p, "Games");
            if ui
                .checkbox(&mut g.games_on_all_disks, "Also list Steam and Epic games on external and network disks")
                .on_hover_text("macOS asks you whether Sauron may look there.")
                .changed()
            {
                ch.features = true;
            }
        }

        section(ui, p, "In the Eye");
        for line in [
            "Night Mode · toggles the tint (Brightness 25–100% sets the hardware level)",
            "Close Background Apps · shows what would close, Enter closes it",
            "Mouse: Gaming Profile / Mouse: Restore",
            "All of them are automation steps too (Settings → Automations).",
        ] {
            ui.label(RichText::new(line).size(12.5).color(p.text_secondary));
        }
    }

    fn widgets(&mut self, ui: &mut Ui, cfg: &mut Config, p: &Palette, ch: &mut Changes) {
        section(ui, p, "Under the Eye");
        ui.label(RichText::new("Shown when Sauron opens, until you start typing.").size(12.5).color(p.text_secondary));
        ch.widgets |= ui.checkbox(&mut cfg.widgets.media, "Now Playing: controls for whatever is playing").changed();
        ch.widgets |= ui.checkbox(&mut cfg.widgets.stats, "System stats: live CPU, memory and GPU graphs").changed();
        ui.add_enabled_ui(cfg.widgets.stats, |ui| {
            ui.indent("sauron-stat-kinds", |ui| {
                ui.horizontal(|ui| {
                    ch.widgets |= ui.checkbox(&mut cfg.widgets.cpu, "CPU").changed();
                    ch.widgets |= ui.checkbox(&mut cfg.widgets.ram, "Memory").changed();
                    ch.widgets |= ui.checkbox(&mut cfg.widgets.gpu, "GPU").changed();
                });
            });
        });

        section(ui, p, "Media keys");
        ui.label(RichText::new("Play/pause, skip and volume have global shortcuts too.").size(12.5).color(p.text_secondary));
        if ui.button("Edit media shortcuts →").clicked() {
            self.tab = Tab::Shortcuts;
        }
    }

    fn general(&mut self, ui: &mut Ui, cfg: &mut Config, p: &Palette, ch: &mut Changes) {
        section(ui, p, "Launcher");
        ch.other |= ui.add(Slider::new(&mut cfg.max_results, 4..=12).text("Visible results")).changed();
        ch.other |= ui.checkbox(&mut cfg.hide_on_blur, "Hide when Sauron loses focus").changed();

        section(ui, p, per_os!(win: "Windows", mac: "macOS"));
        ch.autostart |= ui.checkbox(&mut cfg.launch_at_login, per_os!(win: "Launch Sauron when Windows starts", mac: "Launch Sauron at login")).changed();
        ui.label(
            RichText::new("Starts quietly in the background; the Eye opens only when you summon it.")
                .size(12.0)
                .color(p.text_muted),
        );
        ch.taskbar |= ui.checkbox(&mut cfg.show_in_taskbar, per_os!(win: "Show Sauron in the taskbar", mac: "Show Sauron in the Dock")).changed();
        ui.label(
            RichText::new(per_os!(
                win: "Keeps a taskbar button while Sauron runs: click it (or Alt+Tab to it) to summon the Eye. Off = tray only.",
                mac: "Also puts Sauron in the ⌘Tab switcher; click the Dock icon to summon the Eye. Off = menu bar only.",
            ))
                .size(12.0)
                .color(p.text_muted),
        );
        #[cfg(target_os = "macos")]
        self.permissions(ui, p);

        section(ui, p, "Files");
        ui.label(RichText::new(paths::config_file().display().to_string()).monospace().size(11.5).color(p.text_muted));
        ui.horizontal(|ui| {
            ch.open_config |= ui.button("Open config file").clicked();
            ch.open_folder |= ui.button("Open data folder").clicked();
        });
        ui.label(
            RichText::new(per_os!(
                win: "Drop aura.png, iris.png and pupil.png into assets\\eye\\ in the data folder to replace the Eye artwork.",
                mac: "Drop aura.png, iris.png and pupil.png into assets/eye/ in the data folder to replace the Eye artwork.",
            ))
                .size(12.0)
                .color(p.text_muted),
        );
    }
}

#[cfg(target_os = "macos")]
impl SettingsUi {
    /// The one permission much of Sauron depends on. macOS lets nobody but the user grant it.
    fn permissions(&mut self, ui: &mut Ui, p: &Palette) {
        use sauron_mac::permissions::{self, Pane};
        section(ui, p, "Permissions");
        let allowed = match self.accessibility {
            Some((at, allowed)) if at.elapsed().as_secs() < 1 => allowed,
            _ => {
                let allowed = permissions::accessibility();
                self.accessibility = Some((std::time::Instant::now(), allowed));
                allowed
            }
        };
        let (mark, color, text) = if allowed {
            ("✓", p.ok, "Accessibility is allowed.")
        } else {
            ("✕", p.warn, "Accessibility is not allowed yet.")
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(mark).size(14.0).color(color));
            ui.label(RichText::new(text).size(13.0).color(p.text_primary));
            if !allowed && ui.button("Allow…").clicked() {
                // macOS's own dialog adds Sauron to the list in System Settings and leads there.
                // Should that not show again, go to the list directly.
                if std::mem::replace(&mut self.asked_for_accessibility, true) {
                    let _ = permissions::open_settings(Pane::Accessibility).map_err(|e| log::warn!("{e}"));
                } else {
                    permissions::prompt_accessibility();
                }
            }
        });
        ui.label(
            RichText::new("Needed to paste into other apps, expand snippets, read selected text, move or close windows, and for the play and skip keys.")
                .size(12.0)
                .color(p.text_muted),
        );
    }
}

/// Drag payload for reordering steps within one list.
#[derive(Clone, Copy, Debug)]
struct StepDrag {
    list: egui::Id,
    index: usize,
}

/// Draws an editable, drag-reorderable list of steps (recursing into If branches).
fn steps_editor(ui: &mut Ui, p: &Palette, steps: &mut Vec<crate::automation::Step>, list_id: egui::Id, width: f32) {
    use crate::automation::{Condition, Step, model::DAY_NAMES};
    let mut remove: Option<usize> = None;
    let mut moved: Option<(usize, usize)> = None;
    let n = steps.len();
    let inner_w = (width - 16.0).max(200.0);
    for (i, step) in steps.iter_mut().enumerate() {
        let row_id = list_id.with(i);
        let resp = ui
            .dnd_drag_source(row_id, StepDrag { list: list_id, index: i }, |ui| {
                egui::Frame::new().fill(p.surface_hover).corner_radius(8.0).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
                    ui.set_max_width(inner_w);
                    ui.set_min_width(inner_w);
                    ui.spacing_mut().slider_width = 80.0;
                    let wrap = egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
                    ui.allocate_ui_with_layout(vec2(inner_w, 0.0), wrap, |ui| {
                        ui.set_max_width(inner_w);
                        ui.label(RichText::new("⋮⋮").size(14.0).color(p.text_muted)).on_hover_text("Drag to reorder");
                        ui.label(RichText::new(format!("{}.", i + 1)).size(12.0).color(p.text_muted));
                        if ui.small_button("✕").on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                        if i > 0 && ui.small_button("▲").on_hover_text("Move up").clicked() {
                            moved = Some((i, i - 1));
                        }
                        if i + 1 < n && ui.small_button("▼").on_hover_text("Move down").clicked() {
                            moved = Some((i, i + 1));
                        }
                        step_params(ui, p, step);
                    });
                    if let Step::If { then, otherwise, .. } = step {
                        ui.indent(row_id.with("then"), |ui| {
                            let nested_w = inner_w - 24.0;
                            ui.label(RichText::new("then").size(11.5).color(p.accent_soft));
                            steps_editor(ui, p, then, row_id.with("then-list"), nested_w);
                            add_step_menu(ui, then, row_id.with("then-list"));
                            ui.label(RichText::new("otherwise").size(11.5).color(p.accent_soft));
                            steps_editor(ui, p, otherwise, row_id.with("else-list"), nested_w);
                            add_step_menu(ui, otherwise, row_id.with("else-list"));
                        });
                    }
                });
            })
            .response;
        // Drop onto a row: insert the dragged step at this position (same list only).
        if let Some(drag) = resp.dnd_hover_payload::<StepDrag>()
            && drag.list == list_id
            && drag.index != i
        {
            let y = if drag.index < i { resp.rect.bottom() } else { resp.rect.top() };
            ui.painter().hline(resp.rect.x_range(), y, egui::Stroke::new(2.0, p.accent));
        }
        if let Some(drag) = resp.dnd_release_payload::<StepDrag>()
            && drag.list == list_id
            && drag.index != i
        {
            moved = Some((drag.index, i));
        }
        let _ = DAY_NAMES;
        let _ = Condition::ALL;
    }
    if let Some(i) = remove {
        steps.remove(i);
    } else if let Some((from, to)) = moved
        && from < steps.len()
        && to < steps.len()
    {
        let s = steps.remove(from);
        steps.insert(to, s);
    }
}

/// In a wrapping row: start a new line (consumes what's left of the current one).
fn newline(ui: &mut Ui) {
    let w = ui.available_width();
    if w > 0.0 {
        ui.allocate_exact_size(vec2(w, 0.0), Sense::hover());
    }
}

/// Inline parameter widgets for one step.
fn step_params(ui: &mut Ui, p: &Palette, step: &mut crate::automation::Step) {
    use crate::automation::{Condition, Step, model::DAY_NAMES};
    let label = |ui: &mut Ui, t: &str| ui.label(RichText::new(t).size(13.0).color(p.text_primary));
    match step {
        Step::LaunchApp { app } => {
            label(ui, "Launch");
            ui.add(egui::TextEdit::singleline(app).desired_width(200.0).hint_text("app name as shown in the Eye, or a path"));
        }
        Step::Open { target } => {
            label(ui, "Open");
            ui.add(egui::TextEdit::singleline(target).desired_width(200.0).hint_text(per_os!(win: "https://…, C:\\folder, file", mac: "https://…, ~/folder, file")));
        }
        Step::RunCommand { title } => {
            label(ui, "Run command");
            ui.add(egui::TextEdit::singleline(title).desired_width(200.0).hint_text("exact title, e.g. Lock Screen"));
        }
        Step::Wait { seconds } => {
            label(ui, "Wait");
            ui.add(egui::DragValue::new(seconds).range(0.0..=3600.0).speed(0.5).suffix(" s"));
        }
        Step::TypeText { text } => {
            label(ui, "Type");
            ui.add(egui::TextEdit::singleline(text).desired_width(200.0).hint_text("text with {date} {clipboard} placeholders"));
        }
        Step::Volume { percent } => {
            label(ui, "Volume");
            ui.spacing_mut().slider_width = 70.0;
            newline(ui);
            ui.add(egui::Slider::new(percent, 0..=100).suffix("%"));
        }
        Step::Notify { text } => {
            label(ui, "Show");
            ui.add(egui::TextEdit::singleline(text).desired_width(200.0).hint_text("message"));
        }
        Step::KillBackground { whitelist } => {
            label(ui, "Close background apps, keep");
            list_editor(ui, whitelist, ',', |ui, text| {
                ui.add(egui::TextEdit::singleline(text).desired_width(180.0).hint_text(per_os!(win: "discord.exe, spotify.exe", mac: "Discord, Spotify")))
            });
        }
        Step::NightMode { on, brightness, warmth } => {
            label(ui, "Night mode");
            ui.checkbox(on, "on");
            if *on {
                ui.spacing_mut().slider_width = 70.0;
                newline(ui);
                ui.label(RichText::new("brightness").size(12.5).color(p.text_secondary));
                ui.add(egui::Slider::new(brightness, crate::gaming::MIN_NIGHT_BRIGHTNESS..=100).suffix("%"));
                newline(ui);
                ui.label(RichText::new("warmth").size(12.5).color(p.text_secondary));
                ui.add(egui::Slider::new(warmth, 0..=100).suffix("%"));
            }
        }
        Step::MouseProfile { speed, acceleration } => {
            label(ui, "Mouse");
            ui.spacing_mut().slider_width = 70.0;
            ui.checkbox(acceleration, per_os!(win: "enhance precision", mac: "pointer acceleration"));
            newline(ui);
            ui.label(RichText::new("speed").size(12.5).color(p.text_secondary));
            ui.add(egui::Slider::new(speed, 1..=20));
        }
        Step::If { condition, .. } => {
            label(ui, "If");
            egui::ComboBox::from_id_salt(ui.next_auto_id()).selected_text(condition.label()).show_ui(ui, |ui| {
                for l in Condition::ALL {
                    if ui.selectable_label(condition.label() == l, l).clicked() && condition.label() != l {
                        *condition = Condition::from_label(l);
                    }
                }
            });
            match condition {
                Condition::TimeBetween { from, to } => {
                    ui.add(egui::TextEdit::singleline(from).desired_width(50.0));
                    ui.label("–");
                    ui.add(egui::TextEdit::singleline(to).desired_width(50.0));
                }
                Condition::DayIs { days } => {
                    for (i, name) in DAY_NAMES.iter().enumerate() {
                        let mut on = days.contains(&(i as u8));
                        if ui.toggle_value(&mut on, *name).changed() {
                            if on {
                                days.push(i as u8);
                            } else {
                                days.retain(|x| *x != i as u8);
                            }
                            days.sort_unstable();
                        }
                    }
                }
                Condition::AppRunning { exe } | Condition::AppNotRunning { exe } => {
                    ui.add(egui::TextEdit::singleline(exe).desired_width(140.0).hint_text(per_os!(win: "game.exe", mac: "Game")));
                }
            }
        }
        Step::Stop => {
            label(ui, "Stop here");
        }
    }
}

/// "+ Add step" menu grouped by category.
fn add_step_menu(ui: &mut Ui, steps: &mut Vec<crate::automation::Step>, list_id: egui::Id) {
    use crate::automation::Step;
    ui.push_id(list_id.with("add"), |ui| {
        ui.menu_button("+ Add step", |ui| {
            let palette = Step::palette();
            let mut last_cat = "";
            for (cat, label, template) in palette {
                if cat != last_cat {
                    if !last_cat.is_empty() {
                        ui.separator();
                    }
                    ui.label(RichText::new(cat).size(11.0).strong());
                    last_cat = cat;
                }
                if ui.button(label).clicked() {
                    steps.push(template);
                    ui.close();
                }
            }
        });
    });
}

/// What the user is doing with a control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edit {
    changed: bool,
    /// Still typing or dragging.
    busy: bool,
}

/// A slider for a setting that should only take effect when the user lets go.
fn patient_slider(ui: &mut Ui, slider: Slider) -> Edit {
    // Its number can be typed too, which counts when it is complete.
    let resp = ui.add(slider.update_while_editing(false));
    Edit { changed: resp.changed(), busy: resp.dragged() || resp.has_focus() }
}

/// A "one item per line" editor for string lists.
fn lines_editor(ui: &mut Ui, p: &Palette, label: &str, items: &mut Vec<String>) -> Edit {
    ui.label(RichText::new(label).size(12.5).color(p.text_secondary));
    list_editor(ui, items, '\n', |ui, text| {
        ui.add(egui::TextEdit::multiline(text).desired_rows(2).desired_width(f32::INFINITY).font(FontId::monospace(12.0)))
    })
}

/// Edits a list as text, drawn by `edit`.
fn list_editor(ui: &mut Ui, items: &mut Vec<String>, separator: char, edit: impl FnOnce(&mut Ui, &mut String) -> egui::Response) -> Edit {
    let parse = |text: &str| -> Vec<String> { text.split(separator).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect() };
    let joined = |items: &[String]| items.join(if separator == ',' { ", " } else { "\n" });
    // While the user types, the text is kept as it is. Made from the list again, it would lose
    // each space, comma and line break before the next letter arrives.
    let id = ui.next_auto_id().with("sauron-list-text");
    let typed = ui.data(|d| d.get_temp::<String>(id)).filter(|text| parse(text) == *items);
    let mut text = typed.unwrap_or_else(|| joined(items));
    let resp = edit(ui, &mut text);
    let busy = resp.has_focus();
    if resp.changed() {
        *items = parse(&text);
    }
    ui.data_mut(|d| {
        if busy {
            d.insert_temp(id, text);
        } else {
            d.remove::<String>(id);
        }
    });
    Edit { changed: resp.changed(), busy }
}

fn key_table(ui: &mut Ui, p: &Palette, rows: &[(&[&str], &str)]) {
    for (keys, label) in rows {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(110.0, 24.0), Sense::hover());
            keycaps_ltr(ui.painter(), p, r.left(), r.center().y, keys);
            ui.label(RichText::new(*label).size(12.5).color(p.text_secondary));
        });
    }
}

/// A tiny almond eye in a preset's colours.
fn mini_eye(painter: &egui::Painter, c: egui::Pos2, pal: &Palette) {
    painter.circle_filled(c, 22.0, alpha(pal.eye_flame, 0.55));
    let pts: Vec<egui::Pos2> = (0..40)
        .map(|i| {
            let t = i as f32 / 40.0 * std::f32::consts::TAU;
            c + vec2(t.cos() * 20.0, t.sin() * t.sin().abs() * 10.0)
        })
        .collect();
    painter.add(Shape::convex_polygon(pts.clone(), pal.eye_base, Stroke::NONE));
    painter.circle_filled(c, 7.0, alpha(pal.eye_iris_bright, 0.9));
    painter.circle_filled(c, 3.5, alpha(pal.eye_core_hot, 0.9));
    painter.rect_filled(Rect::from_center_size(c, vec2(2.4, 16.0)), 1.2, pal.eye_pupil);
    painter.add(PathShape::closed_line(pts, Stroke::new(1.0, pal.eye_flame_tip)));
    painter.circle_filled(c + vec2(17.0, 12.0), 4.0, pal.accent);
}

fn pretty(token: &str) -> String {
    let s = token.replace('_', " ");
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers};

    /// A window with one control, driven by made-up input.
    struct Screen(egui::Context);

    impl Screen {
        fn new() -> Self {
            Self(egui::Context::default())
        }

        fn frame<R>(&self, events: Vec<Event>, mut draw: impl FnMut(&mut Ui) -> R) -> R {
            let screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0)));
            let mut out = None;
            let mut drawn = self.0.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| out = Some(draw(ui)));
            drawn.textures_delta.clear(); // nobody will look at it
            out.expect("drawn")
        }

        /// Clicks into the text and types, one key per frame.
        fn type_into(&self, text: &str, mut draw: impl FnMut(&mut Ui) -> (Rect, Edit)) -> Edit {
            let (rect, _) = self.frame(vec![], &mut draw);
            let pos = rect.right_bottom() - vec2(3.0, 3.0);
            let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(pos)], &mut draw);
            self.frame(vec![button(true)], &mut draw);
            self.frame(vec![button(false)], &mut draw);
            let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
            self.frame(vec![key(Key::End)], &mut draw);
            let mut last = Edit { changed: false, busy: false };
            for c in text.chars() {
                let event = if c == '\n' { key(Key::Enter) } else { Event::Text(c.to_string()) };
                last = self.frame(vec![event], &mut draw).1;
            }
            last
        }
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn lists_can_be_typed() {
        for (before, typed, after) in [
            (vec!["Passwords", "Enpass"], "\nMy Bank App", vec!["Passwords", "Enpass", "My Bank App"]),
            (vec![], "Google Chrome\n\nSteam", vec!["Google Chrome", "Steam"]),
            (vec!["~/Documents"], "\n~/Projects\n", vec!["~/Documents", "~/Projects"]),
        ] {
            let mut items = list(&before);
            let edit = Screen::new().type_into(typed, |ui| {
                let edit = lines_editor(ui, &Palette::from_config(&Config::default().theme), "Apps", &mut items);
                (ui.min_rect(), edit)
            });
            assert_eq!(items, after);
            assert!(edit.busy, "not to be applied yet");
        }
    }

    #[test]
    fn comma_lists_can_be_typed() {
        let mut items = list(&["Discord"]);
        Screen::new().type_into(", Google Chrome,Steam", |ui| {
            let edit = list_editor(ui, &mut items, ',', |ui, text| ui.add(egui::TextEdit::singleline(text)));
            (ui.min_rect(), edit)
        });
        assert_eq!(items, ["Discord", "Google Chrome", "Steam"]);
    }

    #[test]
    fn lists_show_changes_from_elsewhere() {
        let screen = Screen::new();
        let mut items = list(&["a"]);
        let mut shown = String::new();
        let mut draw = |ui: &mut Ui, items: &mut Vec<String>| {
            list_editor(ui, items, '\n', |ui, text| {
                shown = text.clone();
                ui.add(egui::TextEdit::multiline(text))
            })
        };
        screen.frame(vec![], |ui| draw(ui, &mut items));
        items.push("b".into());
        screen.frame(vec![], |ui| draw(ui, &mut items));
        assert_eq!(shown, "a\nb");
    }

    #[test]
    fn sliders_wait_until_they_are_let_go() {
        let screen = Screen::new();
        let mut days = 90u32;
        let mut draw = |ui: &mut Ui| {
            let edit = patient_slider(ui, Slider::new(&mut days, 0..=365));
            (edit, days)
        };
        let button = |x: f32, pressed| Event::PointerButton { pos: pos2(x, 10.0), button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        screen.frame(vec![], &mut draw);
        screen.frame(vec![Event::PointerMoved(pos2(40.0, 10.0))], &mut draw);
        screen.frame(vec![button(40.0, true)], &mut draw);
        let (edit, value) = screen.frame(vec![Event::PointerMoved(pos2(12.0, 10.0))], &mut draw);
        assert!(edit.busy && value < 90, "{edit:?} {value}");
        screen.frame(vec![button(12.0, false)], &mut draw);
        let (edit, _) = screen.frame(vec![], &mut draw);
        assert!(!edit.busy);
    }
}
