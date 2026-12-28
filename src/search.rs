//! The item model shared by every provider, and fuzzy ranking.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::frecency::Frecency;
use crate::platform::system::SystemCmd;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    App,
    Command,
    Setting,
    Calculator,
    Quicklink,
    Web,
    Url,
    Path,
    Ai,
    Script,
    Game,
    File,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Ai => "AI",
            Kind::Script => "Script",
            Kind::Game => "Game",
            Kind::File => "File",
            Kind::App => "Application",
            Kind::Command => "Command",
            Kind::Setting => "Settings",
            Kind::Calculator => "Calculator",
            Kind::Quicklink => "Quicklink",
            Kind::Web => "Web Search",
            Kind::Url => "Website",
            Kind::Path => "File",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Steel,
    Ember,
    Danger,
}

#[derive(Clone, Debug)]
pub enum Icon {
    /// Real icon texture, looked up by item id (apps, games, scripts with icon files).
    App(String),
    /// A glyph on a coloured tile.
    Glyph(&'static str, Tone),
    /// An owned glyph (e.g. a script's emoji) on a coloured tile.
    Text(String, Tone),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SauronCmd {
    Settings,
    OpenConfig,
    ReloadConfig,
    OpenDataFolder,
    Quit,
}

/// Root commands that open a pushed view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewKind {
    ClipboardHistory,
    Snippets,
    SwitchWindows,
    SearchFiles,
    AiChat,
    Performance,
    CloseApps,
}

/// Gaming commands that run directly (Close Background Apps opens a view instead).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GamingCmd {
    NightModeToggle,
    MouseGaming,
    MouseRestore,
    /// Hardware brightness percent on every monitor that supports it.
    Brightness(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopCmd {
    Next,
    Previous,
    /// macOS offers no way to add or remove Spaces.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    New,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Close,
}

#[derive(Clone, Debug)]
pub enum Action {
    OpenView(ViewKind),
    /// Arrange the window that was in front (a `sauron_desktop::Layout` id).
    WindowLayout(String),
    Desktop(DesktopCmd),
    /// Run a script command (by its stable id), collecting arguments first if it has any.
    RunScript(String),
    /// Run an AI command on the selection of the window you came from.
    AiCommand(String),
    /// Run an automation by id.
    RunWorkflow(String),
    /// Open Settings on a tab.
    OpenSettingsTab(String),
    /// Night mode, mouse profile, brightness.
    Gaming(GamingCmd),
    /// Open AI Chat and send this question straight away.
    AskAi(String),
    ToggleFavorite(String),
    PromptAlias(String),
    PromptHotkey(String),
    LaunchApp(String),
    RunAsAdmin(String),
    Open(String),
    /// Open a script in an editor, never run it.
    Edit(String),
    Reveal(String),
    Copy(String),
    SetQuery(String),
    System(SystemCmd),
    Sauron(SauronCmd),
    ResetRanking(String),
}

#[derive(Clone, Debug)]
pub struct ActionEntry {
    pub label: String,
    pub action: Action,
    pub destructive: bool,
    /// Housekeeping (favourites, aliases, hotkeys…): listed under Ctrl+K (Cmd+K) but never
    /// promoted to the Ctrl+↵ (Cmd+↵) secondary action.
    pub meta: bool,
}

impl ActionEntry {
    pub fn new(label: impl Into<String>, action: Action) -> Self {
        Self { label: label.into(), action, destructive: false, meta: false }
    }
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
    pub fn meta(mut self) -> Self {
        self.meta = true;
        self
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    /// Stable id used for frecency, e.g. `app:<AUMID>`, `sys:lock`, `ql:g`.
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub kind: Kind,
    pub icon: Icon,
    pub keywords: Vec<String>,
    pub alias: Option<String>,
    /// `[0]` runs on Enter, `[1]` on Ctrl+Enter; all appear in the action panel.
    pub actions: Vec<ActionEntry>,
    /// Requires a second Enter (shut down, empty recycle bin…).
    pub confirm: bool,
    /// Pinned by the user (shown first in the empty-search list).
    pub favorite: bool,
    pub score: f32,
    /// Char indices in `title` that matched the query.
    pub highlights: Vec<u32>,
}

impl Item {
    pub fn new(id: impl Into<String>, title: impl Into<String>, kind: Kind, icon: Icon) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            subtitle: String::new(),
            kind,
            icon,
            keywords: Vec::new(),
            alias: None,
            actions: Vec::new(),
            confirm: false,
            favorite: false,
            score: 0.0,
            highlights: Vec::new(),
        }
    }
    pub fn subtitle(mut self, s: impl Into<String>) -> Self {
        self.subtitle = s.into();
        self
    }
    pub fn keywords(mut self, k: &[&str]) -> Self {
        self.keywords = k.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn action(mut self, a: ActionEntry) -> Self {
        self.actions.push(a);
        self
    }
    pub fn confirm(mut self) -> Self {
        self.confirm = true;
        self
    }
    /// Items whose usage is worth remembering.
    pub fn remembers(&self) -> bool {
        !self.id.starts_with("dyn:")
    }
    /// The Ctrl+↵ action: the first non-housekeeping action after the primary.
    pub fn secondary_action(&self) -> Option<usize> {
        self.actions.iter().enumerate().skip(1).find(|(_, a)| !a.meta).map(|(i, _)| i)
    }
}

pub struct Searcher {
    matcher: Matcher,
    buf: Vec<char>,
    indices: Vec<u32>,
}

impl Searcher {
    pub fn new() -> Self {
        Self { matcher: Matcher::new(Config::DEFAULT), buf: Vec::new(), indices: Vec::new() }
    }

    /// Ranks `catalog` against `query`: alias > fuzzy title/keyword score > frecency.
    pub fn rank(&mut self, query: &str, catalog: &[Item], frecency: &Frecency, limit: usize) -> Vec<Item> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let ql = q.to_lowercase();
        let pattern = Pattern::parse(q, CaseMatching::Ignore, Normalization::Smart);
        let mut out: Vec<Item> = Vec::new();

        for item in catalog {
            let mut best: Option<(f32, Vec<u32>)> = None;

            self.indices.clear();
            if let Some(s) =
                pattern.indices(Utf32Str::new(&item.title, &mut self.buf), &mut self.matcher, &mut self.indices)
            {
                let mut idx = self.indices.clone();
                idx.sort_unstable();
                idx.dedup();
                best = Some((s as f32, idx));
            }
            for kw in &item.keywords {
                if let Some(s) = pattern.score(Utf32Str::new(kw, &mut self.buf), &mut self.matcher) {
                    let s = s as f32 * 0.85;
                    if best.as_ref().is_none_or(|(b, _)| s > *b) {
                        best = Some((s, Vec::new()));
                    }
                }
            }

            let alias_bonus = match &item.alias {
                Some(a) if *a == ql => Some(10_000.0),
                Some(a) if a.starts_with(&ql) => Some(400.0),
                _ => None,
            };
            if best.is_none() && alias_bonus.is_none() {
                continue;
            }
            let (mut score, highlights) = best.unwrap_or((0.0, Vec::new()));
            score += alias_bonus.unwrap_or(0.0);

            let title = item.title.to_lowercase();
            if title.starts_with(&ql) {
                score += 60.0;
            } else if title.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&ql)) {
                score += 25.0;
            }
            score += frecency.bonus(&item.id, &ql);

            let mut hit = item.clone();
            hit.score = score;
            hit.highlights = highlights;
            out.push(hit);
        }

