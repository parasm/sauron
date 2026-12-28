//! Global hotkeys: summon, settings, media control, and per-item hotkeys
//! (any app/command/quicklink), all user-configurable.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::app::Signal;
use crate::config::{ItemHotkey, Shortcuts};
use crate::platform::wording::per_os;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    Summon,
    Settings,
    PlayPause,
    NextTrack,
    PrevTrack,
    VolumeUp,
    VolumeDown,
    Mute,
}

impl HotkeyAction {
    pub const ALL: [HotkeyAction; 8] = [
        Self::Summon,
        Self::Settings,
        Self::PlayPause,
        Self::NextTrack,
        Self::PrevTrack,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::Mute,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Summon => "Summon Sauron",
            Self::Settings => "Open Settings",
            Self::PlayPause => "Play / Pause",
            Self::NextTrack => "Next Track",
            Self::PrevTrack => "Previous Track",
            Self::VolumeUp => "Volume Up",
            Self::VolumeDown => "Volume Down",
            Self::Mute => "Mute / Unmute",
        }
    }

    pub fn spec(self, s: &Shortcuts) -> &str {
        match self {
            Self::Summon => &s.summon,
            Self::Settings => &s.settings,
            Self::PlayPause => &s.play_pause,
            Self::NextTrack => &s.next_track,
            Self::PrevTrack => &s.prev_track,
            Self::VolumeUp => &s.volume_up,
            Self::VolumeDown => &s.volume_down,
            Self::Mute => &s.mute,
        }
    }

    pub fn spec_mut(self, s: &mut Shortcuts) -> &mut String {
        match self {
            Self::Summon => &mut s.summon,
            Self::Settings => &mut s.settings,
            Self::PlayPause => &mut s.play_pause,
            Self::NextTrack => &mut s.next_track,
            Self::PrevTrack => &mut s.prev_track,
            Self::VolumeUp => &mut s.volume_up,
            Self::VolumeDown => &mut s.volume_down,
            Self::Mute => &mut s.mute,
        }
    }
}

#[derive(Clone, Debug)]
enum Target {
    Action(HotkeyAction),
    Item(String),
}

/// Registration problems, keyed by what failed.
#[derive(Default)]
pub struct HotkeyErrors {
    pub actions: HashMap<HotkeyAction, String>,
    pub items: HashMap<String, String>,
}

pub struct Hotkeys {
    manager: Option<GlobalHotKeyManager>,
    registered: Vec<HotKey>,
    ids: Arc<Mutex<HashMap<u32, Target>>>,
}

