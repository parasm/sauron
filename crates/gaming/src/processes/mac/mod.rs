//! macOS: the process list, what is in front, and quitting apps, all built on `sauron-mac`.

mod apps;
mod front;
mod quit;
pub(super) mod rules;
mod windows;

use std::collections::{HashMap, HashSet};

use sauron_mac::app::{self, RunningApp};
use sauron_mac::process::{self, Process};
use sauron_mac::window;

use super::ProcessInfo;
use super::plan::{PlanContext, protection_reason};

pub use apps::AppTable;
pub(super) use quit::execute;

/// The process table and the running apps at one moment.
struct Snapshot {
    processes: Vec<Process>,
    /// Only those that could be closed as far as their owner and path go. The rules never get to
    /// ask about the others, and looking one up takes a round trip to another process, which adds
    /// up when the Mac is busy.
    apps: Vec<RunningApp>,
}

impl Snapshot {
    fn take() -> Self {
        let processes = process::list();
        let me = std::process::id() as i32;
        let uid = processes.iter().find(|p| p.pid == me).map(|p| p.uid);
        let apps = processes
            .iter()
            .filter(|p| Some(p.uid) == uid && p.path.as_deref().is_some_and(|path| !rules::is_system_path(path)))
            .filter_map(|p| app::by_pid(p.pid))
            .collect();
        Self { processes, apps }
    }

    fn context(&self) -> PlanContext {
        PlanContext::from_tables(std::process::id(), &self.processes, &self.apps, front::pid())
    }
}

impl PlanContext {
    /// Facts about the live system: our PID and everything above it, our user id, whether we are
    /// root, the app in front (the one used before, if that is Sauron) and the ordinary apps.
    /// Reads the process table (about 10 ms, more when the Mac is busy).
    pub fn current() -> Self {
        Snapshot::take().context()
    }

    pub(super) fn from_tables(
        current_pid: u32,
        processes: &[Process],
        running: &[RunningApp],
        foreground: Option<i32>,
    ) -> Self {
        let by_pid: HashMap<i32, &Process> = processes.iter().map(|p| (p.pid, p)).collect();
        let pid = i32::try_from(current_pid).unwrap_or(-1);
        let me = by_pid.get(&pid);
        let unsigned = |pid: i32| u32::try_from(pid).ok();
        Self {
            current_pid,
            current_parent_pid: me.and_then(|p| unsigned(p.ppid)),
            // Nobody's id: without knowing who we are, everybody else is a stranger.
            current_session: me.map_or(u32::MAX, |p| p.uid),
            we_are_elevated: me.is_some_and(|p| p.uid == 0),
            foreground_pid: foreground.and_then(unsigned),
            ancestors: apps::ancestors(pid, &by_pid).into_iter().filter_map(unsigned).collect(),
            apps: AppTable::new(processes, running),
        }
    }
}

/// The process as the rest of the crate sees it; `None` for other users' processes.
fn info(process: &Process, windows: &HashSet<i32>, ctx: &PlanContext) -> Option<ProcessInfo> {
    if process.uid != ctx.current_session {
        return None;
    }
    let mut info = ProcessInfo {
        pid: u32::try_from(process.pid).ok()?,
        parent_pid: u32::try_from(process.ppid).unwrap_or(0),
        exe_name: process.name.clone(),
        exe_path: process.path.clone(),
        session_id: process.uid,
        is_elevated: Some(process.uid == 0),
        has_visible_window: windows.contains(&process.pid),
        working_set_bytes: process.resident_bytes,
        is_protected: false,
        started: process.started,
    };
    info.is_protected = protection_reason(&info, ctx).is_some();
    Some(info)
}

pub(super) fn list() -> Vec<ProcessInfo> {
    let snapshot = Snapshot::take();
    let ctx = snapshot.context();
    let windows = windows::owners();
    snapshot.processes.iter().filter_map(|p| info(p, &windows, &ctx)).collect()
}

pub(super) fn foreground_process() -> Option<ProcessInfo> {
    let pid = app::frontmost_pid()?;
    let snapshot = Snapshot::take();
    let process = snapshot.processes.iter().find(|p| p.pid == pid)?;
    info(process, &windows::owners(), &snapshot.context())
}

pub(super) fn foreground_is_fullscreen() -> bool {
    window::front_is_fullscreen()
}

pub(super) fn current_process_elevated() -> Option<bool> {
    Some(process::is_root(std::process::id() as i32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::{KeepReason, KillOptions, plan_kill_with};

    /// Read-only: on this very Mac, with every option at its boldest, nothing could be closed that
    /// must not be.
    #[test]
    fn smoke_the_live_plan_only_contains_ordinary_apps() {
        let snapshot = Snapshot::take();
        let ctx = snapshot.context();
        let options = KillOptions {
            keep_foreground: false,
            only_background: false,
            keep_children_of_whitelist: false,
            keep_helpers_of_windowed: false,
            ..KillOptions::default()
        };
        let started = std::time::Instant::now();
        let list = list();
        let listed = started.elapsed();
        let plan = plan_kill_with(&list, &options, &ctx);
        let regular = |pid: u32| snapshot.apps.iter().any(|a| a.pid == pid as i32 && a.is_regular);
        for p in &plan.kill {
            let lead = ctx.apps.app_of(p.pid).expect("an app or part of one");
            assert!(regular(lead), "{} is no ordinary app", p.exe_name);
            let path = p.exe_path.as_deref().expect("a known path");
            for system in ["/System", "/usr/libexec", "/usr/sbin", "/usr/bin", "/bin", "/sbin"] {
                assert!(!path.starts_with(system), "{}", path.display());
            }
            assert!(!ctx.ancestors.contains(&p.pid) && !ctx.ancestors.contains(&lead), "{} started us", p.exe_name);
        }
        for name in ["Finder", "Dock", "WindowServer", "loginwindow", "SystemUIServer", "ControlCenter", "Spotlight"] {
            assert!(plan.kill.iter().all(|p| p.exe_name != name), "{name}");
        }
        let apps = plan.kill.iter().filter(|p| ctx.apps.app_of(p.pid) == Some(p.pid)).count();
        let not_apps = plan.keep.iter().filter(|(_, r)| *r == KeepReason::NotAnApp).count();
        println!(
            "{} of our {} processes could be closed, {apps} of them apps; {not_apps} are no apps; listed in {listed:?}",
            plan.kill.len(),
            list.len(),
        );
    }

    #[test]
    fn who_we_are() {
        let ctx = PlanContext::current();
        assert_eq!(ctx.ancestors.first().copied(), ctx.current_parent_pid);
        assert_eq!(ctx.ancestors.last(), Some(&1), "all the way up to launchd");
        assert_eq!(ctx.apps.app_of(ctx.current_pid), None, "a test program is no app");
        assert_ne!(ctx.current_session, u32::MAX);
    }
}
