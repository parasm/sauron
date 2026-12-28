//! Built-in commands: power/session, the system's settings pages, and Sauron itself.

use crate::platform::system::SystemCmd;
use crate::platform::wording::{self, per_os};
use crate::search::{Action, ActionEntry, Icon, Item, Kind, SauronCmd, Tone, ViewKind};

pub fn items() -> Vec<Item> {
    let mut v = Vec::new();

    let sys = |id: &str, title: &str, sub: &str, glyph: &'static str, kw: &[&str], cmd: SystemCmd| {
        Item::new(format!("sys:{id}"), title, Kind::Command, Icon::Glyph(glyph, Tone::Steel))
            .subtitle(sub)
            .keywords(kw)
            .action(ActionEntry::new(title, Action::System(cmd)))
    };
    v.push(sys("lock", "Lock Screen", per_os!(win: "Lock this PC", mac: "Lock this Mac"), "🔒", &["lock", "away"], SystemCmd::Lock));
    v.push(sys("sleep", "Sleep", per_os!(win: "Put the PC to sleep", mac: "Put the Mac to sleep"), "🌙", &["suspend", "standby"], SystemCmd::Sleep));
    #[cfg(windows)] // macOS decides by itself when sleep turns into hibernation
    v.push(sys("hibernate", "Hibernate", "Save session to disk and power off", "❄", &["suspend"], SystemCmd::Hibernate));
    v.push(sys("darkmode", "Toggle Dark Mode", per_os!(win: "Switch Windows between light and dark", mac: "Switch macOS between light and dark"), "🌓", &["theme", "light mode", "appearance"], SystemCmd::ToggleDarkMode));

    let danger = |id: &str, title: &str, sub: &str, glyph: &'static str, kw: &[&str], cmd: SystemCmd| {
        Item::new(format!("sys:{id}"), title, Kind::Command, Icon::Glyph(glyph, Tone::Danger))
            .subtitle(sub)
            .keywords(kw)
            .action(ActionEntry::new(title, Action::System(cmd)).destructive())
            .confirm()
    };
    v.push(danger("signout", per_os!(win: "Sign Out", mac: "Log Out"), per_os!(win: "End your Windows session", mac: "End your session; open apps can ask to save"), "🚪", &["log out", "logout", "logoff", "sign out"], SystemCmd::SignOut));
    v.push(danger("restart", "Restart", per_os!(win: "Restart the PC", mac: "Restart the Mac; open apps can ask to save"), "🔄", &["reboot"], SystemCmd::Restart));
    v.push(danger("shutdown", "Shut Down", per_os!(win: "Power off the PC", mac: "Turn the Mac off; open apps can ask to save"), "🔌", &["shutdown", "power off", "turn off"], SystemCmd::ShutDown));
    v.push(danger(
        "emptybin",
        per_os!(win: "Empty Recycle Bin", mac: "Empty Trash"),
        per_os!(win: "Permanently delete everything in the bin", mac: "Permanently delete everything in the Trash"),
        "🗑",
        &["trash", "empty trash", "bin"],
        SystemCmd::EmptyRecycleBin,
    ));

    v.push(
        Item::new("sys:openbin", per_os!(win: "Open Recycle Bin", mac: "Open Trash"), Kind::Command, Icon::Glyph("🗑", Tone::Steel))
            .subtitle("Show deleted files")
            .keywords(&["trash"])
            .action(ActionEntry::new("Open", Action::Open(per_os!(win: "shell:RecycleBinFolder", mac: "~/.Trash").into()))),
    );

    for (id, title, uri, kw) in SETTINGS_PAGES {
        v.push(
            Item::new(format!("set:{id}"), *title, Kind::Setting, Icon::Glyph("⚙", Tone::Steel))
                .subtitle(per_os!(win: "Windows Settings", mac: "System Settings"))
                .keywords(kw)
                .action(ActionEntry::new("Open", Action::Open((*uri).to_owned()))),
        );
    }

    // Root commands that open a pushed view (backed by the feature crates).
    let view = |id: &str, title: &str, sub: &str, glyph: &'static str, kw: &[&str], kind: ViewKind| {
        Item::new(format!("view:{id}"), title, Kind::Command, Icon::Glyph(glyph, Tone::Steel))
            .subtitle(sub)
            .keywords(kw)
            .action(ActionEntry::new("Open", Action::OpenView(kind)))
    };
    v.push(view("clipboard", "Clipboard History", "Everything you've copied, searchable", "📋", &["paste", "copied", "clips", "history"], ViewKind::ClipboardHistory));
    v.push(view("snippets", "Search Snippets", "Reusable text with placeholders", "✂", &["text expansion", "templates", "expand", "abbreviation"], ViewKind::Snippets));
    v.push(view("windows", "Switch Windows", "Jump to any open window", "▣", &["alt tab", "switcher", "apps open", "window"], ViewKind::SwitchWindows));
    v.push(view("files", "Search Files", "Find files and folders by name", "📁", &["find", "documents", "folder", "finder", "explorer"], ViewKind::SearchFiles));
    v.push(view("ai", "AI Chat", "Ask anything, with your own API key", "✨", &["chat", "ask", "gpt", "claude", "llm", "assistant", "ollama"], ViewKind::AiChat));
    v.push(view("perf", "Performance", "Which programs use the most CPU, memory and GPU", "📈", &["task manager", "processes", "cpu", "memory", "ram", "gpu", "usage", "top", "resources"], ViewKind::Performance));

    let sauron = |id: &str, title: &str, sub: &str, kw: &[&str], cmd: SauronCmd| {
        Item::new(format!("sauron:{id}"), title, Kind::Command, Icon::Glyph("👁", Tone::Ember))
            .subtitle(sub)
            .keywords(kw)
            .action(ActionEntry::new(title, Action::Sauron(cmd)))
    };
    v.push(sauron("settings", "Sauron: Settings", &wording::keys("Colours, shortcuts and widgets (Ctrl+,)"), &["preferences", "theme", "colors", "hotkeys", "shortcuts"], SauronCmd::Settings));
    v.push(sauron("config", "Sauron: Open Config File", "Edit config.toml by hand", &["toml", "quicklinks"], SauronCmd::OpenConfig));
    v.push(sauron("reload", "Sauron: Reload Config", "Apply changes from config.toml", &["refresh"], SauronCmd::ReloadConfig));
    v.push(sauron("folder", "Sauron: Open Data Folder", "Config, logs and Eye artwork", &["assets", "logs"], SauronCmd::OpenDataFolder));
    v.push(sauron("quit", "Sauron: Quit", "Close the Eye for good", &["exit", "close"], SauronCmd::Quit));
    v
}

