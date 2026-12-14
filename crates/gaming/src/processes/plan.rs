//! The pure part of "close background apps": the protected list, the safety rules and
//! [`plan_kill_with`], which turns a process list plus options into a [`KillPlan`] without
//! touching the system. Fully unit-tested with synthetic process lists.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use super::ProcessInfo;
use super::glob::whitelist_matches;

/// Executables that are never killed, whatever the options say: Windows session and shell
/// infrastructure, Defender, audio/GPU vendor services, input hosts, and Sauron itself.
/// Matched case-insensitively, with or without `.exe`. Everything under `%WINDIR%`, from
/// another session, elevated (when we are not), without a readable path, and the current
/// process and its parent are protected by rule in addition to this list.
pub const PROTECTED_NAMES: &[&str] = &[
    // Kernel-reported pseudo processes
    "System",
    "Registry",
    "Memory Compression",
    "Secure System",
    "vmmem",
    "vmmemWSL",
    // Session / logon
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "LsaIso.exe",
    "svchost.exe",
    "fontdrvhost.exe",
    "LogonUI.exe",
    "userinit.exe",
    "LockApp.exe",
    "dwm.exe",
    "sihost.exe",
    "taskhostw.exe",
    "taskhost.exe",
    "ctfmon.exe",
    "conhost.exe",
    "RuntimeBroker.exe",
    "dllhost.exe",
    "WmiPrvSE.exe",
    "unsecapp.exe",
    "msdtc.exe",
    "spoolsv.exe",
    "audiodg.exe",
    "WUDFHost.exe",
    "dasHost.exe",
    "CompPkgSrv.exe",
    "UserOOBEBroker.exe",
    "backgroundTaskHost.exe",
    "ApplicationFrameHost.exe",
    "SystemSettings.exe",
    "SystemSettingsBroker.exe",
    // Shell
    "explorer.exe",
    "ShellHost.exe",
    "ShellExperienceHost.exe",
    "StartMenuExperienceHost.exe",
    "SearchHost.exe",
    "SearchApp.exe",
    "SearchUI.exe",
    "SearchIndexer.exe",
    "SearchProtocolHost.exe",
    "SearchFilterHost.exe",
    "TextInputHost.exe",
    "WindowsInternal.ComposableShell.Experiences.TextInput.InputApp.exe",
    "Widgets.exe",
    "WidgetService.exe",
    // Security
    "MsMpEng.exe",
    "NisSrv.exe",
    "MpDefenderCoreService.exe",
    "SecurityHealthService.exe",
    "SecurityHealthSystray.exe",
    "SecurityHealthHost.exe",
    "smartscreen.exe",
    // Servicing
    "TrustedInstaller.exe",
    "TiWorker.exe",
    "MoUsoCoreWorker.exe",
    "UsoClient.exe",
    // GPU / audio / input vendor services (live outside %WINDIR%)
    "NVDisplay.Container.exe",
    "nvcontainer.exe",
    "atieclxx.exe",
    "atiesrxx.exe",
    "igfxEM.exe",
    "igfxHK.exe",
    "igfxTray.exe",
    "igfxCUIService.exe",
    "IntelCpHDCPSvc.exe",
    "IntelCpHeciSvc.exe",
    "RtkAudUService64.exe",
    "RtkAudioService64.exe",
    "RAVBg64.exe",
    "RAVCpl64.exe",
    "WavesSvc64.exe",
    "NahimicService.exe",
    // The host
    "sauron.exe",
];

/// True if `name` (an executable file name, with or without `.exe`, any case) is on
/// [`PROTECTED_NAMES`].
pub fn is_protected_name(name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    PROTECTED_NAMES.iter().any(|p| {
        p.eq_ignore_ascii_case(name) || p.strip_suffix(".exe").is_some_and(|stem| stem.eq_ignore_ascii_case(name))
    })
}

