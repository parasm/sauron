//! Automations as root items ("Run" + edit).

use crate::automation::Workflow;
use crate::search::{Action, ActionEntry, Icon, Item, Kind, Tone};

pub fn items(workflows: &[Workflow]) -> Vec<Item> {
    workflows
        .iter()
        .map(|w| {
            let icon = if w.icon.trim().is_empty() { Icon::Glyph("⚡", Tone::Ember) } else { Icon::Text(w.icon.clone(), Tone::Ember) };
            let steps: Vec<String> = w.steps.iter().take(3).map(|s| s.label()).collect();
            let more = if w.steps.len() > 3 { " → …" } else { "" };
            let mut item = Item::new(w.item_id(), w.name.clone(), Kind::Command, icon)
                .subtitle(format!(
                    "{}{} · {}{}",
                    w.trigger.describe(),
                    if w.enabled { "" } else { " (disabled)" },
                    if steps.is_empty() { "no steps".to_owned() } else { steps.join(" → ") },
                    more
                ))
                .keywords(&["automation", "workflow", "run"])
                .action(ActionEntry::new("Run", Action::RunWorkflow(w.id.clone())))
                .action(ActionEntry::new("Edit in Settings", Action::OpenSettingsTab("automations".into())));
            if w.confirm {
                item = item.confirm();
            }
            item
        })
        .collect()
}