/// Windows Settings pages (ms-settings: URIs): (id, title, URI, keywords).
#[cfg(windows)]
const SETTINGS_PAGES: &[(&str, &str, &str, &[&str])] = &[
    ("settings", "Windows Settings", "ms-settings:", &["preferences", "control panel"]),
    ("display", "Display Settings", "ms-settings:display", &["resolution", "scale", "monitor", "brightness"]),
    ("sound", "Sound Settings", "ms-settings:sound", &["audio", "volume", "speaker", "microphone"]),
    ("bluetooth", "Bluetooth & Devices", "ms-settings:bluetooth", &["devices", "pair"]),
    ("wifi", "Wi-Fi Settings", "ms-settings:network-wifi", &["wireless", "network", "internet"]),
    ("network", "Network & Internet", "ms-settings:network", &["ethernet", "vpn", "proxy"]),
    ("apps", "Installed Apps", "ms-settings:appsfeatures", &["uninstall", "programs", "add remove"]),
    ("defaultapps", "Default Apps", "ms-settings:defaultapps", &["browser", "file associations"]),
    ("personalization", "Personalization", "ms-settings:personalization", &["wallpaper", "background", "colors"]),
    ("power", "Power & Sleep", "ms-settings:powersleep", &["battery", "energy"]),
    ("update", "Windows Update", "ms-settings:windowsupdate", &["updates", "patch"]),
    ("storage", "Storage", "ms-settings:storagesense", &["disk", "space", "cleanup"]),
    ("notifications", "Notifications", "ms-settings:notifications", &["focus assist", "do not disturb"]),
    ("nightlight", "Night Light", "ms-settings:nightlight", &["blue light", "warm"]),
    ("mouse", "Mouse Settings", "ms-settings:mousetouchpad", &["cursor", "touchpad", "pointer"]),
    ("keyboard", "Keyboard & Typing", "ms-settings:typing", &["language", "input"]),
    ("privacy", "Privacy & Security", "ms-settings:privacy", &["permissions", "camera", "location"]),
    ("about", "About This PC", "ms-settings:about", &["system info", "specs", "rename pc"]),
];

