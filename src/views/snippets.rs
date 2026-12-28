//! Search Snippets: paste or copy a snippet (rendering its placeholders), with
//! argument prompts when the snippet asks for input. Editing lives in Settings.

use sauron_snippets::placeholders::Template;
use sauron_snippets::store::{Snippet, SnippetStore};

use super::prompts::{ArgSpec, ArgsPrompt, PromptTarget};
use super::{AppCmd, Detail, DetailBody, Outcome, Row, RowIcon, View, ViewAction, ViewCtx, tile};
use crate::theme::Palette;

pub struct SnippetsView {
    store: SnippetStore,
    hits: Vec<Snippet>,
    rows: Vec<Row>,
    seen: Option<(u64, String)>,
    palette: Palette,
}

impl SnippetsView {
    pub fn new(store: SnippetStore, palette: Palette) -> Self {
        Self { store, hits: Vec::new(), rows: Vec::new(), seen: None, palette }
    }

    fn rebuild(&mut self, query: &str) {
        self.hits = self.store.search(query.trim(), 100).into_iter().map(|h| h.snippet).collect();
        let p = self.palette;
        self.rows = self
            .hits
            .iter()
            .map(|s| {
                let mut r = Row::new(s.name.clone());
                r.subtitle = one_line(&s.text, 80);
                r.accessory = s.keyword.clone().unwrap_or_default();
                r.icon = RowIcon::Glyph("✂".into(), tile(&p));
                r
            })
            .collect();
    }

    /// Argument prompts for a snippet, if its template declares any.
    fn arg_specs(snippet: &Snippet) -> Vec<ArgSpec> {
        Template::parse(&snippet.text)
            .arguments()
            .into_iter()
            .map(|a| ArgSpec {
                placeholder: if a.default.is_some() { format!("{} (default: {})", a.name, a.default.clone().unwrap_or_default()) } else { a.name.clone() },
                optional: a.default.is_some(),
                secret: false,
                options: a.options.iter().map(|o| (o.clone(), o.clone())).collect(),
            })
            .collect()
    }

    fn use_snippet(&self, index: usize, paste: bool) -> Outcome {
        let Some(s) = self.hits.get(index) else { return Outcome::Stay };
        let specs = Self::arg_specs(s);
        if specs.is_empty() {
            Outcome::App(AppCmd::PasteSnippet { id: s.id, args: Vec::new(), paste })
        } else {
            Outcome::Push(Box::new(ArgsPrompt::new(PromptTarget::Snippet { id: s.id, paste }, s.name.clone(), specs)))
        }
    }
}

fn one_line(s: &str, max: usize) -> String {
    let joined: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > max { format!("{}…", joined.chars().take(max).collect::<String>()) } else { joined }
}

impl View for SnippetsView {
    fn title(&self) -> String {
        "Snippets".into()
    }

    fn placeholder(&self) -> String {
        "Search snippets by name, keyword or text…".into()
    }

    fn update(&mut self, _ctx: &ViewCtx, query: &str) {
        let key = (self.store.generation(), query.to_owned());
        if self.seen.as_ref() != Some(&key) {
            self.seen = Some(key);
            self.rebuild(query);
        }
    }

    fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn has_detail(&self) -> bool {
        true
    }

    fn detail(&mut self, _ctx: &ViewCtx, index: usize) -> Option<Detail> {
        let s = self.hits.get(index)?;
        let mut metadata = Vec::new();
        if let Some(k) = &s.keyword {
            metadata.push(("Keyword".into(), k.clone()));
        }
        if !s.tags.is_empty() {
            metadata.push(("Tags".into(), s.tags.join(", ")));
        }
        metadata.push(("Used".into(), format!("{} time{}", s.use_count, if s.use_count == 1 { "" } else { "s" })));
        let args = Self::arg_specs(s);
        if !args.is_empty() {
            metadata.push(("Asks for".into(), args.iter().map(|a| a.placeholder.clone()).collect::<Vec<_>>().join(", ")));
        }
        Some(Detail { body: DetailBody::Mono(s.text.clone()), metadata })
    }

    fn actions(&self, index: usize) -> Vec<ViewAction> {
        let mut v = Vec::new();
        if self.hits.get(index).is_some() {
            v.push(ViewAction::new("Paste"));
            v.push(ViewAction::new("Copy"));
            v.push(ViewAction::new("Edit in Settings"));
            v.push(ViewAction::destructive("Delete Snippet"));
        }
        v.push(ViewAction::new("New Snippet…"));
        v
    }

    fn run(&mut self, _ctx: &ViewCtx, index: usize, action: usize) -> Outcome {
        let has = self.hits.get(index).is_some();
        match (action, has) {
            (0, true) => self.use_snippet(index, true),
            (1, true) => self.use_snippet(index, false),
            (2, true) => Outcome::App(AppCmd::OpenSettings(Some("snippets".into()))),
            (3, true) => {
                if let Some(s) = self.hits.get(index) {
                    let _ = self.store.delete(s.id);
                }
                Outcome::Toast("Snippet deleted".into())
            }
            _ => Outcome::App(AppCmd::OpenSettings(Some("snippets".into()))),
        }
    }

    fn empty_text(&self) -> String {
        if self.store.is_empty() {
            crate::platform::wording::keys("No snippets yet. Ctrl+K → New Snippet… (or type a keyword like ;sig in any app once you have some).")
        } else {
            "No snippets match".into()
        }
    }
}
