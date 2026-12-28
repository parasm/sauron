//! The launcher: state machine, keyboard handling, layout and drawing.

use std::collections::{HashMap, HashSet};
use std::f32::consts::TAU;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align, Align2, Color32, Event, FontFamily, FontId, Frame, Id, Key, Margin, Modifiers, Painter, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, TextEdit, TextureHandle, TextureOptions, pos2, vec2,
};

use crate::config::{self, Config};
use crate::eye::{Eye, EyeFrame};
use crate::frecency::Frecency;
use crate::hotkey::{HotkeyAction, Hotkeys, spec_from_egui, spelled};
use crate::platform::media::{Media, MediaCmd};
use crate::platform::stats::Stats;
use crate::platform::wording::{self, ENTER_KEY, PRIMARY, PRIMARY_KEY, per_os};
use crate::platform::{self, apps::AppEntry, autostart, paths, shell, system};
use crate::providers::apps::{self as app_provider, IndexMsg};
use crate::providers::calc::Calc;
use crate::providers::{system as system_provider, web};
use crate::search::{Action, Icon, Item, Kind, SauronCmd, Searcher, Tone, ViewKind};
use crate::views::{self, Outcome, View, ViewCtx, ViewState};
use sauron_ai::{AiClient, ChatStore, ProviderConfig, ProviderKind};
use sauron_clipboard::{ClipboardConfig, ClipboardHistory};
use sauron_files::{FileIndex, FileIndexConfig};
use sauron_launchables::games::Game;
use sauron_launchables::scripts::{InlineRefresher, OutputMode, RefresherOptions, RunHandle, RunOptions, ScriptCommand};
use sauron_snippets::expander::{Expander, ExpanderConfig, ExpansionMode};
use sauron_snippets::placeholders::{Context as SnippetContext, Encoding, Template};
use sauron_snippets::store::SnippetStore;
use crate::providers::launchables as launchables_provider;
use crate::settings::SettingsUi;
use crate::theme::{self, Palette, SEMIBOLD, alpha, lerp};
use crate::ui_kit::{hint_ltr, keycaps_rtl};
use crate::widgets;

pub const WIN_W: f32 = 920.0;
pub const WIN_H: f32 = 660.0;
const EYE_Y: f32 = 250.0;
const BAR_W: f32 = 640.0;
const BAR_H: f32 = 56.0;
const ROW_H: f32 = 44.0;
const FOOTER_H: f32 = 34.0;
const PANEL_GAP: f32 = 12.0;
/// Pushed views are wider than the bar to fit a detail pane.
const VIEW_W: f32 = 820.0;
const ACTION_ROW_H: f32 = 34.0;
/// Widgets sit just below the Eye's lower lid.
const WIDGETS_TOP: f32 = EYE_Y + 172.0;
const HINT: &str = "Speak, friend, and enter…";
const REINDEX_AFTER: Duration = Duration::from_secs(120);

/// Requests coming from hotkeys, the tray, other instances, or commands.
pub enum Signal {
    Hotkey(HotkeyAction),
    Summon,
    OpenSettings,
    OpenConfig,
    OpenFolder,
    Reload,
    ToggleAutostart,
    ToggleTaskbar,
    /// A per-item global hotkey fired.
    RunItem(String),
    /// A background job finished: message and whether it succeeded.
    Toast(String, bool),
    /// The scheduler (or the user) wants an automation to run.
    RunWorkflow(String),
    /// A running automation needs the app to do something.
    WorkflowEffect(crate::automation::Effect),
    /// An automation finished: (name, result, ok).
    WorkflowDone(String, String, bool),
    /// Work on another app's window finished, see [`views::Job`].
    JobDone(Result<(), views::JobError>, views::After, Origin),
    /// The text selected in the app the user came from (or why there is none), for the AI command
    /// with this id.
    Selection(String, Result<String, String>, Origin),
    /// An API key was saved (`saved`) or removed, or that failed.
    AiKey { provider: String, saved: bool, result: Result<(), String> },
    /// The user has allowed what the snippet expander needs.
    ExpanderAllowed,
    /// Something started earlier didn't work out.
    #[cfg(target_os = "macos")]
    Problem(platform::Problem),
    /// The user switched to Sauron with Cmd+Tab.
    #[cfg(target_os = "macos")]
    Activated,
    Quit,
}

/// Where background work was started from, which decides what its result may do.
#[derive(Clone, Copy, Debug)]
pub struct Origin {
    /// Which opening of the Eye; `None` if it was closed (a hotkey, a link). A result for an
    /// opening that is over is of no use any more.
    showing: Option<u64>,
    /// Started by a link or an automation. The user may not even be there, so no permission dialogs.
    #[cfg_attr(windows, allow(dead_code))]
    unattended: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Launcher,
    Settings,
}

pub struct Options {
    pub show_on_start: bool,
    pub query: Option<String>,
    /// Dev aid: keep the Eye open when it loses focus or is clicked outside.
    pub pin: bool,
    /// Dev aid: open straight into Settings.
    pub settings: bool,
    /// Dev aid: initial Settings tab.
    pub tab: Option<String>,
    /// Dev aid: save our own rendered frame to this PNG, then quit.
    pub snapshot: Option<std::path::PathBuf>,
    /// Dev aid: open a demo pushed view on start.
    pub demo_view: bool,
    /// Dev aid: open a real view on start (ai|clipboard|snippets|windows|files).
    pub open_view: Option<String>,
    /// Dev aid: open AI Chat and send this question.
    pub ask: Option<String>,
    /// Dev aid: run the item with this exact title as soon as it appears in the catalog.
    pub run_title: Option<String>,
    /// Dev aid for screenshots: register no global hotkeys and show demo data (Now Playing,
    /// stats, clipboard, snippets, process lists) instead of anything from this machine.
    pub demo: bool,
    /// Dev aid: open the action panel (Ctrl+K) on the first result.
    pub actions: bool,
}

struct Toast {
    text: String,
    color: Color32,
    until: f64,
}

/// A script command in flight.
struct ScriptRun {
    handle: RunHandle,
    cmd: ScriptCommand,
    mode: OutputMode,
}

pub struct SauronApp {
    ctx: egui::Context,
    cfg: Config,
    palette: Palette,
    win: Option<platform::window::Window>,
    tx: Sender<Signal>,
    rx: Receiver<Signal>,
    hotkeys: Hotkeys,
    tray: Option<crate::tray::Tray>,
    /// winit handle, for toggling the taskbar button at runtime.
    winit_window: Option<std::sync::Arc<winit::window::Window>>,
    /// Focus moved to the taskbar: wait briefly to see if it was our button being clicked.
    blur_hide_at: Option<f64>,
    eye: Eye,
    searcher: Searcher,
    calc: Calc,
    frecency: Frecency,
    frecency_dirty: bool,
    media: Media,
    media_art: Option<TextureHandle>,
    media_art_id: u64,
    stats: Stats,
    clipboard: Option<ClipboardHistory>,
    snippets: Option<SnippetStore>,
    snippets_gen: u64,
    automations: crate::automation::Store,
    _scheduler: crate::automation::Scheduler,
    expander: Option<Expander>,
    /// Why keywords don't expand; shown the next time the Eye opens.
    expander_problem: Option<String>,
    /// What else went wrong while the Eye was closed, and when.
    problem: Option<(String, Instant)>,
    /// Counts how often the Eye has opened, see [`Origin`].
    showing: u64,
    /// A link or an automation is being carried out, see [`Origin`].
    unattended: bool,
    /// Links that were carried out together leave behind their requests to open the Eye:
    /// how many, and when.
    spare_summons: (usize, f64),
    /// Whether the user has been told that the media keys need a permission.
    #[cfg(target_os = "macos")]
    explained_media_keys: bool,
    /// When a restart or the like was last asked for by hand.
    #[cfg(target_os = "macos")]
    system_asked_at: Option<Instant>,
    /// When the Eye was last closed.
    #[cfg(target_os = "macos")]
    closed_at: Instant,
    /// A thread is waiting for the permission the expander needs.
    awaiting_expander: bool,
    /// Work on another app's window that is still running.
    job: Option<std::thread::JoinHandle<()>>,
    /// Another app is being asked for its selection and may come to the front meanwhile.
    reading_selection: bool,
    ai_commands: Vec<sauron_ai::AiCommand>,
    files: Option<FileIndex>,
    scripts: Vec<ScriptCommand>,
    games: Vec<Game>,
    refresher: Option<InlineRefresher>,
    refresher_gen: u64,
    script_runs: Vec<ScriptRun>,
    results_files_gen: u64,
    ai: AiClient,
    ai_store: Option<ChatStore>,
    /// The configured provider can be used (key saved, or none needed).
    ai_ready: bool,
    settings: SettingsUi,
    save_at: Option<f64>,
    /// Feature settings were typed or dragged but not applied yet.
    unapplied: bool,

    apps: Vec<AppEntry>,
    catalog: Vec<Item>,
    catalog_gen: u64,
    icons: HashMap<String, TextureHandle>,
    index_tx: Sender<IndexMsg>,
    index_rx: Receiver<IndexMsg>,
    last_index: Instant,

    mode: Mode,
    visible: bool,
    hide_at: Option<f64>,
    close_at: Option<f64>,
    query: String,
    pending_query: Option<String>,
    pending_settings: bool,
    results: Vec<Item>,
    results_key: Option<String>,
    results_gen: u64,
    selected: usize,
    scroll: usize,
    show_recents: bool,
    action_panel: Option<usize>,
    confirm: Option<String>,
    toast: Option<Toast>,
    seen_focus: bool,
    panel_t: f32,
    cursor_to_end: bool,
    last_toggle: f64,
    last_pointer: Option<Pos2>,
    pointer_active_until: f64,
    shown_at: f64,
    pin: bool,
    snapshot: Option<std::path::PathBuf>,
    /// Pushed views (Clipboard History, Snippets, …); empty = root search.
    views: Vec<(Box<dyn View>, ViewState)>,
    /// The window in front before Sauron opened: paste and window-layout target.
    prev_foreground: Option<isize>,
    /// Position while browsing search history with ↑.
    history_pos: Option<usize>,
    /// Deeplinked item waiting for the app index.
    deferred_run: Option<String>,
    /// Dev aid: open a demo view on the next show.
    demo_view: bool,
    /// `--demo`: made-up data for screenshots (see `Options::demo`).
    demo: bool,
    /// `--actions`: open the action panel once results exist.
    start_actions: bool,
    /// Dev aid: open this view / ask this question on the next show.
    start_view: Option<String>,
    start_ask: Option<String>,
    /// Dev aid: (title, deadline) of an item to run once the catalog contains it.
    run_title: Option<(String, Instant)>,
}

impl SauronApp {
    pub fn new(cc: &eframe::CreationContext<'_>, mut cfg: Config, config_error: Option<String>, opts: Options) -> Self {
        let ctx = cc.egui_ctx.clone();
        // The login item (on Windows the "Run" entry) is the source of truth for launch-at-login.
        autostart::repair();
        cfg.launch_at_login = autostart::is_enabled();
        platform::deeplink::ensure_registered();
        theme::install_fonts(&ctx);
        // egui would quit on Cmd+Q, and with it the hotkeys, automations and clipboard history.
        #[cfg(target_os = "macos")]
        ctx.options_mut(|o| o.quit_shortcuts.clear());
        let palette = Palette::from_config(&cfg.theme);
        theme::apply_visuals(&ctx, &palette);

        let (tx, rx) = channel();
        let win = platform::window::Window::from_handle(cc);
        if let Some(w) = &win {
            w.prepare();
        } else {
            log::error!("no native window handle; show/hide will not work");
        }

        let mut hotkeys = Hotkeys::new(tx.clone(), ctx.clone());
        let hotkey_errors = if opts.demo { crate::hotkey::HotkeyErrors::default() } else { hotkeys.apply(&cfg.shortcuts, &cfg.item_hotkeys) };
        let tray = crate::tray::create(tx.clone(), ctx.clone(), cfg.launch_at_login, cfg.show_in_taskbar);
        {
            let tx = tx.clone();
            let ctx = ctx.clone();
            platform::instance::listen_for_summon(move || {
                let _ = tx.send(Signal::Summon);
                ctx.request_repaint();
            });
        }
        #[cfg(target_os = "macos")]
        {
            let signal = {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                move |s: Signal| {
                    let _ = tx.send(s);
                    ctx.request_repaint();
                }
            };
            let (quit, activated) = (signal.clone(), signal.clone());
            platform::on_problem(move |p| signal(Signal::Problem(p)));
            platform::on_terminate(move || quit(Signal::Quit));
            platform::instance::listen_for_activation(move || activated(Signal::Activated));
        }
        let (index_tx, index_rx) = channel();
        app_provider::spawn_index(ctx.clone(), index_tx.clone(), HashSet::new());
        launchables_provider::spawn_discovery(ctx.clone(), index_tx.clone(), &cfg, HashSet::new());

        let automations = crate::automation::Store::load();
        let scheduler = crate::automation::Scheduler::spawn(
            automations.clone(),
            tx.clone(),
            ctx.clone(),
            std::sync::Arc::new(crate::gaming::reapply_tint),
        );

        let mut settings = SettingsUi::new();
        let summon_error = hotkey_errors.actions.get(&HotkeyAction::Summon).cloned();
        settings.errors = hotkey_errors.actions;
        settings.item_errors = hotkey_errors.items;

        let mut app = Self {
            eye: Eye::new(&ctx),
            media: Media::spawn(ctx.clone()),
            media_art: None,
            media_art_id: 0,
            stats: Stats::spawn(cfg.widgets.stats),
            clipboard: spawn_clipboard(&cfg, opts.demo),
            snippets: SnippetStore::open(paths::data_dir()).map_err(|e| log::error!("snippet store: {e}")).ok(),
            snippets_gen: 0,
            automations,
            _scheduler: scheduler,
            expander: None,
            expander_problem: None,
            problem: None,
            showing: 0,
            unattended: false,
            spare_summons: (0, 0.0),
            #[cfg(target_os = "macos")]
            explained_media_keys: false,
            #[cfg(target_os = "macos")]
            system_asked_at: None,
            // Starting up can make Sauron the active app for a moment, too.
            #[cfg(target_os = "macos")]
            closed_at: Instant::now() + Duration::from_secs(2),
            awaiting_expander: false,
            job: None,
            reading_selection: false,
            ai_commands: sauron_ai::builtin_commands(),
            files: spawn_files(&cfg),
            scripts: Vec::new(),
            games: Vec::new(),
            refresher: None,
            refresher_gen: 0,
            script_runs: Vec::new(),
            results_files_gen: 0,
            ai: AiClient::new(ai_providers(&cfg)),
            ai_store: ChatStore::open(paths::data_dir()).map_err(|e| log::warn!("chat store: {e}")).ok(),
            ai_ready: ai_is_ready(&cfg),
            settings,
            save_at: None,
            unapplied: false,
            ctx: ctx.clone(),
            cfg,
            palette,
            win,
            tx,
            rx,
            hotkeys,
            tray,
            winit_window: cc.winit_window().cloned(),
            blur_hide_at: None,
            searcher: Searcher::new(),
            calc: Calc::new(),
            frecency: Frecency::load(),
            frecency_dirty: false,
            apps: Vec::new(),
            catalog: Vec::new(),
            catalog_gen: 0,
            icons: HashMap::new(),
            index_tx,
            index_rx,
            last_index: Instant::now(),
            mode: Mode::Launcher,
            visible: false,
            hide_at: None,
            close_at: None,
            query: String::new(),
            pending_query: opts.query.clone(),
            pending_settings: opts.settings,
            results: Vec::new(),
            results_key: None,
            results_gen: 0,
            selected: 0,
            scroll: 0,
            show_recents: false,
            action_panel: None,
            confirm: None,
            toast: None,
            seen_focus: false,
            panel_t: 0.0,
            cursor_to_end: false,
            last_toggle: -1.0,
            last_pointer: None,
            pointer_active_until: 0.0,
            shown_at: 0.0,
            pin: opts.pin || opts.snapshot.is_some(),
            snapshot: opts.snapshot.clone(),
            views: Vec::new(),
            prev_foreground: None,
            history_pos: None,
            deferred_run: None,
            demo_view: opts.demo_view,
            start_view: opts.open_view.clone(),
            start_ask: opts.ask.clone(),
            run_title: opts.run_title.clone().map(|t| (t, Instant::now() + Duration::from_secs(15))),
            demo: opts.demo,
            start_actions: opts.actions,
        };
        if let Some(tab) = opts.tab.as_deref() {
            app.settings.tab = crate::settings::Tab::from_name(tab);
        }
        if opts.demo {
            app.seed_demo();
        }
        app.settings.snippets = app.snippets.clone();
        app.settings.automations = Some(app.automations.clone());
        app.apply_expander();
        app.rebuild_catalog();
        if let Some(err) = config_error.or(summon_error.map(|e| format!("Summon shortcut: {e}"))) {
            app.toast(err, app.palette.warn, 8.0);
        }
        if opts.show_on_start || opts.query.is_some() || opts.settings {
            let _ = app.tx.send(Signal::Summon);
            ctx.request_repaint();
        } else if let Some(w) = &app.win {
            // Started hidden (e.g. at login): just the taskbar button / tray icon.
            w.park(app.cfg.show_in_taskbar);
        }
        app
    }

