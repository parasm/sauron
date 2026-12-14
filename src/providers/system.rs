//! Built-in commands: power/session, Windows settings pages, and Sauron itself.

use crate::platform::system::SystemCmd;
use crate::search::{Action, ActionEntry, Icon, Item, Kind, SauronCmd, Tone, ViewKind};

pub fn items() -> Vec<Item> {
    let mut v = Vec::new();

    let sys = |id: &str, title: &str, sub: &str, glyph: &'static str, kw: &[&str], cmd: SystemCmd| {
        Item::new(format!("sys:{id}"), title, Kind::Command, Icon::Glyph(glyph, Tone::Steel))
            .subtitle(sub)
            .keywords(kw)
            .action(ActionEntry::new(title, Action::System(cmd)))
    };
    v.push(sys("lock", "Lock Screen", "Lock this PC", "🔒", &["lock", "away"], SystemCmd::Lock));
    v.push(sys("sleep", "Sleep", "Put the PC to sleep", "🌙", &["suspend", "standby"], SystemCmd::Sleep));
    v.push(sys("hibernate", "Hibernate", "Save session to disk and power off", "❄", &["suspend"], SystemCmd::Hibernate));
    v.push(sys("darkmode", "Toggle Dark Mode", "Switch Windows between light and dark", "🌓", &["theme", "light mode", "appearance"], SystemCmd::ToggleDarkMode));

    let danger = |id: &str, title: &str, sub: &str, glyph: &'static str, kw: &[&str], cmd: SystemCmd| {
        Item::new(format!("sys:{id}"), title, Kind::Command, Icon::Glyph(glyph, Tone::Danger))
            .subtitle(sub)
            .keywords(kw)
            .action(ActionEntry::new(title, Action::System(cmd)).destructive())
            .confirm()
    };
    v.push(danger("signout", "Sign Out", "End your Windows session", "🚪", &["log out", "logout", "logoff"], SystemCmd::SignOut));
    v.push(danger("restart", "Restart", "Restart the PC", "🔄", &["reboot"], SystemCmd::Restart));
    v.push(danger("shutdown", "Shut Down", "Power off the PC", "🔌", &["shutdown", "power off", "turn off"], SystemCmd::ShutDown));
    v.push(danger("emptybin", "Empty Recycle Bin", "Permanently delete everything in the bin", "🗑", &["trash", "empty trash"], SystemCmd::EmptyRecycleBin));

    v.push(
        Item::new("sys:openbin", "Open Recycle Bin", Kind::Command, Icon::Glyph("🗑", Tone::Steel))
            .subtitle("Show deleted files")
            .keywords(&["trash"])
            .action(ActionEntry::new("Open", Action::Open("shell:RecycleBinFolder".into()))),
    );

    // Windows Settings pages (ms-settings: URIs).
    let settings: &[(&str, &str, &str, &[&str])] = &[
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
    for (id, title, uri, kw) in settings {
        v.push(
            Item::new(format!("set:{id}"), *title, Kind::Setting, Icon::Glyph("⚙", Tone::Steel))
                .subtitle("Windows Settings")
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
    v.push(sauron("settings", "Sauron: Settings", "Colours, shortcuts and widgets (Ctrl+,)", &["preferences", "theme", "colors", "hotkeys", "shortcuts"], SauronCmd::Settings));
    v.push(sauron("config", "Sauron: Open Config File", "Edit config.toml by hand", &["toml", "quicklinks"], SauronCmd::OpenConfig));
    v.push(sauron("reload", "Sauron: Reload Config", "Apply changes from config.toml", &["refresh"], SauronCmd::ReloadConfig));
    v.push(sauron("folder", "Sauron: Open Data Folder", "Config, logs and Eye artwork", &["assets", "logs"], SauronCmd::OpenDataFolder));
    v.push(sauron("quit", "Sauron: Quit", "Close the Eye for good", &["exit", "close"], SauronCmd::Quit));
    v
}
