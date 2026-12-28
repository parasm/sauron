//! Small input prompts built on the view framework (the search bar is the text field).

use crate::hotkey::spelled;
use crate::platform::wording::{self, per_os};

use super::{AppCmd, KeyCapture, Outcome, Row, RowIcon, View, ViewAction, ViewCtx};

/// "Set Alias…" for any root item. Aliases: lowercase letters, digits, spaces.
pub struct AliasPrompt {
    item_id: String,
    item_title: String,
    current: Option<String>,
    rows: Vec<Row>,
    candidate: Option<String>,
}

impl AliasPrompt {
    pub fn new(item_id: String, item_title: String, current: Option<String>) -> Self {
        Self { item_id, item_title, current, rows: Vec::new(), candidate: None }
    }
}

/// Normalises an alias; `None` if it contains characters aliases can't have.
pub fn normalize_alias(s: &str) -> Option<String> {
    let a = s.trim().to_lowercase();
    (!a.is_empty() && a.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == ' ')).then_some(a)
}

impl View for AliasPrompt {
    fn title(&self) -> String {
        "Set Alias".into()
    }

    fn placeholder(&self) -> String {
        format!("Type an alias for {}…", self.item_title)
    }

    fn update(&mut self, _ctx: &ViewCtx, query: &str) {
        self.candidate = normalize_alias(query);
        let glyph = |p: &str| RowIcon::Glyph(p.to_owned(), egui::Color32::from_rgb(0x3d, 0x5a, 0x74));
        self.rows = match (&self.candidate, &self.current, query.trim().is_empty()) {
            (Some(a), _, _) => {
                let mut r = Row::new(format!("Save alias “{a}”"));
                r.subtitle = format!("for {}", self.item_title);
                r.icon = glyph("⌨");
                vec![r]
            }
            (None, Some(cur), true) => {
                let mut r = Row::new(format!("Remove alias “{cur}”"));
                r.subtitle = format!("from {}", self.item_title);
                r.icon = glyph("✕");
                vec![r]
            }
            (None, _, true) => Vec::new(),
            (None, _, false) => {
                let mut r = Row::new("Aliases use lowercase letters, digits and spaces");
                r.icon = glyph("⚠");
                vec![r]
            }
        };
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn actions(&self, _index: usize) -> Vec<ViewAction> {
        match (&self.candidate, &self.current) {
            (Some(_), _) => vec![ViewAction::new("Save Alias")],
            (None, Some(_)) => vec![ViewAction::destructive("Remove Alias")],
            _ => Vec::new(),
        }
    }

    fn run(&mut self, _ctx: &ViewCtx, _index: usize, _action: usize) -> Outcome {
        match (&self.candidate, &self.current) {
            (Some(a), _) => Outcome::App(AppCmd::SetAlias { item: self.item_id.clone(), alias: Some(a.clone()) }),
            (None, Some(_)) => Outcome::App(AppCmd::SetAlias { item: self.item_id.clone(), alias: None }),
            _ => Outcome::Stay,
        }
    }

    fn empty_text(&self) -> String {
        "Type the alias, then press Enter. Typing it later jumps straight here.".into()
    }
}

/// "Set Hotkey…" for any root item: press a combination to bind it globally.
pub struct HotkeyPrompt {
    item_id: String,
    item_title: String,
    current: Option<String>,
    rows: Vec<Row>,
    message: Option<String>,
}

impl HotkeyPrompt {
    pub fn new(item_id: String, item_title: String, current: Option<String>) -> Self {
        Self { item_id, item_title, current, rows: Vec::new(), message: None }
    }
}

impl View for HotkeyPrompt {
    fn title(&self) -> String {
        "Set Hotkey".into()
    }

    fn placeholder(&self) -> String {
        format!("Press a shortcut for {}…", self.item_title)
    }