        out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.title.len().cmp(&b.title.len())));
        out.truncate(limit);
        out
    }

    /// Most-used items, for the empty-query "recents" list.
    pub fn recents(catalog: &[Item], frecency: &Frecency, limit: usize) -> Vec<Item> {
        let mut scored: Vec<(f32, &Item)> =
            catalog.iter().map(|i| (frecency.bonus(&i.id, ""), i)).filter(|(s, _)| *s > 0.0).collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.into_iter().take(limit).map(|(_, i)| i.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, title: &str) -> Item {
        Item::new(id, title, Kind::App, Icon::Glyph("•", Tone::Steel))
    }

    #[test]
    fn prefix_beats_scattered_match() {
        let catalog = vec![item("a", "Visual Studio Code"), item("b", "Calculator"), item("c", "Character Map")];
        let mut s = Searcher::new();
        let r = s.rank("calc", &catalog, &Frecency::default(), 10);
        assert_eq!(r[0].id, "b");
    }

    #[test]
    fn alias_exact_wins() {
        let mut yt = item("ql:yt", "YouTube");
        yt.alias = Some("yt".into());
        let catalog = vec![item("a", "Yt Downloader Thing"), yt];
        let mut s = Searcher::new();
        let r = s.rank("yt", &catalog, &Frecency::default(), 10);
        assert_eq!(r[0].id, "ql:yt");
    }

    #[test]
    fn frecency_breaks_ties() {
        let catalog = vec![item("a", "Notepad"), item("b", "Notepad++")];
        let mut f = Frecency::default();
        for _ in 0..5 {
            f.record("b", "note");
        }
        let mut s = Searcher::new();
        let r = s.rank("note", &catalog, &f, 10);
        assert_eq!(r[0].id, "b");
    }
}
