//! `config.toml` in the data folder. Edited by hand or through the Settings panel (Ctrl+, / Cmd+,).

use serde::{Deserialize, Serialize};

use crate::platform::paths;
use crate::platform::wording::per_os;
use crate::theme::ThemeConfig;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub max_results: usize,
    pub hide_on_blur: bool,
    /// Mirrors the login item (Windows: the "Run" registry entry), which wins at startup.
    pub launch_at_login: bool,
    /// Keep a taskbar button while Sauron runs (the Eye minimises instead of hiding).
    /// On macOS: show Sauron in the Dock and Cmd+Tab, not just in the menu bar.
    pub show_in_taskbar: bool,
    pub fallbacks: Vec<String>,
    /// Custom aliases: item id (e.g. `app:…`, `sys:lock`) → alias typed in the bar.
    pub aliases: std::collections::BTreeMap<String, String>,
    /// Item ids pinned to the top of the empty-search list.
    pub favorites: Vec<String>,
    /// Global hotkeys that run a specific item: item id → (title, keys).
    pub item_hotkeys: std::collections::BTreeMap<String, ItemHotkey>,
    pub shortcuts: Shortcuts,
    pub widgets: Widgets,
    pub eye: EyeConfig,
    pub theme: ThemeConfig,
    pub quicklinks: Vec<Quicklink>,
    pub clipboard: ClipboardConfig,
    pub snippets: SnippetsConfig,
    pub files: FilesConfig,
    pub scripts: ScriptsConfig,
    pub windows: WindowsConfig,
    pub ai: AiConfig,
    pub gaming: GamingConfig,
}

/// Settings for the gaming commands and automation steps (Settings → Gaming).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GamingConfig {
    /// Executable names or path globs that "Close Background Apps" always keeps.
    pub whitelist: Vec<String>,
    /// Never close the app that is in front.
    pub keep_foreground: bool,
    /// Only close apps without a visible window? No: close every non-protected app that isn't whitelisted.
    pub only_background: bool,
    /// Night mode dimming, percent of normal (50–100; Windows rejects gamma ramps below 50 %).
    pub night_brightness: u8,
    /// Night mode warmth, 0 = neutral, 100 = candlelight.
    pub night_warmth: u8,
    /// Night mode also lowers hardware brightness (laptop panel via WMI, monitors via DDC/CI).
    pub night_hardware: bool,
    /// Hardware brightness percent used while night mode is on.
    pub night_hardware_percent: u8,
    /// "Mouse: Gaming Profile" pointer speed, 1–20 (10 = 1:1).
    pub mouse_speed: u8,
    /// "Mouse: Gaming Profile" keeps Windows' "Enhance pointer precision".
    pub mouse_acceleration: bool,
    /// Whether to list games on external and network disks too, for which macOS asks the user.
    #[cfg(target_os = "macos")]
    pub games_on_all_disks: bool,
}