    fn update(&mut self, _ctx: &ViewCtx, _query: &str) {
        let tile = egui::Color32::from_rgb(0x3d, 0x5a, 0x74);
        let mut rows = Vec::new();
        let mut r = Row::new(self.message.clone().unwrap_or_else(|| wording::keys("Press the keys you want, e.g. Ctrl+Alt+K")));
        r.subtitle = "Esc cancels".into();
        r.icon = RowIcon::Glyph("⌨".into(), tile);
        rows.push(r);
        if let Some(cur) = &self.current {
            let mut r = Row::new(format!("Current: {}", spelled(cur)));
            r.subtitle = per_os!(win: "Backspace removes it", mac: "Delete removes it").into();
            r.icon = RowIcon::Glyph("✕".into(), tile);
            rows.push(r);
        }
        self.rows = rows;
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn actions(&self, _index: usize) -> Vec<ViewAction> {
        Vec::new()
    }

    fn run(&mut self, _ctx: &ViewCtx, _index: usize, _action: usize) -> Outcome {
        Outcome::Stay
    }

    fn captures_keys(&self) -> bool {
        true
    }

    fn key_captured(&mut self, key: KeyCapture) -> Outcome {
        let (item, title) = (self.item_id.clone(), self.item_title.clone());
        match key {
            KeyCapture::Spec(s) => Outcome::App(AppCmd::SetItemHotkey { item, title, keys: Some(s) }),
            KeyCapture::Clear if self.current.is_some() => Outcome::App(AppCmd::SetItemHotkey { item, title, keys: None }),
            KeyCapture::Clear => Outcome::Stay,
            KeyCapture::Invalid => {
                self.message = Some(format!("Add {} (F-keys work alone)", wording::MODIFIER_NAMES));
                Outcome::Stay
            }
        }
    }
}

/// One argument a script command asks for.
#[derive(Clone, Debug)]
pub struct ArgSpec {
    pub placeholder: String,
    pub optional: bool,
    pub secret: bool,
    /// Dropdown choices as (label, value); empty = free text.
    pub options: Vec<(String, String)>,
}

/// What an [`ArgsPrompt`] runs once every argument is collected.
#[derive(Clone, Debug)]
pub enum PromptTarget {
    Script(String),
    Snippet { id: u64, paste: bool },
}

/// Collects arguments one at a time through the search bar, then runs the target.
pub struct ArgsPrompt {
    target: PromptTarget,
    script_title: String,
    specs: Vec<ArgSpec>,
    values: Vec<String>,
    rows: Vec<Row>,
    candidate: String,
}

impl ArgsPrompt {
    pub fn new(target: PromptTarget, title: String, specs: Vec<ArgSpec>) -> Self {
        Self { target, script_title: title, specs, values: Vec::new(), rows: Vec::new(), candidate: String::new() }
    }

    fn current(&self) -> Option<&ArgSpec> {
        self.specs.get(self.values.len())
    }

    fn finish(&self) -> Outcome {
        let mut args = self.values.clone();
        match &self.target {
            PromptTarget::Script(id) => {
                while args.last().is_some_and(|a| a.is_empty()) {
                    args.pop();
                }
                Outcome::App(AppCmd::RunScriptWith { id: id.clone(), args })
            }
            PromptTarget::Snippet { id, paste } => Outcome::App(AppCmd::PasteSnippet { id: *id, args, paste: *paste }),
        }
    }
}

impl View for ArgsPrompt {
    fn title(&self) -> String {
        format!("{} · {}/{}", self.script_title, self.values.len() + 1, self.specs.len())
    }

    fn placeholder(&self) -> String {
        match self.current() {
            Some(s) if s.secret => format!("{} (shown while typing; sent masked)", s.placeholder),
            Some(s) => s.placeholder.clone(),
            None => "Running…".into(),
        }
    }

    fn update(&mut self, _ctx: &ViewCtx, query: &str) {
        self.candidate = query.to_owned();
        let tile = egui::Color32::from_rgb(0x3d, 0x5a, 0x74);
        let Some(spec) = self.current().cloned() else {
            self.rows.clear();
            return;
        };
        let q = query.trim().to_lowercase();
        self.rows = if spec.options.is_empty() {
            let shown = if query.trim().is_empty() {
                if spec.optional { "Skip (leave empty)".to_owned() } else { format!("Type {}…", spec.placeholder) }
            } else {
                format!("Use “{}”", query.trim())
            };
            let mut r = Row::new(shown);
            r.subtitle = spec.placeholder.clone();
            r.icon = RowIcon::Glyph("›".into(), tile);
            vec![r]
        } else {
            spec.options
                .iter()
                .filter(|(label, value)| q.is_empty() || label.to_lowercase().contains(&q) || value.to_lowercase().contains(&q))
                .map(|(label, value)| {
                    let mut r = Row::new(label.clone());
                    if label != value {
                        r.subtitle = value.clone();
                    }
                    r.icon = RowIcon::Glyph("•".into(), tile);
                    r
                })
                .collect()
        };
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn actions(&self, _index: usize) -> Vec<ViewAction> {
        let last = self.values.len() + 1 >= self.specs.len();
        vec![ViewAction::new(if last { "Run" } else { "Next" })]
    }

    fn run(&mut self, _ctx: &ViewCtx, index: usize, _action: usize) -> Outcome {
        let Some(spec) = self.current().cloned() else { return self.finish() };
        let value = if spec.options.is_empty() {
            let v = self.candidate.trim().to_owned();
            if v.is_empty() && !spec.optional {
                return Outcome::Toast(format!("{} is required", spec.placeholder));
            }
            v
        } else {
            let q = self.candidate.trim().to_lowercase();
            let chosen = spec.options.iter().filter(|(l, v)| q.is_empty() || l.to_lowercase().contains(&q) || v.to_lowercase().contains(&q)).nth(index);
            match chosen {
                Some((_, v)) => v.clone(),
                None => return Outcome::Stay,
            }
        };
        self.values.push(value);
        if self.values.len() >= self.specs.len() {
            self.finish()
        } else {
            Outcome::SetQuery(String::new())
        }
    }

    fn empty_text(&self) -> String {
        "No option matches".into()
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_alias;

    #[test]
    fn aliases() {
        assert_eq!(normalize_alias(" VSC ").as_deref(), Some("vsc"));
        assert_eq!(normalize_alias("my app 2").as_deref(), Some("my app 2"));
        assert!(normalize_alias("c++").is_none());
        assert!(normalize_alias("  ").is_none());
    }
}