    // ── state ────────────────────────────────────────────────────────────

    fn rebuild_catalog(&mut self) {
        let mut items: Vec<Item> = self.apps.iter().map(app_provider::to_item).collect();
        items.extend(system_provider::items());
        items.extend(crate::providers::windows::items());
        items.extend(web::quicklink_items(&self.cfg.quicklinks));
        if self.cfg.scripts.enabled {
            for c in &self.scripts {
                let inline = self.refresher.as_ref().and_then(|r| r.get(&c.id));
                items.push(launchables_provider::script_item(c, inline.as_ref(), self.icons.contains_key(&c.id)));
            }
        }
        for g in &self.games {
            items.push(launchables_provider::game_item(g, self.icons.contains_key(&g.id)));
        }
        if self.cfg.ai.enabled {
            items.extend(crate::providers::ai_commands::items(&self.ai_commands));
        }
        items.extend(crate::providers::automations::items(&self.automations.all()));
        items.extend(crate::providers::gaming::items(&self.cfg.gaming));
        // Personalisation: custom aliases, favourites, and the actions to change them.
        for item in &mut items {
            if let Some(alias) = self.cfg.aliases.get(&item.id) {
                item.alias = Some(alias.clone());
            }
            item.favorite = self.cfg.favorites.contains(&item.id);
            for a in &mut item.actions {
                if matches!(a.action, Action::ResetRanking(_)) {
                    a.meta = true;
                }
            }
            let fav_label = if item.favorite { "Remove from Favorites" } else { "Add to Favorites" };
            item.actions.push(crate::search::ActionEntry::new(fav_label, Action::ToggleFavorite(item.id.clone())).meta());
            let alias_label = if self.cfg.aliases.contains_key(&item.id) { "Change Alias…" } else { "Set Alias…" };
            item.actions.push(crate::search::ActionEntry::new(alias_label, Action::PromptAlias(item.id.clone())).meta());
            let hotkey_label = match self.cfg.item_hotkeys.get(&item.id) {
                Some(h) => format!("Change Hotkey ({})…", spelled(&h.keys)),
                None => "Set Hotkey…".to_owned(),
            };
            item.actions.push(crate::search::ActionEntry::new(hotkey_label, Action::PromptHotkey(item.id.clone())).meta());
            if item.remembers() {
                let link = platform::deeplink::link_for_item(&item.id);
                item.actions.push(crate::search::ActionEntry::new("Copy Deeplink", Action::Copy(link)).meta());
            }
        }
        self.catalog = items;
        self.catalog_gen += 1;
        if let Some((title, deadline)) = self.run_title.clone() {
            if let Some(id) = self.catalog.iter().find(|i| i.title == title).map(|i| i.id.clone()) {
                self.run_title = None;
                log::info!("--run: running {title:?}");
                self.run_by_id(&id);
            } else if Instant::now() > deadline {
                self.run_title = None;
                log::warn!("--run: no item titled {title:?}");
            }
        }
    }

    fn reindex(&mut self) {
        self.last_index = Instant::now();
        let have: HashSet<String> = self.icons.keys().cloned().collect();
        app_provider::spawn_index(self.ctx.clone(), self.index_tx.clone(), have.clone());
        launchables_provider::spawn_discovery(self.ctx.clone(), self.index_tx.clone(), &self.cfg, have);
    }

    /// Runs an automation's steps on a worker thread; effects come back as signals.
    fn run_workflow(&mut self, id: &str) {
        let Some(wf) = self.automations.get(id) else {
            self.toast("That automation no longer exists", self.palette.warn, 2.0);
            return;
        };
        log::info!("running automation {:?}", wf.name);
        if self.visible {
            self.toast(format!("Running {}…", wf.name), self.palette.text_secondary, 8.0);
        }
        let (tx, ctx, store) = (self.tx.clone(), self.ctx.clone(), self.automations.clone());
        let _ = std::thread::Builder::new().name("sauron-workflow".into()).spawn(move || {
            let mut emit = |e: crate::automation::Effect| -> Result<(), String> {
                tx.send(Signal::WorkflowEffect(e)).map_err(|_| "Sauron is closing".to_owned())?;
                ctx.request_repaint();
                Ok(())
            };
            let (result, ok) = match crate::automation::execute(&wf.steps, &mut emit) {
                Ok(n) => (format!("done ({n} step{})", if n == 1 { "" } else { "s" }), true),
                Err(e) => (format!("failed: {e}"), false),
            };
            store.note_run(&wf.id, &result);
            let _ = tx.send(Signal::WorkflowDone(wf.name, result, ok));
            ctx.request_repaint();
        });
    }

    /// Applies one automation step that needs app state or the UI thread.
    fn apply_effect(&mut self, effect: crate::automation::Effect) {
        use crate::automation::Effect;
        match effect {
            Effect::RunCommandByTitle(title) => {
                let t = title.trim().to_lowercase();
                match self.catalog.iter().find(|i| i.title.to_lowercase() == t).map(|i| i.id.clone()) {
                    Some(id) => self.run_unattended(&id),
                    None => {
                        log::warn!("automation: no command titled {title:?}");
                        self.tell(format!("Automation: there is no command called “{}”", title.trim()));
                    }
                }
            }
            Effect::LaunchApp(app) => {
                let a = app.trim();
                let path = web::expand_env(a);
                if std::path::Path::new(&path).exists() || a.contains("://") {
                    shell::open(if a.contains("://") { a } else { &path });
                    return;
                }
                let al = a.to_lowercase();
                let found = self
                    .catalog
                    .iter()
                    .filter(|i| i.id.starts_with("app:") || i.id.starts_with("steam:") || i.id.starts_with("epic:") || i.id.starts_with("gog:"))
                    .find(|i| i.title.to_lowercase() == al)
                    .or_else(|| self.catalog.iter().filter(|i| i.id.starts_with("app:")).find(|i| i.title.to_lowercase().contains(&al)))
                    .map(|i| i.id.clone());
                match found {
                    Some(id) => self.run_unattended(&id),
                    None => {
                        log::warn!("automation: no app named {app:?}");
                        self.tell(format!("Automation: there is no app called “{a}”"));
                    }
                }
            }
            Effect::Open(target) => shell::open(target.trim()),
            Effect::TypeText(text) => {
                let mut ctx = SnippetContext::new().with_encoding(Encoding::None);
                if let Some(t) = sauron_clipboard::read_text() {
                    ctx = ctx.with_clipboard([t]);
                }
                let rendered = Template::parse(&text).render(&ctx);
                let target = if self.visible { self.prev_foreground } else { platform::window::foreground_hwnd() };
                let opts = expander_config(&self.cfg).inject_options();
                let _ = std::thread::Builder::new().name("sauron-type".into()).spawn(move || {
                    if let Some(h) = target {
                        let _ = sauron_desktop::activate(h);
                        std::thread::sleep(Duration::from_millis(80));
                    }
                    if let Err(e) = sauron_snippets::expander::paste_text(&rendered, &opts) {
                        log::warn!("type text: {e}");
                    }
                });
            }
            Effect::Volume(p) => self.media.send(MediaCmd::SetVolume(f32::from(p.min(100)) / 100.0)),
            Effect::Notify(text) => {
                log::info!("automation says: {text}");
                if self.visible {
                    self.toast(text, self.palette.accent_soft, 4.0);
                }
            }
            Effect::KillBackground(extra_keep) => {
                let plan = crate::gaming::plan(&self.cfg.gaming, &extra_keep);
                self.run_kill_plan(plan);
            }
            Effect::NightMode { on, brightness, warmth } => self.set_night_mode(on, brightness, warmth),
            Effect::MouseProfile { speed, acceleration } => {
                let r = crate::gaming::mouse_apply_profile(speed, acceleration);
                match &r {
                    Ok(m) => log::info!("automation: {m}"),
                    Err(e) => log::warn!("automation: mouse profile: {e}"),
                }
                if self.visible {
                    self.gaming_result(r);
                }
            }
        }
    }

    /// `--demo`: made-up Now Playing, stats and snippets so screenshots show the features
    /// without anything from this machine.
    fn seed_demo(&mut self) {
        self.media.set_demo(crate::platform::media::MediaState {
            has_session: true,
            title: "The Road Goes Ever On".into(),
            artist: "Rivendell Session Players".into(),
            app: "Spotify".into(),
            playing: true,
            volume: 0.62,
            ..Default::default()
        });
        self.stats.set_demo();
        if let Some(s) = &self.snippets
            && s.is_empty()
        {
            use sauron_snippets::store::SnippetDraft;
            let drafts = [
                SnippetDraft { name: "Email signature".into(), text: "Kind regards,\nFrodo Baggins\nBag End, Hobbiton".into(), keyword: Some(";sig".into()), tags: vec!["email".into()] },
                SnippetDraft { name: "Today's date".into(), text: "{date}".into(), keyword: Some(";date".into()), tags: vec![] },
                SnippetDraft { name: "Meeting notes".into(), text: "# {argument name=\"topic\"} · {date}\n\n## Decisions\n- {cursor}\n\n## Actions\n- ".into(), keyword: Some(";mtg".into()), tags: vec!["work".into()] },
                SnippetDraft { name: "Shrug".into(), text: "¯\\_(ツ)_/¯".into(), keyword: Some(";shrug".into()), tags: vec![] },
                SnippetDraft { name: "Paste as code block".into(), text: "```\n{clipboard}\n```".into(), keyword: Some(";code".into()), tags: vec!["markdown".into()] },
            ];
            for d in drafts {
                if let Err(e) = s.create(d) {
                    log::warn!("demo snippet: {e}");
                }
            }
            self.snippets_gen = 0;
        }
    }

    /// Night Mode, mouse profiles and brightness (gaming root commands).
    fn run_gaming(&mut self, cmd: crate::search::GamingCmd) {
        use crate::search::GamingCmd;
        match cmd {
            GamingCmd::NightModeToggle => {
                let on = !crate::gaming::night_mode_on();
                let (b, w) = (self.cfg.gaming.night_brightness, self.cfg.gaming.night_warmth);
                self.set_night_mode(on, b, w);
            }
            GamingCmd::MouseGaming => {
                let (s, a) = (self.cfg.gaming.mouse_speed, self.cfg.gaming.mouse_acceleration);
                self.gaming_result(crate::gaming::mouse_apply_profile(s, a));
            }
            GamingCmd::MouseRestore => self.gaming_result(crate::gaming::mouse_restore()),
            GamingCmd::Brightness(pct) => {
                self.toast(format!("Setting brightness to {pct}%…"), self.palette.text_secondary, 6.0);
                let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                let _ = std::thread::Builder::new().name("sauron-brightness".into()).spawn(move || {
                    let (msg, ok) = crate::gaming::set_brightness_all(pct);
                    let _ = tx.send(Signal::Toast(msg, ok));
                    ctx.request_repaint();
                });
            }
        }
        self.begin_hide(0.14, "gaming");
    }

    fn gaming_result(&mut self, r: Result<String, String>) {
        match r {
            Ok(msg) => self.toast(msg, self.palette.ok, 2.0),
            Err(e) => self.toast(e, self.palette.warn, 5.0),
        }
    }

    /// Gamma tint right here (fast); hardware brightness on a worker (WMI / DDC-CI are slow).
    fn set_night_mode(&mut self, on: bool, brightness: u8, warmth: u8) {
        match crate::gaming::set_night_mode(on, brightness, warmth) {
            Ok(limited) => {
                let msg = match (on, limited) {
                    (true, false) => format!("Night mode on · {brightness}% · warmth {warmth}%"),
                    (true, true) => format!("Night mode on · {brightness}% · warmth {warmth}% (driver limits dimming below 50%)"),
                    (false, _) => "Night mode off".to_owned(),
                };
                log::info!("{msg}");
                if self.visible {
                    self.toast(msg, self.palette.ok, 2.0);
                }
            }
            Err(e) => {
                log::warn!("night mode: {e}");
                if self.visible {
                    self.toast(format!("Night mode: {e}"), self.palette.warn, 5.0);
                }
            }
        }
        if self.cfg.gaming.night_hardware {
            let pct = self.cfg.gaming.night_hardware_percent;
            let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
            let _ = std::thread::Builder::new().name("sauron-brightness".into()).spawn(move || {
                let (msg, ok) = crate::gaming::night_hardware(on, pct);
                if !msg.is_empty() {
                    log::info!("{msg}");
                    let _ = tx.send(Signal::Toast(msg, ok));
                    ctx.request_repaint();
                }
            });
        }
    }

    /// Closes everything in a plan on a worker thread (WM_CLOSE first, terminate after 2 s).
    fn run_kill_plan(&mut self, plan: sauron_gaming::processes::KillPlan) {
        let n = plan.kill.len();
        if n == 0 {
            if self.visible {
                self.toast("Nothing to close", self.palette.ok, 1.6);
            }
            return;
        }
        log::info!("closing {n} background apps");
        if self.visible {
            self.toast(format!("Closing {n} app{}…", if n == 1 { "" } else { "s" }), self.palette.text_secondary, 8.0);
        }
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let _ = std::thread::Builder::new().name("sauron-close-apps".into()).spawn(move || {
            let (msg, ok) = crate::gaming::execute(&plan);
            log::info!("close apps: {msg}");
            let _ = tx.send(Signal::Toast(msg, ok));
            ctx.request_repaint();
        });
    }

    /// Starts, reconfigures or stops the system-wide snippet expander to match the config.
    fn apply_expander(&mut self) {
        // The low-level keyboard hook only exists while there is a keyword to expand, and never
        // in screenshot mode, which leaves the rest of the system alone.
        let has_keywords = self.snippets.as_ref().is_some_and(|s| !s.keywords().is_empty());
        let want = self.cfg.snippets.expansion && has_keywords && !self.demo;
        let config = expander_config(&self.cfg);
        match (&self.expander, want) {
            (Some(e), true) => e.set_config(config),
            (None, true) => {
                let store = self.snippets.clone().expect("checked");
                match Expander::spawn(config, store, || {
                    // {clipboard} comes from the live clipboard; the Eye's own UI never pastes secrets.
                    let mut ctx = SnippetContext::new();
                    if let Some(t) = sauron_clipboard::read_text() {
                        ctx = ctx.with_clipboard([t]);
                    }
                    ctx
                }) {
                    Ok(e) => {
                        self.expander = Some(e);
                        self.expander_problem = None;
                    }
                    Err(e) => {
                        log::error!("snippet expander: {e}");
                        if e.is_permission() && !self.awaiting_expander {
                            self.expander_problem = Some(format!("Snippets can't expand yet: {e}"));
                            self.await_expander_permission();
                        }
                    }
                }
            }
            (Some(_), false) => {
                if let Some(e) = self.expander.take() {
                    e.stop();
                }
            }
            (None, false) => {}
        }
    }

