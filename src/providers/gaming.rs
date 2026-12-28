//! Gaming commands: Night Mode, Close Background Apps, mouse profiles, screen brightness.

use crate::config::GamingConfig;
use crate::platform::wording::per_os;
use crate::search::{Action, ActionEntry, GamingCmd, Icon, Item, Kind, Tone, ViewKind};

pub fn items(cfg: &GamingConfig) -> Vec<Item> {
    let settings = || ActionEntry::new("Gaming Settings", Action::OpenSettingsTab("gaming".into())).meta();
    let mut v = Vec::new();
    v.push(
        Item::new("gaming:night", "Night Mode", Kind::Command, Icon::Glyph("🌙", Tone::Steel))
            .subtitle(format!("Dim and warm every screen ({}% · warmth {}%); run again to turn off", cfg.night_brightness, cfg.night_warmth))
            .keywords(&["night", "dark", "dim", "warm", "flux", "eyes", "tint", "gamma", "evening", "toggle"])
            .action(ActionEntry::new("Toggle Night Mode", Action::Gaming(GamingCmd::NightModeToggle)))
            .action(settings()),
    );
    let kept = cfg.whitelist.len();
    v.push(
        Item::new("gaming:close", "Close Background Apps", Kind::Command, Icon::Glyph(per_os!(win: "🧹", mac: "💨"), Tone::Danger))
            .subtitle(format!(
                "Preview, then close everything except {} kept app{} and what's in front",
                kept,
                if kept == 1 { "" } else { "s" }
            ))
            .keywords(&["close", "kill", "background", "free", "memory", "ram", "boost", "game mode", "clean", "processes"])
            .action(ActionEntry::new("Preview What Closes", Action::OpenView(ViewKind::CloseApps)))
            .action(settings()),
    );
    v.push(
        Item::new("gaming:mouse", "Mouse: Gaming Profile", Kind::Command, Icon::Glyph("🖱", Tone::Ember))
            .subtitle(format!(
                "Pointer speed {}, {} {} (until you restore or quit)",
                cfg.mouse_speed,
                per_os!(win: "precision", mac: "acceleration"),
                if cfg.mouse_acceleration { "on" } else { "off" }
            ))
            .keywords(&["mouse", "dpi", "sensitivity", "speed", "acceleration", "raw", "pointer", "precision"])
            .action(ActionEntry::new("Apply Gaming Profile", Action::Gaming(GamingCmd::MouseGaming)))
            .action(ActionEntry::new("Restore Mouse", Action::Gaming(GamingCmd::MouseRestore)))
            .action(settings()),
    );
    v.push(
        Item::new("gaming:mouse-restore", "Mouse: Restore", Kind::Command, Icon::Glyph("🖱", Tone::Steel))
            .subtitle(per_os!(win: "Back to your usual pointer speed and precision", mac: "Back to your usual pointer speed and acceleration"))
            .keywords(&["mouse", "reset", "normal", "pointer", "undo"])
            .action(ActionEntry::new("Restore Mouse", Action::Gaming(GamingCmd::MouseRestore))),
    );
    for pct in [100u8, 75, 50, 25] {
        v.push(
            Item::new(format!("gaming:brightness:{pct}"), format!("Brightness {pct}%"), Kind::Command, Icon::Glyph(if pct >= 75 { "🔆" } else { "🔅" }, Tone::Steel))
                .subtitle(per_os!(win: "Hardware brightness on every monitor that supports it (laptop panel, DDC/CI)", mac: "Brightness of the built-in display"))
                .keywords(&["brightness", "screen", "monitor", "dim", "bright", "backlight", "display"])
                .action(ActionEntry::new(format!("Set Brightness to {pct}%"), Action::Gaming(GamingCmd::Brightness(pct)))),
        );
    }
    v
}