impl Hotkeys {
    /// Must be created on the UI thread (its message window lives there).
    pub fn new(tx: Sender<Signal>, ctx: egui::Context) -> Self {
        let manager = GlobalHotKeyManager::new().map_err(|e| log::error!("hotkey manager: {e}")).ok();
        let ids: Arc<Mutex<HashMap<u32, Target>>> = Arc::default();
        let lookup = ids.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if e.state() != HotKeyState::Pressed {
                return;
            }
            let target = lookup.lock().ok().and_then(|m| m.get(&e.id()).cloned());
            let signal = match target {
                Some(Target::Action(a)) => Signal::Hotkey(a),
                Some(Target::Item(id)) => Signal::RunItem(id),
                None => return,
            };
            if matches!(signal, Signal::Hotkey(HotkeyAction::Summon | HotkeyAction::Settings) | Signal::RunItem(_)) {
                crate::platform::window::wake();
            }
            let _ = tx.send(signal);
            ctx.request_repaint();
        }));
        Self { manager, registered: Vec::new(), ids }
    }

    /// Releases every hotkey (e.g. while a recorder listens for keys).
    pub fn suspend(&mut self) {
        if let Some(m) = &self.manager {
            for hk in self.registered.drain(..) {
                let _ = m.unregister(hk);
            }
        }
        if let Ok(mut ids) = self.ids.lock() {
            ids.clear();
        }
    }

    /// (Re)registers all shortcuts; built-in actions win conflicts with item hotkeys.
    pub fn apply(&mut self, shortcuts: &Shortcuts, items: &BTreeMap<String, ItemHotkey>) -> HotkeyErrors {
        self.suspend();
        let mut errors = HotkeyErrors::default();
        let Some(manager) = &self.manager else {
            errors.actions.insert(HotkeyAction::Summon, "Global hotkeys are unavailable".to_owned());
            return errors;
        };
        let mut seen: HashMap<u32, Target> = HashMap::new();
        let mut owner_label: HashMap<u32, String> = HashMap::new();
        let wanted = HotkeyAction::ALL
            .iter()
            .map(|a| (Target::Action(*a), a.spec(shortcuts).to_owned(), a.label().to_owned()))
            .chain(items.iter().map(|(id, h)| (Target::Item(id.clone()), h.keys.clone(), h.title.clone())));
        for (target, spec, label) in wanted {
            let spec = spec.trim();
            if spec.is_empty() {
                continue;
            }
            let result: Result<HotKey, String> = spec.parse::<HotKey>().map_err(|e| format!("Not a valid shortcut ({e})")).and_then(|hk| {
                if let Some(other) = owner_label.get(&hk.id()) {
                    return Err(format!("Already used by {other}"));
                }
                manager.register(hk).map(|_| hk).map_err(|e| {
                    log::warn!("register {spec}: {e}");
                    "Taken by another app (or by another Sauron)".to_owned()
                })
            });
            match (result, target) {
                (Ok(hk), target) => {
                    owner_label.insert(hk.id(), label);
                    seen.insert(hk.id(), target);
                    self.registered.push(hk);
                }
                (Err(e), Target::Action(a)) => {
                    errors.actions.insert(a, e);
                }
                (Err(e), Target::Item(id)) => {
                    errors.items.insert(id, e);
                }
            }
        }
        if let Ok(mut ids) = self.ids.lock() {
            *ids = seen;
        }
        log::info!("registered {} hotkeys, {} failed", self.registered.len(), errors.actions.len() + errors.items.len());
        errors
    }
}

/// Converts a key press captured by egui into the `global-hotkey` spec format.
/// Returns `None` for keys that can't be used globally.
pub fn spec_from_egui(key: egui::Key, mods: egui::Modifiers) -> Option<String> {
    use egui::Key as K;
    let name: String = match key {
        K::ArrowUp => "Up".into(),
        K::ArrowDown => "Down".into(),
        K::ArrowLeft => "Left".into(),
        K::ArrowRight => "Right".into(),
        K::Equals | K::Plus => "Equal".into(),
        K::Backtick => "Backquote".into(),
        K::OpenBracket => "BracketLeft".into(),
        K::CloseBracket => "BracketRight".into(),
        K::Space | K::Comma | K::Minus | K::Period | K::Semicolon | K::Backslash | K::Slash | K::Quote | K::Tab
        | K::Enter | K::Insert | K::Delete | K::Home | K::End | K::PageUp | K::PageDown | K::Backspace => {
            key.name().to_owned()
        }
        _ => {
            let n = key.name();
            let is_letter = n.len() == 1 && n.chars().all(|c| c.is_ascii_alphanumeric());
            let is_fn = n.starts_with('F') && n.len() <= 3 && n[1..].chars().all(|c| c.is_ascii_digit());
            if is_letter || is_fn { n.to_owned() } else { return None }
        }
    };
    let mut parts = Vec::new();
    if mods.ctrl {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }
    if mods.mac_cmd {
        parts.push("Cmd"); // only ever set on macOS
    }
    let is_fn = name.starts_with('F') && name.len() > 1 && name[1..].chars().all(|c| c.is_ascii_digit());
    if parts.is_empty() && !is_fn {
        return None; // bare keys would hijack normal typing
    }
    let mut spec = parts.join("+");
    if !spec.is_empty() {
        spec.push('+');
    }
    spec.push_str(&name);
    Some(spec)
}