    /// Starts the expander as soon as the user has allowed it, without a restart.
    fn await_expander_permission(&mut self) {
        if std::mem::replace(&mut self.awaiting_expander, true) {
            return;
        }
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let spawned = std::thread::Builder::new().name("sauron-await-permission".into()).spawn(move || {
            while !sauron_snippets::expander::permission_granted() {
                std::thread::sleep(Duration::from_secs(3));
            }
            let _ = tx.send(Signal::ExpanderAllowed);
            ctx.request_repaint();
        });
        self.awaiting_expander = spawned.is_ok();
    }

    /// Whether the system lets Sauron work in other apps, for which macOS wants the
    /// Accessibility permission. If not, says what to do and lets macOS show its own dialog.
    fn may_control_apps(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        if !sauron_mac::permissions::accessibility() {
            self.ask_for_accessibility(sauron_mac::Error::NotTrusted.to_string(), self.unattended);
            return false;
        }
        true
    }

    /// `unattended`: see [`Origin`]; then it only says what is missing.
    #[cfg(target_os = "macos")]
    fn ask_for_accessibility(&mut self, why: String, unattended: bool) {
        self.tell(why);
        if !self.demo && !unattended {
            sauron_mac::permissions::prompt_accessibility();
        }
    }

    /// Tells the user what went wrong: now if the Eye is open, else when it opens next.
    fn tell(&mut self, what: String) {
        if self.is_open() {
            self.toast(what, self.palette.warn, 8.0);
        } else {
            self.problem = Some((what, Instant::now()));
        }
    }

    /// Whether the user has the Eye in front of them, and it isn't about to close.
    fn is_open(&self) -> bool {
        self.visible && self.hide_at.is_none()
    }

    fn origin(&self) -> Origin {
        Origin { showing: self.is_open().then_some(self.showing), unattended: self.unattended }
    }

    /// Runs work on another app's window; one at a time, so a second Enter does nothing.
    fn run_job(&mut self, job: views::Job) {
        let origin = self.origin();
        if cfg!(windows) {
            // Answers at once, and Windows lets only the foreground window's thread hand over the foreground.
            self.job_done((job.run)(), job.then, origin);
            return;
        }
        if self.job.as_ref().is_some_and(|j| !j.is_finished()) {
            return;
        }
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.job = std::thread::Builder::new()
            .name("sauron-window-job".into())
            .spawn(move || {
                let _ = tx.send(Signal::JobDone((job.run)(), job.then, origin));
                ctx.request_repaint();
            })
            .ok();
    }

    fn job_done(&mut self, result: Result<(), views::JobError>, then: views::After, origin: Origin) {
        if let Err(e) = &result {
            log::warn!("{}", e.text);
            #[cfg(target_os = "macos")]
            if e.not_allowed {
                self.ask_for_accessibility(e.text.clone(), origin.unattended);
                return;
            }
        }
        if !self.is_open() || origin.showing != Some(self.showing) {
            // Usually the other app came to the front, which closed the Eye.
            if let (Err(e), None) = (result, origin.showing) {
                self.tell(e.text); // the Eye wasn't open in the first place
            }
            return;
        }
        match (result, then) {
            (Ok(()), views::After::Hide) => self.begin_hide(0.14, "window action"),
            (Ok(()), views::After::HideWithToast(t)) => self.apply_outcome(Outcome::HideWithToast(t)),
            (Ok(()), views::After::Minimized(window)) => {
                if let Some((view, _)) = self.views.last_mut() {
                    view.minimized(window);
                }
            }
            (Err(e), _) => self.toast(e.text, self.palette.warn, 3.5),
        }
    }

