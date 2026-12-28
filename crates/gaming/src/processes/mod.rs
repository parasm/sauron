//! Process list, kill planning and execution, foreground / fullscreen detection.
//!
//! * [`list`] — every process of the current session with the data the UI and the planner
//!   need (~5–15 ms for ~250 processes on Windows, 10–50 ms on macOS; fine on the UI thread,
//!   nicer on a worker).
//! * [`plan_kill`] / [`plan_kill_with`] — pure planning with built-in protection rules
//!   ([`protection_reason`], [`PROTECTED_NAMES`]) and the user's [`KillOptions`].
//! * [`execute`] — asks each target to close, waits up to the graceful timeout, then ends what is
//!   left if it may (never on macOS). **Worker thread**: blocks for up to `graceful_timeout` +
//!   ~1 s.
//! * [`foreground_process`] / [`foreground_is_fullscreen`] — is a game in front?
//!
//! ## Windows
//! Everything can be killed that isn't protected: [`PROTECTED_NAMES`], what is under `%WINDIR%`,
//! elevated, in another session or unidentifiable.
//! * Processes that cannot be opened (another user's, protected/PPL) report `exe_path: None`
//!   and are therefore protected.
//! * Elevated processes cannot be terminated (or sent `WM_CLOSE`, UIPI) from a
//!   non-elevated Sauron; they are planned as kept ([`KeepReason::Elevated`]).
//! * Store/UWP app windows belong to `ApplicationFrameHost`; the app's own process is
//!   found through the frame's `CoreWindow` child so it still counts as "has a window".
//!
//! ## macOS
//! Only **ordinary apps** can be closed: those with a Dock icon and a Quit command, outside the
//! system folders. An app's helpers go with it: they appear in the plan next to it, for the
//! memory they use, but are never touched themselves. All other processes are kept, whatever the
//! options say: daemons, agents, menu bar extras, command-line programs
//! ([`KeepReason::NotAnApp`]); macOS itself with all the apps that come with it; terminals, apps in
//! which a shell is running, and apps started from one ([`KeepReason::RunsTerminal`],
//! [`KeepReason::FromTerminal`]); Sauron and whatever started it.
//! * `exe_name` is the app's name, the same for an app and its helpers ("Google Chrome"), and the
//!   session is the user (their id).
//! * [`execute`] asks an app to quit like its Quit command does, so it can offer to save. Nothing
//!   is ever ended by force: an app that refuses, one that is still saving and one that hangs can't
//!   be told apart.
//! * No permission is needed for any of this.

mod glob;
#[cfg(target_os = "macos")]
mod mac;
mod plan;
#[cfg(windows)]
mod win;

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

pub use glob::{glob_match, is_path_pattern};
#[cfg(target_os = "macos")]
pub use mac::AppTable;
pub use plan::{
    KeepReason, KillOptions, KillPlan, PROTECTED_NAMES, PlanContext, is_protected_name, plan_kill, plan_kill_with,
    protection_reason, whitelist_entries_for,
};
#[cfg(windows)]
pub use win::is_borderless_style;

/// One process of the current session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    /// Process id.
    pub pid: u32,
    /// Parent process id as recorded at creation (the parent may have exited; PIDs are reused).
    pub parent_pid: u32,
    /// Executable file name (`steam.exe`), from the Toolhelp snapshot. On macOS the name of the app
    /// that the executable is part of (`Steam`), or its file name if it is in none.
    pub exe_name: String,
    /// Full executable path, `None` if it could not be read.
    pub exe_path: Option<PathBuf>,
    /// Terminal-services session id, or the owner's user id on macOS; [`list`] only returns the
    /// current session.
    pub session_id: u32,
    /// Whether the token is elevated, or the process runs as root; `None` if it could not be read.
    pub is_elevated: Option<bool>,
    /// Owns at least one visible, titled, non-cloaked top-level window (or a UWP `CoreWindow`).
    /// On macOS: a window on any layer, also one that stays on top or covers the display; it may
    /// be minimised, hidden or on another Space. Menu bar extras don't count.
    pub has_visible_window: bool,
    /// Working set in bytes (0 if unreadable).
    pub working_set_bytes: u64,
    /// Protected by a safety rule ([`protection_reason`] with the live context); never killed.
    pub is_protected: bool,
    /// Creation time, if readable.
    pub started: Option<SystemTime>,
}

