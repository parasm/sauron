//! Running programs by name: for automation triggers ("when X starts") and for quitting
//! apps from the Performance view.

use std::path::Path;

use sauron_mac::app::RunningApp;
use sauron_mac::process::{self, Process, bundle_path, same_app};

/// What is running at one moment.
pub struct Running {
    apps: Vec<RunningApp>,
    /// Names of the programs that aren't part of an app.
    programs: Vec<String>,
}

impl Running {
    pub fn now() -> Self {
        let on_its_own = |p: &Process| p.path.as_deref().is_none_or(|path| bundle_path(path).is_none());
        Self {
            apps: sauron_mac::app::running().into_iter().filter(is_app_itself).collect(),
            programs: process::list().into_iter().filter(on_its_own).map(|p| p.name).collect(),
        }
    }

    /// Whether the app or program the user means is running: by its name, with or without `.app`
    /// (or the `.exe` of a list from Windows), its bundle identifier or its path.
    pub fn has(&self, wanted: &str) -> bool {
        let wanted = normalize_exe(wanted);
        self.apps.iter().any(|a| means(a, &wanted)) || self.programs.iter().any(|p| same_app(&wanted, p))
    }
}

/// Whether the bundle is part of another app, like the helpers of a browser.
fn is_nested(bundle: &Path) -> bool {
    bundle_path(bundle).is_some_and(|outermost| outermost != bundle)
}

/// The app rather than a part of it. Its widgets run while the app is closed.
fn is_app_itself(a: &RunningApp) -> bool {
    let Some(bundle) = &a.bundle_path else { return false };
    let is_extension = bundle.extension().is_some_and(|e| e == "appex" || e == "xpc");
    // Simulator is inside Xcode but an app of its own.
    !is_extension && (a.is_regular || !is_nested(bundle))
}

fn means(a: &RunningApp, wanted: &str) -> bool {
    match &a.bundle_path {
        // Its app name is that of the app around it.
        Some(bundle) if is_nested(bundle) => {
            let own_name = bundle.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            same_app(wanted, &a.name) || same_app(wanted, &own_name) || a.bundle_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(wanted))
        }
        _ => a.is(wanted),
    }
}

/// Things Sauron never quits: the desktop itself, and Sauron.
const PROTECTED: &[&str] = &[
    "kernel_task", "launchd", "windowserver", "loginwindow", "finder", "dock", "systemuiserver", "controlcenter",
    "control center", "notificationcenter", "notification center", "spotlight", "windowmanager", "cfprefsd", "tccd",
    "securityd", "secd", "trustd", "opendirectoryd", "coreaudiod", "bluetoothd", "airportd", "configd", "powerd",
    "logd", "distnoted", "usereventagent", "runningboardd", "launchservicesd", "coreservicesd", "coreservicesuiagent",
    "mds", "mds_stores", "mdworker_shared", "sharingd", "textinputmenuagent", "sauron",
];

pub fn is_protected(name: &str) -> bool {
    PROTECTED.contains(&normalize_exe(name).as_str())
}

/// Background parts of macOS aren't Sauron's to stop.
fn is_system_service(p: &Process) -> bool {
    p.path.as_ref().is_none_or(|path| ["/System/", "/usr/libexec/", "/usr/sbin/", "/sbin/"].iter().any(|dir| path.starts_with(dir)))
}

