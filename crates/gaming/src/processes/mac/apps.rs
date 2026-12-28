//! Which processes are ordinary apps, and which belong to one.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sauron_mac::app::RunningApp;
use sauron_mac::process::Process;

/// Programs that people work in. An app that started one of them is a terminal, or an editor with
/// one open, whatever its name.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "tcsh", "csh", "ksh", "dash", "nu", "pwsh", "xonsh", "elvish", "tmux", "screen",
    "zellij", "login",
];

/// The ordinary apps that are running, and the helpers of each. Built from the live system by
/// [`super::super::PlanContext::current`]; from made-up processes in tests.
///
/// *Ordinary* means what macOS calls a regular app: it has a Dock icon and a menu bar, and
/// something in it called Quit. Menu bar extras, agents, daemons and command-line programs are not.
///
/// A *helper* is a process that an app started, directly or through other helpers, that belongs to
/// the same user and is part of the app: its executable is inside the app's bundle, or it has the
/// app's name. Everything else an app started (a compiler, a game) is not its helper.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppTable {
    apps: HashMap<u32, App>,
    /// Helper → its app.
    helpers: HashMap<u32, u32>,
}

/// What the rules need to know about an ordinary app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct App {
    pub(super) pid: u32,
    /// The name used for its process.
    pub(super) name: String,
    /// The path of its process.
    pub(super) path: Option<PathBuf>,
    /// A shell or terminal multiplexer descends from it.
    pub(super) runs_shell: bool,
    /// It descends from one itself.
    pub(super) from_shell: bool,
    info: RunningApp,
}

impl App {
    /// Whether `wanted` is its name, in English or the user's language, or its bundle identifier.
    pub(super) fn is(&self, wanted: &str) -> bool {
        self.info.is(wanted)
    }

    fn has_part(&self, process: &Process) -> bool {
        let in_bundle = match (&self.info.bundle_path, &process.path) {
            (Some(bundle), Some(path)) => path.starts_with(bundle),
            _ => false,
        };
        in_bundle || process.name == self.name
    }
}

impl AppTable {
    /// Sorts out `processes`, which should be *all* that run, other users' included: a terminal
    /// starts its shell through a process of root's.
    pub fn new(processes: &[Process], running: &[RunningApp]) -> Self {
        let by_pid: HashMap<i32, &Process> = processes.iter().map(|p| (p.pid, p)).collect();
        let mut apps: HashMap<i32, App> = running
            .iter()
            .filter(|a| a.is_regular)
            .filter_map(|a| {
                let process = by_pid.get(&a.pid)?;
                let app = App {
                    pid: u32::try_from(a.pid).ok()?,
                    name: process.name.clone(),
                    path: process.path.clone(),
                    runs_shell: false,
                    from_shell: ancestors(a.pid, &by_pid)
                        .iter()
                        .any(|pid| by_pid.get(pid).is_some_and(|p| is_shell(p))),
                    info: a.clone(),
                };
                Some((a.pid, app))
            })
            .collect();

        let mut helpers = HashMap::new();
        for process in processes {
            let above = ancestors(process.pid, &by_pid);
            if is_shell(process) {
                for pid in &above {
                    if let Some(app) = apps.get_mut(pid) {
                        app.runs_shell = true;
                    }
                }
            }
            if apps.contains_key(&process.pid) {
                continue;
            }
            let Some(app) = above.iter().find_map(|pid| apps.get(pid)) else { continue };
            let same_user = by_pid.get(&app.info.pid).is_some_and(|p| p.uid == process.uid);
            if same_user
                && app.has_part(process)
                && let Ok(pid) = u32::try_from(process.pid)
            {
                helpers.insert(pid, app.pid);
            }
        }
        Self { apps: apps.into_values().map(|a| (a.pid, a)).collect(), helpers }
    }

    /// The ordinary app that the process is or belongs to.
    pub fn app_of(&self, pid: u32) -> Option<u32> {
        self.apps.contains_key(&pid).then_some(pid).or_else(|| self.helpers.get(&pid).copied())
    }

