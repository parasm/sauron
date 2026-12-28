//! The pure part of "close background apps": [`plan_kill_with`], which turns a process list plus
//! options into a [`KillPlan`] without touching the system. The safety rules differ between the
//! systems and are in `win/rules.rs` and `mac/rules.rs`. Fully unit-tested with synthetic process
//! lists.

use std::collections::{HashMap, HashSet};
use std::fmt;
#[cfg(windows)]
use std::path::PathBuf;

use super::ProcessInfo;
use super::os::rules;

pub use rules::{PROTECTED_NAMES, is_protected_name, protection_reason};

/// Why a process is kept out of a [`KillPlan`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeepReason {
    /// It is us.
    CurrentProcess,
    /// It is our parent (the shell or terminal that launched Sauron).
    ParentProcess,
    /// It belongs to another session (on macOS, to another user).
    OtherSession,
    /// Its name is on [`PROTECTED_NAMES`].
    ProtectedName,
    /// Its executable lives under `%WINDIR%`, or in a folder that belongs to macOS.
    SystemDirectory,
    /// Its executable path could not be read (we do not kill what we cannot identify).
    UnknownPath,
    /// It runs elevated (or its elevation is unknown) while we do not; on macOS, it runs as root.
    Elevated,
    /// The lister flagged it protected (`ProcessInfo::is_protected`).
    MarkedProtected,
    /// macOS: it is no ordinary app and no helper of one, but a daemon, an agent, a menu bar extra
    /// or a command-line program.
    NotAnApp,
    /// macOS: it is a terminal, or an app in which a shell is running.
    RunsTerminal,
    /// macOS: it is an app that somebody started from a shell, so it belongs to their work there.
    FromTerminal,
    /// It matched a whitelist entry.
    Whitelisted,
    /// One of its ancestors matched a whitelist entry.
    ChildOfWhitelisted,
    /// It owns the foreground window.
    Foreground,
    /// It is an ancestor of the foreground process (the launcher that started the game).
    ForegroundAncestor,
    /// It has a visible window and only background processes were requested.
    HasWindow,
    /// It has no window itself but descends from a process that has one (browser renderer,
    /// Electron helper), and only background processes were requested.
    HelperOfWindowed,
    /// Its working set is below the requested minimum.
    TooSmall,
}

impl KeepReason {
    /// True for the safety rules that no option can override (as opposed to the user's
    /// whitelist/foreground/window/size preferences).
    pub fn is_protection(&self) -> bool {
        matches!(
            self,
            KeepReason::CurrentProcess
                | KeepReason::ParentProcess
                | KeepReason::OtherSession
                | KeepReason::ProtectedName
                | KeepReason::SystemDirectory
                | KeepReason::UnknownPath
                | KeepReason::Elevated
                | KeepReason::MarkedProtected
                | KeepReason::NotAnApp
                | KeepReason::RunsTerminal
                | KeepReason::FromTerminal
        )
    }
}

impl fmt::Display for KeepReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let or_on_mac = |windows, mac| if cfg!(windows) { windows } else { mac };
        f.write_str(match self {
            KeepReason::CurrentProcess => "this is Sauron",
            KeepReason::ParentProcess => "launched Sauron",
            KeepReason::OtherSession => or_on_mac("another session", "another user's"),
            KeepReason::ProtectedName => or_on_mac("Windows component", "part of macOS"),
            KeepReason::SystemDirectory => or_on_mac("in the Windows directory", "in a system folder"),
            KeepReason::UnknownPath => "path unknown",
            KeepReason::Elevated => or_on_mac("elevated", "runs as root"),
            KeepReason::MarkedProtected => "protected",
            KeepReason::NotAnApp => "background process, not an app",
            KeepReason::RunsTerminal => "runs a terminal",
            KeepReason::FromTerminal => "started from a terminal",
            KeepReason::Whitelisted => "whitelisted",
            KeepReason::ChildOfWhitelisted => "child of a whitelisted process",
            KeepReason::Foreground => "in the foreground",
            KeepReason::ForegroundAncestor => "launched the foreground app",
            KeepReason::HasWindow => "has a window",
            KeepReason::HelperOfWindowed => "helper of an app with a window",
            KeepReason::TooSmall => "below the memory threshold",
        })
    }
}