/// What "Quit" means for everything that goes by one name.
#[derive(Debug, PartialEq, Eq)]
enum Quit {
    /// Ask these apps, as Cmd+Q does. Their helpers leave with them.
    Apps(Vec<i32>),
    /// SIGTERM for these programs, which have no windows that could ask to save.
    Programs(Vec<i32>),
    /// Nothing, and why.
    Leave(&'static str),
}

fn how_to_quit(matching: &[Process], apps: &[RunningApp]) -> Quit {
    if matching.is_empty() {
        return Quit::Leave("is already gone");
    }
    let main: Vec<i32> = matching.iter().map(|p| p.pid).filter(|pid| apps.iter().any(|a| a.pid == *pid && is_app_itself(a))).collect();
    if !main.is_empty() {
        return Quit::Apps(main);
    }
    let programs: Vec<&Process> = matching.iter().filter(|p| !is_system_service(p)).collect();
    if programs.is_empty() {
        return Quit::Leave("is a part of macOS that Sauron leaves alone");
    }
    // A widget, or `git` out of Xcode: not what somebody who quits the app has in mind.
    let own: Vec<i32> = programs.iter().filter(|p| p.path.as_deref().is_none_or(|path| bundle_path(path).is_none())).map(|p| p.pid).collect();
    if own.is_empty() { Quit::Leave("isn't open; only helpers of it are running") } else { Quit::Programs(own) }
}

/// Asks everything with this name to quit (except protected ones), and says what came of it.
/// Nothing is ever killed.
pub fn end(name: &str) -> String {
    let target = normalize_exe(name);
    if target.is_empty() || is_protected(&target) {
        return format!("{name} is protected");
    }
    let me = std::process::id() as i32;
    let matching: Vec<Process> = process::list().into_iter().filter(|p| p.name.to_lowercase() == target && p.pid != me).collect();
    let (pids, results): (Vec<i32>, Vec<_>) = match how_to_quit(&matching, &sauron_mac::app::running()) {
        Quit::Leave(why) => return format!("{name} {why}"),
        Quit::Apps(pids) => pids.into_iter().map(|pid| (pid, sauron_mac::app::quit_pid(pid))).unzip(),
        Quit::Programs(pids) => pids.into_iter().map(|pid| (pid, process::terminate(pid))).unzip(),
    };
    for (pid, result) in pids.iter().zip(&results) {
        if let Err(e) = result {
            log::warn!("could not quit {name} ({pid}): {e}");
        }
    }
    match results.into_iter().find_map(Result::err) {
        None => format!("Asked {name} to quit"),
        Some(e) => format!("{name} can't be asked to quit: {e}"),
    }
}

/// Normalises a user-typed app name for comparison: `Steam`, `Steam.app`,
/// `/Applications/Steam.app` → `steam`.
pub fn normalize_exe(name: &str) -> String {
    let base = name.trim().trim_end_matches('/').rsplit('/').next().unwrap_or("").to_lowercase();
    base.strip_suffix(".app").map(str::to_owned).unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_names() {
        assert_eq!(normalize_exe("Steam"), "steam");
        assert_eq!(normalize_exe("/Applications/Google Chrome.app/"), "google chrome");
        assert_eq!(normalize_exe(" zoom.us.app "), "zoom.us");
        assert_eq!(normalize_exe(""), "");
    }

    #[test]
    fn protects_the_desktop() {
        for name in ["Finder", "WindowServer", "Dock.app", "Sauron", "launchd"] {
            assert!(is_protected(name), "{name}");
            assert_eq!(end(name), format!("{name} is protected"));
        }
        assert!(!is_protected("Steam"));
    }

    #[test]
    fn sees_itself() {
        // The test binary is always running.
        let running = Running::now();
        let me = std::env::current_exe().unwrap();
        assert!(running.has(&me.to_string_lossy()));
        assert!(running.has("Finder") && running.has("com.apple.finder") && running.has("finder.app"));
        assert!(!running.has("") && !running.has("definitely-not-running-xyz"));
    }

    fn app(pid: i32, name: &str, id: &str, bundle: &str, is_regular: bool) -> RunningApp {
        RunningApp {
            pid,
            name: name.into(),
            bundle_id: Some(id.into()),
            bundle_path: Some(bundle.into()),
            executable_path: Some(Path::new(bundle).join("Contents/MacOS/x")),
            is_regular,
            is_hidden: false,
        }
    }

    fn running(apps: &[RunningApp]) -> Running {
        Running { apps: apps.iter().filter(|a| is_app_itself(a)).cloned().collect(), programs: vec!["node".into()] }
    }

    #[test]
    fn only_the_app_itself_counts_as_running() {
        let steam = app(1, "Steam", "com.valvesoftware.steam", "/Users/me/Library/Application Support/Steam/Steam.AppBundle/Steam", true);
        let r = running(std::slice::from_ref(&steam));
        for name in ["Steam", "steam.exe", "/Applications/Steam.app", "com.valvesoftware.steam", "Node"] {
            assert!(r.has(name), "{name}");
        }
        let widget = app(2, "Calendar", "com.apple.iCal.widget", "/System/Applications/Calendar.app/Contents/PlugIns/CalendarWidget.appex", false);
        let helper = app(3, "Google Chrome Helper", "com.google.Chrome.helper", "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper.app", false);
        let r = running(&[widget, helper]);
        assert!(!r.has("Calendar") && !r.has("Google Chrome"));
        let simulator = app(4, "Simulator", "com.apple.iphonesimulator", "/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app", true);
        let r = running(&[simulator]);
        assert!(r.has("Simulator") && r.has("com.apple.iphonesimulator") && !r.has("Xcode"));
    }

    #[test]
    fn quitting_never_hits_parts_of_an_app() {
        let process = |pid: i32, path: &str| Process { pid, path: Some(path.into()), name: process::app_name_for_path(Path::new(path)), ..process::get(std::process::id() as i32).unwrap() };
        let chrome = app(1, "Google Chrome", "com.google.Chrome", "/Applications/Google Chrome.app", true);
        let of_chrome = [process(1, "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"), process(2, "/Applications/Google Chrome.app/Contents/Frameworks/x")];
        assert_eq!(how_to_quit(&of_chrome, &[chrome]), Quit::Apps(vec![1]));
        assert_eq!(how_to_quit(&[process(3, "/Applications/Xcode.app/Contents/Developer/usr/bin/git")], &[]), Quit::Leave("isn't open; only helpers of it are running"));
        assert!(matches!(how_to_quit(&[process(4, "/usr/libexec/secinitd")], &[]), Quit::Leave(_)));
        assert_eq!(how_to_quit(&[process(5, "/opt/homebrew/bin/node")], &[]), Quit::Programs(vec![5]));
        assert_eq!(how_to_quit(&[], &[]), Quit::Leave("is already gone"));
    }
}
