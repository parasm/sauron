//! What "close background apps" may touch on macOS.
//!
//! Windows' way, a list of what must not be touched, doesn't work here: a Mac runs several hundred
//! background processes, most of them part of macOS, many started on demand and with names that
//! change between versions. So it is the other way round. Only an **ordinary app** (see
//! [`AppTable`]) can be closed at all, because such an app can be asked to quit, may offer to save,
//! and is something the user can start again. Its helpers go with it and are never touched
//! themselves. Everything else is kept as [`KeepReason::NotAnApp`]: daemons, agents, menu bar
//! extras, login items, command-line programs.
//!
//! Of the ordinary apps, these are kept too, and no option changes that:
//!
//! * Sauron itself, and everything that led to it being started;
//! * other users' processes and root's;
//! * [`PROTECTED_NAMES`], and whatever runs from a system folder ([`is_system_path`]), which
//!   includes the apps that come with macOS;
//! * terminals, by name and by what they do: any app with a shell among its descendants, such as
//!   an editor with a terminal open. Quitting one ends the work running inside;
//! * apps that were started from a shell, because they are part of that work.

use std::path::{Component, Path};

use sauron_mac::process::same_app;

use super::apps::App;
use crate::processes::ProcessInfo;
use crate::processes::glob::{is_path_pattern, whitelist_matches};
use crate::processes::plan::{KeepReason, PlanContext};

#[allow(unused_imports)] // for the documentation
use super::apps::AppTable;

/// Apps that are never closed, whatever the options say: the parts of macOS that make up the
/// desktop, terminals, and Sauron itself. Compared like all app names, regardless of case and
/// `.app`. This is only the second line of defence: nothing but ordinary apps outside the system
/// folders can be closed in the first place.
pub const PROTECTED_NAMES: &[&str] = &[
    // Session
    "kernel_task",
    "launchd",
    "loginwindow",
    "WindowServer",
    "WindowManager",
    "SecurityAgent",
    "CoreServicesUIAgent",
    "UserNotificationCenter",
    // Desktop
    "Finder",
    "Dock",
    "SystemUIServer",
    "ControlCenter",
    "Control Center",
    "NotificationCenter",
    "Notification Center",
    "Spotlight",
    "WallpaperAgent",
    "System Settings",
    "System Preferences",
    // Input and accessibility
    "TextInputMenuAgent",
    "TextInputSwitcher",
    "CharacterPalette",
    "PressAndHold",
    "UniversalControl",
    "universalaccessd",
    "VoiceOver",
    // Terminals
    "Terminal",
    "iTerm",
    "iTerm2",
    "Ghostty",
    "kitty",
    "Alacritty",
    "WezTerm",
    "Warp",
    "Hyper",
    "Tabby",
    "Rio",
    "Wave",
    // The host
    "Sauron",
];

/// The terminals among [`PROTECTED_NAMES`]. They are recognised without a shell too: the work may
/// be a remote connection.
const TERMINALS: &[&str] = &[
    "Terminal",
    "iTerm",
    "iTerm2",
    "Ghostty",
    "kitty",
    "Alacritty",
    "WezTerm",
    "Warp",
    "Hyper",
    "Tabby",
    "Rio",
    "Wave",
];

/// Folders that belong to macOS.
const SYSTEM_FOLDERS: &[&[&str]] =
    &[&["System"], &["usr"], &["bin"], &["sbin"], &["Library", "Apple"], &["private", "var", "db"]];

/// Folders inside any `Library` (the Mac's, a user's, an app's) for programs that extend the
/// system.
const LIBRARY_FOLDERS: &[&str] =
    &["Input Methods", "Printers", "PrivilegedHelperTools", "SystemExtensions", "Extensions"];

/// True if `name` (an app's name, with or without `.app`, any case, or its path) is on
/// [`PROTECTED_NAMES`].
pub fn is_protected_name(name: &str) -> bool {
    is_one_of(PROTECTED_NAMES, name)
}

fn is_one_of(names: &[&str], name: &str) -> bool {
    names.iter().any(|n| same_app(n, name))
}