impl Default for GamingConfig {
    fn default() -> Self {
        Self {
            whitelist: per_os!(win: ["discord.exe", "steam.exe", "spotify.exe"], mac: ["Discord", "Steam", "Spotify"]).map(String::from).to_vec(),
            keep_foreground: true,
            only_background: false,
            night_brightness: 80,
            night_warmth: 50,
            night_hardware: false,
            night_hardware_percent: 40,
            mouse_speed: 10,
            mouse_acceleration: false,
            #[cfg(target_os = "macos")]
            games_on_all_disks: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipboardConfig {
    pub enabled: bool,
    /// Entries older than this are pruned (pinned ones never are). 0 = keep forever.
    pub keep_days: u32,
    pub max_entries: usize,
    /// Executable names whose copies are never recorded.
    pub excluded_apps: Vec<String>,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            keep_days: 90,
            max_entries: 1000,
            excluded_apps: sauron_clipboard::DEFAULT_EXCLUDED_APPS.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpansionMode {
    Immediately,
    AfterDelimiterKeep,
    AfterDelimiterDiscard,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SnippetsConfig {
    /// Expand snippet keywords as you type in any app.
    pub expansion: bool,
    pub mode: ExpansionMode,
    pub expand_within_words: bool,
    /// Executable names where expansion is off.
    pub disabled_apps: Vec<String>,
}

impl Default for SnippetsConfig {
    fn default() -> Self {
        Self {
            expansion: true,
            mode: ExpansionMode::Immediately,
            expand_within_words: false,
            disabled_apps: per_os!(
                win: ["1Password.exe", "KeePass.exe", "KeePassXC.exe", "Bitwarden.exe"],
                mac: ["1Password", "KeePassXC", "Bitwarden", "Passwords", "Keychain Access"],
            )
            .map(String::from)
            .to_vec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesConfig {
    pub enabled: bool,
    /// Folders to index; empty = your user folder.
    pub roots: Vec<String>,
    /// Extra ignore globs, e.g. `*.log`, `build/**`.
    pub extra_ignores: Vec<String>,
    pub include_hidden: bool,
    /// Honour .gitignore / .ignore / .sauronignore files.
    pub respect_ignore_files: bool,
    /// Also show matching files in the root search (not just in Search Files).
    pub in_root_search: bool,
    /// Whether to look into Desktop, Documents, Downloads and iCloud Drive too, for which macOS
    /// asks the user. Unset until they have decided.
    #[cfg(target_os = "macos")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_folders: Option<bool>,
}

impl Default for FilesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            roots: Vec::new(),
            extra_ignores: Vec::new(),
            include_hidden: false,
            respect_ignore_files: true,
            in_root_search: true,
            #[cfg(target_os = "macos")]
            protected_folders: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptsConfig {
    pub enabled: bool,
    /// Folders scanned for script commands; empty = `scripts` in the data folder.
    pub dirs: Vec<String>,
}

impl Default for ScriptsConfig {
    fn default() -> Self {
        Self { enabled: true, dirs: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowsConfig {
    /// Gap between windows and screen edges for layouts, in logical pixels.
    pub gap: i32,
    /// Pressing Left/Right Half again cycles ½ → ⅔ → ⅓.
    pub cycle_halves: bool,
}

impl Default for WindowsConfig {
    fn default() -> Self {
        Self { gap: 0, cycle_halves: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    pub enabled: bool,
    /// Provider id: anthropic, openai, openrouter, ollama.
    pub provider: String,
    /// Model per provider id; missing = the provider's default.
    pub models: std::collections::BTreeMap<String, String>,
    pub ollama_url: String,
    pub max_tokens: u32,
    /// Put the result of Quick AI straight on the clipboard.
    pub copy_quick_answers: bool,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: "anthropic".into(),
            models: Default::default(),
            ollama_url: "http://localhost:11434".into(),
            max_tokens: 1024,
            copy_quick_answers: false,
        }
    }
}

/// Global hotkeys. An empty string disables one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcuts {
    pub summon: String,
    pub settings: String,
    pub play_pause: String,
    pub next_track: String,
    pub prev_track: String,
    pub volume_up: String,
    pub volume_down: String,
    pub mute: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemHotkey {
    /// Shown in Settings (ids like `app:…` aren't friendly).
    pub title: String,
    pub keys: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Widgets {
    /// Now Playing card under the Eye.
    pub media: bool,
    /// CPU / memory / GPU card under the Eye.
    pub stats: bool,
    pub cpu: bool,
    pub ram: bool,
    pub gpu: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct EyeConfig {
    pub animate: bool,
    pub follow_cursor: bool,
    pub sparks: bool,
    pub intensity: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Quicklink {
    pub name: String,
    #[serde(default)]
    pub alias: Option<String>,
    pub url: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_results: 7,
            hide_on_blur: true,
            launch_at_login: false,
            // Launchers live in the menu bar on macOS; a Dock icon is opt-in.
            show_in_taskbar: per_os!(win: true, mac: false),
            fallbacks: vec!["g".into(), "yt".into(), "wiki".into()],
            aliases: Default::default(),
            favorites: Vec::new(),
            item_hotkeys: Default::default(),
            shortcuts: Shortcuts::default(),
            widgets: Widgets::default(),
            eye: EyeConfig::default(),
            theme: ThemeConfig::default(),
            quicklinks: default_quicklinks(),
            clipboard: ClipboardConfig::default(),
            snippets: SnippetsConfig::default(),
            files: FilesConfig::default(),
            scripts: ScriptsConfig::default(),
            windows: WindowsConfig::default(),
            ai: AiConfig::default(),
            gaming: GamingConfig::default(),
        }
    }
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            summon: "Alt+Space".into(),
            settings: "Ctrl+Alt+Comma".into(),
            // On macOS Ctrl+Alt+Space switches between keyboard layouts.
            play_pause: per_os!(win: "Ctrl+Alt+Space", mac: "Ctrl+Alt+P").into(),
            next_track: "Ctrl+Alt+Right".into(),
            prev_track: "Ctrl+Alt+Left".into(),
            volume_up: "Ctrl+Alt+Up".into(),
            volume_down: "Ctrl+Alt+Down".into(),
            mute: "Ctrl+Alt+M".into(),
        }
    }
}

impl Default for Widgets {
    fn default() -> Self {
        Self { media: true, stats: false, cpu: true, ram: true, gpu: true }
    }
}

impl Default for EyeConfig {
    fn default() -> Self {
        Self { animate: true, follow_cursor: true, sparks: true, intensity: 1.0 }
    }
}

fn default_quicklinks() -> Vec<Quicklink> {
    let q = |name: &str, alias: &str, url: &str| Quicklink { name: name.into(), alias: Some(alias.into()), url: url.into() };
    vec![
        q("Google", "g", "https://www.google.com/search?q={query}"),
        q("DuckDuckGo", "ddg", "https://duckduckgo.com/?q={query}"),
        q("YouTube", "yt", "https://www.youtube.com/results?search_query={query}"),
        q("Wikipedia", "wiki", "https://en.wikipedia.org/w/index.php?search={query}"),
        q("GitHub", "gh", "https://github.com/search?q={query}"),
        q("Stack Overflow", "so", "https://stackoverflow.com/search?q={query}"),
        q("crates.io", "crates", "https://crates.io/search?q={query}"),
        q("docs.rs", "docs", "https://docs.rs/releases/search?query={query}"),
        q("Google Maps", "maps", "https://www.google.com/maps/search/{query}"),
        q("Google Translate", "tr", "https://translate.google.com/?sl=auto&tl=en&text={query}"),
    ]
}

const HEADER: &str = per_os!(win: HEADER_WINDOWS, mac: HEADER_MACOS);

#[cfg(windows)]
const HEADER_WINDOWS: &str = "\
# ─────────────────────────────────────────────────────────────
#  Sauron configuration
#  Easiest: press Ctrl+, while the Eye is open to use Settings.
#  Hand edits: save, then tray icon → Reload config.
#  Colours are \"#rrggbb\" or \"#rrggbbaa\". Shortcuts look like
#  \"Alt+Space\", \"Ctrl+Shift+K\", \"F13\"; \"\" disables one.
# ─────────────────────────────────────────────────────────────

";

#[cfg(target_os = "macos")]
const HEADER_MACOS: &str = "\
# ─────────────────────────────────────────────────────────────
#  Sauron configuration
#  Easiest: press Cmd+, while the Eye is open to use Settings.
#  Hand edits: save, then menu bar icon → Reload config.
#  Colours are \"#rrggbb\" or \"#rrggbbaa\". Shortcuts look like
#  \"Alt+Space\", \"Shift+Cmd+K\", \"F13\" (Alt is the Option key);
#  \"\" disables one. Letters and signs mean the key in that place
#  on a US keyboard.
# ─────────────────────────────────────────────────────────────

";

/// Loads the config, creating it on first run.
pub fn load() -> Result<Config, String> {
    let path = paths::config_file();
    if !path.exists() {
        let cfg = Config::default();
        if let Err(e) = save(&cfg) {
            log::warn!("could not write default config: {e}");
        }
        return Ok(cfg);
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    toml::from_str::<Config>(&text).map_err(|e| format!("config.toml: {}", e.message()))
}

pub fn save(cfg: &Config) -> Result<(), String> {
    let body = toml::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    let path = paths::config_file();
    std::fs::write(&path, format!("{HEADER}{body}")).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

/// Ensures the file exists (used before opening it in an editor).
pub fn ensure_file() {
    if !paths::config_file().exists() {
        let _ = save(&Config::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_toml() {
        let cfg = Config::default();
        let text = format!("{HEADER}{}", toml::to_string_pretty(&cfg).unwrap());
        let back: Config = toml::from_str(&text).expect("saved config parses");
        assert_eq!(back.shortcuts, cfg.shortcuts);
        assert_eq!(back.quicklinks.len(), cfg.quicklinks.len());
        assert_eq!(back.theme.eye_base, "#2c3e50");
    }

    #[test]
    fn old_and_partial_files_still_load() {
        // The first MVP build wrote a top-level `hotkey`; unknown keys are ignored.
        let cfg: Config = toml::from_str("hotkey = \"Alt+Space\"\nmax_results = 5\n[widgets]\nstats = true\n").unwrap();
        assert_eq!(cfg.max_results, 5);
        assert!(cfg.widgets.stats && cfg.widgets.media);
        assert_eq!(cfg.shortcuts.summon, "Alt+Space");
    }
}