/// "Ctrl+Alt+Right" → ["Ctrl", "Alt", "→"] for keycap display (["⌃", "⌥", "→"] on macOS).
pub fn display_keys(spec: &str) -> Vec<String> {
    spec.split('+')
        .map(|k| match k.trim() {
            "Right" | "ArrowRight" => "→".to_owned(),
            "Left" | "ArrowLeft" => "←".to_owned(),
            "Up" | "ArrowUp" => "↑".to_owned(),
            "Down" | "ArrowDown" => "↓".to_owned(),
            "Comma" => ",".to_owned(),
            "Period" => ".".to_owned(),
            "Backquote" => "`".to_owned(),
            "Equal" => "=".to_owned(),
            "Minus" => "-".to_owned(),
            "Semicolon" => ";".to_owned(),
            "Quote" => "'".to_owned(),
            "Slash" => "/".to_owned(),
            "Backslash" => "\\".to_owned(),
            "BracketLeft" => "[".to_owned(),
            "BracketRight" => "]".to_owned(),
            "Super" | "Meta" | "Cmd" => per_os!(win: "Win", mac: "⌘").to_owned(),
            "Ctrl" => per_os!(win: "Ctrl", mac: "⌃").to_owned(),
            "Alt" => per_os!(win: "Alt", mac: "⌥").to_owned(),
            "Shift" => per_os!(win: "Shift", mac: "⇧").to_owned(),
            other => other.to_owned(),
        })
        .map(on_this_keyboard)
        .collect()
}

/// Shortcuts name keys by what a US keyboard has in their place. This is what the user's own
/// keyboard has there: `Z` is the key labelled Y on a German one.
fn on_this_keyboard(key: String) -> String {
    #[cfg(target_os = "macos")]
    if let Some(c) = one_char(&key).and_then(sauron_mac::keys::char_in_place_of) {
        return c.to_uppercase().collect();
    }
    key
}

#[cfg(target_os = "macos")]
fn one_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// A shortcut within a sentence: `Ctrl+Alt+K`, or `⌃⌥K` on macOS.
pub fn spelled(spec: &str) -> String {
    per_os!(win: spec.to_owned(), mac: display_keys(spec).concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egui_keys_become_parseable_specs() {
        let ctrl_alt = egui::Modifiers { ctrl: true, alt: true, ..Default::default() };
        for (key, expect) in [(egui::Key::ArrowRight, "Ctrl+Alt+Right"), (egui::Key::Comma, "Ctrl+Alt+Comma"), (egui::Key::M, "Ctrl+Alt+M")] {
            let spec = spec_from_egui(key, ctrl_alt).unwrap();
            assert_eq!(spec, expect);
            assert!(spec.parse::<HotKey>().is_ok(), "{spec} should parse");
        }
        assert!(spec_from_egui(egui::Key::A, egui::Modifiers::NONE).is_none());
        assert_eq!(spec_from_egui(egui::Key::F13, egui::Modifiers::NONE).as_deref(), Some("F13"));
    }

    #[test]
    fn cmd_shortcuts_parse() {
        let cmd_shift = egui::Modifiers { shift: true, mac_cmd: true, command: true, ..Default::default() };
        let spec = spec_from_egui(egui::Key::K, cmd_shift).unwrap();
        assert_eq!(spec, "Shift+Cmd+K");
        assert!(spec.parse::<HotKey>().is_ok());
        assert_eq!(display_keys("Shift+Cmd+K"), per_os!(win: ["Shift", "Win", "K"], mac: ["⇧", "⌘", "K"]));
    }

    #[test]
    fn shortcuts_in_sentences() {
        assert_eq!(spelled("Ctrl+Alt+Right"), per_os!(win: "Ctrl+Alt+Right", mac: "⌃⌥→"));
        assert_eq!(spelled("Ctrl+F5"), per_os!(win: "Ctrl+F5", mac: "⌃F5"));
    }

    #[test]
    fn default_shortcuts_parse() {
        let s = Shortcuts::default();
        for a in HotkeyAction::ALL {
            assert!(a.spec(&s).parse::<HotKey>().is_ok(), "{:?}", a);
        }
    }
}