    /// Saves (`Some`) or removes an API key. The system may have to ask the user first, so not
    /// on this thread.
    fn change_ai_key(&mut self, provider: String, key: Option<String>) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let id = provider.clone();
        let spawned = std::thread::Builder::new().name("sauron-ai-key".into()).spawn(move || {
            let result = match &key {
                Some(k) => sauron_ai::secrets::set_key(&id, k),
                None => sauron_ai::secrets::delete_key(&id),
            };
            let _ = tx.send(Signal::AiKey { provider: id, saved: key.is_some(), result: result.map_err(|e| e.to_string()) });
            ctx.request_repaint();
        });
        if let Err(e) = spawned {
            self.settings.ai_key_done(provider, true, &Err(e.to_string()));
        }
    }

    /// Renders a snippet with positional argument values, then pastes or copies it.
    fn paste_snippet(&mut self, id: u64, args: Vec<String>, paste: bool) {
        if paste && !self.may_control_apps() {
            return;
        }
        let Some(store) = &self.snippets else { return };
        let Some(snippet) = store.get(id) else {
            self.toast("That snippet is gone", self.palette.warn, 2.0);
            return;
        };
        let template = Template::parse(&snippet.text);
        let mut ctx = SnippetContext::new().with_encoding(Encoding::None).with_snippet_lookup(store.snippet_lookup());
        if let Some(t) = sauron_clipboard::read_text() {
            ctx = ctx.with_clipboard([t]);
        }
        for (spec, value) in template.arguments().iter().zip(args) {
            let value = if value.is_empty() { spec.default.clone().unwrap_or_default() } else { value };
            ctx = ctx.with_argument(spec.name.clone(), value);
        }
        let rendered = template.render(&ctx);
        store.record_use(id);
        if paste {
            let target = self.prev_foreground;
            let opts = expander_config(&self.cfg).inject_options();
            self.begin_hide(0.14, "paste snippet");
            let _ = std::thread::Builder::new().name("sauron-paste".into()).spawn(move || {
                std::thread::sleep(Duration::from_millis(260));
                if let Some(h) = target
                    && let Err(e) = sauron_desktop::activate(h)
                {
                    log::debug!("paste: activate failed: {e}");
                }
                std::thread::sleep(Duration::from_millis(60));
                if let Err(e) = sauron_snippets::expander::paste_text(&rendered, &opts) {
                    log::warn!("paste snippet: {e}");
                }
            });
        } else {
            match sauron_clipboard::copy_text(&rendered.text, false) {
                Ok(()) => self.toast("Snippet copied", self.palette.ok, 1.0),
                Err(e) => self.toast(format!("Couldn't copy: {e}"), self.palette.danger, 3.0),
            }
            self.close_at = Some(self.eye.now() + 0.55);
        }
    }

    /// Runs an AI command on the selection of the window you came from.
    fn run_ai_command(&mut self, id: &str) {
        let Some(cmd) = self.ai_commands.iter().find(|c| c.id == id).cloned() else { return };
        if !self.ai_ready {
            self.open_launcher();
            self.toast("Add an AI key first (Settings → Features → AI)", self.palette.warn, 3.0);
            return;
        }
        #[cfg(target_os = "macos")]
        if !sauron_mac::permissions::accessibility() {
            self.open_launcher(); // where it says why nothing happens
        }
        if !self.may_control_apps() {
            return;
        }
        let target = self.prev_foreground;
        let origin = self.origin();
        if cfg!(windows) {
            let selection = platform::selection::capture(target);
            self.open_launcher();
            self.ask_about_selection(&cmd.id, selection);
            return;
        }
        // The other app has to answer, which can take a second.
        if std::mem::replace(&mut self.reading_selection, true) {
            return;
        }
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let spawned = std::thread::Builder::new().name("sauron-selection".into()).spawn(move || {
            let _ = tx.send(Signal::Selection(cmd.id, platform::selection::capture(target), origin));
            ctx.request_repaint();
        });
        self.reading_selection = spawned.is_ok();
    }

    /// Opens the chat for an AI command, now that the selection it is about is known.
    fn ask_about_selection(&mut self, id: &str, selection: Result<String, String>) {
        let Some(cmd) = self.ai_commands.iter().find(|c| c.id == id).cloned() else { return };
        let selection = match selection {
            Ok(text) => text,
            Err(why) => {
                self.toast(why, self.palette.warn, 5.0);
                return;
            }
        };
        let rendered = Template::parse(&cmd.prompt_template).render(&SnippetContext::new().with_encoding(Encoding::None).with_selection(selection));
        match self.ai_chat(Some(rendered.text)) {
            Some(v) => self.push_view(Box::new(v.with_system(sauron_ai::COMMAND_SYSTEM_PROMPT))),
            None => self.toast("AI chats can't be stored right now (see the log)", self.palette.warn, 3.0),
        }
    }

    fn on_launchables(&mut self, d: launchables_provider::Discovered) {
        for (id, img) in d.icons {
            let tex = self.ctx.load_texture(format!("icon:{id}"), img, TextureOptions::LINEAR);
            self.icons.insert(id, tex);
        }
        if let Some(games) = d.games {
            self.games = games;
        }
        let Some(scripts) = d.scripts else {
            self.rebuild_catalog();
            return;
        };
        self.scripts = scripts.commands;
        if self.scripts.iter().any(|c| c.auto_refreshes()) {
            let refresher = self.refresher.get_or_insert_with(|| {
                let ctx = self.ctx.clone();
                InlineRefresher::new(RefresherOptions { notify: Some(std::sync::Arc::new(move || ctx.request_repaint())), ..Default::default() })
            });
            refresher.set_commands(self.scripts.clone());
        } else if let Some(r) = self.refresher.take() {
            r.stop();
        }
        self.rebuild_catalog();
    }

    /// Starts a script command; prompts for arguments first when it declares any.
    fn run_script(&mut self, id: String, args: Vec<String>) {
        let Some(cmd) = self.scripts.iter().find(|c| c.id == id).cloned() else {
            self.toast("That script is gone; rescanning", self.palette.warn, 2.0);
            self.reindex();
            return;
        };
        if args.is_empty() && !cmd.arguments.is_empty() {
            let specs = cmd
                .arguments
                .iter()
                .map(|a| views::prompts::ArgSpec {
                    placeholder: if a.placeholder.is_empty() { "value".into() } else { a.placeholder.clone() },
                    optional: a.optional,
                    secret: matches!(a.kind, sauron_launchables::scripts::ArgumentKind::Password),
                    options: a.data.iter().map(|d| (d.title.clone(), d.value.clone())).collect(),
                })
                .collect();
            self.push_view(Box::new(views::prompts::ArgsPrompt::new(views::prompts::PromptTarget::Script(cmd.id.clone()), cmd.title.clone(), specs)));
            return;
        }
        let ctx = self.ctx.clone();
        let opts = RunOptions::new().timeout(Duration::from_secs(120)).notify(std::sync::Arc::new(move || ctx.request_repaint()));
        let mode = cmd.effective_mode();
        match sauron_launchables::scripts::run(&cmd, &args, opts) {
            Ok(handle) => {
                match mode {
                    OutputMode::FullOutput => self.push_view(Box::new(views::output::OutputView::running(cmd.id.clone(), args.clone(), cmd.title.clone()))),
                    OutputMode::Compact | OutputMode::Inline => self.toast(format!("Running {}…", cmd.title), self.palette.text_secondary, 30.0),
                    OutputMode::Silent => self.begin_hide(0.14, "script"),
                }
                self.script_runs.push(ScriptRun { handle, cmd, mode });
            }
            Err(e) => self.toast(format!("Couldn't run {}: {e}", cmd.title), self.palette.danger, 5.0),
        }
    }

    fn poll_scripts(&mut self) {
        let mut done = Vec::new();
        for (i, run) in self.script_runs.iter().enumerate() {
            if let Some(result) = run.handle.try_result() {
                done.push((i, result));
            }
        }
        for (i, result) in done.into_iter().rev() {
            let run = self.script_runs.remove(i);
            let ok = result.success();
            let summary = if ok {
                result.last_line().unwrap_or_else(|| "Done".into())
            } else if result.timed_out {
                format!("{} timed out", run.cmd.title)
            } else {
                result.error_line().unwrap_or_else(|| format!("{} failed (exit {:?})", run.cmd.title, result.exit_code))
            };
            match run.mode {
                OutputMode::FullOutput => {
                    let mut text = result.stdout.clone();
                    if !result.stderr.trim().is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&result.stderr);
                    }
                    for (v, _) in self.views.iter_mut() {
                        if let Some(out) = v.as_any_mut().and_then(|a| a.downcast_mut::<views::output::OutputView>())
                            && out.script_id() == run.cmd.id
                            && out.is_running()
                        {
                            out.finish(text.clone(), ok);
                        }
                    }
                }
                OutputMode::Compact => {
                    let color = if ok { self.palette.ok } else { self.palette.warn };
                    self.toast(summary, color, if ok { 3.0 } else { 6.0 });
                }
                OutputMode::Silent => {
                    if !ok {
                        self.toast(summary, self.palette.warn, 6.0);
                    }
                }
                OutputMode::Inline => {
                    if let Some(r) = &self.refresher {
                        r.refresh(&run.cmd.id);
                    }
                    self.toast(summary, if ok { self.palette.ok } else { self.palette.warn }, 3.0);
                }
            }
        }
        if let Some(r) = &self.refresher
            && r.generation() != self.refresher_gen
        {
            self.refresher_gen = r.generation();
            self.rebuild_catalog();
        }
    }

    fn on_signal(&mut self, sig: Signal) {
        let now = self.eye.now();
        match sig {
            Signal::Hotkey(action) => match action {
                HotkeyAction::Summon => {
                    if now - self.last_toggle < 0.2 {
                        return;
                    }
                    self.last_toggle = now;
                    if self.is_open() {
                        self.begin_hide(0.11, "toggle");
                    } else {
                        self.show(Mode::Launcher);
                    }
                }
                HotkeyAction::Settings => {
                    if self.is_open() && self.mode == Mode::Settings {
                        self.begin_hide(0.11, "settings toggle");
                    } else if self.is_open() {
                        self.enter_settings();
                    } else {
                        self.show(Mode::Settings);
                    }
                }
                HotkeyAction::PlayPause => self.media.send(MediaCmd::PlayPause),
                HotkeyAction::NextTrack => self.media.send(MediaCmd::Next),
                HotkeyAction::PrevTrack => self.media.send(MediaCmd::Prev),
                HotkeyAction::VolumeUp => self.media.send(MediaCmd::KeyVolumeUp),
                HotkeyAction::VolumeDown => self.media.send(MediaCmd::KeyVolumeDown),
                HotkeyAction::Mute => self.media.send(MediaCmd::KeyMute),
            },
            Signal::Summon => {
                let links = platform::deeplink::take_pending();
                if !links.is_empty() {
                    self.spare_summons = (links.len() - 1, now);
                    for url in links {
                        self.handle_deeplink(&url);
                    }
                    return;
                }
                let (spare, since) = self.spare_summons;
                if spare > 0 && now - since < 1.0 {
                    self.spare_summons.0 -= 1; // from a link that has been dealt with already
                    return;
                }
                if !self.is_open() {
                    let mode = if std::mem::take(&mut self.pending_settings) { Mode::Settings } else { Mode::Launcher };
                    self.show(mode);
                }
            }
            Signal::OpenSettings => {
                if self.is_open() {
                    self.enter_settings();
                } else {
                    self.show(Mode::Settings);
                }
            }
            Signal::OpenConfig => self.open_config(),
            Signal::OpenFolder => shell::open(&paths::data_dir().to_string_lossy()),
            Signal::Reload => self.reload(),
            Signal::ToggleAutostart => {
                self.cfg.launch_at_login = !self.cfg.launch_at_login;
                self.apply_autostart();
                self.mark_dirty();
            }
            Signal::RunItem(id) => self.run_by_id(&id),
            Signal::Toast(msg, ok) => {
                let color = if ok { self.palette.ok } else { self.palette.warn };
                self.toast(msg, color, if ok { 2.0 } else { 6.0 });
            }
            Signal::RunWorkflow(id) => self.run_workflow(&id),
            Signal::WorkflowEffect(effect) => self.apply_effect(effect),
            Signal::WorkflowDone(name, result, ok) => {
                log::info!("automation {name:?}: {result}");
                if self.visible {
                    let color = if ok { self.palette.ok } else { self.palette.warn };
                    self.toast(format!("{name}: {result}"), color, if ok { 2.0 } else { 6.0 });
                }
                self.rebuild_catalog();
            }
            Signal::JobDone(result, then, origin) => self.job_done(result, then, origin),
            Signal::Selection(id, selection, origin) => {
                self.reading_selection = false;
                if origin.showing.is_some_and(|n| !self.is_open() || n != self.showing) {
                    return; // closed meanwhile
                }
                if self.is_open() {
                    // Copying there may have brought the other app to the front; the answer opens here.
                    #[cfg(target_os = "macos")]
                    if let Some(w) = &self.win {
                        self.seen_focus = false;
                        w.focus();
                    }
                }
                self.open_launcher();
                self.ask_about_selection(&id, selection);
            }
            #[cfg(target_os = "macos")]
            Signal::Problem(platform::Problem::NoMediaKeys) => {
                if !std::mem::replace(&mut self.explained_media_keys, true) {
                    let why = "Play and skip need a permission: allow Sauron under System Settings → Privacy & Security → Accessibility";
                    self.ask_for_accessibility(why.into(), false);
                }
            }
            #[cfg(target_os = "macos")]
            Signal::Problem(platform::Problem::Failed(what)) => {
                // macOS asks only once whether Sauron may control an app, and then remembers a "no".
                // Longer ago than this, the user has given up on it.
                let by_hand = self.system_asked_at.take().is_some_and(|t| t.elapsed() < Duration::from_secs(150));
                if by_hand && what == sauron_mac::script::NOT_AUTHORIZED {
                    use sauron_mac::permissions::{Pane, open_settings};
                    if let Err(e) = open_settings(Pane::Automation) {
                        log::warn!("{e}");
                    }
                }
                self.tell(what);
            }
            #[cfg(target_os = "macos")]
            Signal::Activated => {
                // Right after closing it is macOS sorting out who comes next, not the user.
                if self.cfg.show_in_taskbar && !self.visible && self.closed_at.elapsed() > Duration::from_secs(1) {
                    self.show(Mode::Launcher);
                }
            }
            Signal::AiKey { provider, saved, result } => {
                self.settings.ai_key_done(provider, saved, &result);
                self.apply_features();
            }
            Signal::ExpanderAllowed => {
                self.awaiting_expander = false;
                self.expander_problem = None;
                self.apply_expander();
            }
            Signal::ToggleTaskbar => {
                self.cfg.show_in_taskbar = !self.cfg.show_in_taskbar;
                self.apply_taskbar();
                self.mark_dirty();
            }
            Signal::Quit => {
                self.save_frecency();
                self.flush_config();
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn show(&mut self, mode: Mode) {
        log::debug!("show {mode:?}");
        self.showing += 1;
        self.hide_at = None;
        self.close_at = None;
        self.mode = mode;
        self.query = self.pending_query.take().unwrap_or_default();
        self.cursor_to_end = !self.query.is_empty();
        self.results.clear();
        self.results_key = None;
        self.selected = 0;
        self.scroll = 0;
        self.show_recents = false;
        self.action_panel = None;
        self.confirm = None;
        self.panel_t = 0.0;
        self.seen_focus = false;
        self.last_pointer = None;
        self.pointer_active_until = 0.0;
        self.drop_views();
        if std::mem::take(&mut self.demo_view) {
            // Dev aid: render the view framework without a backend.
            let q = std::mem::take(&mut self.query);
            self.push_view(Box::new(views::prompts::AliasPrompt::new("app:demo".into(), "Visual Studio Code".into(), None)));
            self.query = q;
            self.cursor_to_end = true;
        }
        let start_view = self.start_view.take().and_then(|name| match name.as_str() {
            "ai" => Some(ViewKind::AiChat),
            "clipboard" => Some(ViewKind::ClipboardHistory),
            "snippets" => Some(ViewKind::Snippets),
            "windows" => Some(ViewKind::SwitchWindows),
            "files" => Some(ViewKind::SearchFiles),
            "performance" | "perf" => Some(ViewKind::Performance),
            "closeapps" | "close-apps" | "close" => Some(ViewKind::CloseApps),
            _ => None,
        });
        if let Some(kind) = start_view {
            let q = std::mem::take(&mut self.query);
            match self.make_view(kind) {
                Ok(v) => self.push_view(v),
                Err(why) => log::warn!("--view {kind:?}: {why}"),
            }
            self.query = q;
            self.cursor_to_end = true;
        }
        if let Some(question) = self.start_ask.take()
            && let Some(v) = self.ai_view(Some(question))
        {
            self.push_view(v);
        }
        if let Some(w) = &self.win {
            let fg = platform::window::foreground_hwnd();
            if fg != w.hwnd() {
                self.prev_foreground = fg;
            }
            w.show_on_cursor_monitor(WIN_W, WIN_H);
        }
        self.visible = true;
        self.eye.summon();
        self.shown_at = self.eye.now();
        // Something from hours ago would only confuse.
        let recent = self.problem.take().filter(|(_, at)| at.elapsed() < Duration::from_secs(15 * 60));
        if let Some(problem) = recent.map(|(what, _)| what).or_else(|| self.expander_problem.take()) {
            self.toast(problem, self.palette.warn, 8.0);
        }
        self.media.set_active(true);
        if self.last_index.elapsed() > REINDEX_AFTER {
            self.reindex();
        }
        self.ctx.request_repaint();
    }

    /// Opens the Eye if it is closed, and leaves Settings if they are open.
    fn open_launcher(&mut self) {
        if !self.is_open() {
            self.show(Mode::Launcher);
        } else if self.mode == Mode::Settings {
            self.leave_settings();
        }
    }

    fn enter_settings(&mut self) {
        self.mode = Mode::Settings;
        self.action_panel = None;
        self.confirm = None;
    }

    fn leave_settings(&mut self) {
        self.stop_recording();
        self.apply_typed();
        self.mode = Mode::Launcher;
        self.cursor_to_end = true;
    }

    fn begin_hide(&mut self, secs: f64, why: &str) {
        if self.hide_at.is_some() || !self.visible {
            return;
        }
        log::debug!("begin_hide: {why}");
        self.eye.close(secs);
        self.hide_at = Some(self.eye.now() + secs);
        self.action_panel = None;
    }

    /// `already_away`: Windows minimised us itself (taskbar click, Win+D).
    fn finish_hide(&mut self, already_away: bool) {
        log::debug!("finish_hide");
        self.hide_at = None;
        self.blur_hide_at = None;
        self.close_at = None;
        self.visible = false;
        if !already_away && let Some(w) = &self.win {
            w.hide(self.cfg.show_in_taskbar);
        }
        #[cfg(target_os = "macos")]
        {
            self.closed_at = Instant::now();
        }
        self.stop_recording();
        self.apply_typed();
        // A prompt that listens for a shortcut holds back the hotkeys, the one for the Eye included.
        // The other views stay until the next opening, since an AI answer may still be coming in.
        let recording = self.views.iter().any(|(v, _)| v.captures_keys());
        self.views.retain(|(v, _)| !v.captures_keys());
        if recording {
            self.apply_shortcuts();
        }
        self.media.set_active(false);
        self.query.clear();
        self.results.clear();
        self.results_key = None;
        self.save_frecency();
        self.flush_config();
    }

    fn save_frecency(&mut self) {
        if self.frecency_dirty {
            self.frecency.save();
            self.frecency_dirty = false;
        }
    }

    fn flush_config(&mut self) {
        if self.save_at.take().is_some()
            && let Err(e) = config::save(&self.cfg)
        {
            log::warn!("{e}");
        }
    }

    fn toast(&mut self, text: impl Into<String>, color: Color32, secs: f64) {
        self.toast = Some(Toast { text: text.into(), color, until: self.eye.now() + secs });
    }

    fn open_config(&mut self) {
        self.flush_config();
        config::ensure_file();
        shell::open(&paths::config_file().to_string_lossy());
    }

    fn reload(&mut self) {
        match config::load() {
            Ok(cfg) => {
                self.cfg = cfg;
                self.apply_theme();
                self.apply_shortcuts();
                self.stats.set_enabled(self.cfg.widgets.stats);
                self.eye.reload_art(&self.ctx);
                self.rebuild_catalog();
                match self.settings.errors.get(&HotkeyAction::Summon).cloned() {
                    Some(e) => self.toast(format!("Summon shortcut: {e}"), self.palette.warn, 6.0),
                    None => self.toast("Config reloaded", self.palette.ok, 1.6),
                }
            }
            Err(e) => self.toast(e, self.palette.danger, 8.0),
        }
    }

    /// Pushes feature settings (clipboard, snippets, files, scripts, AI) to their backends.
    fn apply_features(&mut self) {
        self.ai.set_providers(ai_providers(&self.cfg));
        self.ai_ready = ai_is_ready(&self.cfg);
        match (&self.clipboard, self.cfg.clipboard.enabled) {
            (Some(h), true) => h.set_config(clipboard_config(&self.cfg)),
            (None, true) => self.clipboard = spawn_clipboard(&self.cfg, self.demo),
            (Some(_), false) => self.clipboard = None, // dropping the last handle flushes and stops the monitor
            (None, false) => {}
        }
        self.apply_expander();
        match (&self.files, self.cfg.files.enabled) {
            (Some(f), true) => f.set_config(files_config(&self.cfg)),
            (None, true) => self.files = spawn_files(&self.cfg),
            (Some(f), false) => {
                f.shutdown();
                self.files = None;
            }
            (None, false) => {}
        }
        self.reindex();
    }

    fn ai_view(&self, question: Option<String>) -> Option<Box<dyn View>> {
        self.ai_chat(question).map(|v| Box::new(v) as Box<dyn View>)
    }

    fn ai_chat(&self, question: Option<String>) -> Option<views::ai::AiChatView> {
        let store = self.ai_store.clone()?;
        Some(views::ai::AiChatView::new(self.ai.clone(), store, &self.cfg.ai, question, self.palette))
    }

    /// Runs `test_connection` for the configured AI provider off the UI thread.
    fn test_ai_connection(&mut self) {
        let client = self.ai.clone();
        let provider = self.cfg.ai.provider.clone();
        let label = client.provider(&provider).map(|p| p.display_name).unwrap_or_else(|| provider.clone());
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.toast(format!("Testing {label}…"), self.palette.text_secondary, 10.0);
        let _ = std::thread::Builder::new().name("sauron-ai-test".into()).spawn(move || {
            let result = client.test_connection(&provider);
            let _ = tx.send(match result {
                Ok(()) => Signal::Toast(format!("{label} is ready"), true),
                Err(e) => Signal::Toast(format!("{label}: {e}"), false),
            });
            ctx.request_repaint();
        });
    }

    fn apply_theme(&mut self) {
        self.palette = Palette::from_config(&self.cfg.theme);
        theme::apply_visuals(&self.ctx, &self.palette);
    }

    /// Applies feature settings that were typed or dragged, once the user is done with them.
    fn apply_typed(&mut self) {
        if std::mem::take(&mut self.unapplied) {
            self.apply_features();
        }
    }

    fn apply_shortcuts(&mut self) {
        if self.demo {
            return; // see Options::demo
        }
        let errors = self.hotkeys.apply(&self.cfg.shortcuts, &self.cfg.item_hotkeys);
        self.settings.errors = errors.actions;
        self.settings.item_errors = errors.items;
    }

    fn stop_recording(&mut self) {
        if self.settings.recording.take().is_some() {
            self.settings.notice = None;
            self.apply_shortcuts();
        }
    }

    fn page(&self) -> usize {
        self.cfg.max_results.clamp(1, 12)
    }

    fn select(&mut self, i: usize) {
        if i != self.selected {
            self.confirm = None;
        }
        self.selected = i;
        let rows = self.page();
        if i < self.scroll {
            self.scroll = i;
        } else if i >= self.scroll + rows {
            self.scroll = i + 1 - rows;
        }
    }

    fn refresh_results(&mut self) {
        let recents = self.query.trim().is_empty() && self.show_recents;
        let key = if recents { "\u{1}recents".to_owned() } else { self.query.clone() };
        let query_changed = self.results_key.as_deref() != Some(key.as_str());
        let files_gen = self.files.as_ref().map_or(0, |f| f.generation());
        if !query_changed && self.results_gen == self.catalog_gen && self.results_files_gen == files_gen {
            return;
        }
        let prev_id = self.results.get(self.selected).map(|i| i.id.clone());
        self.results_key = Some(key);
        self.results_gen = self.catalog_gen;
        self.results_files_gen = files_gen;

        let q = self.query.trim().to_owned();
        let mut out = Vec::new();
        if q.is_empty() {
            if recents {
                // Favourites (in the user's order), then most-used.
                out = self
                    .cfg
                    .favorites
                    .iter()
                    .filter_map(|id| self.catalog.iter().find(|i| &i.id == id).cloned())
                    .collect();
                out.extend(Searcher::recents(&self.catalog, &self.frecency, 30).into_iter().filter(|i| !i.favorite));
            }
        } else {
            self.show_recents = false;
            out.extend(web::alias_item(&q, &self.cfg.quicklinks));
            out.extend(web::url_item(&q));
            out.extend(web::path_item(&q));
            let ranked = self.searcher.rank(&q, &self.catalog, &self.frecency, 60);
            match self.calc.eval(&q).map(|ans| Calc::item(&q, &ans)) {
                Some(c) if Calc::is_explicit(&q) || ranked.is_empty() => {
                    out.push(c);
                    out.extend(ranked);
                }
                Some(c) => {
                    let mut it = ranked.into_iter();
                    out.extend(it.next());
                    out.push(c);
                    out.extend(it);
                }
                None => out.extend(ranked),
            }
            if self.cfg.files.in_root_search
                && q.chars().count() >= 2
                && let Some(files) = &self.files
            {
                for hit in files.search(&q, 4) {
                    out.push(file_item(&hit));
                }
            }
            if self.cfg.ai.enabled && self.ai_ready && q.chars().count() >= 3 {
                out.push(
                    Item::new("dyn:ask-ai", format!("Ask AI: “{q}”"), Kind::Ai, Icon::Glyph("✨", Tone::Ember))
                        .subtitle("Answer streams into AI Chat")
                        .action(crate::search::ActionEntry::new("Ask", Action::AskAi(q.clone()))),
                );
            }
            out.extend(web::fallback_items(&q, &self.cfg));
        }
        self.results = out;

        if query_changed {
            self.selected = 0;
            self.scroll = 0;
            self.confirm = None;
            self.action_panel = None;
            if !q.is_empty() {
                self.eye.pulse();
            }
        } else {
            // The catalog changed underneath (apps/icons finished loading). Keep the
            // user's pick if they moved off the top; otherwise show the new best match.
            let keep = if self.selected == 0 {
                0
            } else {
                prev_id.and_then(|id| self.results.iter().position(|i| i.id == id)).unwrap_or(0)
            };
            self.scroll = 0;
            self.selected = 0;
            self.select(keep);
        }
    }

    fn run(&mut self, idx: usize, action_idx: usize) {
        let Some(item) = self.results.get(idx).cloned() else { return };
        let Some(entry) = item.actions.get(action_idx).cloned() else { return };
        if item.confirm && action_idx == 0 && self.confirm.as_deref() != Some(item.id.as_str()) {
            self.confirm = Some(item.id.clone());
            return;
        }
        self.confirm = None;
        let remember = |this: &mut Self| {
            if item.remembers() {
                this.frecency.record(&item.id, &this.query);
                this.frecency_dirty = true;
            }
        };
        const BLINK: f64 = 0.14;
        match entry.action {
            Action::SetQuery(q) => {
                self.query = q;
                self.cursor_to_end = true;
            }
            Action::ToggleFavorite(id) => {
                let now_fav = if let Some(pos) = self.cfg.favorites.iter().position(|f| *f == id) {
                    self.cfg.favorites.remove(pos);
                    false
                } else {
                    self.cfg.favorites.push(id);
                    true
                };
                self.rebuild_catalog();
                self.mark_dirty();
                let msg = if now_fav { "Added to Favorites (↓ on an empty bar)" } else { "Removed from Favorites" };
                self.toast(msg, self.palette.ok, 1.6);
            }
            Action::PromptAlias(id) => {
                let current = self.cfg.aliases.get(&id).cloned();
                self.push_view(Box::new(views::prompts::AliasPrompt::new(id, item.title.clone(), current)));
            }
            Action::PromptHotkey(id) => {
                let current = self.cfg.item_hotkeys.get(&id).map(|h| h.keys.clone());
                self.push_view(Box::new(views::prompts::HotkeyPrompt::new(id, item.title.clone(), current)));
            }
            Action::OpenView(kind) => {
                remember(self);
                match self.make_view(kind) {
                    Ok(v) => self.push_view(v),
                    Err(why) => self.toast(why, self.palette.warn, 3.0),
                }
            }
            Action::WindowLayout(id) => {
                remember(self);
                let Some(layout) = sauron_desktop::Layout::from_id(&id) else { return };
                match self.prev_foreground {
                    Some(hwnd) => {
                        let opts = sauron_desktop::LayoutOptions { gap: self.cfg.windows.gap, cycle: self.cfg.windows.cycle_halves };
                        self.run_job(views::Job::new("arrange that window", views::After::Hide, move || {
                            sauron_desktop::apply_layout(hwnd, layout, &opts)
                        }));
                    }
                    None => self.toast("Open Sauron from the window you want to arrange", self.palette.warn, 3.0),
                }
            }
            Action::Desktop(cmd) => {
                remember(self);
                // May wait up to 0.5 s for the user's modifier keys to come up.
                let run = move || {
                    use sauron_desktop::Direction;
                    match cmd {
                        crate::search::DesktopCmd::Next => sauron_desktop::switch_desktop(Direction::Right),
                        crate::search::DesktopCmd::Previous => sauron_desktop::switch_desktop(Direction::Left),
                        crate::search::DesktopCmd::New => sauron_desktop::new_desktop(),
                        crate::search::DesktopCmd::Close => sauron_desktop::close_desktop(),
                    }
                };
                if cfg!(target_os = "macos") {
                    // The Eye stays until it worked: macOS may want a permission or a setting changed first.
                    self.run_job(views::Job::new("switch desktops", views::After::Hide, run));
                    return;
                }
                self.begin_hide(BLINK, "action");
                let _ = std::thread::Builder::new().name("sauron-desktop".into()).spawn(move || {
                    if let Err(e) = run() {
                        log::warn!("desktop command {cmd:?}: {e}");
                    }
                });
            }
            Action::RunScript(id) => {
                remember(self);
                self.run_script(id, Vec::new());
            }
            Action::AiCommand(id) => {
                remember(self);
                self.run_ai_command(&id);
            }
            Action::RunWorkflow(id) => {
                remember(self);
                self.run_workflow(&id);
            }
            Action::OpenSettingsTab(tab) => {
                self.settings.tab = crate::settings::Tab::from_name(&tab);
                self.enter_settings();
            }
            Action::AskAi(question) => match self.ai_view(Some(question)) {
                Some(v) => self.push_view(v),
                None => self.toast("AI chats can't be stored right now (see the log)", self.palette.warn, 3.0),
            },
            Action::Copy(text) => {
                remember(self);
                match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
                    Ok(()) => self.toast("Copied to clipboard", self.palette.ok, 1.0),
                    Err(e) => self.toast(format!("Clipboard error: {e}"), self.palette.danger, 3.0),
                }
                self.close_at = Some(self.eye.now() + 0.55);
            }
            Action::ResetRanking(id) => {
                self.frecency.reset(&id);
                self.frecency_dirty = true;
                self.toast("Ranking reset", self.palette.ok, 1.4);
            }
            Action::Sauron(cmd) => match cmd {
                SauronCmd::Settings => self.enter_settings(),
                SauronCmd::OpenConfig => {
                    self.open_config();
                    self.begin_hide(BLINK, "action");
                }
                SauronCmd::ReloadConfig => self.reload(),
                SauronCmd::OpenDataFolder => {
                    shell::open(&paths::data_dir().to_string_lossy());
                    self.begin_hide(BLINK, "action");
                }
                SauronCmd::Quit => {
                    let _ = self.tx.send(Signal::Quit);
                }
            },
            Action::LaunchApp(id) => {
                remember(self);
                shell::launch_app(&id);
                self.begin_hide(BLINK, "action");
            }
            Action::RunAsAdmin(target) => {
                remember(self);
                shell::run_as_admin(&target);
                self.begin_hide(BLINK, "action");
            }
            Action::Open(target) => {
                remember(self);
                shell::open(&target);
                self.begin_hide(BLINK, "action");
            }
            Action::Edit(path) => {
                remember(self);
                shell::edit(&path);
                self.begin_hide(BLINK, "action");
            }
            Action::Reveal(path) => {
                remember(self);
                shell::reveal(&path);
                self.begin_hide(BLINK, "action");
            }
            Action::System(cmd) => {
                remember(self);
                #[cfg(target_os = "macos")]
                {
                    self.system_asked_at = (!self.unattended).then(Instant::now);
                }
                system::run(cmd);
                self.begin_hide(BLINK, "action");
            }
            Action::Gaming(cmd) => {
                remember(self);
                self.run_gaming(cmd);
            }
        }
    }

    // ── input ────────────────────────────────────────────────────────────

    fn handle_launcher_keys(&mut self, ctx: &egui::Context) {
        let (ctrl_enter, enter, esc, down, up, ctrl_n, ctrl_p, pgdn, pgup, tab, ctrl_k, ctrl_comma) = ctx.input_mut(|i| {
            (
                i.consume_key(PRIMARY, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::CTRL, Key::N),
                i.consume_key(Modifiers::CTRL, Key::P),
                i.consume_key(Modifiers::NONE, Key::PageDown),
                i.consume_key(Modifiers::NONE, Key::PageUp),
                i.consume_key(Modifiers::NONE, Key::Tab),
                i.consume_key(PRIMARY, Key::K),
                i.consume_key(PRIMARY, Key::Comma),
            )
        });

        if ctrl_comma {
            self.enter_settings();
            return;
        }

        if let Some(sel) = self.action_panel {
            let n = self.results.get(self.selected).map_or(0, |it| it.actions.len());
            if esc || ctrl_k || n == 0 {
                self.action_panel = None;
            } else if down || ctrl_n {
                self.action_panel = Some((sel + 1) % n);
            } else if up || ctrl_p {
                self.action_panel = Some((sel + n - 1) % n);
            } else if enter || ctrl_enter {
                self.action_panel = None;
                self.run(self.selected, sel);
            }
            return;
        }

        if esc {
            self.begin_hide(0.11, "escape");
            return;
        }
        let len = self.results.len();
        if (down || ctrl_n) && len == 0 && self.query.trim().is_empty() {
            self.show_recents = true;
            return;
        }
        // ↑ on an empty bar (or while browsing history at the top) recalls earlier searches.
        let browsing = self.history_pos.and_then(|i| self.frecency.history().get(i)).is_some_and(|h| *h == self.query);
        if up && (self.query.is_empty() || (browsing && self.selected == 0)) {
            let next = self.history_pos.map_or(0, |i| i + 1);
            if let Some(q) = self.frecency.history().get(next).cloned() {
                self.history_pos = Some(next);
                self.query = q;
                self.cursor_to_end = true;
            }
            return;
        }
        if !browsing {
            self.history_pos = None;
        }
        if len == 0 {
            return;
        }
        let page = self.page();
        if down || ctrl_n {
            self.select((self.selected + 1) % len);
        }
        if up || ctrl_p {
            self.select((self.selected + len - 1) % len);
        }
        if pgdn {
            self.select((self.selected + page).min(len - 1));
        }
        if pgup {
            self.select(self.selected.saturating_sub(page));
        }
        if ctrl_k {
            self.action_panel = Some(0);
        }
        if tab && let Some(item) = self.results.get(self.selected) {
            self.query = match &item.alias {
                Some(a) => format!("{a} "),
                None => item.title.clone(),
            };
            self.cursor_to_end = true;
        }
        if ctrl_enter {
            let idx = self.results.get(self.selected).and_then(|it| it.secondary_action()).unwrap_or(0);
            self.run(self.selected, idx);
        } else if enter {
            self.run(self.selected, 0);
        }
    }

    fn handle_settings_keys(&mut self, ctx: &egui::Context) {
        if let Some(action) = self.settings.recording {
            // Capture the next key press for the shortcut being recorded.
            if let Some((key, mods)) = ctx.input_mut(take_key_press) {
                let bare = !wording::has_modifier(mods);
                if key == Key::Escape && bare {
                    self.stop_recording();
                } else if matches!(key, Key::Backspace | Key::Delete) && bare {
                    action.spec_mut(&mut self.cfg.shortcuts).clear();
                    self.stop_recording();
                    self.mark_dirty();
                } else if let Some(spec) = spec_from_egui(key, mods) {
                    *action.spec_mut(&mut self.cfg.shortcuts) = spec;
                    self.stop_recording();
                    self.mark_dirty();
                } else {
                    self.settings.notice = Some(format!("Add {} (bare keys would hijack typing). F-keys work alone.", wording::MODIFIER_NAMES));
                }
            }
            return;
        }
        let (esc, ctrl_comma) =
            ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::Escape), i.consume_key(PRIMARY, Key::Comma)));
        if esc || ctrl_comma {
            self.leave_settings();
        }
    }

    /// Cmd+Q and Cmd+W close the Eye. Quitting is in the menu bar menu, because the hotkeys,
    /// automations and clipboard history would go with it.
    #[cfg(target_os = "macos")]
    fn handle_close_keys(&mut self, ctx: &egui::Context) {
        if self.settings.recording.is_some() || self.views.last().is_some_and(|(v, _)| v.captures_keys()) {
            return; // it may be the shortcut the user wants
        }
        if ctx.input_mut(|i| i.consume_key(PRIMARY, Key::Q) || i.consume_key(PRIMARY, Key::W)) {
            self.begin_hide(0.11, "close keys");
        }
    }

    fn mark_dirty(&mut self) {
        self.save_at = Some(self.eye.now() + 0.6);
    }

    // ── drawing ──────────────────────────────────────────────────────────

    fn draw_bar(&mut self, ui: &mut egui::Ui, bar: Rect, now: f64) {
        let p = self.palette;
        let painter = ui.painter().clone();
        let pulse = if self.cfg.eye.animate { 0.5 + 0.5 * ((now as f32) * TAU / 2.6).sin() } else { 0.5 };

        for i in 1..=4 {
            let e = i as f32 * 3.5;
            painter.rect_filled(bar.expand(e), 16.0 + e, alpha(p.eye_flame, (0.11 / i as f32) * (0.7 + 0.3 * pulse)));
        }
        painter.rect_filled(bar, 16.0, p.surface_bar);
        painter.rect_stroke(bar, 16.0, Stroke::new(1.0, lerp(p.border_glow, p.eye_flame_tip, pulse * 0.6)), StrokeKind::Inside);

        let ic = pos2(bar.left() + 28.0, bar.center().y);
        painter.circle_stroke(ic + vec2(-2.0, -2.0), 7.5, Stroke::new(2.0, p.accent));
        painter.line_segment([ic + vec2(3.5, 3.5), ic + vec2(8.5, 8.5)], Stroke::new(2.6, p.accent));

        let hint_left = keycaps_rtl(&painter, &p, pos2(bar.right() - 16.0, bar.center().y), &[PRIMARY_KEY, "K"]);

        // Breadcrumb chip for a pushed view ("Clipboard History ›").
        let mut text_left = bar.left() + 50.0;
        let (hint, crumb) = match self.views.last() {
            Some((v, _)) => (v.placeholder(), Some(v.title())),
            None => (HINT.to_owned(), None),
        };
        if let Some(crumb) = crumb {
            let font = FontId::new(12.5, FontFamily::Name(SEMIBOLD.into()));
            let g = painter.layout_no_wrap(crumb, font, p.accent_soft);
            let chip = Rect::from_min_size(pos2(text_left, bar.center().y - 13.0), vec2(g.size().x + 22.0, 26.0));
            painter.rect_filled(chip, 8.0, lerp(p.surface_selected, p.accent, 0.12));
            painter.rect_stroke(chip, 8.0, Stroke::new(1.0, alpha(p.accent, 0.45)), StrokeKind::Inside);
            painter.galley(pos2(chip.left() + 11.0, chip.center().y - g.size().y / 2.0), g, p.accent_soft);
            text_left = chip.right() + 12.0;
        }

        let te_rect = Rect::from_min_max(pos2(text_left, bar.top() + 6.0), pos2(hint_left - 12.0, bar.bottom() - 6.0));
        let id = Id::unique("sauron-bar");
        let edit = TextEdit::singleline(&mut self.query)
            .id(id)
            .frame(Frame::NONE)
            .margin(Margin::ZERO)
            .font(FontId::proportional(20.0))
            .text_color(p.text_primary)
            .hint_text(RichText::new(hint).color(p.text_muted).size(20.0))
            .align(Align2::LEFT_CENTER)
            .desired_width(te_rect.width());
        let resp = ui.put(te_rect, edit);
        if self.views.last().is_some_and(|(v, _)| v.captures_keys()) {
            // While it has the focus, macOS takes Option+N for the beginning of an ñ.
            resp.surrender_focus();
        } else if self.hide_at.is_none() && !resp.has_focus() {
            resp.request_focus();
        }
        if self.cursor_to_end {
            if let Some(mut state) = TextEdit::load_state(ui.ctx(), id) {
                let n = self.query.chars().count();
                state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(n))));
                TextEdit::store_state(ui.ctx(), id, state);
            }
            self.cursor_to_end = false;
        }
    }

    fn draw_icon(&self, painter: &Painter, icon: &Icon, title: &str, rect: Rect) {
        let p = &self.palette;
        match icon {
            Icon::App(id) => {
                if let Some(tex) = self.icons.get(id) {
                    painter.image(tex.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                } else {
                    painter.rect_filled(rect, 7.0, lerp(p.eye_base, p.eye_iris_mid, 0.35));
                    let letter: String = title.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                    painter.text(rect.center(), Align2::CENTER_CENTER, letter, FontId::new(14.0, FontFamily::Name(SEMIBOLD.into())), p.text_primary);
                }
            }
            Icon::Glyph(_, tone) | Icon::Text(_, tone) => {
                let g: &str = match icon {
                    Icon::Glyph(g, _) => g,
                    Icon::Text(s, _) => s.as_str(),
                    Icon::App(_) => unreachable!(),
                };
                let bg = match tone {
                    Tone::Steel => lerp(p.eye_base, p.eye_iris_mid, 0.45),
                    Tone::Ember => lerp(p.eye_deep, p.accent, 0.55),
                    Tone::Danger => lerp(p.eye_deep, p.danger, 0.5),
                };
                painter.rect_filled(rect, 7.0, bg);
                painter.text(rect.center(), Align2::CENTER_CENTER, g, FontId::proportional(14.0), p.text_primary);
            }
        }
    }

    fn draw_results(&mut self, ui: &mut egui::Ui, panel: Rect, rows: usize, interactive: bool, pointer_moved: bool) {
        let p = self.palette;
        let painter = ui.painter().with_clip_rect(panel.expand(1.0));
        painter.rect_filled(panel, 16.0, p.surface_panel);
        painter.rect_stroke(panel, 16.0, Stroke::new(1.0, p.border_subtle), StrokeKind::Inside);

        let mut hovered = None;
        let mut clicked = None;
        for vi in 0..rows {
            let idx = self.scroll + vi;
            let Some(item) = self.results.get(idx) else { break };
            let row = Rect::from_min_size(pos2(panel.left() + 6.0, panel.top() + 5.0 + vi as f32 * ROW_H), vec2(panel.width() - 12.0, ROW_H));
            if row.top() > panel.bottom() {
                break;
            }
            if interactive && self.action_panel.is_none() {
                let resp = ui.interact(row.intersect(panel), Id::unique(("sauron-row", vi)), Sense::click());
                if resp.hovered() && pointer_moved {
                    hovered = Some(idx);
                }
                if resp.clicked() {
                    clicked = Some(idx);
                }
            }

            if idx == self.selected {
                painter.rect_filled(row, 10.0, p.surface_selected);
                painter.rect_filled(Rect::from_center_size(pos2(row.left() + 3.0, row.center().y), vec2(3.0, 20.0)), 2.0, p.accent);
            }

            let icon_rect = Rect::from_center_size(pos2(row.left() + 28.0, row.center().y), vec2(26.0, 26.0));
            self.draw_icon(&painter, &item.icon, &item.title, icon_rect);

            let confirming = self.confirm.as_deref() == Some(item.id.as_str());
            let (label, label_col) = if confirming {
                (format!("Press {ENTER_KEY} again to confirm"), p.warn)
            } else if item.favorite {
                (format!("★ {}", item.kind.label()), p.accent_soft)
            } else {
                (item.kind.label().to_owned(), p.text_muted)
            };
            let label_g = painter.layout_no_wrap(label, FontId::proportional(12.0), label_col);
            let label_x = row.right() - 14.0 - label_g.size().x;
            painter.galley(pos2(label_x, row.center().y - label_g.size().y / 2.0), label_g, label_col);

            let text_left = icon_rect.right() + 12.0;
            let max_w = (label_x - 18.0 - text_left).max(40.0);
            let (font, col) = if item.kind == Kind::Calculator {
                (FontId::new(16.0, FontFamily::Name(SEMIBOLD.into())), p.accent_soft)
            } else {
                (FontId::proportional(15.0), p.text_primary)
            };
            let job = title_job(&item.title, &item.highlights, font, col, p.accent, &item.subtitle, p.text_muted, max_w);
            let g = painter.layout_job(job);
            painter.galley(pos2(text_left, row.center().y - g.size().y / 2.0), g, col);
        }

        let fy = panel.bottom() - FOOTER_H;
        if fy > panel.top() + 6.0 {
            painter.line_segment([pos2(panel.left() + 1.0, fy), pos2(panel.right() - 1.0, fy)], Stroke::new(1.0, p.border_subtle));
            let cy = fy + FOOTER_H / 2.0;
            if let Some(item) = self.results.get(self.selected) {
                let mut x = panel.left() + 16.0;
                if let Some(a0) = item.actions.first() {
                    x = hint_ltr(&painter, &p, x, cy, &[ENTER_KEY], &a0.label) + 16.0;
                }
                if let Some(a1) = item.secondary_action().and_then(|i| item.actions.get(i)) {
                    hint_ltr(&painter, &p, x, cy, &[PRIMARY_KEY, ENTER_KEY], &a1.label);
                }
            }
            let left = keycaps_rtl(&painter, &p, pos2(panel.right() - 14.0, cy), &[PRIMARY_KEY, "K"]);
            let g = painter.layout_no_wrap("Actions".to_owned(), FontId::proportional(12.0), p.text_muted);
            painter.galley(pos2(left - 6.0 - g.size().x, cy - g.size().y / 2.0), g, p.text_muted);
        }

        if let Some(i) = hovered {
            self.select(i);
        }
        if let Some(i) = clicked {
            self.select(i);
            self.run(i, 0);
        }
    }

    fn draw_action_panel(&mut self, ui: &mut egui::Ui, panel: Rect, sel: usize) -> Rect {
        let p = self.palette;
        let Some(item) = self.results.get(self.selected) else { return Rect::NOTHING };
        let n = item.actions.len();
        let w = 300.0;
        let h = n as f32 * ACTION_ROW_H + 44.0;
        let rect = Rect::from_min_size(pos2(panel.right() - w - 10.0, panel.bottom() - FOOTER_H - h - 6.0), vec2(w, h));
        let painter = ui.painter().clone();
        painter.rect_filled(rect.expand(8.0), 18.0, alpha(p.bg_void, 0.45));
        painter.rect_filled(rect, 12.0, p.surface_bar);
        painter.rect_stroke(rect, 12.0, Stroke::new(1.0, p.border_glow), StrokeKind::Inside);

        let title = painter.layout(item.title.clone(), FontId::proportional(12.0), p.text_muted, w - 28.0);
        painter.galley(pos2(rect.left() + 14.0, rect.top() + 12.0), title, p.text_muted);

        let mut clicked = None;
        for (i, a) in item.actions.iter().enumerate() {
            let row = Rect::from_min_size(pos2(rect.left() + 6.0, rect.top() + 36.0 + i as f32 * ACTION_ROW_H), vec2(w - 12.0, ACTION_ROW_H - 2.0));
            if ui.interact(row, Id::unique(("sauron-action", i)), Sense::click()).clicked() {
                clicked = Some(i);
            }
            if i == sel {
                painter.rect_filled(row, 8.0, p.surface_selected);
            }
            let col = if a.destructive { p.danger } else { p.text_primary };
            let g = painter.layout_no_wrap(a.label.clone(), FontId::proportional(14.0), col);
            painter.galley(pos2(row.left() + 12.0, row.center().y - g.size().y / 2.0), g, col);
            let keys: &[&str] = if i == 0 {
                &[ENTER_KEY]
            } else if Some(i) == item.secondary_action() {
                &[PRIMARY_KEY, ENTER_KEY]
            } else {
                &[]
            };
            if !keys.is_empty() {
                keycaps_rtl(&painter, &p, pos2(row.right() - 10.0, row.center().y), keys);
            }
        }
        if let Some(i) = clicked {
            self.action_panel = None;
            self.run(self.selected, i);
        }
        rect
    }

    /// Now Playing + System cards; returns their rects (for outside-click detection).
    fn draw_widgets(&mut self, ui: &mut egui::Ui, center_x: f32, opacity: f32, interactive: bool) -> Vec<Rect> {
        let (media_rect, stats_rect) = widgets::layout(&self.cfg.widgets, center_x, WIDGETS_TOP, BAR_W);
        let p = self.palette;
        if let Some(r) = media_rect {
            let state = self.media.state();
            if state.art_id != self.media_art_id {
                self.media_art_id = state.art_id;
                self.media_art = state.art.as_ref().map(|img| ui.ctx().load_texture("sauron-media-art", (**img).clone(), TextureOptions::LINEAR));
            }
            let cmds = widgets::media_card(ui, r, &p, &state, self.media_art.as_ref(), opacity, interactive);
            for cmd in cmds {
                match cmd {
                    MediaCmd::SetVolume(v) => self.media.patch(|s| {
                        s.volume = v;
                        s.muted = false;
                    }),
                    MediaCmd::PlayPause => self.media.patch(|s| s.playing = !s.playing),
                    MediaCmd::ToggleMute => self.media.patch(|s| s.muted = !s.muted),
                    _ => {}
                }
                self.media.send(cmd);
            }
        }
        if let Some(r) = stats_rect {
            widgets::stats_card(ui, r, &p, &self.stats.snapshot(), &self.cfg.widgets, opacity);
            if interactive {
                let resp = ui.interact(r, Id::unique("sauron-stats-card"), Sense::click()).on_hover_text("Open Performance: which programs use the most CPU, memory and GPU");
                if resp.clicked()
                    && self.views.is_empty()
                    && let Ok(v) = self.make_view(ViewKind::Performance)
                {
                    self.push_view(v);
                }
            }
        }
        media_rect.into_iter().chain(stats_rect).collect()
    }

    fn draw_toast(&mut self, ui: &egui::Ui, anchor: Pos2, now: f64) {
        let Some(t) = &self.toast else { return };
        if now > t.until {
            self.toast = None;
            return;
        }
        let p = self.palette;
        let fade = (((t.until - now) / 0.25).min(1.0) as f32).max(0.0);
        let painter = ui.painter();
        let g = painter.layout(t.text.clone(), FontId::proportional(13.5), alpha(p.text_primary, fade), 560.0);
        let size = g.size() + vec2(40.0, 14.0);
        let r = Rect::from_center_size(pos2(anchor.x, anchor.y - size.y / 2.0), size);
        painter.rect_filled(r, 12.0, p.surface_bar.gamma_multiply(fade));
        painter.rect_stroke(r, 12.0, Stroke::new(1.0, alpha(t.color, fade)), StrokeKind::Inside);
        painter.circle_filled(pos2(r.left() + 16.0, r.center().y), 3.5, alpha(t.color, fade));
        painter.galley(pos2(r.left() + 28.0, r.top() + 7.0), g, p.text_primary);
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui, screen: Rect, center: Pos2, now: f64) {
        let p = self.palette;
        let frame = EyeFrame {
            center,
            scale: 1.0,
            dim: 1.0,
            look_at: ui.input(|i| i.pointer.hover_pos()).filter(|_| self.cfg.eye.follow_cursor),
            intensity: self.cfg.eye.intensity,
            animate: self.cfg.eye.animate,
            sparks: self.cfg.eye.sparks,
        };
        self.eye.paint(ui.painter(), &p, &frame);

        let rect = screen.shrink2(vec2(40.0, 34.0));
        let changes = self.settings.draw(ui, rect, &mut self.cfg, &p);
        if changes.theme {
            self.apply_theme();
        }
        if changes.shortcuts {
            self.apply_shortcuts();
        }
        if changes.widgets {
            self.stats.set_enabled(self.cfg.widgets.stats);
        }
        if changes.autostart {
            self.apply_autostart();
        }
        if changes.taskbar {
            self.apply_taskbar();
        }
        if changes.quicklinks {
            self.rebuild_catalog();
        }
        self.unapplied |= changes.typed;
        if changes.features {
            self.unapplied = false;
            self.apply_features();
        } else if !changes.typing {
            self.apply_typed();
        }
        if let Some((provider, key)) = changes.ai_key.clone() {
            self.change_ai_key(provider, key);
        }
        if changes.ai_test {
            self.test_ai_connection();
        }
        if changes.automations || changes.gaming {
            self.rebuild_catalog();
        }
        if let Some(id) = changes.run_workflow.clone() {
            self.run_workflow(&id);
        }
        if changes.needs_save() {
            self.mark_dirty();
        }
        if let Some(action) = changes.start_recording {
            self.settings.recording = Some(action);
            self.settings.notice = None;
            self.hotkeys.suspend();
        }
        if changes.open_config {
            self.open_config();
        }
        if changes.open_folder {
            shell::open(&paths::data_dir().to_string_lossy());
        }
        if changes.close {
            self.leave_settings();
        }
        self.draw_toast(ui, pos2(center.x, rect.top() - 4.0), now);
    }
}