/// Why a process is kept out of a [`KillPlan`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeepReason {
    /// It is us.
    CurrentProcess,
    /// It is our parent (the shell or terminal that launched Sauron).
    ParentProcess,
    /// It belongs to another session.
    OtherSession,
    /// Its name is on [`PROTECTED_NAMES`].
    ProtectedName,
    /// Its executable lives under `%WINDIR%`.
    SystemDirectory,
    /// Its executable path could not be read (we do not kill what we cannot identify).
    UnknownPath,
    /// It runs elevated (or its elevation is unknown) while we do not.
    Elevated,
    /// The lister flagged it protected (`ProcessInfo::is_protected`).
    MarkedProtected,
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
        )
    }
}

impl fmt::Display for KeepReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            KeepReason::CurrentProcess => "this is Sauron",
            KeepReason::ParentProcess => "launched Sauron",
            KeepReason::OtherSession => "another session",
            KeepReason::ProtectedName => "Windows component",
            KeepReason::SystemDirectory => "in the Windows directory",
            KeepReason::UnknownPath => "path unknown",
            KeepReason::Elevated => "elevated",
            KeepReason::MarkedProtected => "protected",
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
    /// case-insensitive; see [`super::glob_match`] for the syntax.
    pub whitelist: Vec<String>,
    /// Keep the process that owns the foreground window (the game) and its ancestors (the
    /// launcher that started it).
    pub keep_foreground: bool,
    /// Only kill processes without a visible top-level window.
    pub only_background: bool,
    /// Keep descendants of whitelisted processes (a game launched by a whitelisted launcher).
    pub keep_children_of_whitelist: bool,
    /// With `only_background`: also keep windowless processes that descend from a process
    /// with a window (browser renderers, Electron/Chromium helpers, crash handlers).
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
    /// Our session id.
    pub current_session: u32,
    /// Whether we run elevated (then elevated processes are fair game).
    pub we_are_elevated: bool,
    /// The PID owning the foreground window, if any.
    pub foreground_pid: Option<u32>,
    /// `%WINDIR%` (`C:\Windows`).
    pub windir: PathBuf,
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

fn path_starts_with_ci(path: &Path, dir: &Path) -> bool {
    let norm = |p: &Path| PathBuf::from(p.to_string_lossy().replace('/', "\\").to_lowercase());
    norm(path).starts_with(norm(dir))
}

/// The safety rule that protects `info`, if any. These rules are evaluated before any
/// option and cannot be overridden; [`super::list`] uses the same function to fill
/// [`ProcessInfo::is_protected`].
pub fn protection_reason(info: &ProcessInfo, ctx: &PlanContext) -> Option<KeepReason> {
    if info.pid == ctx.current_pid {
        return Some(KeepReason::CurrentProcess);
    }
    if ctx.current_parent_pid == Some(info.pid) {
        return Some(KeepReason::ParentProcess);
    }
    if info.session_id != ctx.current_session {
        return Some(KeepReason::OtherSession);
    }
    if is_protected_name(&info.exe_name) {
        return Some(KeepReason::ProtectedName);
    }
    let Some(path) = &info.exe_path else {
        return Some(KeepReason::UnknownPath);
    };
    if path_starts_with_ci(path, &ctx.windir) {
        return Some(KeepReason::SystemDirectory);
    }
    if !ctx.we_are_elevated && info.is_elevated != Some(false) {
        return Some(KeepReason::Elevated);
    }
    if info.is_protected {
        return Some(KeepReason::MarkedProtected);
    }
    None
}

