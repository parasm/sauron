//! Script commands (Raycast-compatible metadata) and installed games as root items.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::Sender;

use sauron_launchables::games::Game;
use sauron_launchables::scripts::{Discovery, InlineOutput, OutputMode, ScriptCommand, ScriptIcon};

use crate::config::Config;
use crate::platform::wording::per_os;
use crate::platform::{self, paths, wording};
use crate::providers::apps::IndexMsg;
use crate::search::{Action, ActionEntry, Icon, Item, Kind, Tone};

/// What a scan found. Scripts and games arrive one after the other.
pub struct Discovered {
    pub scripts: Option<Discovery>,
    pub games: Option<Vec<Game>>,
    /// Icons for games (by game id) and scripts with file icons (by script id).
    pub icons: Vec<(String, egui::ColorImage)>,
}

/// The sample written on first use: (file name, contents).
#[cfg(windows)]
const SAMPLE_SCRIPT: (&str, &str) = (
    "hello.ps1",
    r#"# A Sauron script command. Any .ps1/.bat/.cmd/.py/.js/.sh in this folder
# with these comments becomes a command in the Eye (Raycast's format).
# @raycast.schemaVersion 1
# @raycast.title Hello from Sauron
# @raycast.mode compact
# @raycast.icon 👁
# @raycast.packageName Sauron
# @raycast.description Shows how script commands work
# @raycast.argument1 {"type":"text","placeholder":"your name","optional":true}
param([string]$Name = "friend")
"Hello, $Name! Edit me in $PSCommandPath"
"#,
);
#[cfg(target_os = "macos")]
const SAMPLE_SCRIPT: (&str, &str) = (
    "hello.sh",
    r#"#!/bin/bash
# A Sauron script command. Any .sh/.py/.js/.rb/.swift/.applescript in this folder
# with these comments becomes a command in the Eye (Raycast's format).
# @raycast.schemaVersion 1
# @raycast.title Hello from Sauron
# @raycast.mode compact
# @raycast.icon 👁
# @raycast.packageName Sauron
# @raycast.description Shows how script commands work
# @raycast.argument1 {"type":"text","placeholder":"your name","optional":true}
echo "Hello, ${1:-friend}! Edit me in $0"
"#,
);

/// Script folders from config; the default folder is created with a sample on first use.
pub fn script_dirs(cfg: &Config) -> Vec<PathBuf> {
    if !cfg.scripts.dirs.is_empty() {
        return cfg.scripts.dirs.iter().map(|d| PathBuf::from(crate::providers::web::expand_env(d))).collect();
    }
    let dir = paths::data_dir().join("scripts");
    if !dir.exists() {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::warn!("scripts dir: {e}");
        } else {
            let path = dir.join(SAMPLE_SCRIPT.0);
            let _ = std::fs::write(&path, SAMPLE_SCRIPT.1);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    vec![dir]
}

/// Discovers scripts and games on a worker thread and streams the result + icons.
pub fn spawn_discovery(ctx: egui::Context, tx: Sender<IndexMsg>, cfg: &Config, have_icons: HashSet<String>) {
    let dirs = script_dirs(cfg);
    let enabled_scripts = cfg.scripts.enabled;
    let games_on_all_disks = per_os!(win: true, mac: cfg.gaming.games_on_all_disks);
    let _ = std::thread::Builder::new().name("sauron-launchables".into()).spawn(move || {
        let _com = platform::ComGuard::init();
        let t0 = std::time::Instant::now();
        let scripts = if enabled_scripts { sauron_launchables::scripts::discover(&dirs) } else { Discovery { commands: Vec::new(), warnings: Vec::new() } };
        log::info!("found {} script commands ({} warnings) in {:?}", scripts.commands.len(), scripts.warnings.len(), t0.elapsed());
        for (path, why) in &scripts.warnings {
            log::warn!("script {}: {why}", path.display());
        }
        let mut icons = Vec::new();
        for c in &scripts.commands {
            if have_icons.contains(&c.id) {
                continue;
            }
            if let Some(ScriptIcon::File(p)) = &c.icon
                && let Some(img) = load_image_file(p).or_else(|| shell_icon(p))
            {
                icons.push((c.id.clone(), img));
            }
        }
        if tx.send(IndexMsg::Launchables(Discovered { scripts: Some(scripts), games: None, icons })).is_err() {
            return;
        }
        ctx.request_repaint();

        // On another disk, macOS may ask the user first, which takes as long as they like.
        use sauron_launchables::games::{discover_games, discover_games_on_all_disks};
        let t1 = std::time::Instant::now();
        let games = if games_on_all_disks { discover_games_on_all_disks() } else { discover_games() };
        log::info!("found {} games in {:?}", games.len(), t1.elapsed());
        let mut icons = Vec::new();
        for g in &games {
            if have_icons.contains(&g.id) {
                continue;
            }
            let img = g.icon.as_ref().and_then(|p| load_image_file(p)).or_else(|| g.exe.as_ref().and_then(|e| shell_icon(e)));
            if let Some(img) = img {
                icons.push((g.id.clone(), img));
            }
        }
        let _ = tx.send(IndexMsg::Launchables(Discovered { scripts: None, games: Some(games), icons }));
        ctx.request_repaint();
    });
}

fn load_image_file(path: &std::path::Path) -> Option<egui::ColorImage> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
        return None;
    }
    let img = image::open(path).ok()?.resize(64, 64, image::imageops::FilterType::Triangle).to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw()))
}