/// User preferences for [`plan_kill`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct KillOptions {
    /// Executable names (`steam.exe`, `steam`, `discord*`) or path globs (`C:\Games\**`),
    /// case-insensitive; see [`super::glob_match`] for the syntax. On macOS also app names
    /// (`Steam`), bundle identifiers (`com.valvesoftware.steam`), and folders or apps with
    /// everything in them (`/Applications/Steam.app`, `~/Games`).
    pub whitelist: Vec<String>,
    /// Keep the process that owns the foreground window (the game) and its ancestors (the
    /// launcher that started it).
    pub keep_foreground: bool,
    /// Only kill processes without a visible top-level window.
    pub only_background: bool,
    /// Keep descendants of whitelisted processes (a game launched by a whitelisted launcher).
    pub keep_children_of_whitelist: bool,
    /// With `only_background`: also keep windowless processes that descend from a process
    /// with a window (browser renderers, Electron/Chromium helpers, crash handlers). An app's
    /// own helpers always stay with it on macOS, whatever this and
    /// `keep_children_of_whitelist` say.
    pub keep_helpers_of_windowed: bool,
    /// Skip processes whose working set is smaller than this many bytes (0 = no minimum).
    pub min_working_set: u64,
}

impl Default for KillOptions {
    /// Conservative: nothing whitelisted, keep the foreground (and its launcher), only
    /// background processes, keep children of whitelisted and of windowed processes, no size
    /// minimum.
    fn default() -> Self {
        Self {
            whitelist: Vec::new(),
            keep_foreground: true,
            only_background: true,
            keep_children_of_whitelist: true,
            keep_helpers_of_windowed: true,
            min_working_set: 0,
        }
    }
}

/// Facts about the calling process and session that the safety rules need. Built from
/// the live system by [`PlanContext::current`]; constructed by hand in tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanContext {
    /// Our PID.
    pub current_pid: u32,
    /// Our parent's PID, if known.
    pub current_parent_pid: Option<u32>,
    /// Our session id, or user id on macOS.
    pub current_session: u32,
    /// Whether we run elevated (then elevated processes are fair game, but not on macOS).
    pub we_are_elevated: bool,
    /// The PID owning the foreground window, if any.
    pub foreground_pid: Option<u32>,
    /// `%WINDIR%` (`C:\Windows`).
    #[cfg(windows)]
    pub windir: PathBuf,
    /// Everything that led to our being started, our parent first: a terminal and its shell, say.
    #[cfg(target_os = "macos")]
    pub ancestors: Vec<u32>,
    /// The ordinary apps and their helpers. Whatever is not in it is never closed.
    #[cfg(target_os = "macos")]
    pub apps: super::AppTable,
}

/// The outcome of planning: what to kill and what to keep, with reasons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KillPlan {
    /// Processes to terminate, largest working set first.
    pub kill: Vec<ProcessInfo>,
    /// Processes left alone, in input order, each with the first reason that applied.
    pub keep: Vec<(ProcessInfo, KeepReason)>,
}

impl KillPlan {
    /// Sum of the working sets of the processes to kill.
    pub fn freed_bytes_estimate(&self) -> u64 {
        self.kill.iter().map(|p| p.working_set_bytes).sum()
    }

    /// True when there is nothing to kill.
    pub fn is_empty(&self) -> bool {
        self.kill.is_empty()
    }
}

/// Plans against the live context ([`PlanContext::current`]). Pure apart from reading our
/// own PID/session/elevation and the foreground window; see [`plan_kill_with`].
pub fn plan_kill(processes: &[ProcessInfo], options: &KillOptions) -> KillPlan {
    plan_kill_with(processes, options, &PlanContext::current())
}

/// The entries of a whitelist that keep any of these processes. What an entry can be is
/// explained at [`KillOptions::whitelist`].
pub fn whitelist_entries_for(whitelist: &[String], processes: &[ProcessInfo]) -> Vec<String> {
    let ctx = PlanContext::current();
    whitelist.iter().filter(|w| processes.iter().any(|p| rules::whitelists(w, p, &ctx))).cloned().collect()
}

/// Ancestors of `pid` that are in the list (nearest first), stopping at unknown parents and
/// cycles (PID reuse can make parent chains loop).
fn ancestors<'a>(pid: u32, by_pid: &'a HashMap<u32, &'a ProcessInfo>) -> Vec<&'a ProcessInfo> {
    let mut out = Vec::new();
    let mut visited = HashSet::from([pid]);
    let mut cur = by_pid.get(&pid).map_or(0, |p| p.parent_pid);
    while cur != 0 && visited.insert(cur) {
        match by_pid.get(&cur) {
            Some(parent) => {
                out.push(*parent);
                cur = parent.parent_pid;
            }
            None => break,
        }
    }
    out
}