    pub(super) fn app(&self, pid: u32) -> Option<&App> {
        self.apps.get(&pid)
    }
}

fn is_shell(process: &Process) -> bool {
    let file = process.path.as_deref().and_then(Path::file_name).and_then(|n| n.to_str());
    SHELLS.contains(&file.unwrap_or(&process.name))
}

/// The processes above `pid`, nearest first; ends at an unknown parent or a cycle.
pub(super) fn ancestors(pid: i32, by_pid: &HashMap<i32, &Process>) -> Vec<i32> {
    let mut out = Vec::new();
    let mut seen = HashSet::from([pid]);
    let mut current = pid;
    while let Some(parent) = by_pid.get(&current).map(|p| p.ppid)
        && parent > 0
        && seen.insert(parent)
    {
        out.push(parent);
        current = parent;
    }
    out
}

/// Made-up processes and apps.
#[cfg(test)]
pub(super) mod made_up {
    use std::time::Duration;

    use sauron_mac::process::{app_name_for_path, bundle_path};

    use super::*;

    pub(in crate::processes) const ME: u32 = 501;

    pub(in crate::processes) fn process(pid: i32, ppid: i32, path: &str) -> Process {
        Process {
            pid,
            ppid,
            uid: ME,
            path: Some(PathBuf::from(path)),
            name: app_name_for_path(Path::new(path)),
            started: None,
            resident_bytes: 100 << 20,
            cpu_time: Duration::ZERO,
        }
    }