fn shell_icon(path: &std::path::Path) -> Option<egui::ColorImage> {
    platform::apps::icon_for_path(path, 64).map(|(w, h, rgba)| egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba))
}

pub fn script_item(cmd: &ScriptCommand, inline: Option<&InlineOutput>, has_icon: bool) -> Item {
    let icon = match (&cmd.icon, has_icon) {
        (Some(ScriptIcon::Emoji(e)), _) => Icon::Text(e.clone(), Tone::Steel),
        (Some(ScriptIcon::File(_)), true) => Icon::App(cmd.id.clone()),
        _ => Icon::Glyph("⚙", Tone::Steel),
    };
    let folder = cmd.path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
    let subtitle = match (cmd.effective_mode(), inline) {
        (OutputMode::Inline, Some(out)) => out.text.clone(),
        _ => cmd.description.clone().or_else(|| cmd.package_name.clone()).or(folder).unwrap_or_default(),
    };
    let mut item = Item::new(cmd.id.clone(), cmd.title.clone(), Kind::Script, icon)
        .subtitle(subtitle)
        .action(ActionEntry::new(if cmd.arguments.is_empty() { "Run" } else { "Run…" }, Action::RunScript(cmd.id.clone())))
        .action(ActionEntry::new("Edit Script", Action::Edit(cmd.path.to_string_lossy().to_string())))
        .action(ActionEntry::new(wording::REVEAL, Action::Reveal(cmd.path.to_string_lossy().to_string())))
        .action(ActionEntry::new("Copy Path", Action::Copy(cmd.path.to_string_lossy().to_string())));
    if let Some(p) = &cmd.package_name {
        item.keywords.push(p.clone());
    }
    item.keywords.push("script".into());
    if cmd.needs_confirmation {
        item = item.confirm();
    }
    item
}

pub fn game_item(g: &Game, has_icon: bool) -> Item {
    let icon = if has_icon { Icon::App(g.id.clone()) } else { Icon::Glyph("🎮", Tone::Ember) };
    let mut item = Item::new(g.id.clone(), g.name.clone(), Kind::Game, icon)
        .subtitle(g.launcher.display_name())
        .keywords(&["game", "play"])
        .action(ActionEntry::new("Play", Action::Open(g.launch.clone())));
    item.keywords.push(g.launcher.display_name().to_lowercase());
    if let Some(dir) = &g.install_dir {
        item.actions.push(ActionEntry::new("Open Install Folder", Action::Open(dir.to_string_lossy().to_string())));
    }
    item.actions.push(ActionEntry::new("Copy Launch Link", Action::Copy(g.launch.clone())));
    item
}