/// Whether the calling process runs elevated (as root on macOS); `None` if that cannot be read.
pub fn current_process_elevated() -> Option<bool> {
    os::current_process_elevated()
}

/// All processes of the current session; on macOS all of the current user. `is_protected` is
/// already evaluated against the live [`PlanContext`]. (Windows: `CreateToolhelp32Snapshot` +
/// `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` per process + one `EnumWindows`.)
pub fn list() -> Vec<ProcessInfo> {
    os::list()
}

/// The process owning the foreground window, if any; on macOS the app in front, Sauron included.
pub fn foreground_process() -> Option<ProcessInfo> {
    os::foreground_process()
}

/// Pure: does `window` (left, top, right, bottom) cover all of `monitor`?
pub fn covers_monitor(window: (i32, i32, i32, i32), monitor: (i32, i32, i32, i32)) -> bool {
    window.0 <= monitor.0 && window.1 <= monitor.1 && window.2 >= monitor.2 && window.3 >= monitor.3
}

/// Whether a game or a presentation fills a screen.
///
/// Windows: true when the shell reports a fullscreen app (`SHQueryUserNotificationState`: D3D
/// exclusive fullscreen, "busy" fullscreen window or presentation mode), or the foreground
/// window is borderless (no `WS_CAPTION`/`WS_THICKFRAME`) and covers its whole monitor.
/// The desktop itself (`Progman`/`WorkerW`) never counts.
///
/// macOS: true when the app in front has a window as large as its display, in full screen or
/// without a border. The desktop, and windows that only fill the space below the menu bar, don't
/// count.
pub fn foreground_is_fullscreen() -> bool {
    os::foreground_is_fullscreen()
}

/// How [`execute`] kills.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExecuteOptions {
    /// Post `WM_CLOSE` to each target's visible windows and wait this long (in total, not per
    /// process) before `TerminateProcess`. Zero skips the graceful phase.
    ///
    /// macOS: how long to wait after asking the apps to quit. They are asked even if this is zero.
    pub graceful_timeout: Duration,
    /// Report what would happen without touching any process.
    pub dry_run: bool,
    /// `true` (default): `TerminateProcess` whatever is still alive after the graceful wait.
    /// `false`: never terminate; survivors (an editor showing its Save dialog) and processes
    /// without a window to close are reported in [`KillReport::declined`] instead. Use this
    /// for windowed apps and a second `execute` with `true` for windowless background
    /// processes.
    ///
    /// macOS: makes no difference; what is still running is always declined. An app without a
    /// window may have refused, or may still be saving, and nothing tells that from the outside.
    pub terminate_after_timeout: bool,
}

impl Default for ExecuteOptions {
    /// 2 s graceful timeout, not a dry run, terminate after the timeout (on Windows).
    fn default() -> Self {
        Self { graceful_timeout: Duration::from_secs(2), dry_run: false, terminate_after_timeout: true }
    }
}

/// What [`execute`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KillReport {
    /// `(pid, exe_name)` of processes that exited (gracefully or terminated), or would have
    /// in a dry run.
    pub killed: Vec<(u32, String)>,
    /// `(pid, exe_name)` of processes left running because
    /// [`ExecuteOptions::terminate_after_timeout`] is `false`: still alive after the graceful
    /// wait (probably asking the user to save) or without a window to close. Not failures,
    /// and not counted in `freed_bytes_estimate`. On macOS every app that is still running after
    /// the wait, whatever the options say, and the helpers of apps that stay.
    pub declined: Vec<(u32, String)>,
    /// `(pid, exe_name, reason)` of processes that could not be killed.
    pub failed: Vec<(u32, String, String)>,
    /// Sum of the killed processes' working sets as listed.
    pub freed_bytes_estimate: u64,
}