/// Plans against the live context ([`PlanContext::current`]). Pure apart from reading our
/// own PID/session/elevation and the foreground window; see [`plan_kill_with`].
pub fn plan_kill(processes: &[ProcessInfo], options: &KillOptions) -> KillPlan {
    plan_kill_with(processes, options, &PlanContext::current())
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

/// Pure planner. Rule order per process: safety rules ([`protection_reason`]), whitelist,
/// children of whitelisted processes, foreground process, ancestors of the foreground
/// process, visible window, helpers of windowed processes, working-set minimum; whatever
/// remains is killed. Duplicate PIDs are planned once. `kill` is sorted by working set,
/// largest first.
pub fn plan_kill_with(processes: &[ProcessInfo], options: &KillOptions, ctx: &PlanContext) -> KillPlan {
    let mut seen = HashSet::new();
    let unique: Vec<&ProcessInfo> = processes.iter().filter(|p| seen.insert(p.pid)).collect();
    let by_pid: HashMap<u32, &ProcessInfo> = unique.iter().map(|p| (p.pid, *p)).collect();

    let whitelisted: HashSet<u32> = unique
        .iter()
        .filter(|p| options.whitelist.iter().any(|w| whitelist_matches(w, &p.exe_name, p.exe_path.as_deref())))
        .map(|p| p.pid)
        .collect();

    let foreground_ancestors: HashSet<u32> = match ctx.foreground_pid {
        Some(fg) if options.keep_foreground => ancestors(fg, &by_pid).iter().map(|p| p.pid).collect(),
        _ => HashSet::new(),
    };

    let mut plan = KillPlan::default();
    for p in unique {
        let reason = if let Some(r) = protection_reason(p, ctx) {
            Some(r)
        } else if whitelisted.contains(&p.pid) {
            Some(KeepReason::Whitelisted)
        } else if options.keep_children_of_whitelist && ancestors(p.pid, &by_pid).iter().any(|a| whitelisted.contains(&a.pid)) {
            Some(KeepReason::ChildOfWhitelisted)
        } else if options.keep_foreground && ctx.foreground_pid == Some(p.pid) {
            Some(KeepReason::Foreground)
        } else if foreground_ancestors.contains(&p.pid) {
            Some(KeepReason::ForegroundAncestor)
        } else if options.only_background && p.has_visible_window {
            Some(KeepReason::HasWindow)
        } else if options.only_background
            && options.keep_helpers_of_windowed
            && ancestors(p.pid, &by_pid).iter().any(|a| a.has_visible_window)
        {
            Some(KeepReason::HelperOfWindowed)
        } else if p.working_set_bytes < options.min_working_set {
            Some(KeepReason::TooSmall)
        } else {
            None
        };
        match reason {
            Some(r) => plan.keep.push((p.clone(), r)),
            None => plan.kill.push(p.clone()),
        }
    }
    plan.kill.sort_by(|a, b| b.working_set_bytes.cmp(&a.working_set_bytes).then(a.pid.cmp(&b.pid)));
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    fn ctx() -> PlanContext {
        PlanContext {
            current_pid: 1000,
            current_parent_pid: Some(900),
            current_session: 1,
            we_are_elevated: false,
            foreground_pid: Some(2000),
            windir: PathBuf::from(r"C:\Windows"),
        }
    }

    fn proc(pid: u32, parent: u32, path: &str) -> ProcessInfo {
        let path = PathBuf::from(path);
        ProcessInfo {
            pid,
            parent_pid: parent,
            exe_name: path.file_name().unwrap().to_string_lossy().into_owned(),
            exe_path: Some(path),
            session_id: 1,
            is_elevated: Some(false),
            has_visible_window: false,
            working_set_bytes: 100 * MB,
            is_protected: false,
            started: None,
        }
    }

    fn opts(whitelist: &[&str]) -> KillOptions {
        KillOptions { whitelist: whitelist.iter().map(|s| s.to_string()).collect(), ..KillOptions::default() }
    }

    fn kill_pids(plan: &KillPlan) -> Vec<u32> {
        plan.kill.iter().map(|p| p.pid).collect()
    }

    fn keep_reason(plan: &KillPlan, pid: u32) -> Option<KeepReason> {
        plan.keep.iter().find(|(p, _)| p.pid == pid).map(|(_, r)| r.clone())
    }

    #[test]
    fn protected_names_case_and_extension() {
        assert!(is_protected_name("explorer.exe"));
        assert!(is_protected_name("EXPLORER.EXE"));
        assert!(is_protected_name("explorer"));
        assert!(is_protected_name("  svchost.exe "));
        assert!(is_protected_name("System"));
        assert!(is_protected_name("Memory Compression"));
        assert!(is_protected_name("NVDisplay.Container.exe"));
        assert!(is_protected_name("nvdisplay.container"));
        assert!(is_protected_name("sauron.exe"));
        assert!(!is_protected_name("steam.exe"), "Steam is the user's choice");
        assert!(!is_protected_name("steamwebhelper.exe"));
        assert!(!is_protected_name("explorer.exe.bak"));
        assert!(!is_protected_name(""));
        assert!(!is_protected_name("exe"));
    }

    #[test]
    fn protected_list_has_no_duplicates_and_core_entries() {
        let mut lower: Vec<String> = PROTECTED_NAMES.iter().map(|s| s.to_lowercase()).collect();
        let n = lower.len();
        lower.sort();
        lower.dedup();
        assert_eq!(lower.len(), n, "duplicate entries in PROTECTED_NAMES");
        for core in ["csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "svchost.exe", "smss.exe", "dwm.exe", "explorer.exe"] {
            assert!(is_protected_name(core), "{core} missing");
        }
    }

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
        let plan = plan_kill_with(std::slice::from_ref(&p), &KillOptions::default(), &ctx());
        assert_eq!(plan.kill, vec![p]);
        assert!(plan.keep.is_empty());
        assert_eq!(plan.freed_bytes_estimate(), 100 * MB);
        assert!(!plan.is_empty());
    }

    #[test]
    fn empty_input_gives_empty_plan() {
        let plan = plan_kill_with(&[], &KillOptions::default(), &ctx());
        assert!(plan.is_empty());
        assert_eq!(plan.freed_bytes_estimate(), 0);
    }

    #[test]
    fn protected_names_are_kept_even_outside_windir() {
        let procs = [proc(10, 1, r"C:\Program Files\NVIDIA Corporation\Display.NvContainer\NVDisplay.Container.exe"), proc(11, 1, r"D:\x\SVCHOST.EXE")];
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert!(plan.is_empty());
        assert_eq!(keep_reason(&plan, 10), Some(KeepReason::ProtectedName));
        assert_eq!(keep_reason(&plan, 11), Some(KeepReason::ProtectedName));
    }

    #[test]
    fn windows_directory_is_protected_but_lookalikes_are_not() {
        let procs = [
            proc(20, 1, r"C:\Windows\System32\notepad.exe"),
            proc(21, 1, r"c:\windows\SysWOW64\foo.exe"),
            proc(22, 1, "C:/Windows/bar.exe"),
            proc(23, 1, r"C:\WindowsOld\baz.exe"),
            proc(24, 1, r"C:\Windows.old\qux.exe"),
            proc(25, 1, r"D:\Windows\System32\other.exe"),
        ];
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 20), Some(KeepReason::SystemDirectory));
        assert_eq!(keep_reason(&plan, 21), Some(KeepReason::SystemDirectory));
        assert_eq!(keep_reason(&plan, 22), Some(KeepReason::SystemDirectory));
        assert_eq!(kill_pids(&plan), vec![23, 24, 25]);
    }

    #[test]
    fn other_session_is_kept() {
        let mut p = proc(30, 1, r"C:\Apps\a.exe");
        p.session_id = 2;
        let plan = plan_kill_with(&[p], &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 30), Some(KeepReason::OtherSession));
    }

    #[test]
    fn elevation_rules() {
        let mut elevated = proc(40, 1, r"C:\Apps\admin.exe");
        elevated.is_elevated = Some(true);
        let mut unknown = proc(41, 1, r"C:\Apps\mystery.exe");
        unknown.is_elevated = None;
        let normal = proc(42, 1, r"C:\Apps\normal.exe");
        let procs = [elevated, unknown, normal];

        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 40), Some(KeepReason::Elevated));
        assert_eq!(keep_reason(&plan, 41), Some(KeepReason::Elevated), "unknown elevation is treated as elevated");
        assert_eq!(kill_pids(&plan), vec![42]);

        let elevated_ctx = PlanContext { we_are_elevated: true, ..ctx() };
        let plan = plan_kill_with(&procs, &KillOptions::default(), &elevated_ctx);
        assert_eq!(kill_pids(&plan), vec![40, 41, 42], "an elevated Sauron may kill elevated processes");
    }

    #[test]
    fn current_process_and_parent_are_kept() {
        let procs = [proc(1000, 900, r"C:\Apps\sauron-dev.exe"), proc(900, 1, r"C:\Apps\terminal.exe"), proc(50, 1, r"C:\Apps\x.exe")];
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 1000), Some(KeepReason::CurrentProcess));
        assert_eq!(keep_reason(&plan, 900), Some(KeepReason::ParentProcess));
        assert_eq!(kill_pids(&plan), vec![50]);

        let no_parent = PlanContext { current_parent_pid: None, ..ctx() };
        let plan = plan_kill_with(&procs, &KillOptions::default(), &no_parent);
        assert_eq!(kill_pids(&plan), vec![50, 900]);
    }

    #[test]
    fn unknown_path_is_kept() {
        let mut p = proc(60, 1, r"C:\Apps\a.exe");
        p.exe_path = None;
        let plan = plan_kill_with(&[p], &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 60), Some(KeepReason::UnknownPath));
    }

    #[test]
    fn lister_protected_flag_is_honoured() {
        let mut p = proc(61, 1, r"C:\Apps\a.exe");
        p.is_protected = true;
        let plan = plan_kill_with(&[p], &KillOptions::default(), &ctx());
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
        let plan = plan_kill_with(&procs, &opts(&["STEAM", "discord*", r"C:\Games\**"]), &ctx());
        for pid in [70, 71, 72, 73] {
            assert_eq!(keep_reason(&plan, pid), Some(KeepReason::Whitelisted), "pid {pid}");
        }
        assert_eq!(kill_pids(&plan), vec![74, 75]);
    }

    #[test]
    fn whitelist_glob_forward_slashes_and_exact_path() {
        let procs = [proc(80, 1, r"C:\Games\Doom\doom.exe"), proc(81, 1, r"C:\Games\Quake\quake.exe")];
        let plan = plan_kill_with(&procs, &opts(&["C:/Games/Doom/**", r"c:\games\quake\QUAKE.EXE"]), &ctx());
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
        let plan = plan_kill_with(&procs, &opts(&["steam.exe"]), &ctx());
        assert_eq!(keep_reason(&plan, 100), Some(KeepReason::Whitelisted));
        assert_eq!(keep_reason(&plan, 101), Some(KeepReason::ChildOfWhitelisted));
        assert_eq!(keep_reason(&plan, 102), Some(KeepReason::ChildOfWhitelisted), "grandchild");
        assert_eq!(keep_reason(&plan, 103), Some(KeepReason::ChildOfWhitelisted));
        assert_eq!(kill_pids(&plan), vec![104]);

        let no_children = KillOptions { keep_children_of_whitelist: false, ..opts(&["steam.exe"]) };
        let plan = plan_kill_with(&procs, &no_children, &ctx());
        assert_eq!(kill_pids(&plan), vec![101, 102, 103, 104]);
    }

    #[test]
    fn parent_cycles_do_not_hang() {
        // PID reuse can make the parent chain loop.
        let procs = [proc(110, 111, r"C:\Apps\a.exe"), proc(111, 110, r"C:\Apps\b.exe"), proc(112, 112, r"C:\Apps\self-parent.exe")];
        let plan = plan_kill_with(&procs, &opts(&["nothing.exe"]), &ctx());
        assert_eq!(kill_pids(&plan), vec![110, 111, 112]);
    }

    #[test]
    fn children_of_protected_processes_are_not_kept() {
        let procs = [proc(120, 1, r"C:\Windows\explorer.exe"), proc(121, 120, r"C:\Apps\launched-from-explorer.exe")];
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(kill_pids(&plan), vec![121]);
    }

    #[test]
    fn foreground_rule() {
        let procs = [proc(2000, 1, r"C:\Games\game.exe"), proc(130, 1, r"C:\Apps\bg.exe")];
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 2000), Some(KeepReason::Foreground));
        assert_eq!(kill_pids(&plan), vec![130]);

        let plan = plan_kill_with(&procs, &KillOptions { keep_foreground: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![130, 2000]);

        let plan = plan_kill_with(&procs, &KillOptions::default(), &PlanContext { foreground_pid: None, ..ctx() });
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
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 2000), Some(KeepReason::Foreground));
        assert_eq!(keep_reason(&plan, 301), Some(KeepReason::ForegroundAncestor));
        assert_eq!(keep_reason(&plan, 300), Some(KeepReason::ForegroundAncestor), "grandparent");
        assert_eq!(kill_pids(&plan), vec![302, 303], "siblings of the game are not ancestors");

        let plan = plan_kill_with(&procs, &KillOptions { keep_foreground: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![300, 301, 302, 303, 2000]);

        let plan = plan_kill_with(&procs, &KillOptions::default(), &PlanContext { foreground_pid: Some(999), ..ctx() });
        assert_eq!(kill_pids(&plan), vec![300, 301, 302, 303, 2000], "unknown foreground pid: no ancestors");
    }

    #[test]
    fn only_background_rule() {
        let mut windowed = proc(140, 1, r"C:\Apps\editor.exe");
        windowed.has_visible_window = true;
        let procs = [windowed, proc(141, 1, r"C:\Apps\bg.exe")];
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 140), Some(KeepReason::HasWindow));
        assert_eq!(kill_pids(&plan), vec![141]);

        let plan = plan_kill_with(&procs, &KillOptions { only_background: false, ..KillOptions::default() }, &ctx());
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
        let plan = plan_kill_with(&procs, &KillOptions::default(), &ctx());
        assert_eq!(keep_reason(&plan, 400), Some(KeepReason::HasWindow));
        assert_eq!(keep_reason(&plan, 401), Some(KeepReason::HelperOfWindowed));
        assert_eq!(keep_reason(&plan, 402), Some(KeepReason::HelperOfWindowed), "grandchild");
        assert_eq!(kill_pids(&plan), vec![403]);

        let plan = plan_kill_with(&procs, &KillOptions { keep_helpers_of_windowed: false, ..KillOptions::default() }, &ctx());
        assert_eq!(kill_pids(&plan), vec![401, 402, 403]);

        let plan = plan_kill_with(&procs, &KillOptions { only_background: false, ..KillOptions::default() }, &ctx());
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
        let plan = plan_kill_with(&procs, &KillOptions { min_working_set: 50 * MB, ..KillOptions::default() }, &ctx());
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
        let plan = plan_kill_with(&[a, b, c], &KillOptions::default(), &ctx());
        assert_eq!(kill_pids(&plan), vec![161, 159, 160]);
        assert_eq!(plan.freed_bytes_estimate(), 320 * MB);
    }

    #[test]
    fn duplicates_are_planned_once_and_keep_preserves_order() {
        let p = proc(170, 1, r"C:\Apps\a.exe");
        let w = proc(171, 1, r"C:\Windows\w.exe");
        let s = proc(172, 1, r"C:\Apps\svchost.exe");
        let plan = plan_kill_with(&[p.clone(), w.clone(), p.clone(), s.clone()], &KillOptions::default(), &ctx());
        assert_eq!(kill_pids(&plan), vec![170]);
        assert_eq!(plan.keep.iter().map(|(p, _)| p.pid).collect::<Vec<_>>(), vec![171, 172]);
    }

    #[test]
    fn protection_beats_whitelist_and_whitelist_beats_foreground() {
        let procs = [proc(180, 1, r"C:\Windows\System32\svchost.exe"), proc(2000, 1, r"C:\Games\game.exe")];
        let plan = plan_kill_with(&procs, &opts(&["svchost.exe", "game.exe"]), &ctx());
        assert_eq!(keep_reason(&plan, 180), Some(KeepReason::ProtectedName));
        assert_eq!(keep_reason(&plan, 2000), Some(KeepReason::Whitelisted));
    }

    #[test]
    fn protection_reason_order() {
        let c = ctx();
        let mut p = proc(1000, 900, r"C:\Windows\x.exe");
        p.session_id = 7;
        assert_eq!(protection_reason(&p, &c), Some(KeepReason::CurrentProcess), "own pid wins over everything");
        p.pid = 900;
        assert_eq!(protection_reason(&p, &c), Some(KeepReason::ParentProcess));
        p.pid = 5;
        assert_eq!(protection_reason(&p, &c), Some(KeepReason::OtherSession));
        p.session_id = 1;
        assert_eq!(protection_reason(&p, &c), Some(KeepReason::SystemDirectory));
        p.exe_path = Some(PathBuf::from(r"C:\Apps\x.exe"));
        assert_eq!(protection_reason(&p, &c), None);
        p.is_elevated = Some(true);
        assert_eq!(protection_reason(&p, &c), Some(KeepReason::Elevated));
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