/// What a process, or an app and its helpers together, bring to the decision.
#[derive(Clone, Copy, Debug, Default)]
struct Combined {
    whitelisted: bool,
    has_window: bool,
    working_set: u64,
}

/// Why a helper is kept when its app is kept for `reason`.
fn for_helper(reason: KeepReason) -> KeepReason {
    match reason {
        KeepReason::Whitelisted => KeepReason::ChildOfWhitelisted,
        KeepReason::HasWindow => KeepReason::HelperOfWindowed,
        other => other,
    }
}

/// Pure planner. Rule order per process: safety rules ([`protection_reason`]), whitelist,
/// children of whitelisted processes, foreground process, ancestors of the foreground
/// process, visible window, helpers of windowed processes, working-set minimum; whatever
/// remains is killed. Duplicate PIDs are planned once. `kill` is sorted by working set,
/// largest first.
///
/// On macOS an app is decided together with its helpers: what one of them brings (a window, a
/// place in front, a whitelist match, its memory) counts for all, and they are all closed or all
/// kept.
pub fn plan_kill_with(processes: &[ProcessInfo], options: &KillOptions, ctx: &PlanContext) -> KillPlan {
    let mut seen = HashSet::new();
    let unique: Vec<&ProcessInfo> = processes.iter().filter(|p| seen.insert(p.pid)).collect();
    let by_pid: HashMap<u32, &ProcessInfo> = unique.iter().map(|p| (p.pid, *p)).collect();

    // Where a process is decided: in the app it belongs to, or by itself.
    let lead = |pid: u32| rules::app_of(pid, ctx).unwrap_or(pid);
    let mut combined: HashMap<u32, Combined> = HashMap::new();
    for p in &unique {
        let c = combined.entry(lead(p.pid)).or_default();
        c.whitelisted |= options.whitelist.iter().any(|w| rules::whitelists(w, p, ctx));
        c.has_window |= p.has_visible_window;
        c.working_set += p.working_set_bytes;
    }
    let of = |pid: u32| combined.get(&pid).copied().unwrap_or_default();

    let foreground = ctx.foreground_pid.filter(|_| options.keep_foreground).map(lead);
    let foreground_ancestors: HashSet<u32> =
        foreground.map(|fg| ancestors(fg, &by_pid).iter().map(|p| p.pid).collect()).unwrap_or_default();

    let decide = |p: &ProcessInfo| {
        if let Some(r) = protection_reason(p, ctx) {
            Some(r)
        } else if of(p.pid).whitelisted {
            Some(KeepReason::Whitelisted)
        } else if options.keep_children_of_whitelist && ancestors(p.pid, &by_pid).iter().any(|a| of(a.pid).whitelisted) {
            Some(KeepReason::ChildOfWhitelisted)
        } else if foreground == Some(p.pid) {
            Some(KeepReason::Foreground)
        } else if foreground_ancestors.contains(&p.pid) {
            Some(KeepReason::ForegroundAncestor)
        } else if options.only_background && of(p.pid).has_window {
            Some(KeepReason::HasWindow)
        } else if options.only_background
            && options.keep_helpers_of_windowed
            && ancestors(p.pid, &by_pid).iter().any(|a| of(a.pid).has_window)
        {
            Some(KeepReason::HelperOfWindowed)
        } else if of(p.pid).working_set < options.min_working_set {
            Some(KeepReason::TooSmall)
        } else {
            None
        }
    };

    let mut plan = KillPlan::default();
    for p in &unique {
        let app = lead(p.pid);
        let reason = if app == p.pid {
            decide(p)
        } else if let Some(r) = protection_reason(p, ctx) {
            Some(r)
        } else if let Some(app) = by_pid.get(&app) {
            decide(app).map(for_helper)
        } else {
            // Without the app there is nothing that could be asked to close.
            Some(KeepReason::NotAnApp)
        };
        match reason {
            Some(r) => plan.keep.push(((*p).clone(), r)),
            None => plan.kill.push((*p).clone()),
        }
    }
    plan.kill.sort_by(|a, b| b.working_set_bytes.cmp(&a.working_set_bytes).then(a.pid.cmp(&b.pid)));
    plan
}