/// System Settings panes: (id, title, URL, keywords). Ids match the Windows table where the
/// page means the same thing, so aliases and favourites carry over.
#[cfg(target_os = "macos")]
const SETTINGS_PAGES: &[(&str, &str, &str, &[&str])] = &[
    ("settings", "System Settings", "x-apple.systempreferences:", &["preferences", "control panel"]),
    ("display", "Displays", "x-apple.systempreferences:com.apple.Displays-Settings.extension", &["resolution", "scale", "monitor", "brightness"]),
    ("sound", "Sound", "x-apple.systempreferences:com.apple.Sound-Settings.extension", &["audio", "volume", "speaker", "microphone"]),
    ("bluetooth", "Bluetooth", "x-apple.systempreferences:com.apple.BluetoothSettings", &["devices", "pair"]),
    ("wifi", "Wi-Fi", "x-apple.systempreferences:com.apple.wifi-settings-extension", &["wireless", "network", "internet"]),
    ("network", "Network", "x-apple.systempreferences:com.apple.Network-Settings.extension", &["ethernet", "proxy", "dns"]),
    ("vpn", "VPN", "x-apple.systempreferences:com.apple.NetworkExtensionSettingsUI.NESettingsUIExtension", &["network", "tunnel"]),
    ("apps", "Login Items & Extensions", "x-apple.systempreferences:com.apple.LoginItems-Settings.extension", &["startup", "background", "extensions"]),
    ("defaultapps", "Desktop & Dock", "x-apple.systempreferences:com.apple.Desktop-Settings.extension", &["default browser", "mission control", "hot corners", "stage manager"]),
    ("personalization", "Appearance", "x-apple.systempreferences:com.apple.Appearance-Settings.extension", &["theme", "accent", "colors", "dark mode"]),
    ("wallpaper", "Wallpaper", "x-apple.systempreferences:com.apple.Wallpaper-Settings.extension", &["background", "desktop picture"]),
    ("power", "Battery & Energy", "x-apple.systempreferences:com.apple.Battery-Settings.extension", &["battery", "energy", "low power", "sleep"]),
    ("lockscreen", "Lock Screen", "x-apple.systempreferences:com.apple.Lock-Screen-Settings.extension", &["password", "screen saver", "turn display off"]),
    ("update", "Software Update", "x-apple.systempreferences:com.apple.Software-Update-Settings.extension", &["updates", "patch"]),
    ("storage", "Storage", "x-apple.systempreferences:com.apple.settings.Storage", &["disk", "space", "cleanup"]),
    ("notifications", "Notifications", "x-apple.systempreferences:com.apple.Notifications-Settings.extension", &["alerts", "banners"]),
    ("focus", "Focus", "x-apple.systempreferences:com.apple.Focus-Settings.extension", &["do not disturb"]),
    ("nightlight", "Night Shift", "x-apple.systempreferences:com.apple.Displays-Settings.extension?nightShiftSection", &["blue light", "warm", "night light"]),
    ("mouse", "Mouse", "x-apple.systempreferences:com.apple.Mouse-Settings.extension", &["cursor", "pointer", "scroll"]),
    ("trackpad", "Trackpad", "x-apple.systempreferences:com.apple.Trackpad-Settings.extension", &["touchpad", "gestures", "tap to click"]),
    ("keyboard", "Keyboard", "x-apple.systempreferences:com.apple.Keyboard-Settings.extension", &["shortcuts", "input sources", "typing", "language"]),
    ("privacy", "Privacy & Security", "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension", &["permissions", "camera", "location", "filevault"]),
    (
        "accessibility-access",
        "Accessibility Permissions",
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        &["allow", "permissions", "control your computer", "paste", "snippets", "windows"],
    ),
    ("accessibility", "Accessibility", "x-apple.systempreferences:com.apple.Accessibility-Settings.extension", &["zoom", "voiceover", "reduce motion"]),
    ("accounts", "Users & Groups", "x-apple.systempreferences:com.apple.Users-Groups-Settings.extension", &["accounts", "login"]),
    ("about", "About This Mac", "x-apple.systempreferences:com.apple.SystemProfiler.AboutExtension", &["system info", "specs", "macos version"]),
];