/// Whether the executable is part of macOS or extends it.
pub(super) fn is_system_path(path: &Path) -> bool {
    let folders: Vec<String> = path
        .components()
        .filter(|c| !matches!(c, Component::RootDir))
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    // The usual Mac volume ignores case.
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let starts_with =
        |prefix: &[&str]| folders.len() >= prefix.len() && folders.iter().zip(prefix).all(|(f, p)| same(f, p));
    if starts_with(&["usr", "local"]) {
        // Installed by the user.
        return false;
    }
    SYSTEM_FOLDERS.iter().any(|p| starts_with(p))
        || folders.windows(2).any(|w| same(&w[0], "Library") && LIBRARY_FOLDERS.iter().any(|f| same(&w[1], f)))
}

/// The safety rule that protects `info`, if any. These rules are evaluated before any
/// option and cannot be overridden; [`super::super::list`] uses the same function to fill
/// [`ProcessInfo::is_protected`]. A helper is protected whenever its app is.
pub fn protection_reason(info: &ProcessInfo, ctx: &PlanContext) -> Option<KeepReason> {
    if let Some(reason) = our_own(info.pid, ctx) {
        return Some(reason);
    }
    if info.session_id != ctx.current_session {
        return Some(KeepReason::OtherSession);
    }
    if info.is_elevated != Some(false) {
        // Not even when we are root ourselves.
        return Some(KeepReason::Elevated);
    }
    if let Some(reason) = by_name_and_path(&info.exe_name, info.exe_path.as_deref()) {
        return Some(reason);
    }
    let Some(app) = ctx.apps.app_of(info.pid).and_then(|pid| ctx.apps.app(pid)) else {
        return Some(KeepReason::NotAnApp);
    };
    if let Some(reason) = of_app(app, ctx) {
        return Some(reason);
    }
    if info.is_protected {
        return Some(KeepReason::MarkedProtected);
    }
    None
}

fn our_own(pid: u32, ctx: &PlanContext) -> Option<KeepReason> {
    if pid == ctx.current_pid {
        Some(KeepReason::CurrentProcess)
    } else if ctx.current_parent_pid == Some(pid) || ctx.ancestors.contains(&pid) {
        Some(KeepReason::ParentProcess)
    } else {
        None
    }
}

fn by_name_and_path(name: &str, path: Option<&Path>) -> Option<KeepReason> {
    if is_one_of(TERMINALS, name) {
        return Some(KeepReason::RunsTerminal);
    }
    if is_protected_name(name) {
        return Some(KeepReason::ProtectedName);
    }
    match path {
        None => Some(KeepReason::UnknownPath),
        Some(path) if is_system_path(path) => Some(KeepReason::SystemDirectory),
        Some(_) => None,
    }
}

fn of_app(app: &App, ctx: &PlanContext) -> Option<KeepReason> {
    our_own(app.pid, ctx)
        .or_else(|| by_name_and_path(&app.name, app.path.as_deref()))
        .or_else(|| app.runs_shell.then_some(KeepReason::RunsTerminal))
        .or_else(|| app.from_shell.then_some(KeepReason::FromTerminal))
}

/// The ordinary app that a process is or belongs to; what happens to it is decided there.
pub(in crate::processes) fn app_of(pid: u32, ctx: &PlanContext) -> Option<u32> {
    ctx.apps.app_of(pid)
}

/// Does a whitelist entry match a process? Entries work as on Windows ([`whitelist_matches`]).
/// In addition, an entry without a path can be an app's name in the user's language or its bundle
/// identifier; and a path may start with `~/` and means everything below it, so that
/// `/Applications/Steam.app` or `~/Games` are enough.
pub(in crate::processes) fn whitelists(entry: &str, info: &ProcessInfo, ctx: &PlanContext) -> bool {
    let entry = with_home(entry.trim());
    let path = info.exe_path.as_deref();
    if whitelist_matches(&entry, &info.exe_name, path) {
        return true;
    }
    if is_path_pattern(&entry) {
        return path.is_some_and(|p| is_at_or_below(p, &entry));
    }
    same_app(&entry, &info.exe_name) || ctx.apps.app(info.pid).is_some_and(|app| app.is(&entry))
}

