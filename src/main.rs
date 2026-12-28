//! Sauron: a keyboard-first launcher for Windows and macOS, watched over by the Eye.
//!
//! Flags:
//!   --hidden          start without showing the Eye (for autostart)
//!   --show            show the Eye immediately (default when launched by hand)
//!   --query <text>    show the Eye with <text> pre-typed
//!   --deeplink <url>  handle a sauron:// link (registered automatically per user;
//!                     on macOS links arrive as Apple events instead)
//!   --settings        open straight into Settings
//!   --tab <name>      (dev) open Settings on appearance|shortcuts|widgets|general
//!   --view <name>     (dev) open a view on start: ai|clipboard|snippets|windows|files
//!   --ask <text>      (dev) open AI Chat and send <text>
//!   --run <title>     (dev) run the root item with this exact title once indexed
//!   --pin             (dev) don't hide on focus loss / outside click
//!   --preset <name>   (dev) preview a built-in colour scheme (not saved)
//!   --snapshot <png>  (dev) save Sauron's own rendered frame (over a neutral
//!                     backdrop, never the desktop) after 2.5 s, then quit
//!   --write-icon <ico> (dev) write the multi-size Eye icon that build.rs embeds
//!                     into the exe (assets\sauron.ico), then quit; on macOS a path
//!                     ending in .iconset gets the PNGs of the app icon instead

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod automation;
mod config;
mod eye;
mod frecency;
mod gaming;
mod hotkey;
mod platform;
mod providers;
mod search;
mod settings;
mod theme;
mod tray;
mod ui_kit;
mod views;
mod widgets;

use std::sync::Arc;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hidden = args.iter().any(|a| a == "--hidden");
    let show = args.iter().any(|a| a == "--show");
    let query = args.iter().position(|a| a == "--query").and_then(|i| args.get(i + 1)).cloned();
    let deeplink = args.iter().position(|a| a == "--deeplink").and_then(|i| args.get(i + 1)).cloned();

    // Dev aid: regenerate the icon the exe is built with (see build.rs); no instance, no window.
    if let Some(path) = args.iter().position(|a| a == "--write-icon").and_then(|i| args.get(i + 1)) {
        let path = std::path::Path::new(path);
        #[cfg(windows)]
        let written = tray::write_ico(path);
        #[cfg(target_os = "macos")]
        let written = if path.extension().is_some_and(|e| e == "iconset") { tray::write_iconset(path) } else { tray::write_ico(path) };
        if let Err(e) = written {
            eprintln!("could not write {}: {e}", path.display());
            std::process::exit(1);
        }
        return Ok(());
    }

    init_logging();

    // A deeplink is handed to whichever instance ends up running (us or an existing one).
    if let Some(url) = &deeplink {
        platform::deeplink::hand_off(url);
    }
    let Some(_instance) = platform::instance::acquire() else {
        log::info!("already running; summoning the existing Eye");
        platform::instance::summon_existing();
        return Ok(());
    };
    // A new log for each run, but only now: until here it may be that of the running Sauron.
    let _ = std::fs::OpenOptions::new().write(true).truncate(true).open(platform::paths::log_file());
    log::info!("Sauron {} starting", env!("CARGO_PKG_VERSION"));

    let (cfg, config_error) = match config::load() {
        Ok(cfg) => (cfg, None),
        Err(e) => {
            log::error!("{e}");
            (config::Config::default(), Some(e))
        }
    };

    #[cfg(target_os = "macos")]
    platform::stay_responsive();

    let show_in_taskbar = cfg.show_in_taskbar;
    #[cfg(windows)]
    let icon = egui::IconData { rgba: tray::eye_icon_rgba(64), width: 64, height: 64 };
    // Empty means: leave the app bundle's icon alone.
    #[cfg(target_os = "macos")]
    let icon = egui::IconData::default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Sauron")
            .with_app_id("sauron")
            .with_inner_size([app::WIN_W, app::WIN_H])
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(show_in_taskbar)
            .with_visible(false)
            .with_icon(Arc::new(icon)),
        renderer: eframe::Renderer::Glow,
        event_loop_builder: Some(Box::new(move |builder| configure_event_loop(builder, show_in_taskbar))),
        ..Default::default()
    };
    let pin = args.iter().any(|a| a == "--pin");
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let tab = value("--tab");
    let settings = args.iter().any(|a| a == "--settings") || tab.is_some();
    let snapshot = value("--snapshot").map(std::path::PathBuf::from);
    // Dev aid: preview a built-in colour scheme without saving it.
    let mut cfg = cfg;
    if let Some(name) = value("--preset")
        && let Some(preset) = theme::presets().into_iter().find(|p| p.name.to_lowercase().starts_with(&name.to_lowercase()))
    {
        cfg.theme = preset.theme;
    }
    let demo_view = args.iter().any(|a| a == "--demo-view");
    let open_view = value("--view");
    let ask = value("--ask");
    let run_title = value("--run");
    // Dev aid for screenshots: no global hotkeys, demo media/stats/clipboard/process data.
    let demo = args.iter().any(|a| a == "--demo");
    let actions = args.iter().any(|a| a == "--actions");
    let opts = app::Options { show_on_start: show || !hidden || deeplink.is_some(), query, pin, settings, tab, snapshot, demo_view, open_view, ask, run_title, demo, actions };
    eframe::run_native(
        "Sauron",
        options,
        Box::new(move |cc| Ok(Box::new(app::SauronApp::new(cc, cfg, config_error, opts)))),
    )
}

type EventLoopBuilder = winit::event_loop::EventLoopBuilder<eframe::UserEvent>;

#[cfg(windows)]
fn configure_event_loop(_builder: &mut EventLoopBuilder, _show_in_taskbar: bool) {}

/// A menu bar app: no Dock icon unless asked for, no menus (their Cmd+Q would quit Sauron
/// while the Eye is open), and no stealing the focus when started at login.
#[cfg(target_os = "macos")]
fn configure_event_loop(builder: &mut EventLoopBuilder, show_in_taskbar: bool) {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    builder
        .with_activation_policy(if show_in_taskbar { ActivationPolicy::Regular } else { ActivationPolicy::Accessory })
        .with_default_menu(false)
        .with_activate_ignoring_other_apps(false);
}

fn init_logging() {
    let level = if cfg!(debug_assertions) { log::LevelFilter::Debug } else { log::LevelFilter::Info };
    let config = simplelog::ConfigBuilder::new().add_filter_allow_str("sauron").build();
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(platform::paths::log_file()) {
        let _ = simplelog::WriteLogger::init(level, config, file);
    }
    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
    }));
}