impl eframe::App for SauronApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(sig) = self.rx.try_recv() {
            self.on_signal(sig);
        }
        while let Ok(msg) = self.index_rx.try_recv() {
            match msg {
                IndexMsg::Apps(apps) => {
                    self.apps = apps;
                    self.rebuild_catalog();
                    // A `sauron://run/app:…` that arrived before apps were indexed.
                    if let Some(id) = self.deferred_run.take() {
                        self.run_unattended(&id);
                    }
                }
                IndexMsg::Icon { app_id, image } => {
                    let tex = ctx.load_texture(format!("icon:{app_id}"), image, TextureOptions::LINEAR);
                    self.icons.insert(app_id, tex);
                }
                IndexMsg::Launchables(d) => self.on_launchables(d),
            }
        }
        if !self.script_runs.is_empty() || self.refresher.is_some() {
            self.poll_scripts();
        }
        // Snippets edited in Settings may add or remove the first keyword.
        if let Some(g) = self.snippets.as_ref().map(|s| s.generation())
            && g != self.snippets_gen
        {
            self.snippets_gen = g;
            self.apply_expander();
        }
        let now = self.eye.now();
        if let Some(t) = self.save_at
            && now >= t
        {
            self.flush_config();
        }
        if let Some(t) = self.close_at
            && now >= t
        {
            self.close_at = None;
            self.begin_hide(0.12, "after copy");
        }
        if let Some(t) = self.blur_hide_at
            && now >= t
        {
            self.blur_hide_at = None;
            self.begin_hide(0.11, "focus lost (taskbar)");
        }
        if let Some(t) = self.hide_at
            && now >= t
        {
            self.finish_hide(false);
        }
        if let Some(w) = &self.win {
            if self.cfg.show_in_taskbar && platform::window::PARKS_IN_TASKBAR {
                // The taskbar button, Alt+Tab or Win+D changed our state directly.
                let iconic = w.is_iconic();
                if !self.visible && !iconic && w.is_shown() {
                    log::debug!("restored from the taskbar");
                    self.show(Mode::Launcher);
                } else if self.visible && iconic {
                    log::debug!("minimised by Windows");
                    self.finish_hide(true);
                }
            } else if !self.visible && w.is_shown() {
                // eframe shows the window after its first frame; an invisible topmost
                // window would swallow clicks, so keep tray-only Sauron truly hidden.
                w.park(false);
            }
        }
        if self.visible {
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.visible {
            return;
        }
        let ctx = ui.ctx().clone();
        let now = self.eye.now();
        let screen = ui.max_rect();
        let center = pos2(screen.center().x, screen.top() + EYE_Y);
        #[cfg(target_os = "macos")]
        self.handle_close_keys(&ctx);
        let interactive = self.hide_at.is_none();

        if self.mode == Mode::Settings {
            if interactive {
                self.handle_settings_keys(&ctx);
            }
            if self.mode == Mode::Settings {
                self.ui_settings(ui, screen, center, now);
                self.check_dismiss(ui, &[screen.shrink2(vec2(40.0, 34.0))]);
                self.maybe_snapshot(now);
                return;
            }
        }

        let p = self.palette;
        let bar = Rect::from_center_size(center, vec2(BAR_W, BAR_H));
        if interactive {
            if self.views.is_empty() {
                self.handle_launcher_keys(&ctx);
            } else {
                self.handle_view_keys(&ctx);
            }
        }
        if self.mode == Mode::Settings {
            return; // Ctrl+, was pressed this frame; settings draw next frame
        }

        // A real mouse move (not the cursor merely being under the window when it
        // appears) steers the gaze and lets hover change the selection.
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let mut pointer_moved = false;
        if pointer.is_some() && pointer != self.last_pointer {
            if self.last_pointer.is_some() {
                self.pointer_active_until = now + 2.0;
                pointer_moved = true;
            }
            self.last_pointer = pointer;
        }
        let pointer_active = now < self.pointer_active_until;

        if !self.views.is_empty() {
            self.ui_view(ui, screen, center, bar, now, pointer.filter(|_| pointer_active), pointer_moved, interactive);
            return;
        }
        self.refresh_results();
        if self.start_actions && !self.results.is_empty() {
            self.start_actions = false;
            self.action_panel = Some(0);
        }

        let dt = ui.input(|i| i.stable_dt).clamp(0.0, 0.05);
        let rows = self.results.len().min(self.page());
        let target = if rows > 0 { 1.0 } else { 0.0 };
        self.panel_t += (target - self.panel_t) * (1.0 - (-dt * 16.0).exp());
        if (self.panel_t - target).abs() < 0.002 {
            self.panel_t = target;
        }
        let full_h = rows as f32 * ROW_H + 10.0 + FOOTER_H;
        let panel = Rect::from_min_size(pos2(bar.left(), bar.bottom() + PANEL_GAP), vec2(BAR_W, full_h * ease_out_cubic(self.panel_t)));

        let selected_row = (rows > 0).then(|| {
            let vi = self.selected.saturating_sub(self.scroll) as f32;
            pos2(panel.left() + 120.0, panel.top() + 5.0 + vi * ROW_H + ROW_H / 2.0)
        });
        let look_at = if !self.cfg.eye.follow_cursor {
            None
        } else if pointer_active {
            pointer
        } else {
            selected_row
        };
        let frame = EyeFrame {
            center,
            scale: 1.0,
            dim: self.panel_t,
            look_at,
            intensity: self.cfg.eye.intensity,
            animate: self.cfg.eye.animate,
            sparks: self.cfg.eye.sparks,
        };
        self.eye.paint(ui.painter(), &p, &frame);

        self.draw_bar(ui, bar, now);

        let mut keep: Vec<Rect> = vec![bar];
        if rows == 0 && self.panel_t < 0.98 {
            let opacity = (1.0 - self.panel_t) * self.eye_presence(now);
            keep.extend(self.draw_widgets(ui, center.x, opacity, interactive));
        }
        if rows > 0 && self.panel_t > 0.01 {
            keep.push(panel);
            self.draw_results(ui, panel, rows, interactive, pointer_moved);
            if let Some(sel) = self.action_panel {
                keep.push(self.draw_action_panel(ui, panel, sel));
            }
        }
        self.draw_toast(ui, pos2(bar.center().x, bar.top() - 18.0), now);
        self.check_dismiss(ui, &keep);
        self.maybe_snapshot(now);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        log::info!("quitting");
        self.save_frecency();
        self.flush_config();
        // Gamma tint, hardware brightness and mouse profile go back to what they were.
        crate::gaming::restore_all();
        // Dropping the last handle writes the clipboard index and stops its threads.
        self.views.clear();
        self.clipboard = None;
        if let Some(f) = self.files.take() {
            f.shutdown();
        }
        if let Some(r) = self.refresher.take() {
            r.stop();
        }
        for run in self.script_runs.drain(..) {
            run.handle.cancel();
        }
        if let Some(e) = self.expander.take() {
            e.stop();
        }
        if let Some(s) = &self.snippets
            && let Err(e) = s.flush()
        {
            log::warn!("snippets flush: {e}");
        }
    }
}

