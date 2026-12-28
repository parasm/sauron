//! Words, key names and defaults that differ between Windows and macOS. Code elsewhere uses
//! these instead of checking the platform itself.

use egui::Modifiers;

/// Picks the value for the platform Sauron is built for.
macro_rules! per_os {
    (win: $win:expr, mac: $mac:expr $(,)?) => {{
        #[cfg(windows)]
        let value = $win;
        #[cfg(target_os = "macos")]
        let value = $mac;
        value
    }};
}
pub(crate) use per_os;

/// The modifier for Sauron's own shortcuts: Ctrl on Windows, Cmd on macOS.
pub const PRIMARY: Modifiers = per_os!(win: Modifiers::CTRL, mac: Modifiers::COMMAND);
/// [`PRIMARY`] on a keycap.
pub const PRIMARY_KEY: &str = per_os!(win: "Ctrl", mac: "⌘");
/// The Enter key, in a form the system font has.
pub const ENTER_KEY: &str = per_os!(win: "↵", mac: "⏎");
pub const REVEAL: &str = per_os!(win: "Show in Explorer", mac: "Show in Finder");
/// What recording a shortcut asks for when only a bare key was pressed.
pub const MODIFIER_NAMES: &str = per_os!(win: "Ctrl, Alt or Shift", mac: "⌘, ⌃, ⌥ or ⇧");
/// Ends a program from the Performance view; the program's name follows.
pub const END_TASK: &str = per_os!(win: "End Task: ", mac: "Quit: ");

/// "Ctrl+K" in help texts, as this platform writes it ("⌘K").
pub fn keys(text: &str) -> String {
    per_os!(win: text.to_owned(), mac: text.replace("Ctrl+Alt+", "⌃⌥").replace("Ctrl+", "⌘"))
}

/// Whether any modifier is held that makes a key usable as a global shortcut.
pub fn has_modifier(m: Modifiers) -> bool {
    m.ctrl || m.alt || m.shift || m.mac_cmd
}

/// A program's name without the `.exe` Windows gives it.
pub fn program_name(exe: &str) -> &str {
    exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe)
}