/// Made-up processes. Their paths are Windows' on both systems; the rules they test are the same.
#[cfg(test)]
pub(super) mod testing {
    use std::path::PathBuf;

    use super::*;

    pub(in crate::processes) const MB: u64 = 1024 * 1024;

    pub(in crate::processes) fn ctx() -> PlanContext {
        PlanContext {
            current_pid: 1000,
            current_parent_pid: Some(900),
            current_session: 1,
            we_are_elevated: false,
            foreground_pid: Some(2000),
            #[cfg(windows)]
            windir: PathBuf::from(r"C:\Windows"),
            #[cfg(target_os = "macos")]
            ancestors: vec![900],
            #[cfg(target_os = "macos")]
            apps: Default::default(),
        }
    }

    pub(in crate::processes) fn proc(pid: u32, parent: u32, path: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid: parent,
            exe_name: path.rsplit(['\\', '/']).next().unwrap().to_string(),
            exe_path: Some(PathBuf::from(path)),
            session_id: 1,
            is_elevated: Some(false),
            has_visible_window: false,
            working_set_bytes: 100 * MB,
            is_protected: false,
            started: None,
        }
    }

    pub(in crate::processes) fn opts(whitelist: &[&str]) -> KillOptions {
        KillOptions { whitelist: whitelist.iter().map(|s| s.to_string()).collect(), ..KillOptions::default() }
    }

    pub(in crate::processes) fn kill_pids(plan: &KillPlan) -> Vec<u32> {
        plan.kill.iter().map(|p| p.pid).collect()
    }

    pub(in crate::processes) fn keep_reason(plan: &KillPlan, pid: u32) -> Option<KeepReason> {
        plan.keep.iter().find(|(p, _)| p.pid == pid).map(|(_, r)| r.clone())
    }

    /// [`plan_kill_with`], for processes that are each an ordinary app of its own.
    pub(in crate::processes) fn planned(processes: &[ProcessInfo], options: &KillOptions, ctx: &PlanContext) -> KillPlan {
        #[cfg(target_os = "macos")]
        let ctx = &PlanContext { apps: all_apps(processes), ..ctx.clone() };
        plan_kill_with(processes, options, ctx)
    }

    #[cfg(target_os = "macos")]
    fn all_apps(processes: &[ProcessInfo]) -> super::super::AppTable {
        let processes: Vec<_> = processes
            .iter()
            .map(|p| sauron_mac::process::Process {
                pid: p.pid as i32,
                ppid: p.parent_pid as i32,
                uid: p.session_id,
                path: p.exe_path.clone(),
                name: p.exe_name.clone(),
                started: None,
                resident_bytes: p.working_set_bytes,
                cpu_time: Default::default(),
            })
            .collect();
        let apps: Vec<_> = processes
            .iter()
            .map(|p| sauron_mac::app::RunningApp {
                pid: p.pid,
                name: p.name.clone(),
                bundle_id: None,
                bundle_path: None,
                executable_path: p.path.clone(),
                is_regular: true,
                is_hidden: false,
            })
            .collect();
        super::super::AppTable::new(&processes, &apps)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    /// A program of the system's, in a folder of the system's.
    const SYSTEM_PROGRAM: &str = if cfg!(windows) {
        r"C:\Windows\explorer.exe"
    } else {
        "/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder"
    };
    /// Any program in a folder of the system's.
    const IN_SYSTEM_FOLDER: &str = if cfg!(windows) { r"C:\Windows\w.exe" } else { "/usr/libexec/w" };
    /// Something with the name of a system program elsewhere.
    const SYSTEM_NAME: &str = if cfg!(windows) { r"C:\Apps\svchost.exe" } else { "/Applications/Dock" };

    #[test]
    fn keep_reason_classification() {
        assert!(KeepReason::ProtectedName.is_protection());
        assert!(KeepReason::Elevated.is_protection());
        assert!(!KeepReason::Whitelisted.is_protection());
        assert!(!KeepReason::Foreground.is_protection());
        assert!(!KeepReason::ForegroundAncestor.is_protection());
        assert!(!KeepReason::HelperOfWindowed.is_protection());
        assert!(!KeepReason::TooSmall.is_protection());
        assert_eq!(KeepReason::HasWindow.to_string(), "has a window");
    }

    #[test]
    fn plain_background_process_is_killed() {
        let p = proc(5, 1, r"C:\Program Files\Tool\updater.exe");
        let plan = planned(std::slice::from_ref(&p), &KillOptions::default(), &ctx());
        assert_eq!(plan.kill, vec![p]);
        assert!(plan.keep.is_empty());
        assert_eq!(plan.freed_bytes_estimate(), 100 * MB);
        assert!(!plan.is_empty());
    }

    #[test]
    fn empty_input_gives_empty_plan() {
        let plan = planned(&[], &KillOptions::default(), &ctx());
        assert!(plan.is_empty());
        assert_eq!(plan.freed_bytes_estimate(), 0);
    }

    #[test]
    fn other_session_is_kept() {
        let mut p = proc(30, 1, r"C:\Apps\a.exe");
        p.session_id = 2;
        let plan = planned(&[p], &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 30), Some(KeepReason::OtherSession));
    }

    #[test]
    fn current_process_and_parent_are_kept() {
        let procs = [proc(1000, 900, r"C:\Apps\sauron-dev.exe"), proc(900, 1, r"C:\Apps\launcher.exe"), proc(50, 1, r"C:\Apps\x.exe")];
        let plan = planned(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 1000), Some(KeepReason::CurrentProcess));
        assert_eq!(keep_reason(&plan, 900), Some(KeepReason::ParentProcess));
        assert_eq!(kill_pids(&plan), vec![50]);

        let no_parent = PlanContext {
            current_parent_pid: None,
            #[cfg(target_os = "macos")]
            ancestors: Vec::new(),
            ..ctx()
        };
        let plan = planned(&procs, &KillOptions::default(), &no_parent);
        assert_eq!(kill_pids(&plan), vec![50, 900]);
    }

    #[test]
    fn unknown_path_is_kept() {
        let mut p = proc(60, 1, r"C:\Apps\a.exe");
        p.exe_path = None;
        let plan = planned(&[p], &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 60), Some(KeepReason::UnknownPath));
    }

    #[test]
    fn lister_protected_flag_is_honoured() {
        let mut p = proc(61, 1, r"C:\Apps\a.exe");
        p.is_protected = true;
        let plan = planned(&[p], &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 61), Some(KeepReason::MarkedProtected));
    }

    #[test]
    fn whitelist_by_name_and_glob() {
        let procs = [
            proc(70, 1, r"C:\Program Files (x86)\Steam\steam.exe"),
            proc(71, 1, r"C:\Users\me\AppData\Local\Discord\app-1.0\Discord.exe"),
            proc(72, 1, r"C:\Games\Doom\doom.exe"),
            proc(73, 1, r"C:\Games\deep\er\nested\x.exe"),
            proc(74, 1, r"C:\Games2\nope.exe"),
            proc(75, 1, r"C:\Apps\plain.exe"),
        ];
        let plan = planned(&procs, &opts(&["STEAM", "discord*", r"C:\Games\**"]), &ctx());
        for pid in [70, 71, 72, 73] {
            assert_eq!(keep_reason(&plan, pid), Some(KeepReason::Whitelisted), "pid {pid}");
        }
        assert_eq!(kill_pids(&plan), vec![74, 75]);
    }

    #[test]
    fn whitelist_glob_forward_slashes_and_exact_path() {
        let procs = [proc(80, 1, r"C:\Games\Doom\doom.exe"), proc(81, 1, r"C:\Games\Quake\quake.exe")];
        let plan = planned(&procs, &opts(&["C:/Games/Doom/**", r"c:\games\quake\QUAKE.EXE"]), &ctx());
        assert!(plan.is_empty());
    }

    #[test]
    fn children_of_whitelist() {
        let procs = [
            proc(100, 1, r"C:\Steam\steam.exe"),
            proc(101, 100, r"C:\Steam\steamwebhelper.exe"),
            proc(102, 101, r"C:\Steam\gameoverlayui.exe"),
            proc(103, 100, r"C:\SteamLibrary\common\Game\game.exe"),
            proc(104, 1, r"C:\Apps\unrelated.exe"),
        ];
        let plan = planned(&procs, &opts(&["steam.exe"]), &ctx());
        assert_eq!(keep_reason(&plan, 100), Some(KeepReason::Whitelisted));
        assert_eq!(keep_reason(&plan, 101), Some(KeepReason::ChildOfWhitelisted));
        assert_eq!(keep_reason(&plan, 102), Some(KeepReason::ChildOfWhitelisted), "grandchild");
        assert_eq!(keep_reason(&plan, 103), Some(KeepReason::ChildOfWhitelisted));
        assert_eq!(kill_pids(&plan), vec![104]);

        let no_children = KillOptions { keep_children_of_whitelist: false, ..opts(&["steam.exe"]) };
        let plan = planned(&procs, &no_children, &ctx());
        assert_eq!(kill_pids(&plan), vec![101, 102, 103, 104]);
    }

    #[test]
    fn parent_cycles_do_not_hang() {
        // PID reuse can make the parent chain loop.
        let procs = [proc(110, 111, r"C:\Apps\a.exe"), proc(111, 110, r"C:\Apps\b.exe"), proc(112, 112, r"C:\Apps\self-parent.exe")];
        let plan = planned(&procs, &opts(&["nothing.exe"]), &ctx());
        assert_eq!(kill_pids(&plan), vec![110, 111, 112]);
    }

    #[test]
    fn children_of_protected_processes_are_not_kept() {
        let procs = [proc(120, 1, SYSTEM_PROGRAM), proc(121, 120, r"C:\Apps\launched-from-explorer.exe")];
        let plan = planned(&procs, &KillOptions::default(), &ctx());
        assert_eq!(kill_pids(&plan), vec![121]);
    }

    #[test]
    fn foreground_rule() {
        let procs = [proc(2000, 1, r"C:\Games\game.exe"), proc(130, 1, r"C:\Apps\bg.exe")];
        let plan = planned(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 2000), Some(KeepReason::Foreground));
        assert_eq!(kill_pids(&plan), vec![130]);

        let plan = planned(&procs, &KillOptions { keep_foreground: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![130, 2000]);

        let plan = planned(&procs, &KillOptions::default(), &PlanContext { foreground_pid: None, ..ctx() });
        assert_eq!(kill_pids(&plan), vec![130, 2000]);
    }

    #[test]
    fn foreground_ancestors_are_kept() {
        // Steam (minimized to the tray, no window) launched the game that is in front.
        let procs = [
            proc(300, 1, r"C:\Steam\steam.exe"),
            proc(301, 300, r"C:\Steam\bootstrapper.exe"),
            proc(2000, 301, r"C:\SteamLibrary\common\Game\game.exe"),
            proc(302, 300, r"C:\Steam\steamwebhelper.exe"),
            proc(303, 1, r"C:\Apps\bg.exe"),
        ];
        let plan = planned(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 2000), Some(KeepReason::Foreground));
        assert_eq!(keep_reason(&plan, 301), Some(KeepReason::ForegroundAncestor));
        assert_eq!(keep_reason(&plan, 300), Some(KeepReason::ForegroundAncestor), "grandparent");
        assert_eq!(kill_pids(&plan), vec![302, 303], "siblings of the game are not ancestors");

        let plan = planned(&procs, &KillOptions { keep_foreground: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![300, 301, 302, 303, 2000]);

        let plan = planned(&procs, &KillOptions::default(), &PlanContext { foreground_pid: Some(999), ..ctx() });
        assert_eq!(kill_pids(&plan), vec![300, 301, 302, 303, 2000], "unknown foreground pid: no ancestors");
    }

    #[test]
    fn only_background_rule() {
        let mut windowed = proc(140, 1, r"C:\Apps\editor.exe");
        windowed.has_visible_window = true;
        let procs = [windowed, proc(141, 1, r"C:\Apps\bg.exe")];
        let plan = planned(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 140), Some(KeepReason::HasWindow));
        assert_eq!(kill_pids(&plan), vec![141]);

        let plan = planned(&procs, &KillOptions { only_background: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![140, 141]);
    }

    #[test]
    fn helpers_of_windowed_apps_are_kept() {
        let mut chrome = proc(400, 1, r"C:\Chrome\chrome.exe");
        chrome.has_visible_window = true;
        let procs = [
            chrome,
            proc(401, 400, r"C:\Chrome\chrome.exe"),
            proc(402, 401, r"C:\Chrome\chrome.exe"),
            proc(403, 1, r"C:\Apps\updater.exe"),
        ];
        let plan = planned(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 400), Some(KeepReason::HasWindow));
        assert_eq!(keep_reason(&plan, 401), Some(KeepReason::HelperOfWindowed));
        assert_eq!(keep_reason(&plan, 402), Some(KeepReason::HelperOfWindowed), "grandchild");
        assert_eq!(kill_pids(&plan), vec![403]);

        let plan = planned(&procs, &KillOptions { keep_helpers_of_windowed: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![401, 402, 403]);

        let plan = planned(&procs, &KillOptions { only_background: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![400, 401, 402, 403], "helpers rule is part of only_background");
    }

    #[test]
    fn ancestor_walk() {
        let a = proc(500, 0, r"C:\Apps\a.exe");
        let b = proc(501, 500, r"C:\Apps\b.exe");
        let c = proc(502, 501, r"C:\Apps\c.exe");
        let orphan = proc(503, 777, r"C:\Apps\orphan.exe");
        let by_pid: HashMap<u32, &ProcessInfo> = [&a, &b, &c, &orphan].into_iter().map(|p| (p.pid, p)).collect();
        assert_eq!(ancestors(502, &by_pid).iter().map(|p| p.pid).collect::<Vec<_>>(), vec![501, 500]);
        assert!(ancestors(500, &by_pid).is_empty());
        assert!(ancestors(503, &by_pid).is_empty(), "parent not in the list");
        assert!(ancestors(999, &by_pid).is_empty(), "unknown pid");
    }

    #[test]
    fn min_working_set_rule() {
        let mut small = proc(150, 1, r"C:\Apps\tiny.exe");
        small.working_set_bytes = 5 * MB;
        let mut exact = proc(151, 1, r"C:\Apps\exact.exe");
        exact.working_set_bytes = 50 * MB;
        let procs = [small, exact, proc(152, 1, r"C:\Apps\big.exe")];
        let plan = planned(&procs, &KillOptions { min_working_set: 50 * MB, ..KillOptions::default() }, &ctx());
        assert_eq!(keep_reason(&plan, 150), Some(KeepReason::TooSmall));
        assert_eq!(kill_pids(&plan), vec![152, 151], "exactly the minimum is killed; sorted largest first");
    }

    #[test]
    fn kill_sorted_by_working_set_then_pid() {
        let mut a = proc(160, 1, r"C:\Apps\a.exe");
        a.working_set_bytes = 10 * MB;
        let mut b = proc(161, 1, r"C:\Apps\b.exe");
        b.working_set_bytes = 300 * MB;
        let mut c = proc(159, 1, r"C:\Apps\c.exe");
        c.working_set_bytes = 10 * MB;
        let plan = planned(&[a, b, c], &KillOptions::default(), &ctx());
        assert_eq!(kill_pids(&plan), vec![161, 159, 160]);
        assert_eq!(plan.freed_bytes_estimate(), 320 * MB);
    }

    #[test]
    fn duplicates_are_planned_once_and_keep_preserves_order() {
        let p = proc(170, 1, r"C:\Apps\a.exe");
        let w = proc(171, 1, IN_SYSTEM_FOLDER);
        let s = proc(172, 1, SYSTEM_NAME);
        let plan = planned(&[p.clone(), w.clone(), p.clone(), s.clone()], &KillOptions::default(), &ctx());
        assert_eq!(kill_pids(&plan), vec![170]);
        assert_eq!(plan.keep.iter().map(|(p, _)| p.pid).collect::<Vec<_>>(), vec![171, 172]);
    }

    #[test]
    fn protection_beats_whitelist_and_whitelist_beats_foreground() {
        let procs = [proc(180, 1, SYSTEM_NAME), proc(2000, 1, r"C:\Games\game.exe")];
        let plan = planned(&procs, &opts(&["svchost.exe", "dock", "game.exe"]), &ctx());
        assert_eq!(keep_reason(&plan, 180), Some(KeepReason::ProtectedName));
        assert_eq!(keep_reason(&plan, 2000), Some(KeepReason::Whitelisted));
    }

    #[test]
    fn default_options_are_conservative() {
        let o = KillOptions::default();
        assert!(o.whitelist.is_empty());
        assert!(o.keep_foreground);
        assert!(o.only_background);
        assert!(o.keep_children_of_whitelist);
        assert!(o.keep_helpers_of_windowed);
        assert_eq!(o.min_working_set, 0);
    }
}