fn with_home(entry: &str) -> String {
    match (entry.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if home.starts_with('/') => format!("{}/{rest}", home.trim_end_matches('/')),
        _ => entry.to_string(),
    }
}

/// `folder` as typed; without wildcards.
fn is_at_or_below(path: &Path, folder: &str) -> bool {
    if !folder.starts_with('/') || folder.contains(['*', '?']) || folder.trim_matches('/').is_empty() {
        return false;
    }
    let lower = |s: &str| s.to_lowercase();
    Path::new(&lower(&path.to_string_lossy())).starts_with(lower(folder))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sauron_mac::app::RunningApp;
    use sauron_mac::process::Process;

    use super::super::apps::made_up::{ME, app, process};
    use super::*;
    use crate::processes::plan::{KillOptions, KillPlan, plan_kill_with};

    /// A made-up Mac: Sauron (pid 1000) was started from iTerm.
    struct Mac {
        processes: Vec<Process>,
        apps: Vec<RunningApp>,
        windows: Vec<i32>,
        foreground: Option<i32>,
    }

    impl Mac {
        fn new() -> Self {
            let mut mac = Mac { processes: Vec::new(), apps: Vec::new(), windows: Vec::new(), foreground: None };
            mac.agent(1, 0, "/sbin/launchd").uid = 0;
            mac.regular(900, 1, "/Applications/iTerm.app/Contents/MacOS/iTerm2");
            mac.agent(901, 900, "/usr/bin/login").uid = 0;
            mac.agent(902, 901, "/bin/zsh");
            mac.regular(1000, 902, "/Users/me/sauron/target/debug/Sauron.app/Contents/MacOS/sauron");
            mac
        }

        /// A process that isn't an app.
        fn agent(&mut self, pid: i32, ppid: i32, path: &str) -> &mut Process {
            self.processes.push(process(pid, ppid, path));
            self.processes.last_mut().unwrap()
        }

        /// An ordinary app.
        fn regular(&mut self, pid: i32, ppid: i32, path: &str) -> &mut RunningApp {
            let process = process(pid, ppid, path);
            self.apps.push(app(&process, true));
            self.processes.push(process);
            self.apps.last_mut().unwrap()
        }

        /// A menu bar extra: macOS knows it as an app, but it isn't an ordinary one.
        fn menu_bar_extra(&mut self, pid: i32, path: &str) {
            let process = process(pid, 1, path);
            self.apps.push(app(&process, false));
            self.processes.push(process);
        }

        fn context(&self) -> PlanContext {
            PlanContext::from_tables(1000, &self.processes, &self.apps, self.foreground)
        }

        fn list(&self) -> Vec<ProcessInfo> {
            let ctx = self.context();
            let windows = self.windows.iter().copied().collect();
            self.processes.iter().filter_map(|p| super::super::info(p, &windows, &ctx)).collect()
        }

        fn plan(&self, options: &KillOptions) -> KillPlan {
            plan_kill_with(&self.list(), options, &self.context())
        }

        /// Everything that can be closed is asked for.
        fn plan_all(&self) -> KillPlan {
            self.plan(&KillOptions { only_background: false, keep_foreground: false, ..KillOptions::default() })
        }
    }

    fn killed(plan: &KillPlan) -> Vec<u32> {
        let mut pids: Vec<u32> = plan.kill.iter().map(|p| p.pid).collect();
        pids.sort_unstable();
        pids
    }

    fn reason(plan: &KillPlan, pid: u32) -> Option<KeepReason> {
        plan.keep.iter().find(|(p, _)| p.pid == pid).map(|(_, r)| r.clone())
    }

    fn whitelist(entries: &[&str]) -> KillOptions {
        KillOptions {
            whitelist: entries.iter().map(|s| s.to_string()).collect(),
            only_background: false,
            ..KillOptions::default()
        }
    }

    const CHAT: &str = "/Applications/Chat.app/Contents/MacOS/Chat";
    const CHAT_HELPER: &str = "/Applications/Chat.app/Contents/Frameworks/Chat Helper.app/Contents/MacOS/Chat Helper";

    #[test]
    fn protected_names() {
        for name in [
            "Finder",
            "finder",
            "Finder.app",
            " Dock ",
            "WindowServer",
            "loginwindow",
            "SystemUIServer",
            "ControlCenter",
            "Spotlight",
            "launchd",
            "Terminal",
            "sauron",
            "/System/Library/CoreServices/Finder.app",
        ] {
            assert!(is_protected_name(name), "{name}");
        }
        for name in ["Steam", "Finder 2", "Docker", "Warpinator", "", ".app"] {
            assert!(!is_protected_name(name), "{name}");
        }
        let mut lower: Vec<String> = PROTECTED_NAMES.iter().map(|s| s.to_lowercase()).collect();
        lower.sort();
        lower.dedup();
        assert_eq!(lower.len(), PROTECTED_NAMES.len(), "duplicates");
        assert!(TERMINALS.iter().all(|t| PROTECTED_NAMES.contains(t)));
    }

    #[test]
    fn system_paths() {
        for path in [
            "/System/Applications/Mail.app/Contents/MacOS/Mail",
            "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app/Contents/MacOS/Safari",
            "/system/library/coreservices/Dock.app/Contents/MacOS/Dock",
            "/usr/libexec/rapportd",
            "/usr/sbin/distnoted",
            "/usr/bin/login",
            "/bin/zsh",
            "/sbin/launchd",
            "/Library/Apple/System/Library/CoreServices/XProtect.app/Contents/MacOS/XProtect",
            "/private/var/db/com.apple.xpc.roleaccountd.staging/x",
            "/Library/Input Methods/Squirrel.app/Contents/MacOS/Squirrel",
            "/Users/me/Library/Input Methods/Kana.app/Contents/MacOS/Kana",
            "/Library/PrivilegedHelperTools/com.example.helper",
            "/Library/SystemExtensions/1234/com.example.filter.systemextension/Contents/MacOS/filter",
            "/Users/me/Library/Printers/Office.app/Contents/MacOS/PrinterProxy",
        ] {
            assert!(is_system_path(Path::new(path)), "{path}");
        }
        for path in [
            CHAT,
            "/usr/local/Caskroom/tool/Tool.app/Contents/MacOS/Tool",
            "/Users/me/System/Tool.app/Contents/MacOS/Tool",
            "/Systems/Tool.app/Contents/MacOS/Tool",
            "/Users/me/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/steam_osx",
            "/private/var/folders/ab/cd/T/AppTranslocation/1/d/Tool.app/Contents/MacOS/Tool",
            "/Users/me/Input Methods/Tool.app/Contents/MacOS/Tool",
            "/opt/homebrew/bin/node",
        ] {
            assert!(!is_system_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn only_ordinary_apps_and_their_helpers_are_closed() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        mac.agent(11, 10, CHAT_HELPER);
        mac.agent(12, 11, CHAT_HELPER);
        mac.agent(13, 1, CHAT_HELPER);
        mac.agent(20, 10, "/opt/homebrew/bin/node");
        mac.agent(30, 1, "/usr/libexec/rapportd");
        mac.agent(31, 1, "/Users/me/bin/server");
        mac.agent(32, 1, "/Applications/Backup.app/Contents/Library/LoginItems/Agent.app/Contents/MacOS/Agent");
        mac.menu_bar_extra(33, "/Applications/Caffeine.app/Contents/MacOS/Caffeine");
        let plan = mac.plan_all();
        assert_eq!(killed(&plan), [10, 11, 12]);
        assert_eq!(reason(&plan, 13), Some(KeepReason::NotAnApp), "not started by the app itself");
        assert_eq!(reason(&plan, 20), Some(KeepReason::NotAnApp));
        assert_eq!(reason(&plan, 30), Some(KeepReason::SystemDirectory));
        for pid in [31, 32, 33] {
            assert_eq!(reason(&plan, pid), Some(KeepReason::NotAnApp), "pid {pid}");
        }
        assert_eq!(reason(&plan, 1), None, "root's processes aren't even listed");
        assert!(plan.keep.iter().all(|(p, _)| p.is_protected), "nothing here is a matter of options");
        assert!(plan.kill.iter().all(|p| !p.is_protected));
    }

    /// macOS wouldn't normally call these ordinary apps, or they have windows; either way they
    /// stay.
    #[test]
    fn macos_itself_is_never_closed() {
        let mut mac = Mac::new();
        let core = "/System/Library/CoreServices";
        let paths = [
            format!("{core}/Finder.app/Contents/MacOS/Finder"),
            format!("{core}/Dock.app/Contents/MacOS/Dock"),
            format!("{core}/loginwindow.app/Contents/MacOS/loginwindow"),
            format!("{core}/SystemUIServer.app/Contents/MacOS/SystemUIServer"),
            format!("{core}/ControlCenter.app/Contents/MacOS/ControlCenter"),
            format!("{core}/Spotlight.app/Contents/MacOS/Spotlight"),
            "/System/Library/PrivateFrameworks/SkyLight.framework/Resources/WindowServer".to_string(),
            "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal".to_string(),
            "/System/Applications/TextEdit.app/Contents/MacOS/TextEdit".to_string(),
            "/Users/me/Library/Input Methods/Kana.app/Contents/MacOS/Kana".to_string(),
            "/usr/libexec/UserEventAgent".to_string(),
        ];
        for (pid, path) in (10..).zip(&paths) {
            mac.regular(pid, 1, path);
            mac.windows.push(pid);
        }
        let options = KillOptions {
            whitelist: Vec::new(),
            keep_foreground: false,
            only_background: false,
            keep_children_of_whitelist: false,
            keep_helpers_of_windowed: false,
            min_working_set: 0,
        };
        let plan = mac.plan(&options);
        assert!(plan.is_empty(), "{:?}", plan.kill);
        assert!(plan.keep.iter().all(|(_, r)| r.is_protection()));
        assert_eq!(reason(&plan, 10), Some(KeepReason::ProtectedName));
        assert_eq!(reason(&plan, 17), Some(KeepReason::RunsTerminal));
        assert_eq!(reason(&plan, 18), Some(KeepReason::SystemDirectory));
    }

    #[test]
    fn sauron_and_what_started_it_are_kept() {
        let mut mac = Mac::new();
        // Started from a terminal in an editor this time; the terminal is a helper of a helper.
        mac.processes.retain(|p| p.pid == 1);
        mac.apps.clear();
        mac.regular(800, 1, "/Applications/Editor.app/Contents/MacOS/Editor");
        mac.agent(801, 800, "/Applications/Editor.app/Contents/MacOS/pty");
        mac.agent(802, 801, "/Users/me/bin/run-it");
        mac.regular(1000, 802, "/Users/me/sauron/target/debug/launcher");
        mac.agent(1001, 1000, "/Users/me/sauron/target/debug/launcher");
        mac.agent(803, 800, "/Applications/Editor.app/Contents/MacOS/lsp");
        let plan = mac.plan_all();
        assert!(plan.is_empty(), "{:?}", plan.kill);
        assert_eq!(reason(&plan, 1000), Some(KeepReason::CurrentProcess));
        assert_eq!(reason(&plan, 1001), Some(KeepReason::CurrentProcess), "our helper");
        for pid in [800, 801, 802, 803] {
            assert_eq!(reason(&plan, pid), Some(KeepReason::ParentProcess), "pid {pid}");
        }
    }

    #[test]
    fn an_unknown_context_closes_nothing() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        let list = mac.list();
        let lost = PlanContext::from_tables(5555, &mac.processes, &mac.apps, None);
        let options = KillOptions { only_background: false, ..KillOptions::default() };
        assert!(plan_kill_with(&list, &options, &lost).is_empty(), "we aren't among the processes");
    }

    #[test]
    fn terminals_and_apps_with_a_shell_are_kept() {
        let mut mac = Mac::new();
        mac.regular(10, 1, "/Applications/Ghostty.app/Contents/MacOS/ghostty");
        mac.regular(20, 1, "/Applications/Editor.app/Contents/MacOS/Editor");
        mac.agent(21, 20, "/Applications/Editor.app/Contents/MacOS/Editor Helper");
        mac.agent(22, 21, "/bin/zsh");
        mac.agent(23, 22, "/opt/homebrew/bin/cargo");
        mac.regular(30, 1, "/Applications/Other.app/Contents/MacOS/Other");
        mac.regular(40, 902, "/Users/me/project/Electron.app/Contents/MacOS/Electron");
        mac.agent(41, 40, "/Users/me/project/Electron.app/Contents/MacOS/helper");
        let plan = mac.plan_all();
        assert_eq!(killed(&plan), [30]);
        assert_eq!(reason(&plan, 40), Some(KeepReason::FromTerminal), "somebody is trying out their app");
        assert_eq!(reason(&plan, 41), Some(KeepReason::FromTerminal));
        assert_eq!(reason(&plan, 10), Some(KeepReason::RunsTerminal), "even without a shell");
        assert_eq!(reason(&plan, 20), Some(KeepReason::RunsTerminal));
        assert_eq!(reason(&plan, 21), Some(KeepReason::RunsTerminal), "the helper shares the reason");
        assert_eq!(reason(&plan, 23), Some(KeepReason::NotAnApp), "the work inside");
    }

    #[test]
    fn root_and_other_users_are_kept() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        mac.regular(20, 1, "/Applications/Other.app/Contents/MacOS/Other");
        let mut list = mac.list();
        let ctx = mac.context();
        let chat = list.iter_mut().find(|p| p.pid == 10).unwrap();
        chat.is_elevated = Some(true);
        assert_eq!(protection_reason(chat, &ctx), Some(KeepReason::Elevated));
        let as_root = PlanContext { we_are_elevated: true, ..ctx.clone() };
        assert_eq!(protection_reason(chat, &as_root), Some(KeepReason::Elevated), "not even as root");
        chat.is_elevated = None;
        assert_eq!(protection_reason(chat, &ctx), Some(KeepReason::Elevated));
        let other = list.iter_mut().find(|p| p.pid == 20).unwrap();
        other.session_id = ME + 1;
        assert_eq!(protection_reason(other, &ctx), Some(KeepReason::OtherSession));
        mac.processes.iter_mut().filter(|p| p.pid == 10).for_each(|p| p.uid = ME + 1);
        assert!(mac.list().iter().all(|p| p.pid != 10), "another user's processes aren't listed");
    }

    #[test]
    fn a_helper_shares_its_apps_fate() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        mac.agent(11, 10, CHAT_HELPER);
        mac.regular(20, 1, "/Applications/Music Box.app/Contents/MacOS/Music Box");
        mac.agent(21, 20, "/Applications/Music Box.app/Contents/MacOS/decoder");
        mac.windows = vec![10];

        let plan = mac.plan(&KillOptions::default());
        assert_eq!(killed(&plan), [20, 21], "no window");
        assert_eq!(reason(&plan, 10), Some(KeepReason::HasWindow));
        assert_eq!(reason(&plan, 11), Some(KeepReason::HelperOfWindowed));
        let plan = mac.plan(&KillOptions { keep_helpers_of_windowed: false, ..KillOptions::default() });
        assert_eq!(killed(&plan), [20, 21], "a helper never goes without its app");

        let plan = mac.plan(&KillOptions { keep_children_of_whitelist: false, ..whitelist(&["chat"]) });
        assert_eq!(killed(&plan), [20, 21]);
        assert_eq!(reason(&plan, 10), Some(KeepReason::Whitelisted));
        assert_eq!(reason(&plan, 11), Some(KeepReason::ChildOfWhitelisted));

        mac.foreground = Some(20);
        let plan = mac.plan(&whitelist(&[]));
        assert_eq!(killed(&plan), [10, 11]);
        assert_eq!(reason(&plan, 20), Some(KeepReason::Foreground));
        assert_eq!(reason(&plan, 21), Some(KeepReason::Foreground));
        mac.foreground = Some(21);
        let plan = mac.plan(&whitelist(&[]));
        assert_eq!(killed(&plan), [10, 11], "a helper in front");
    }

    /// Some apps let a helper own their windows.
    #[test]
    fn an_app_is_judged_by_its_helpers_too() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        mac.agent(11, 10, CHAT_HELPER);
        mac.windows = vec![11];
        assert!(mac.plan(&KillOptions::default()).is_empty());
        mac.windows.clear();
        assert_eq!(killed(&mac.plan(&KillOptions::default())), [10, 11]);
        let by_helper = whitelist(&["/Applications/Chat.app/Contents/Frameworks/**"]);
        assert!(mac.plan(&by_helper).is_empty(), "keeping only a helper makes no sense");

        let at_least = |mb: u64| KillOptions { min_working_set: mb << 20, ..KillOptions::default() };
        assert_eq!(killed(&mac.plan(&at_least(200))), [10, 11], "together they use 200 MB");
        let plan = mac.plan(&at_least(201));
        assert!(plan.is_empty());
        assert_eq!(reason(&plan, 11), Some(KeepReason::TooSmall));
    }

    #[test]
    fn a_helper_without_its_app_in_the_list_is_kept() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        mac.agent(11, 10, CHAT_HELPER);
        let mut list = mac.list();
        list.retain(|p| p.pid != 10);
        let plan = plan_kill_with(&list, &KillOptions::default(), &mac.context());
        assert!(plan.is_empty());
        assert_eq!(reason(&plan, 11), Some(KeepReason::NotAnApp));
    }

    #[test]
    fn a_launcher_stays_with_its_game() {
        let mut mac = Mac::new();
        let steam = "/Users/me/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/steam_osx";
        let game = "/Users/me/Library/Application Support/Steam/steamapps/common/Doom/Doom.app/Contents/MacOS/Doom";
        let app = mac.regular(10, 1, steam);
        app.name = "Steam".into();
        app.bundle_id = Some("com.valvesoftware.steam".into());
        mac.regular(20, 10, game);
        mac.regular(30, 1, CHAT);
        mac.foreground = Some(20);
        let plan = mac.plan(&KillOptions::default());
        assert_eq!(killed(&plan), [30]);
        assert_eq!(reason(&plan, 10), Some(KeepReason::ForegroundAncestor));
        assert_eq!(reason(&plan, 20), Some(KeepReason::Foreground));

        mac.foreground = None;
        for entry in ["Steam", "steam.app", "STEAM.EXE", "com.valvesoftware.steam", "steam_osx", "~/x/../y", "steam*"] {
            let plan = mac.plan(&whitelist(&[entry]));
            let kept = !killed(&plan).contains(&10);
            assert_eq!(kept, entry != "~/x/../y", "{entry}");
            if kept {
                assert_eq!(reason(&plan, 20), Some(KeepReason::ChildOfWhitelisted), "{entry}: a game it started");
            }
        }
    }

    #[test]
    fn whitelisted_folders() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        for entry in [
            "/Applications/Chat.app",
            "/applications/chat.app/",
            "/Applications",
            "/Applications/**",
            "/Applications/Chat.app/**",
            CHAT,
        ] {
            assert!(mac.plan(&whitelist(&[entry])).is_empty(), "{entry}");
        }
        for entry in ["/Applications/Chat", "/Applications/Other.app", "/", "//", "/Applications/C*t.app", "", "  "] {
            assert_eq!(killed(&mac.plan(&whitelist(&[entry]))), [10], "{entry}");
        }
        assert_eq!(with_home("~/Games"), format!("{}/Games", std::env::var("HOME").unwrap().trim_end_matches('/')));
        assert_eq!(with_home("~other/Games"), "~other/Games");
        assert_eq!(with_home("/x/~/y"), "/x/~/y");
    }

    #[test]
    fn unknown_paths_and_flags() {
        let mut mac = Mac::new();
        mac.regular(10, 1, CHAT);
        let ctx = mac.context();
        let mut chat = mac.list().into_iter().find(|p| p.pid == 10).unwrap();
        assert_eq!(protection_reason(&chat, &ctx), None);
        chat.is_protected = true;
        assert_eq!(protection_reason(&chat, &ctx), Some(KeepReason::MarkedProtected));
        chat.exe_path = None;
        assert_eq!(protection_reason(&chat, &ctx), Some(KeepReason::UnknownPath));
        chat.exe_path = Some(PathBuf::from("/usr/bin/true"));
        assert_eq!(protection_reason(&chat, &ctx), Some(KeepReason::SystemDirectory));
        chat.exe_name = "Finder".into();
        assert_eq!(protection_reason(&chat, &ctx), Some(KeepReason::ProtectedName));
    }
}
