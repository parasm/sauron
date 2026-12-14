//! Built-in AI commands ("Fix Spelling and Grammar", …) as root items. They act on
//! the text selected in the window you came from.

use sauron_ai::AiCommand;

use crate::search::{Action, ActionEntry, Icon, Item, Kind, Tone};

pub fn items(commands: &[AiCommand]) -> Vec<Item> {
    commands
        .iter()
        .map(|c| {
            let icon = match &c.icon {
                Some(e) => Icon::Text(e.clone(), Tone::Ember),
                None => Icon::Glyph("✨", Tone::Ember),
            };
            Item::new(format!("aicmd:{}", c.id), c.name.clone(), Kind::Ai, icon)
                .subtitle("AI command on the selected text")
                .keywords(&["ai", "text", "rewrite"])
                .action(ActionEntry::new("Run on Selection", Action::AiCommand(c.id.clone())))
        })
        .collect()
}
