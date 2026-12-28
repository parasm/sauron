//! Background app indexer: enumerates apps, then streams icons to the UI.

use std::collections::HashSet;
use std::sync::mpsc::Sender;
use std::time::Instant;

use crate::platform::wording::per_os;
use crate::platform::{self, apps::AppEntry};
use crate::search::{Action, ActionEntry, Icon, Item, Kind};

pub enum IndexMsg {
    Apps(Vec<AppEntry>),
    Icon { app_id: String, image: egui::ColorImage },
    Launchables(crate::providers::launchables::Discovered),
}

const ICON_PX: i32 = 64;

/// Spawns one indexing pass. Icons already in `have_icons` are skipped.
pub fn spawn_index(ctx: egui::Context, tx: Sender<IndexMsg>, have_icons: HashSet<String>) {
    let _ = std::thread::Builder::new().name("sauron-index".into()).spawn(move || {
        let _com = platform::ComGuard::init();
        let t0 = Instant::now();
        let apps = platform::apps::enumerate();
        log::info!("indexed {} apps in {:?}", apps.len(), t0.elapsed());
        if tx.send(IndexMsg::Apps(apps.iter().map(|(e, _)| e.clone()).collect())).is_err() {
            return;
        }
        ctx.request_repaint();

        let t1 = Instant::now();
        let mut sent = 0usize;
        for (entry, item) in &apps {
            if have_icons.contains(&entry.app_id) {
                continue;
            }
            if let Some((w, h, rgba)) = platform::apps::icon_rgba(item, ICON_PX) {
                let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                if tx.send(IndexMsg::Icon { app_id: entry.app_id.clone(), image }).is_err() {
                    return;
                }
                sent += 1;
                if sent.is_multiple_of(24) {
                    ctx.request_repaint();
                }
            }
        }
        ctx.request_repaint();
        log::info!("loaded {sent} icons in {:?}", t1.elapsed());
    });
}

pub fn to_item(app: &AppEntry) -> Item {
    let mut item = Item::new(format!("app:{}", app.app_id), app.name.clone(), Kind::App, Icon::App(app.app_id.clone()));
    item.actions.push(ActionEntry::new("Open", Action::LaunchApp(app.app_id.clone())));
    item.keywords.extend(app.aliases.iter().cloned());

    let exe = app.target.as_deref().filter(|t| t.to_lowercase().ends_with(".exe"));
    if let Some(exe) = exe {
        item.actions.push(ActionEntry::new("Run as Administrator", Action::RunAsAdmin(exe.to_owned())));
        // "code.exe" helps find "Visual Studio Code" by typing "code".
        if let Some(stem) = std::path::Path::new(exe).file_stem().and_then(|s| s.to_str())
            && !app.name.to_lowercase().contains(&stem.to_lowercase())
        {
            item.keywords.push(stem.to_owned());
        }
    }
    if let Some(target) = &app.target {
        item.subtitle = String::new();
        item.actions.push(ActionEntry::new(per_os!(win: "Open File Location", mac: "Show in Finder"), Action::Reveal(target.clone())));
        item.actions.push(ActionEntry::new("Copy Path", Action::Copy(target.clone())));
    }
    item.actions.push(ActionEntry::new("Copy Name", Action::Copy(app.name.clone())));
    item.actions.push(ActionEntry::new("Reset Ranking", Action::ResetRanking(item.id.clone())));
    item
}