impl SauronApp {
    /// Widgets fade in as the lids open and out as they close.
    fn eye_presence(&self, now: f64) -> f32 {
        match self.hide_at {
            Some(t) => ((t - now) / 0.11).clamp(0.0, 1.0) as f32,
            None => (((now - self.shown_at) - 0.08) as f32 * 5.0).clamp(0.0, 1.0),
        }
    }

    // ── deeplinks ────────────────────────────────────────────────────────

    fn handle_deeplink(&mut self, url: &str) {
        use platform::deeplink::Deeplink;
        log::info!("deeplink received");
        match platform::deeplink::parse(url) {
            Some(Deeplink::Open) | None => {
                if !self.is_open() {
                    self.show(Mode::Launcher);
                }
            }
            Some(Deeplink::Search(q)) => {
                if self.is_open() {
                    self.drop_views();
                    self.open_launcher();
                    self.query = q;
                    self.cursor_to_end = true;
                } else {
                    self.pending_query = Some(q);
                    self.show(Mode::Launcher);
                }
            }
            Some(Deeplink::Settings(tab)) => {
                if let Some(tab) = tab {
                    self.settings.tab = crate::settings::Tab::from_name(&tab);
                }
                if self.is_open() {
                    self.enter_settings();
                } else {
                    self.show(Mode::Settings);
                }
            }
            Some(Deeplink::Run(id)) => {
                if self.catalog.iter().any(|i| i.id == id) {
                    self.run_unattended(&id);
                } else if self.apps.is_empty() {
                    self.deferred_run = Some(id);
                } else {
                    self.show(Mode::Launcher);
                    self.toast("That deeplink points at something Sauron can't find", self.palette.warn, 3.0);
                }
            }
        }
    }