impl KillReport {
    fn record_killed(&mut self, info: &ProcessInfo) {
        self.killed.push((info.pid, info.exe_name.clone()));
        self.freed_bytes_estimate += info.working_set_bytes;
    }

    fn record_declined(&mut self, info: &ProcessInfo) {
        self.declined.push((info.pid, info.exe_name.clone()));
    }

    fn record_failed(&mut self, info: &ProcessInfo, reason: impl Into<String>) {
        self.failed.push((info.pid, info.exe_name.clone(), reason.into()));
    }
}

/// Kills the processes in `plan.kill`: re-checks the safety rules against the live context
/// (protected processes are reported as failed, never touched), verifies each PID still
/// belongs to the planned executable, asks them to close, waits up to `graceful_timeout` for them
/// to exit, then ends the rest — or, with `terminate_after_timeout: false` and always on macOS,
/// reports the survivors as declined and leaves them alone.
/// **Worker thread**: blocks for up to `graceful_timeout` + ~1 s.
///
/// Windows: posts `WM_CLOSE` to all visible windows, then `TerminateProcess`.
///
/// macOS: asks each app to quit, with or without a window. Helpers are not touched but waited for,
/// and reported like their app: `killed` once they are gone, `declined` while they run. Nothing is
/// ever ended by force.
pub fn execute(plan: &KillPlan, options: &ExecuteOptions) -> KillReport {
    os::execute(plan, options)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use super::*;

    #[test]
    fn monitor_coverage() {
        let mon = (0, 0, 2560, 1440);
        assert!(covers_monitor((0, 0, 2560, 1440), mon));
        assert!(covers_monitor((-8, -8, 2568, 1448), mon));
        assert!(!covers_monitor((0, 0, 2560, 1400), mon));
        assert!(!covers_monitor((1, 0, 2561, 1440), mon));
        let left = (-1920, 0, 0, 1080);
        assert!(covers_monitor((-1920, 0, 0, 1080), left));
        assert!(!covers_monitor((0, 0, 1920, 1080), left));
    }

    #[test]
    fn execute_options_default() {
        let o = ExecuteOptions::default();
        assert_eq!(o.graceful_timeout, Duration::from_secs(2));
        assert!(!o.dry_run);
        assert!(o.terminate_after_timeout);
    }

    fn stub(pid: u32, name: &str, ws: u64, window: bool) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid: 1,
            exe_name: name.into(),
            exe_path: Some(PathBuf::from(format!(r"C:\Apps\{name}"))),
            session_id: 1,
            is_elevated: Some(false),
            has_visible_window: window,
            working_set_bytes: ws,
            is_protected: false,
            started: None,
        }
    }

    /// Report shaping is pure: only `killed` contributes to the freed estimate.
    #[test]
    fn report_shaping() {
        let editor = stub(10, "editor.exe", 300, true);
        let helper = stub(11, "helper.exe", 200, false);
        let locked = stub(12, "locked.exe", 100, false);
        let mut r = KillReport::default();
        r.record_killed(&editor);
        assert_eq!(r.killed, vec![(10, "editor.exe".to_string())]);
        assert_eq!(r.freed_bytes_estimate, 300);
        r.record_declined(&helper);
        assert_eq!(r.declined, vec![(11, "helper.exe".to_string())]);
        assert_eq!(r.freed_bytes_estimate, 300, "declined memory is not counted");
        r.record_failed(&locked, "access denied");
        assert_eq!(r.failed, vec![(12, "locked.exe".to_string(), "access denied".to_string())]);
        assert_eq!(r.freed_bytes_estimate, 300, "failed memory is not counted");
        assert_eq!(r.killed.len() + r.declined.len() + r.failed.len(), 3);
    }

    /// Read-only smoke: the list contains us (protected), counts and timing only.
    #[test]
    fn smoke_list_contains_self() {
        let t = Instant::now();
        let procs = list();
        let elapsed = t.elapsed();
        assert!(!procs.is_empty());
        let me = std::process::id();
        let mine = procs.iter().find(|p| p.pid == me).expect("current process listed");
        assert!(mine.is_protected, "current process must be protected");
        assert!(mine.exe_path.is_some());
        assert_eq!(mine.is_elevated, current_process_elevated());
        assert!(mine.working_set_bytes > 0);
        assert!(mine.started.is_some());
        assert!(procs.iter().all(|p| p.session_id == mine.session_id));
        let protected = procs.iter().filter(|p| p.is_protected).count();
        let windowed = procs.iter().filter(|p| p.has_visible_window).count();
        let unreadable = procs.iter().filter(|p| p.exe_path.is_none()).count();
        println!(
            "{} processes in {:.1} ms ({protected} protected, {windowed} with windows, {unreadable} unreadable)",
            procs.len(),
            elapsed.as_secs_f64() * 1e3
        );
    }

    /// Read-only smoke: planning on the live list never targets us or a protected process;
    /// a dry run touches nothing.
    #[test]
    fn smoke_plan_and_dry_run_on_live_list() {
        let procs = list();
        let me = std::process::id();
        let t = Instant::now();
        let plan = plan_kill(&procs, &KillOptions::default());
        let planned = t.elapsed();
        assert!(plan.kill.iter().all(|p| p.pid != me && !p.is_protected));
        assert!(plan.kill.iter().all(|p| protection_reason(p, &PlanContext::current()).is_none()));
        assert_eq!(plan.kill.len() + plan.keep.len(), procs.len());
        let report = execute(&plan, &ExecuteOptions { dry_run: true, ..ExecuteOptions::default() });
        assert_eq!(report.killed.len() + report.failed.len(), plan.kill.len());
        assert!(report.declined.is_empty());
        let gentle = execute(&plan, &ExecuteOptions { dry_run: true, terminate_after_timeout: false, ..ExecuteOptions::default() });
        assert_eq!(gentle.killed.len() + gentle.declined.len() + gentle.failed.len(), plan.kill.len());
        // On macOS apps without a window are asked too.
        #[cfg(windows)]
        assert!(gentle.killed.iter().all(|(pid, _)| plan.kill.iter().any(|p| p.pid == *pid && p.has_visible_window)));
        let mut reasons: HashMap<String, usize> = HashMap::new();
        for (_, r) in &plan.keep {
            *reasons.entry(r.to_string()).or_default() += 1;
        }
        let mut reasons: Vec<_> = reasons.into_iter().collect();
        reasons.sort_by_key(|r| std::cmp::Reverse(r.1));
        println!(
            "plan in {:.2} ms: {} would be killed ({} MB), {} kept {:?}; dry run reported {} killed / {} failed",
            planned.as_secs_f64() * 1e3,
            plan.kill.len(),
            plan.freed_bytes_estimate() / (1024 * 1024),
            plan.keep.len(),
            reasons,
            report.killed.len(),
            report.failed.len()
        );
    }

    /// Read-only smoke: foreground queries do not panic (prints pid/flags only).
    #[test]
    fn smoke_foreground_queries() {
        let fg = foreground_process();
        let full = foreground_is_fullscreen();
        println!("foreground pid: {:?}, has window: {:?}, fullscreen: {full}", fg.as_ref().map(|p| p.pid), fg.as_ref().map(|p| p.has_visible_window));
        let ctx = PlanContext::current();
        assert_eq!(ctx.current_pid, std::process::id());
        assert!(ctx.current_parent_pid.is_some());
    }
}
