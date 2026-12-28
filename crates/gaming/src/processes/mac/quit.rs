//! Closing apps: ask politely and wait. Nothing is ever ended by force.
//!
//! An app that is asked to quit may show "Do you want to save the changes?" and wait for an answer
//! for as long as it takes. It may refuse, and it may still be saving or uploading without any
//! window. From outside, all of these look the same as an app that hangs: it was asked, and it is
//! still running. Ending it then could be exactly what the user must be protected from, so an app
//! that stays is left alone and reported as declined, whatever the options say. For an app that
//! really hangs there is Force Quit in the Apple menu.
//!
//! Helpers are left alone too: they end when their app does. They are only watched, so that the
//! report is right.
//!
//! The order of events is in [`execute_on`], which sees the system through [`Host`]; the tests give
//! it a made-up one with its own clock. [`Host`] has no way to end a process.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use sauron_mac::process::Process;
use sauron_mac::{app, process};

use crate::processes::plan::{KeepReason, KillPlan, PlanContext, protection_reason};
use crate::processes::{ExecuteOptions, KillReport, ProcessInfo};
use crate::{Error, Result};

/// How often to look whether the apps have ended.
const POLL: Duration = Duration::from_millis(50);

/// How long to wait at the end for helpers whose app has just ended.
const LAST_WAIT: Duration = Duration::from_secs(1);

/// What closing apps needs from the system.
trait Host {
    fn context(&mut self) -> PlanContext;
    fn find(&mut self, pid: u32) -> Option<Process>;
    fn ask_to_quit(&mut self, pid: u32) -> Result<()>;
    fn now(&self) -> Instant;
    fn sleep(&mut self, time: Duration);
}

/// This Mac.
struct ThisMac;

fn signed(pid: u32) -> Result<i32> {
    i32::try_from(pid).map_err(|_| Error::NoSuchProcess)
}

impl Host for ThisMac {
    fn context(&mut self) -> PlanContext {
        PlanContext::current()
    }

    fn find(&mut self, pid: u32) -> Option<Process> {
        process::get(signed(pid).ok()?)
    }

    fn ask_to_quit(&mut self, pid: u32) -> Result<()> {
        Ok(app::quit_pid(signed(pid)?)?)
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

pub(in crate::processes) fn execute(plan: &KillPlan, options: &ExecuteOptions) -> KillReport {
    execute_on(plan, options, &mut ThisMac)
}

/// Checks that the process from the plan is still there, and not another one with its number.
fn check(info: &ProcessInfo, host: &mut dyn Host) -> Result<()> {
    let now = host.find(info.pid).ok_or(Error::NoSuchProcess)?;
    let same_path = info.exe_path.is_some() && info.exe_path == now.path;
    let same_start = match (info.started, now.started) {
        (Some(planned), Some(now)) => planned == now,
        _ => true,
    };
    if same_path && same_start { Ok(()) } else { Err(Error::PidReused) }
}

/// Whether a process that is gone was part of an app, going by its parent: that is gone too, or it
/// is still part of the same app. Then the end of the process is no surprise, and nothing failed.
/// Apps themselves are normally started by launchd (1).
fn was_helper(info: &ProcessInfo, ctx: &PlanContext, host: &mut dyn Host) -> bool {
    info.parent_pid > 1
        && match ctx.apps.app_of(info.parent_pid).and_then(|pid| ctx.apps.app(pid)) {
            Some(app) => app.name == info.exe_name,
            None => host.find(info.parent_pid).is_none(),
        }
}

/// Waits until all have ended, at most until `deadline`; returns those that haven't.
fn wait_for<'a>(mut waiting: Vec<&'a ProcessInfo>, deadline: Instant, host: &mut dyn Host) -> Vec<&'a ProcessInfo> {
    loop {
        waiting.retain(|info| check(info, host).is_ok());
        let left = deadline.saturating_duration_since(host.now());
        if waiting.is_empty() || left.is_zero() {
            return waiting;
        }
        host.sleep(left.min(POLL));
    }
}