    /// [`Self::run_by_id`] for links and automations, see [`Origin`].
    fn run_unattended(&mut self, id: &str) {
        let before = std::mem::replace(&mut self.unattended, true);
        self.run_by_id(id);
        self.unattended = before;
    }

    /// The part of the Eye an action takes place in. Others work, or open it, by themselves.
    fn stage_of(&self, action: &Action) -> Option<Mode> {
        match action {
            Action::OpenView(_) | Action::PromptAlias(_) | Action::PromptHotkey(_) | Action::AskAi(_) | Action::SetQuery(_) => Some(Mode::Launcher),
            Action::RunScript(id) => {
                let script = self.scripts.iter().find(|c| c.id == *id)?;
                (!script.arguments.is_empty() || script.effective_mode() == OutputMode::FullOutput).then_some(Mode::Launcher)
            }
            Action::OpenSettingsTab(_) | Action::Sauron(SauronCmd::Settings) => Some(Mode::Settings),
            _ => None,
        }
    }

    /// Runs a root item's primary action. Items needing confirmation open the Eye instead.
    fn run_by_id(&mut self, id: &str) {
        let Some(item) = self.catalog.iter().find(|i| i.id == id).cloned() else { return };
        // From a hotkey or deeplink the Eye is closed: the target window is the one in front now.
        if !self.is_open()
            && let Some(fg) = platform::window::foreground_hwnd()
            && self.win.as_ref().and_then(|w| w.hwnd()) != Some(fg)
        {
            self.prev_foreground = Some(fg);
        }
        if item.confirm {
            self.pending_query = Some(item.title.clone());
            self.show(Mode::Launcher);
            return;
        }
        // First of all, because opening the Eye clears the results.
        match item.actions.first().and_then(|a| self.stage_of(&a.action)) {
            Some(Mode::Launcher) => self.open_launcher(),
            Some(Mode::Settings) if !self.is_open() => self.show(Mode::Settings),
            _ => {}
        }
        self.results = vec![item];
        self.results_key = Some(self.query.clone());
        self.results_gen = self.catalog_gen;
        self.selected = 0;
        self.run(0, 0);
    }

    // ── pushed views ─────────────────────────────────────────────────────

    fn push_view(&mut self, view: Box<dyn View>) {
        log::debug!("open view {:?}", view.title());
        if view.captures_keys() {
            self.hotkeys.suspend();
        }
        self.views.push((view, ViewState::default()));
        self.query.clear();
        self.action_panel = None;
        self.cursor_to_end = true;
    }

    /// Closes all views.
    fn drop_views(&mut self) {
        let recording = self.views.iter().any(|(v, _)| v.captures_keys());
        self.views.clear();
        if recording {
            self.apply_shortcuts(); // see push_view
        }
    }

    fn pop_view(&mut self) {
        if let Some((v, _)) = self.views.pop()
            && v.captures_keys()
        {
            self.apply_shortcuts();
        }
        self.query.clear();
        self.results_key = None;
        self.cursor_to_end = true;
    }

    /// Builds the view for a root command; `None` when its backend isn't available.
    fn make_view(&mut self, kind: ViewKind) -> Result<Box<dyn View>, String> {
        match kind {
            ViewKind::AiChat => self.ai_view(None).ok_or_else(|| "AI chats can't be stored right now (see the log)".into()),
            ViewKind::ClipboardHistory => match &self.clipboard {
                Some(h) => Ok(Box::new(views::clipboard::ClipboardView::new(h.clone(), self.palette))),
                None if !self.cfg.clipboard.enabled => Err("Clipboard history is off. Turn it on in Settings → Features.".into()),
                None => Err("Clipboard history couldn't start (see the log)".into()),
            },
            ViewKind::SwitchWindows => {
                let own = self.win.as_ref().and_then(|w| w.hwnd());
                Ok(Box::new(views::windows::WindowsView::new(own, self.cfg.windows.gap, self.cfg.windows.cycle_halves, self.palette)))
            }
            ViewKind::SearchFiles => match &self.files {
                Some(f) => {
                    let view = views::files::FilesView::new(f.clone(), &self.ctx, self.palette);
                    #[cfg(target_os = "macos")]
                    let view = view.guarded_decided(self.cfg.files.protected_folders.is_some());
                    Ok(Box::new(view))
                }
                None => Err("File search is off. Turn it on in Settings → Features.".into()),
            },
            ViewKind::Performance => Ok(Box::new(views::performance::PerformanceView::new(self.stats.clone(), self.palette))),
            ViewKind::CloseApps if self.demo => Ok(Box::new(views::close_apps::CloseAppsView::with_plan(self.cfg.gaming.clone(), self.palette, crate::gaming::demo_plan()))),
            ViewKind::CloseApps => Ok(Box::new(views::close_apps::CloseAppsView::new(self.cfg.gaming.clone(), self.palette))),
            ViewKind::Snippets => match &self.snippets {
                Some(s) => Ok(Box::new(views::snippets::SnippetsView::new(s.clone(), self.palette))),
                None => Err("The snippet store couldn't be opened (see the log)".into()),
            },
        }
    }

    fn handle_view_keys(&mut self, ctx: &egui::Context) {
        if self.views.last().is_some_and(|(v, _)| v.captures_keys()) {
            let Some((key, mods)) = ctx.input_mut(take_key_press) else { return };
            let bare = !wording::has_modifier(mods);
            if key == Key::Escape && bare {
                self.pop_view();
                return;
            }
            let capture = if matches!(key, Key::Backspace | Key::Delete) && bare {
                views::KeyCapture::Clear
            } else {
                spec_from_egui(key, mods).map_or(views::KeyCapture::Invalid, views::KeyCapture::Spec)
            };
            let outcome = self.views.last_mut().map(|(v, _)| v.key_captured(capture));
            if let Some(outcome) = outcome {
                self.apply_outcome(outcome);
            }
            return;
        }
        let empty_query = self.query.is_empty();
        let (ctrl_enter, enter, esc, down, up, ctrl_n, ctrl_p, pgdn, pgup, ctrl_k, ctrl_comma, back) = ctx.input_mut(|i| {
            (
                i.consume_key(PRIMARY, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::CTRL, Key::N),
                i.consume_key(Modifiers::CTRL, Key::P),
                i.consume_key(Modifiers::NONE, Key::PageDown),
                i.consume_key(Modifiers::NONE, Key::PageUp),
                i.consume_key(PRIMARY, Key::K),
                i.consume_key(PRIMARY, Key::Comma),
                empty_query && i.consume_key(Modifiers::NONE, Key::Backspace),
            )
        });
        if ctrl_comma {
            self.enter_settings();
            return;
        }
        let page = self.page();
        let Some((view, st)) = self.views.last_mut() else { return };
        let n = view.rows().len();
        if let Some(sel) = st.action_panel {
            let count = if n > 0 { view.actions(st.selected.min(n - 1)).len() } else { 0 };
            if esc || ctrl_k || count == 0 {
                st.action_panel = None;
            } else if down || ctrl_n {
                st.action_panel = Some((sel + 1) % count);
            } else if up || ctrl_p {
                st.action_panel = Some((sel + count - 1) % count);
            } else if enter || ctrl_enter {
                st.action_panel = None;
                let index = st.selected;
                self.run_view_action(index, sel);
            }
            return;
        }
        if esc || back {
            self.pop_view();
            return;
        }
        if n == 0 {
            return;
        }
        if down || ctrl_n {
            st.select((st.selected + 1) % n, page);
        }
        if up || ctrl_p {
            st.select((st.selected + n - 1) % n, page);
        }
        if pgdn {
            st.select((st.selected + page).min(n - 1), page);
        }
        if pgup {
            st.select(st.selected.saturating_sub(page), page);
        }
        if ctrl_k {
            st.action_panel = Some(0);
        }
        let index = st.selected.min(n - 1);
        if ctrl_enter {
            let second = view.actions(index).len() > 1;
            self.run_view_action(index, if second { 1 } else { 0 });
        } else if enter {
            self.run_view_action(index, 0);
        }
    }

    fn run_view_action(&mut self, index: usize, action: usize) {
        let ctx = self.ctx.clone();
        let query_now = self.query.clone();
        let vctx = ViewCtx { egui: &ctx, prev_foreground: self.prev_foreground, query: &query_now };
        let Some((view, _)) = self.views.last_mut() else { return };
        let outcome = view.run(&vctx, index, action);
        self.apply_outcome(outcome);
    }

