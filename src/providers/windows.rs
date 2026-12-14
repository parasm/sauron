//! Window-management and virtual-desktop commands. They act on the window that was in
//! front when Sauron was summoned (or when a per-item hotkey fired).

use sauron_desktop::Layout;

use crate::search::{Action, ActionEntry, DesktopCmd, Icon, Item, Kind, Tone};

pub fn items() -> Vec<Item> {
    let mut v: Vec<Item> = Layout::ALL
        .iter()
        .map(|l| {
            let title = l.title();
            Item::new(format!("wm:{}", l.id()), title, Kind::Command, Icon::Glyph("▣", Tone::Steel))
                .subtitle("Window: arrange the window you came from")
                .keywords(&["window", "layout", "snap", "tile", "resize", "move"])
                .action(ActionEntry::new(title, Action::WindowLayout(l.id().to_owned())))
        })
        .collect();
    let desk = |id: &str, title: &str, sub: &str, kw: &[&str], cmd: DesktopCmd| {
        Item::new(format!("desk:{id}"), title, Kind::Command, Icon::Glyph("⧉", Tone::Steel))
            .subtitle(sub)
            .keywords(kw)
            .action(ActionEntry::new(title, Action::Desktop(cmd)))
    };
    v.push(desk("next", "Next Desktop", "Switch to the virtual desktop on the right", &["virtual desktop", "workspace", "switch desktop"], DesktopCmd::Next));
    v.push(desk("prev", "Previous Desktop", "Switch to the virtual desktop on the left", &["virtual desktop", "workspace", "switch desktop"], DesktopCmd::Previous));
    v.push(desk("new", "New Desktop", "Create a virtual desktop and switch to it", &["virtual desktop", "workspace", "add desktop"], DesktopCmd::New));
    v.push(desk("close", "Close Desktop", "Close the current virtual desktop", &["virtual desktop", "workspace", "remove desktop"], DesktopCmd::Close));
    v
}