    /// The app that `process` is the main process of.
    pub(in crate::processes) fn app(process: &Process, regular: bool) -> RunningApp {
        let path = process.path.clone();
        RunningApp {
            pid: process.pid,
            name: process.name.clone(),
            bundle_id: Some(format!("org.example.{}", process.name.replace(' ', "-"))),
            bundle_path: path.as_deref().and_then(bundle_path),
            executable_path: path,
            is_regular: regular,
            is_hidden: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::made_up::{app, process};
    use super::*;

    const CHAT: &str = "/Applications/Chat.app/Contents/MacOS/Chat";
    const RENDERER: &str =
        "/Applications/Chat.app/Contents/Frameworks/Chat Helper (Renderer).app/Contents/MacOS/Chat Helper (Renderer)";

    #[test]
    fn helpers_belong_to_the_app_that_started_them() {
        let processes = [
            process(10, 1, CHAT),
            process(11, 10, RENDERER),
            process(12, 11, RENDERER),
            process(13, 10, "/Applications/Chat.app/Contents/MacOS/updater"),
            process(20, 10, "/opt/homebrew/bin/node"),
            process(21, 1, RENDERER),
            process(22, 999, RENDERER),
        ];
        let table = AppTable::new(&processes, &[app(&processes[0], true)]);
        for pid in [10, 11, 12, 13] {
            assert_eq!(table.app_of(pid), Some(10), "pid {pid}");
        }
        assert_eq!(table.app_of(20), None, "started by the app, but not part of it");
        assert_eq!(table.app_of(21), None, "launchd started it: it may outlive the app");
        assert_eq!(table.app_of(22), None, "unknown parent");
        assert_eq!(table.app_of(4711), None);
        assert!(!table.app(10).unwrap().runs_shell);
        assert!(table.app(11).is_none(), "a helper is not an app");
    }

    #[test]
    fn a_bundle_without_the_usual_ending_still_contains_its_helpers() {
        let main = "/Users/me/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/steam_osx";
        let helper = "/Users/me/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/Frameworks/Steam Helper.app/Contents/MacOS/Steam Helper";
        let processes = [process(10, 1, main), process(11, 10, helper)];
        let mut steam = app(&processes[0], true);
        assert_eq!(AppTable::new(&processes, &[steam.clone()]).app_of(11), None, "no bundle known, another name");
        steam.bundle_path = Some("/Users/me/Library/Application Support/Steam/Steam.AppBundle/Steam".into());
        assert_eq!(AppTable::new(&processes, &[steam]).app_of(11), Some(10));
    }

    #[test]
    fn only_regular_apps_count() {
        let processes = [
            process(10, 1, "/Applications/Clock.app/Contents/MacOS/Clock"),
            process(11, 10, "/Applications/Clock.app/Contents/MacOS/tick"),
        ];
        let table = AppTable::new(&processes, &[app(&processes[0], false)]);
        assert_eq!(table.app_of(10), None, "a menu bar extra");
        assert_eq!(table.app_of(11), None);
        let gone = process(99, 1, CHAT);
        assert_eq!(AppTable::new(&processes, &[app(&gone, true)]).app_of(99), None, "no longer running");
    }

    #[test]
    fn an_app_started_by_an_app_is_its_own() {
        let game = "/Users/me/Games/Doom.app/Contents/MacOS/Doom";
        let processes = [
            process(10, 1, CHAT),
            process(20, 10, game),
            process(21, 20, "/Users/me/Games/Doom.app/Contents/MacOS/crash"),
        ];
        let table = AppTable::new(&processes, &[app(&processes[0], true), app(&processes[1], true)]);
        assert_eq!(table.app_of(20), Some(20));
        assert_eq!(table.app_of(21), Some(20), "the nearest app");
    }

    #[test]
    fn another_users_process_is_no_helper() {
        let mut root = process(11, 10, RENDERER);
        root.uid = 0;
        let processes = [process(10, 1, CHAT), root];
        assert_eq!(AppTable::new(&processes, &[app(&processes[0], true)]).app_of(11), None);
    }

    #[test]
    fn shells_are_noticed_through_any_number_of_processes() {
        let mut login = process(11, 10, "/usr/bin/login");
        login.uid = 0;
        let mut nameless = process(31, 30, "/bin/zsh");
        nameless.path = None;
        nameless.name = "zsh".into();
        let processes = [
            process(10, 1, "/Applications/Term.app/Contents/MacOS/Term"),
            login,
            process(20, 1, "/Applications/Editor.app/Contents/MacOS/Editor"),
            process(21, 20, "/Applications/Editor.app/Contents/MacOS/pty"),
            process(22, 21, "/opt/homebrew/bin/fish"),
            process(30, 1, CHAT),
            nameless,
            process(40, 1, "/Applications/Quiet.app/Contents/MacOS/Quiet"),
            process(41, 40, "/usr/local/bin/zshot"),
        ];
        let running: Vec<RunningApp> = [0, 2, 5, 7].map(|i| app(&processes[i], true)).to_vec();
        let table = AppTable::new(&processes, &running);
        for pid in [10, 20, 30] {
            assert!(table.app(pid).unwrap().runs_shell, "pid {pid}");
        }
        assert!(!table.app(40).unwrap().runs_shell, "only the whole name counts");
    }

    #[test]
    fn apps_started_from_a_shell() {
        let processes = [
            process(10, 1, "/Applications/Term.app/Contents/MacOS/Term"),
            process(11, 10, "/bin/zsh"),
            process(12, 11, "/opt/homebrew/bin/npm"),
            process(13, 12, CHAT),
            process(14, 13, RENDERER),
            process(20, 1, "/Applications/Quiet.app/Contents/MacOS/Quiet"),
        ];
        let running: Vec<RunningApp> = [0, 3, 5].map(|i| app(&processes[i], true)).to_vec();
        let table = AppTable::new(&processes, &running);
        assert!(table.app(13).unwrap().from_shell);
        assert!(!table.app(10).unwrap().from_shell && !table.app(20).unwrap().from_shell);
        assert_eq!(table.app_of(14), Some(13));
    }

    #[test]
    fn cycles_end() {
        let processes = [process(10, 11, CHAT), process(11, 10, RENDERER), process(12, 12, RENDERER)];
        let table = AppTable::new(&processes, &[app(&processes[0], true)]);
        assert_eq!(table.app_of(11), Some(10));
        assert_eq!(table.app_of(12), None);
        let by_pid = processes.iter().map(|p| (p.pid, p)).collect();
        assert_eq!(ancestors(10, &by_pid), [11]);
        assert_eq!(ancestors(12, &by_pid), []);
    }
}