    fn apply_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Stay => {}
            Outcome::Toast(t) => self.toast(t, self.palette.ok, 1.4),
            Outcome::Hide => self.begin_hide(0.14, "view action"),
            Outcome::HideWithToast(t) => {
                self.toast(t, self.palette.ok, 1.0);
                self.close_at = Some(self.eye.now() + 0.55);
            }
            Outcome::Push(v) => self.push_view(v),
            Outcome::Job(job) => self.run_job(job),
            #[cfg(target_os = "macos")]
            Outcome::NotAllowed(why) => self.ask_for_accessibility(why, false),
            Outcome::SetQuery(q) => {
                self.query = q;
                self.cursor_to_end = true;
            }
            Outcome::App(cmd) => {
                match cmd {
                    views::AppCmd::SetAlias { item, alias } => {
                        let msg = match &alias {
                            Some(a) => format!("Alias “{a}” saved"),
                            None => "Alias removed".to_owned(),
                        };
                        // An alias belongs to one item at a time.
                        if let Some(a) = &alias {
                            self.cfg.aliases.retain(|_, v| v != a);
                        }
                        match alias {
                            Some(a) => self.cfg.aliases.insert(item, a),
                            None => self.cfg.aliases.remove(&item),
                        };
                        self.rebuild_catalog();
                        self.mark_dirty();
                        self.toast(msg, self.palette.ok, 1.4);
                    }
                    views::AppCmd::RunScriptWith { id, args } => {
                        // The prompt (or previous output) that asked for this run goes away first.
                        self.views.pop();
                        self.query.clear();
                        self.cursor_to_end = true;
                        self.run_script(id, args);
                        return;
                    }
                    views::AppCmd::PasteSnippet { id, args, paste } => {
                        if self.views.last().is_some_and(|(v, _)| v.captures_keys() || v.title() == "Snippets" && !args.is_empty()) {
                            self.views.pop();
                        }
                        self.paste_snippet(id, args, paste);
                        return;
                    }
                    views::AppCmd::OpenSettings(tab) => {
                        if let Some(t) = tab {
                            self.settings.tab = crate::settings::Tab::from_name(&t);
                        }
                        self.enter_settings();
                        return; // the view stays underneath
                    }
                    views::AppCmd::RunKillPlan(plan) => {
                        self.views.pop();
                        self.query.clear();
                        self.results_key = None;
                        self.cursor_to_end = true;
                        self.run_kill_plan(plan);
                        return;
                    }
                    views::AppCmd::AlwaysKeep(exe) => {
                        let list = &mut self.cfg.gaming.whitelist;
                        if !list.iter().any(|w| w.eq_ignore_ascii_case(&exe)) {
                            list.push(exe.clone());
                        }
                        self.mark_dirty();
                        self.rebuild_catalog();
                        self.toast(format!("{exe} is always kept now"), self.palette.ok, 2.0);
                        return; // the preview stays open, already re-planned
                    }
                    views::AppCmd::StopKeeping { exe, entries } => {
                        self.cfg.gaming.whitelist.retain(|w| !entries.contains(w));
                        self.mark_dirty();
                        self.rebuild_catalog();
                        self.toast(format!("{exe} removed from the whitelist"), self.palette.ok, 2.0);
                        return;
                    }
                    views::AppCmd::EditWhitelist { exe, entry } => {
                        self.settings.tab = crate::settings::Tab::from_name("gaming");
                        self.enter_settings();
                        self.toast(format!("“{entry}” keeps more than {exe}, so change it here"), self.palette.warn, 6.0);
                        return;
                    }
                    #[cfg(target_os = "macos")]
                    views::AppCmd::ProtectedFolders(search) => {
                        self.cfg.files.protected_folders = Some(search);
                        self.mark_dirty();
                        if let Some(f) = &self.files {
                            f.set_config(files_config(&self.cfg));
                        }
                        let msg = if search { "Searching them now; macOS asks first" } else { "Left out. Change it in Settings → Features" };
                        self.toast(msg, self.palette.ok, 3.0);
                        return; // the search stays open
                    }
                    views::AppCmd::SetItemHotkey { item, title, keys } => {
                        match &keys {
                            Some(k) => {
                                self.cfg.item_hotkeys.insert(item.clone(), crate::config::ItemHotkey { title, keys: k.clone() });
                            }
                            None => {
                                self.cfg.item_hotkeys.remove(&item);
                            }
                        }
                        // pop_view below re-registers everything; check the result first.
                        self.views.pop();
                        self.apply_shortcuts();
                        self.query.clear();
                        self.results_key = None;
                        self.cursor_to_end = true;
                        match (keys, self.settings.item_errors.get(&item).cloned()) {
                            (Some(_), Some(err)) => {
                                self.cfg.item_hotkeys.remove(&item);
                                self.apply_shortcuts();
                                self.toast(format!("Couldn't use that shortcut: {err}"), self.palette.warn, 3.5);
                            }
                            (Some(k), None) => self.toast(format!("{} now runs it from anywhere", spelled(&k)), self.palette.ok, 2.0),
                            (None, _) => self.toast("Hotkey removed", self.palette.ok, 1.4),
                        }
                        self.rebuild_catalog();
                        self.mark_dirty();
                        return;
                    }
                }
                self.pop_view();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ui_view(
        &mut self,
        ui: &mut egui::Ui,
        screen: Rect,
        center: Pos2,
        bar: Rect,
        now: f64,
        pointer: Option<Pos2>,
        pointer_moved: bool,
        interactive: bool,
    ) {
        let p = self.palette;
        let frame = EyeFrame {
            center,
            scale: 1.0,
            dim: 1.0,
            look_at: pointer.filter(|_| self.cfg.eye.follow_cursor),
            intensity: self.cfg.eye.intensity,
            animate: self.cfg.eye.animate,
            sparks: self.cfg.eye.sparks,
        };
        self.eye.paint(ui.painter(), &p, &frame);
        self.draw_bar(ui, bar, now);

        let max_panel = Rect::from_min_max(
            pos2(center.x - VIEW_W / 2.0, bar.bottom() + PANEL_GAP),
            pos2(center.x + VIEW_W / 2.0, screen.top() + WIN_H - 10.0),
        );
        let notice_h = self.views.last().map_or(0.0, |(v, _)| views::notice_height(ui, &p, v.as_ref(), max_panel.width()));
        let page = ((max_panel.height() - views::FOOTER_H - notice_h - 10.0) / views::ROW_H).floor().max(1.0) as usize;
        let ctx = self.ctx.clone();
        let query_now = self.query.clone();
        let vctx = ViewCtx { egui: &ctx, prev_foreground: self.prev_foreground, query: &query_now };
        let query = self.query.clone();
        let events = {
            let Some((view, st)) = self.views.last_mut() else { return };
            if st.last_query.as_deref() != Some(query.as_str()) {
                st.last_query = Some(query.clone());
                st.selected = 0;
                st.scroll = 0;
                st.action_panel = None;
            }
            view.update(&vctx, &query);
            let n = view.rows().len();
            if let Some(i) = view.take_selection_request() {
                st.select(i.min(n.saturating_sub(1)), page);
            }
            if n > 0 && st.selected >= n {
                st.select(n - 1, page);
            }
            // Plain lists shrink to their content; views with a detail pane use the full height.
            let panel = if view.has_detail() {
                max_panel
            } else {
                let mut headers = 0usize;
                let mut prev: Option<&String> = None;
                for r in view.rows().iter().take(page) {
                    if r.section.is_some() && r.section.as_ref() != prev {
                        headers += 1;
                    }
                    prev = r.section.as_ref();
                }
                let rows_h = n.clamp(2, page) as f32 * views::ROW_H + headers as f32 * 22.0;
                let h = (rows_h + 10.0 + views::FOOTER_H + notice_h).min(max_panel.height());
                Rect::from_min_size(max_panel.min, vec2(max_panel.width(), h))
            };
            views::draw(ui, &p, view.as_mut(), &vctx, st, panel, page, interactive, pointer_moved)
        };
        if let Some((index, action)) = events.run {
            self.run_view_action(index, action);
        }
        if let Some(button) = events.notice
            && let Some(outcome) = self.views.last_mut().map(|(v, _)| v.notice_clicked(button))
        {
            self.apply_outcome(outcome);
        }
        let mut keep = events.kept_rects;
        keep.push(bar);
        self.draw_toast(ui, pos2(bar.center().x, bar.top() - 18.0), now);
        self.check_dismiss(ui, &keep);
        self.maybe_snapshot(now);
    }

    /// Dev aid: once the Eye has settled, save our rendered frame and quit.
    fn maybe_snapshot(&mut self, now: f64) {
        if self.snapshot.is_none() || now - self.shown_at < 2.5 {
            return;
        }
        let path = self.snapshot.take().expect("checked");
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.ctx.request_screenshot(move |img| {
            match save_snapshot(&img, &path) {
                Ok(()) => log::info!("snapshot saved to {}", path.display()),
                Err(e) => log::error!("snapshot failed: {e}"),
            }
            let _ = tx.send(Signal::Quit);
            ctx.request_repaint();
        });
    }

    /// Hide on outside click or focus loss (unless pinned for development).
    fn check_dismiss(&mut self, ui: &egui::Ui, keep: &[Rect]) {
        if self.hide_at.is_some() || self.pin || self.reading_selection {
            return;
        }
        let outside = ui.input(|i| {
            i.pointer.primary_clicked() && i.pointer.interact_pos().is_some_and(|pos| !keep.iter().any(|r| r.contains(pos)))
        });
        // Colour pickers open popups that extend beyond the settings card.
        let popup_open = egui::Popup::is_any_open(ui.ctx());
        if outside && !popup_open {
            self.begin_hide(0.11, "outside click");
        }
        match ui.input(|i| i.viewport().focused) {
            Some(true) => {
                self.seen_focus = true;
                self.blur_hide_at = None;
            }
            Some(false) if self.seen_focus && self.cfg.hide_on_blur => {
                if self.cfg.show_in_taskbar && platform::window::foreground_is_taskbar() {
                    // Probably a click on our own taskbar button, which minimises us
                    // itself; only hide if that doesn't happen shortly.
                    if self.blur_hide_at.is_none() {
                        self.blur_hide_at = Some(self.eye.now() + 0.4);
                    }
                } else {
                    self.begin_hide(0.11, "focus lost");
                }
            }
            _ => {}
        }
    }

    fn apply_autostart(&mut self) {
        if let Err(e) = autostart::set(self.cfg.launch_at_login) {
            self.toast(format!("Couldn't change startup setting: {e}"), self.palette.danger, 4.0);
        }
        self.cfg.launch_at_login = autostart::is_enabled();
        if let Some(t) = &self.tray {
            t.sync(self.cfg.launch_at_login, self.cfg.show_in_taskbar);
        }
    }

    fn apply_taskbar(&mut self) {
        if let Some(w) = &self.winit_window {
            platform::window::set_in_taskbar(w, self.cfg.show_in_taskbar);
        }
        // Re-park the hidden window in the form that matches the new mode.
        if !self.visible
            && let Some(w) = &self.win
        {
            w.park(self.cfg.show_in_taskbar);
        }
        if let Some(t) = &self.tray {
            t.sync(self.cfg.launch_at_login, self.cfg.show_in_taskbar);
        }
    }
}

/// Takes all keyboard input, for recording a shortcut, and returns the first key pressed.
fn take_key_press(i: &mut egui::InputState) -> Option<(Key, Modifiers)> {
    let mut pressed = None;
    i.events.retain(|e| match e {
        Event::Key { key, physical_key, pressed: down, modifiers, .. } => {
            if *down && pressed.is_none() {
                // macOS registers shortcuts by the place of the key, whatever the layout has there.
                let place = per_os!(win: None, mac: *physical_key);
                let _ = physical_key;
                pressed = Some((place.unwrap_or(*key), *modifiers));
            }
            false
        }
        Event::Text(_) | Event::Ime(_) => false,
        _ => true,
    });
    pressed
}

fn expander_config(cfg: &Config) -> ExpanderConfig {
    use crate::config::ExpansionMode as M;
    ExpanderConfig {
        enabled: cfg.snippets.expansion,
        mode: match cfg.snippets.mode {
            M::Immediately => ExpansionMode::Immediately,
            M::AfterDelimiterKeep => ExpansionMode::AfterDelimiterKeep,
            M::AfterDelimiterDiscard => ExpansionMode::AfterDelimiterDiscard,
        },
        expand_within_words: cfg.snippets.expand_within_words,
        disabled_apps: cfg.snippets.disabled_apps.clone(),
        ..ExpanderConfig::default()
    }
}

fn files_config(cfg: &Config) -> FileIndexConfig {
    let mut c = FileIndexConfig { cache_dir: Some(paths::data_dir()), ..Default::default() };
    if !cfg.files.roots.is_empty() {
        c.roots = cfg.files.roots.iter().map(|r| std::path::PathBuf::from(web::expand_env(r))).collect();
    }
    c.extra_ignores = cfg.files.extra_ignores.clone();
    c.include_hidden = cfg.files.include_hidden;
    c.respect_ignore_files = cfg.files.respect_ignore_files;
    #[cfg(target_os = "macos")]
    {
        c.protected_folders = cfg.files.protected_folders == Some(true);
    }
    c
}

fn spawn_files(cfg: &Config) -> Option<FileIndex> {
    cfg.files.enabled.then(|| FileIndex::spawn(files_config(cfg)))
}

/// A file from the index as a root-search result.
fn file_item(hit: &sauron_files::FileHit) -> Item {
    let path = hit.path.to_string_lossy().to_string();
    let glyph = if hit.is_dir { "📁" } else { "📄" };
    let mut item = Item::new(format!("file:{path}"), hit.name.clone(), Kind::File, Icon::Glyph(glyph, if hit.is_dir { Tone::Ember } else { Tone::Steel }))
        .subtitle(hit.parent_display.clone())
        .action(crate::search::ActionEntry::new("Open", Action::Open(path.clone())))
        .action(crate::search::ActionEntry::new(wording::REVEAL, Action::Reveal(path.clone())))
        .action(crate::search::ActionEntry::new("Copy Path", Action::Copy(path)));
    item.highlights = hit.highlights.clone();
    item
}

fn clipboard_config(cfg: &Config) -> ClipboardConfig {
    let mut c = ClipboardConfig::new(paths::data_dir().join("clipboard"));
    c.max_age = (cfg.clipboard.keep_days > 0).then(|| Duration::from_secs(u64::from(cfg.clipboard.keep_days) * 86_400));
    c.max_entries = cfg.clipboard.max_entries;
    c.excluded_apps = cfg.clipboard.excluded_apps.clone();
    c
}

fn spawn_clipboard(cfg: &Config, demo: bool) -> Option<ClipboardHistory> {
    if !cfg.clipboard.enabled {
        return None;
    }
    if demo {
        // Screenshot mode: never reads the real clipboard; shows a few made-up entries instead.
        let h = ClipboardHistory::spawn_detached(clipboard_config(cfg)).map_err(|e| log::error!("clipboard history: {e}")).ok()?;
        if h.entries().is_empty() {
            for (text, app) in [
                ("fn main() {\n    println!(\"One does not simply walk into Mordor\");\n}", per_os!(win: "Code.exe", mac: "Visual Studio Code")),
                ("#2c3e50", per_os!(win: "Figma.exe", mac: "Figma")),
                ("https://github.com/emilk/egui", per_os!(win: "firefox.exe", mac: "Firefox")),
                ("Meeting moved to 15:30, same room. Bring the roadmap printouts.", per_os!(win: "slack.exe", mac: "Slack")),
                (
                    per_os!(win: "C:\\Users\\frodo\\Documents\\there-and-back-again.md", mac: "/Users/frodo/Documents/there-and-back-again.md"),
                    per_os!(win: "explorer.exe", mac: "Finder"),
                ),
                ("The Eye is watching.", per_os!(win: "notepad.exe", mac: "TextEdit")),
            ] {
                h.add_text(text, Some(app));
                std::thread::sleep(Duration::from_millis(15)); // keep the "copied at" order stable
            }
        }
        return Some(h);
    }
    ClipboardHistory::spawn(clipboard_config(cfg)).map_err(|e| log::error!("clipboard history: {e}")).ok()
}

/// The AI providers from config: the crate defaults with the user's model and Ollama URL applied.
fn ai_providers(cfg: &Config) -> Vec<ProviderConfig> {
    sauron_ai::default_providers()
        .into_iter()
        .map(|mut p| {
            if let Some(m) = cfg.ai.models.get(&p.id) {
                p.default_model = m.clone();
            }
            if p.kind == ProviderKind::Ollama {
                p.base_url = Some(cfg.ai.ollama_url.clone());
            }
            p
        })
        .collect()
}

/// Whether the configured provider can be called: a saved key, or a keyless provider.
fn ai_is_ready(cfg: &Config) -> bool {
    cfg.ai.enabled && (cfg.ai.provider == "ollama" || sauron_ai::secrets::has_key(&cfg.ai.provider))
}

/// Composites our (transparent) frame over a neutral wallpaper-like gradient and saves it.
fn save_snapshot(img: &egui::ColorImage, path: &std::path::Path) -> Result<(), String> {
    let [w, h] = img.resolution();
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let t = y as f32 / h.max(1) as f32;
        let bg = [0x5d as f32 + (0xa0 - 0x5d) as f32 * t, 0x6b as f32 + (0x8f - 0x6b) as f32 * t, 0x7d as f32 + (0x7a - 0x7d) as f32 * t];
        for x in 0..w {
            let c = img.pixels()[y * w + x]; // premultiplied
            let inv = 1.0 - c.a() as f32 / 255.0;
            out.push((c.r() as f32 + bg[0] * inv).min(255.0) as u8);
            out.push((c.g() as f32 + bg[1] * inv).min(255.0) as u8);
            out.push((c.b() as f32 + bg[2] * inv).min(255.0) as u8);
            out.push(255);
        }
    }
    image::save_buffer(path, &out, w as u32, h as u32, image::ColorType::Rgba8).map_err(|e| e.to_string())
}

fn ease_out_cubic(x: f32) -> f32 {
    1.0 - (1.0 - x.clamp(0.0, 1.0)).powi(3)
}

/// Title with fuzzy-match highlights, followed by a dimmer subtitle; truncated to one line.
#[allow(clippy::too_many_arguments)]
pub(crate) fn title_job(
    title: &str,
    highlights: &[u32],
    font: FontId,
    base: Color32,
    highlight: Color32,
    subtitle: &str,
    subtitle_col: Color32,
    max_w: f32,
) -> LayoutJob {
    let mut job = LayoutJob { wrap: TextWrapping::truncate_at_width(max_w), ..Default::default() };
    let mut run = String::new();
    let mut run_hl = false;
    let flush = |job: &mut LayoutJob, run: &mut String, hl: bool| {
        if !run.is_empty() {
            let format = TextFormat { font_id: font.clone(), color: if hl { highlight } else { base }, valign: Align::Center, ..Default::default() };
            job.append(run, 0.0, format);
            run.clear();
        }
    };
    for (i, ch) in title.chars().enumerate() {
        let hl = highlights.binary_search(&(i as u32)).is_ok();
        if hl != run_hl {
            flush(&mut job, &mut run, run_hl);
            run_hl = hl;
        }
        run.push(ch);
    }
    flush(&mut job, &mut run, run_hl);
    if !subtitle.is_empty() {
        let format = TextFormat { font_id: FontId::proportional(13.0), color: subtitle_col, valign: Align::Center, ..Default::default() };
        job.append(subtitle, 10.0, format);
    }
    job
}