fn execute_on(plan: &KillPlan, options: &ExecuteOptions, host: &mut dyn Host) -> KillReport {
    let ctx = host.context();
    let mut report = KillReport::default();
    let mut asked: Vec<&ProcessInfo> = Vec::new();
    let mut helpers: Vec<(&ProcessInfo, Option<u32>)> = Vec::new();

    for info in &plan.kill {
        let app = ctx.apps.app_of(info.pid);
        match protection_reason(info, &ctx) {
            None if app == Some(info.pid) => {}
            None => {
                helpers.push((info, app));
                continue;
            }
            // It was a helper, or had one of its own, when the plan was made. Its app is gone, or
            // it is gone itself.
            Some(KeepReason::NotAnApp) if !info.is_protected => {
                helpers.push((info, None));
                continue;
            }
            Some(reason) => {
                report.record_failed(info, format!("protected: {reason}"));
                continue;
            }
        }
        if options.dry_run {
            asked.push(info);
            continue;
        }
        match check(info, host).and_then(|()| host.ask_to_quit(info.pid)) {
            Ok(()) => asked.push(info),
            Err(e) => {
                log::debug!("{} ({}) was not asked to quit: {e}", info.exe_name, info.pid);
                report.record_failed(info, e.to_string());
            }
        }
    }

    let asked_pids: HashSet<u32> = asked.iter().map(|info| info.pid).collect();
    let mut following: Vec<(&ProcessInfo, Option<u32>)> = Vec::new();
    for (info, app) in helpers {
        let follows = app.is_none_or(|app| asked_pids.contains(&app));
        if options.dry_run {
            if follows { report.record_killed(info) } else { report.record_declined(info) }
        } else if follows {
            if host.find(info.pid).is_none() && !was_helper(info, &ctx, host) {
                report.record_failed(info, Error::NoSuchProcess.to_string());
            } else {
                following.push((info, app));
            }
        } else if check(info, host).is_ok() {
            // Its app stays, and so does it.
            report.record_declined(info);
        } else {
            report.record_killed(info);
        }
    }
    if options.dry_run {
        asked.iter().for_each(|info| report.record_killed(info));
        return report;
    }
    if asked.is_empty() && following.is_empty() {
        return report;
    }

    let start = host.now();
    let deadline =
        start.checked_add(options.graceful_timeout).unwrap_or_else(|| start + Duration::from_secs(24 * 60 * 60));
    let everything = asked.iter().copied().chain(following.iter().map(|(info, _)| *info)).collect();
    let left: HashSet<u32> = wait_for(everything, deadline, host).iter().map(|info| info.pid).collect();

    for info in asked {
        if left.contains(&info.pid) {
            log::debug!("{} ({}) is still running; left alone", info.exe_name, info.pid);
            report.record_declined(info);
        } else {
            log::debug!("{} ({}) quit", info.exe_name, info.pid);
            report.record_killed(info);
        }
    }

    // The helpers of apps that ended at the last moment.
    let staying: HashSet<u32> = report.declined.iter().map(|(pid, _)| *pid).collect();
    let late = following
        .iter()
        .filter(|(info, app)| left.contains(&info.pid) && app.is_some_and(|app| !staying.contains(&app)))
        .map(|(info, _)| *info)
        .collect();
    let deadline = host.now() + LAST_WAIT;
    wait_for(late, deadline, host);
    for (info, _) in following {
        if left.contains(&info.pid) && check(info, host).is_ok() {
            report.record_declined(info);
        } else {
            report.record_killed(info);
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::SystemTime;

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationTerminateReply,
        NSBackingStoreType, NSFloatingWindowLevel, NSWindow, NSWindowLevel, NSWindowStyleMask,
    };
    use objc2_core_graphics::CGShieldingWindowLevel;
    use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize};
    use sauron_mac::app::RunningApp;

    use super::super::apps::made_up::{app, process};
    use super::*;
    use crate::processes::{KillOptions, list, plan_kill, plan_kill_with};

    // ---- a made-up Mac ----------------------------------------------------------------------

    /// How an app takes being asked to quit.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Reaction {
        /// Quits after this many milliseconds, its helpers 100 ms later.
        Quits(u64),
        /// Shows a question and waits.
        Asks,
        /// Shows nothing and stays: it refuses, is still saving, or hangs.
        Stays,
        /// macOS says that it can't be asked.
        CantBeAsked,
    }

    struct FakeMac {
        processes: Vec<Process>,
        apps: Vec<RunningApp>,
        reactions: HashMap<i32, Reaction>,
        ends: HashMap<i32, Instant>,
        clock: Instant,
        start: Instant,
        asked: Vec<u32>,
    }

    impl FakeMac {
        fn new() -> Self {
            let start = Instant::now();
            let mut mac = Self {
                processes: vec![
                    process(1, 0, "/sbin/launchd"),
                    process(1000, 1, "/Applications/Sauron.app/Contents/MacOS/sauron"),
                ],
                apps: Vec::new(),
                reactions: HashMap::new(),
                ends: HashMap::new(),
                clock: start,
                start,
                asked: Vec::new(),
            };
            mac.processes[0].uid = 0;
            mac
        }

        fn app(&mut self, pid: i32, name: &str, reaction: Reaction) -> &mut Self {
            let process = process(pid, 1, &format!("/Applications/{name}.app/Contents/MacOS/{name}"));
            self.apps.push(app(&process, true));
            self.processes.push(process);
            self.reactions.insert(pid, reaction);
            self
        }

        fn helper(&mut self, pid: i32, app: i32) -> &mut Self {
            let path = self.processes.iter().find(|p| p.pid == app).unwrap().path.clone().unwrap();
            self.processes.push(process(pid, app, path.with_file_name("helper").to_str().unwrap()));
            self
        }

        fn end(&mut self, pid: i32, after: Duration) {
            let at = self.clock + after;
            self.ends.insert(pid, at);
            let children: Vec<i32> = self.processes.iter().filter(|p| p.ppid == pid).map(|p| p.pid).collect();
            for child in children {
                self.ends.insert(child, at + Duration::from_millis(100));
            }
        }

        /// The end of processes whose time has come. Their children become launchd's.
        fn sweep(&mut self) {
            let gone: HashSet<i32> =
                self.ends.iter().filter(|(_, at)| **at <= self.clock).map(|(pid, _)| *pid).collect();
            self.processes.retain(|p| !gone.contains(&p.pid));
            self.apps.retain(|a| !gone.contains(&a.pid));
            self.processes.iter_mut().filter(|p| gone.contains(&p.ppid)).for_each(|p| p.ppid = 1);
        }

        fn plan(&mut self) -> KillPlan {
            let ctx = self.context();
            let list: Vec<ProcessInfo> =
                self.processes.iter().filter_map(|p| super::super::info(p, &HashSet::new(), &ctx)).collect();
            plan_kill_with(&list, &KillOptions::default(), &ctx)
        }

        fn elapsed(&self) -> Duration {
            self.clock - self.start
        }
    }

    impl Host for FakeMac {
        fn context(&mut self) -> PlanContext {
            PlanContext::from_tables(1000, &self.processes, &self.apps, None)
        }

        fn find(&mut self, pid: u32) -> Option<Process> {
            self.processes.iter().find(|p| p.pid == pid as i32).cloned()
        }

        fn ask_to_quit(&mut self, pid: u32) -> Result<()> {
            match self.reactions[&(pid as i32)] {
                Reaction::CantBeAsked => return Err(Error::Unsupported("this application can't be asked to quit")),
                Reaction::Quits(ms) => self.end(pid as i32, Duration::from_millis(ms)),
                _ => {}
            }
            self.asked.push(pid);
            self.sweep();
            Ok(())
        }

        fn now(&self) -> Instant {
            self.clock
        }

        fn sleep(&mut self, time: Duration) {
            assert!(!time.is_zero() && time <= POLL);
            self.clock += time;
            self.sweep();
        }
    }

    fn pids(entries: &[(u32, String)]) -> Vec<u32> {
        let mut pids: Vec<u32> = entries.iter().map(|(pid, _)| *pid).collect();
        pids.sort_unstable();
        pids
    }

    fn failures(report: &KillReport) -> Vec<(u32, &str)> {
        report.failed.iter().map(|(pid, _, why)| (*pid, why.as_str())).collect()
    }

    fn options(timeout_ms: u64, terminate_after_timeout: bool) -> ExecuteOptions {
        ExecuteOptions { graceful_timeout: Duration::from_millis(timeout_ms), dry_run: false, terminate_after_timeout }
    }

    #[test]
    fn apps_are_asked_and_their_helpers_only_watched() {
        let mut mac = FakeMac::new();
        mac.app(10, "Quick", Reaction::Quits(120)).helper(11, 10).helper(12, 10).app(20, "Slow", Reaction::Quits(1500));
        let plan = mac.plan();
        assert_eq!(plan.kill.len(), 4);
        let report = execute_on(&plan, &options(4000, false), &mut mac);
        assert_eq!(pids(&report.killed), [10, 11, 12, 20]);
        assert!(report.declined.is_empty() && report.failed.is_empty());
        assert_eq!(report.freed_bytes_estimate, 400 << 20);
        mac.asked.sort_unstable();
        assert_eq!(mac.asked, [10, 20]);
        assert!(mac.elapsed() < Duration::from_millis(1700), "doesn't wait longer than it must: {:?}", mac.elapsed());
    }

    /// Also with the default options, which on Windows end by force what is left.
    #[test]
    fn an_app_that_stays_is_left_alone_whatever_the_options_say() {
        for reaction in [Reaction::Asks, Reaction::Stays] {
            for options in [ExecuteOptions::default(), options(2000, false)] {
                let mut mac = FakeMac::new();
                mac.app(10, "Editor", reaction).helper(11, 10).app(20, "Other", Reaction::Quits(50));
                let plan = mac.plan();
                let report = execute_on(&plan, &options, &mut mac);
                assert_eq!(pids(&report.killed), [20]);
                assert_eq!(pids(&report.declined), [10, 11]);
                assert!(report.failed.is_empty());
                assert_eq!(report.freed_bytes_estimate, 100 << 20, "only what is gone");
                assert_eq!(mac.elapsed(), Duration::from_secs(2), "the timeout is for all together");
                assert!([10, 11].iter().all(|&pid| mac.find(pid).is_some()));
            }
        }
    }

    #[test]
    fn an_app_that_cant_be_asked_fails_and_keeps_its_helpers() {
        let mut mac = FakeMac::new();
        mac.app(10, "Odd", Reaction::CantBeAsked).helper(11, 10);
        let plan = mac.plan();
        let report = execute_on(&plan, &options(1000, true), &mut mac);
        assert_eq!(failures(&report), [(10, "not supported: this application can't be asked to quit")]);
        assert_eq!(pids(&report.declined), [11]);
        assert_eq!(mac.elapsed(), Duration::ZERO, "nothing to wait for");
    }

    #[test]
    fn helpers_of_an_app_that_ends_at_the_last_moment_are_not_blamed() {
        let mut mac = FakeMac::new();
        mac.app(10, "Slow", Reaction::Quits(1990)).helper(11, 10);
        let plan = mac.plan();
        let report = execute_on(&plan, &options(2000, false), &mut mac);
        assert_eq!(pids(&report.killed), [10, 11]);
        assert!(mac.elapsed() < Duration::from_millis(2200), "{:?}", mac.elapsed());
    }

    #[test]
    fn without_patience_apps_are_still_asked() {
        let mut mac = FakeMac::new();
        mac.app(10, "Quick", Reaction::Quits(100));
        let plan = mac.plan();
        let report = execute_on(&plan, &options(0, false), &mut mac);
        assert_eq!(mac.asked, [10]);
        assert_eq!(pids(&report.declined), [10]);
        let mut mac = FakeMac::new();
        mac.app(10, "Quick", Reaction::Quits(100));
        let forever = ExecuteOptions { graceful_timeout: Duration::MAX, ..options(0, false) };
        assert_eq!(pids(&execute_on(&plan, &forever, &mut mac).killed), [10]);
    }

    /// The app itself closes windowed apps first and passes everything else in a second call.
    #[test]
    fn helpers_passed_later_than_their_app() {
        let mut mac = FakeMac::new();
        mac.app(10, "Editor", Reaction::Asks).helper(11, 10).app(20, "Quick", Reaction::Quits(0)).helper(21, 20);
        let plan = mac.plan();
        let part = |helpers: bool| {
            let kill = plan.kill.iter().filter(|p| (p.parent_pid != 1) == helpers).cloned().collect();
            KillPlan { kill, keep: Vec::new() }
        };
        let first = execute_on(&part(false), &options(0, false), &mut mac);
        assert_eq!((pids(&first.killed), pids(&first.declined)), (vec![20], vec![10]));
        let second = execute_on(&part(true), &options(2000, false), &mut mac);
        assert_eq!((pids(&second.killed), pids(&second.declined)), (vec![21], vec![11]), "{second:?}");
        assert!(mac.elapsed() <= Duration::from_millis(100), "doesn't wait for the editor's helper");
        let third = execute_on(&part(true), &options(2000, false), &mut mac);
        assert_eq!(pids(&third.killed), [21], "gone with its app before we looked");
        assert!(third.failed.is_empty());
    }

    #[test]
    fn processes_that_ended_before_we_began() {
        let mut mac = FakeMac::new();
        mac.app(10, "Browser", Reaction::Quits(0)).helper(11, 10).app(20, "Launcher", Reaction::Quits(0));
        mac.app(21, "Game", Reaction::Quits(0));
        mac.processes.iter_mut().find(|p| p.pid == 21).unwrap().ppid = 20;
        let plan = mac.plan();
        for pid in [11, 21] {
            mac.end(pid, Duration::ZERO);
        }
        mac.sweep();
        let report = execute_on(&plan, &options(1000, false), &mut mac);
        assert_eq!(pids(&report.killed), [10, 11, 20], "a tab closed by the user counts as closed");
        assert_eq!(failures(&report), [(21, "the process no longer exists")], "a game was no part of its launcher");
    }

    #[test]
    fn stale_plans_are_noticed() {
        let mut mac = FakeMac::new();
        mac.app(10, "Gone", Reaction::Quits(0)).app(20, "Reused", Reaction::Quits(0)).app(
            30,
            "Restarted",
            Reaction::Quits(0),
        );
        mac.processes.iter_mut().for_each(|p| p.started = Some(SystemTime::UNIX_EPOCH));
        let plan = mac.plan();
        assert_eq!(plan.kill.len(), 3);
        mac.end(10, Duration::ZERO);
        mac.sweep();
        let other = mac.processes.iter_mut().find(|p| p.pid == 20).unwrap();
        other.path = Some(PathBuf::from("/Applications/Else.app/Contents/MacOS/Else"));
        let restarted = mac.processes.iter_mut().find(|p| p.pid == 30).unwrap();
        restarted.started = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(60));
        let mut report = execute_on(&plan, &options(1000, true), &mut mac);
        report.failed.sort();
        assert_eq!(
            failures(&report),
            [
                (10, "the process no longer exists"),
                (20, "the process id now belongs to another process"),
                (30, "the process id now belongs to another process")
            ]
        );
        assert!(mac.asked.is_empty());
    }

    /// The rules are checked again, whatever the plan says and however it was made.
    #[test]
    fn protected_processes_are_refused() {
        let mut mac = FakeMac::new();
        mac.app(10, "Finder", Reaction::Quits(0)).app(20, "Editor", Reaction::Quits(0));
        mac.processes.push(process(30, 1, "/Users/me/bin/server"));
        mac.processes.push(process(31, 1, "/usr/libexec/rapportd"));
        let ctx = mac.context();
        let kill = mac.processes.iter().filter_map(|p| super::super::info(p, &HashSet::new(), &ctx)).collect();
        // Since the plan was made, a terminal was opened in the editor.
        mac.processes.push(process(21, 20, "/bin/zsh"));
        let report = execute_on(&KillPlan { kill, keep: Vec::new() }, &options(0, true), &mut mac);
        let mut failed = failures(&report);
        failed.sort_unstable();
        assert_eq!(
            failed,
            [
                (10, "protected: part of macOS"),
                (20, "protected: runs a terminal"),
                (30, "protected: background process, not an app"),
                (31, "protected: in a system folder"),
                (1000, "protected: this is Sauron"),
            ]
        );
        assert!(mac.asked.is_empty());
        assert_eq!(mac.processes.len(), 7);
    }

    #[test]
    fn a_dry_run_touches_nothing() {
        let mut mac = FakeMac::new();
        mac.app(10, "Quick", Reaction::Quits(0)).helper(11, 10);
        let plan = mac.plan();
        let dry = ExecuteOptions { dry_run: true, ..options(1000, true) };
        assert_eq!(pids(&execute_on(&plan, &dry, &mut mac).killed), [10, 11]);
        let only_helper =
            KillPlan { kill: plan.kill.iter().filter(|p| p.pid == 11).cloned().collect(), keep: Vec::new() };
        assert_eq!(pids(&execute_on(&only_helper, &dry, &mut mac).declined), [11]);
        assert!(mac.asked.is_empty());
        assert_eq!(mac.elapsed(), Duration::ZERO);
    }

    // ---- this Mac, with an app of our own -----------------------------------------------------

    const CHILD: &str = "SAURON_GAMING_TEST_APP";

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        struct Stubborn;

        unsafe impl NSObjectProtocol for Stubborn {}

        unsafe impl NSApplicationDelegate for Stubborn {
            #[unsafe(method(applicationShouldTerminate:))]
            fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
                NSApplicationTerminateReply::TerminateCancel
            }
        }
    );

    /// Runs before `main`, on the main thread, which the test harness keeps to itself afterwards and
    /// which is the only one an app can run on. Does nothing in the test program itself.
    #[used]
    #[unsafe(link_section = "__DATA,__mod_init_func")]
    static BEFORE_MAIN: extern "C" fn() = become_test_app;

    /// Turns this process into what the tests below start: an app without windows, or a `tool`
    /// that is no app at all, depending on `CHILD`. Ends by itself after 30 seconds.
    extern "C" fn become_test_app() {
        let Ok(kind) = std::env::var(CHILD) else { return };
        let end_later = || {
            std::thread::sleep(Duration::from_secs(30));
            std::process::exit(2)
        };
        if kind == "tool" {
            end_later();
        }
        std::thread::spawn(end_later);
        let Some(mtm) = MainThreadMarker::new() else { std::process::exit(3) };
        let app = NSApplication::sharedApplication(mtm);
        let ordinary = kind.starts_with("ordinary");
        app.setActivationPolicy(if ordinary {
            NSApplicationActivationPolicy::Regular
        } else {
            NSApplicationActivationPolicy::Accessory
        });
        // SAFETY: `init` of NSObject, on the main thread.
        let stubborn: Retained<Stubborn> = unsafe { msg_send![Stubborn::alloc(mtm), init] };
        if kind.ends_with("stubborn") {
            app.setDelegate(Some(ProtocolObject::from_ref(&*stubborn)));
        }
        let level = kind.split_once("level=").and_then(|(_, level)| level.parse().ok());
        let _window = level.map(|level| show_window(mtm, level));
        app.run();
        std::process::exit(0);
    }

    /// A window that is there for macOS but hardly for the person at this Mac.
    fn show_window(mtm: MainThreadMarker, level: NSWindowLevel) -> Retained<NSWindow> {
        let frame = NSRect::new(NSPoint::new(40.0, 40.0), NSSize::new(60.0, 60.0));
        // SAFETY: a plain window; it isn't released on closing (next line), as Rust owns it.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setAlphaValue(0.01);
        window.setIgnoresMouseEvents(true);
        window.setLevel(level);
        window.orderFrontRegardless();
        window
    }

    /// A program that a test started. Ends with the test, however that ends.
    struct TestApp {
        pid: u32,
        path: PathBuf,
    }

    impl TestApp {
        /// Starts a program through a shell that is gone right away. That makes it a child of
        /// launchd like any app; one of ours would count as started from the terminal that the
        /// tests run in.
        fn run(program: PathBuf, arguments: &[&str], kind: &str) -> Self {
            let output = Command::new("/bin/sh")
                .args(["-c", r#""$@" </dev/null >/dev/null 2>&1 & echo $!"#, "sh"])
                .arg(&program)
                .args(arguments)
                .env(CHILD, kind)
                .output()
                .expect("start a program of our own");
            let pid = String::from_utf8(output.stdout).unwrap().trim().parse().expect("its pid");
            let app = Self { pid, path: program };
            let started = || app.process().is_some_and(|p| p.ppid == 1);
            wait_until(started, "the program didn't start");
            app
        }

        fn spawn(kind: &str) -> Self {
            // Should it start as a test program after all, it has nothing to do.
            Self::run(std::env::current_exe().unwrap().canonicalize().unwrap(), &["--exact", "no such test"], kind)
        }

        /// Returns once the system knows it as an app.
        fn start(kind: &str) -> Self {
            let app = Self::spawn(kind);
            let regular = kind.starts_with("ordinary");
            let known = || app::by_pid(app.pid as i32).is_some_and(|a| a.is_regular == regular);
            wait_until(known, "the app didn't start");
            // Give it a moment to listen, too.
            std::thread::sleep(Duration::from_millis(500));
            app
        }

        /// `None` when it has ended, also if its number is somebody else's now.
        fn process(&self) -> Option<Process> {
            process::get(self.pid as i32).filter(|p| p.path.as_ref() == Some(&self.path))
        }

        fn is_running(&self) -> bool {
            self.process().is_some()
        }

        fn info(&self) -> ProcessInfo {
            list().into_iter().find(|p| p.pid == self.pid).expect("our app is listed")
        }
    }

    impl Drop for TestApp {
        fn drop(&mut self) {
            if self.is_running() {
                let _ = process::kill(self.pid as i32);
            }
        }
    }

    fn wait_until(condition: impl Fn() -> bool, otherwise: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(Instant::now() < deadline, "{otherwise}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// This Mac, except that our app without a Dock icon passes for an ordinary one, and that
    /// nothing else can be touched.
    struct WithTestApp(u32);

    impl Host for WithTestApp {
        fn context(&mut self) -> PlanContext {
            let mut snapshot = super::super::Snapshot::take();
            snapshot.apps.retain(|a| a.pid == self.0 as i32);
            snapshot.apps.iter_mut().for_each(|a| a.is_regular = true);
            snapshot.context()
        }

        fn find(&mut self, pid: u32) -> Option<Process> {
            ThisMac.find(pid)
        }

        fn ask_to_quit(&mut self, pid: u32) -> Result<()> {
            assert_eq!(pid, self.0);
            ThisMac.ask_to_quit(pid)
        }

        fn now(&self) -> Instant {
            ThisMac.now()
        }

        fn sleep(&mut self, time: Duration) {
            ThisMac.sleep(time);
        }
    }

    fn plan_for(info: ProcessInfo) -> KillPlan {
        KillPlan { kill: vec![ProcessInfo { is_protected: false, ..info }], keep: Vec::new() }
    }

    /// Starts an app of its own (no window, no Dock icon) and asks that one to quit.
    #[test]
    fn our_own_app_quits_when_asked() {
        let child = TestApp::start("accessory");
        let pid = child.pid;
        let plan = plan_for(child.info());
        let report = execute_on(&plan, &options(10_000, false), &mut WithTestApp(pid));
        assert_eq!(pids(&report.killed), [pid], "{report:?}");
        assert!(!child.is_running());
        let again = execute_on(&plan, &options(0, true), &mut WithTestApp(pid));
        assert!(again.killed.is_empty() && again.declined.is_empty(), "{again:?}");
        assert_eq!(failures(&again).len(), 1);
    }

    /// Starts an app of its own, without a window, that refuses to quit. Nothing may end it, not
    /// even the default options, which on Windows would.
    #[test]
    fn our_own_app_may_refuse() {
        let child = TestApp::start("accessory stubborn");
        let pid = child.pid;
        let plan = plan_for(child.info());
        for options in [options(700, false), options(0, true), ExecuteOptions::default()] {
            let report = execute_on(&plan, &options, &mut WithTestApp(pid));
            assert_eq!(pids(&report.declined), [pid], "{options:?}: {report:?}");
            assert!(report.killed.is_empty() && report.failed.is_empty(), "{options:?}: {report:?}");
            // A signal would take a moment to work.
            std::thread::sleep(Duration::from_millis(300));
            assert!(child.is_running(), "{options:?}");
        }
    }

    /// Starts apps of its own, each with a single, almost transparent window of 60 x 60 points that
    /// ignores the mouse: one that stays on top, like a video player's, and one that covers
    /// everything, like a game's.
    #[test]
    fn our_own_app_with_a_window_above_the_others_is_kept() {
        for level in [NSFloatingWindowLevel, CGShieldingWindowLevel() as isize] {
            let child = TestApp::start(&format!("accessory level={level}"));
            wait_until(|| child.info().has_visible_window, "the window isn't noticed");
            let ours = plan_for(child.info()).kill;
            let ctx = WithTestApp(child.pid).context();
            let plan = plan_kill_with(&ours, &KillOptions::default(), &ctx);
            assert!(plan.is_empty(), "level {level}");
            assert_eq!(plan.keep[0].1, KeepReason::HasWindow, "level {level}");
            let everything = KillOptions { only_background: false, keep_foreground: false, ..KillOptions::default() };
            assert_eq!(plan_kill_with(&ours, &everything, &ctx).kill.len(), 1, "it is only kept for the window");
        }
    }

    /// Starts `/bin/sleep`, a command-line program outside the system folders, and an app without a
    /// Dock icon, and checks that none of them can be closed.
    #[test]
    fn background_processes_are_left_alone() {
        let sleep = TestApp::run("/bin/sleep".into(), &["30"], "");
        let children = [sleep, TestApp::spawn("tool"), TestApp::start("accessory")];
        let ours = children.each_ref().map(|c| c.pid);
        let list: Vec<ProcessInfo> = list().into_iter().filter(|p| ours.contains(&p.pid)).collect();
        assert_eq!(list.len(), 3, "{list:?}");
        let everything = KillOptions { only_background: false, keep_foreground: false, ..KillOptions::default() };
        let plan = plan_kill(&list, &everything);
        assert!(plan.is_empty(), "{:?}", plan.kill);
        let reasons = ours.map(|pid| plan.keep.iter().find(|(p, _)| p.pid == pid).unwrap().1.clone());
        assert_eq!(reasons, [KeepReason::SystemDirectory, KeepReason::NotAnApp, KeepReason::NotAnApp]);

        // Not even with a made-up plan.
        let forced = KillPlan { kill: list, keep: Vec::new() };
        let report = execute(&forced, &options(0, true));
        assert_eq!(report.failed.len(), 3, "{report:?}");
        let unflagged: Vec<ProcessInfo> =
            forced.kill.into_iter().map(|p| ProcessInfo { is_protected: false, ..p }).collect();
        let report = execute(&KillPlan { kill: unflagged, keep: Vec::new() }, &options(0, true));
        assert!(report.killed.is_empty(), "{report:?}");
        assert!(children.iter().all(TestApp::is_running));
    }

    /// The whole way, from the list to the end, with an ordinary app of our own. Only that app is
    /// passed on, so nothing else can be closed. Run with:
    /// `cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored close_our_own_ordinary_app --nocapture`
    #[test]
    #[ignore = "starts an app of its own that shows an icon in the Dock for a few seconds; run explicitly"]
    fn close_our_own_ordinary_app() {
        let everything = KillOptions { only_background: false, keep_foreground: false, ..KillOptions::default() };
        for kind in ["ordinary", "ordinary stubborn"] {
            let child = TestApp::start(kind);
            let pid = child.pid;
            let plan = plan_kill(&[child.info()], &everything);
            assert_eq!(plan.kill.iter().map(|p| p.pid).collect::<Vec<_>>(), [pid], "{:?}", plan.keep);
            let started = Instant::now();
            let report = execute(&plan, &ExecuteOptions::default());
            println!("{kind}: {report:?} in {:?}", started.elapsed());
            let refuses = kind.ends_with("stubborn");
            assert_eq!(pids(if refuses { &report.declined } else { &report.killed }), [pid]);
            assert_eq!(child.is_running(), refuses);
        }
    }
}
