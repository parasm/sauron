//! Windows: the process list from Toolhelp, windows from `EnumWindows`, `WM_CLOSE` and
//! `TerminateProcess`.

pub(super) mod rules;

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use core::ffi::c_void;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, HWND, LPARAM, RECT,
    WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    WS_CAPTION, WS_THICKFRAME,
};
use windows::core::{BOOL, PWSTR};

use super::plan::{KillPlan, PlanContext, protection_reason};
use super::{ExecuteOptions, KillReport, ProcessInfo, covers_monitor};
use crate::sys::{OwnedHandle, filetime_ticks, filetime_to_system_time, from_wide, is_win32, to_hwnd};
use crate::{Error, Result};

struct RawEntry {
    pid: u32,
    parent_pid: u32,
    exe_name: String,
}

fn snapshot() -> Vec<RawEntry> {
    let mut out = Vec::with_capacity(256);
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return out;
    };
    let snap = OwnedHandle(snap);
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    if unsafe { Process32FirstW(snap.0, &mut entry) }.is_err() {
        return out;
    }
    loop {
        out.push(RawEntry { pid: entry.th32ProcessID, parent_pid: entry.th32ParentProcessID, exe_name: from_wide(&entry.szExeFile) });
        if unsafe { Process32NextW(snap.0, &mut entry) }.is_err() {
            break;
        }
    }
    out
}

fn session_of(pid: u32) -> Option<u32> {
    let mut sid = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut sid) }.ok().map(|_| sid)
}

fn image_path(h: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 1024];
    loop {
        let mut len = buf.len() as u32;
        match unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) } {
            Ok(()) => return Some(PathBuf::from(OsString::from_wide(&buf[..len as usize]))),
            Err(e) if is_win32(&e, ERROR_INSUFFICIENT_BUFFER) && buf.len() < 32 * 1024 => buf.resize(buf.len() * 4, 0),
            Err(_) => return None,
        }
    }
}

fn working_set(h: HANDLE) -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    match unsafe { GetProcessMemoryInfo(h, &mut pmc, pmc.cb) } {
        Ok(()) => pmc.WorkingSetSize as u64,
        Err(_) => 0,
    }
}

fn start_time(h: HANDLE) -> Option<SystemTime> {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) }.ok()?;
    filetime_to_system_time(filetime_ticks(c))
}

fn token_elevated(process: HANDLE) -> Option<bool> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let token = OwnedHandle(token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .ok()?;
    Some(elevation.TokenIsElevated != 0)
}

pub(super) fn current_process_elevated() -> Option<bool> {
    token_elevated(unsafe { GetCurrentProcess() })
}

fn windir() -> PathBuf {
    std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

fn foreground_pid() -> Option<u32> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

impl PlanContext {
    /// Facts about the live system: our PID and parent, our session, our elevation, the
    /// foreground PID and `%WINDIR%`. Takes a Toolhelp snapshot (a few ms) for the parent.
    pub fn current() -> Self {
        Self::from_entries(&snapshot())
    }

    fn from_entries(entries: &[RawEntry]) -> Self {
        let current_pid = unsafe { GetCurrentProcessId() };
        Self {
            current_pid,
            current_parent_pid: entries.iter().find(|e| e.pid == current_pid).map(|e| e.parent_pid),
            current_session: session_of(current_pid).unwrap_or(0),
            we_are_elevated: current_process_elevated().unwrap_or(false),
            foreground_pid: foreground_pid(),
            windir: windir(),
        }
    }
}

const CORE_WINDOW_CLASS: &str = "Windows.UI.Core.CoreWindow";
const FRAME_WINDOW_CLASS: &str = "ApplicationFrameWindow";

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    from_wide(&buf[..n.max(0) as usize])
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4) }.is_ok() && cloaked != 0
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

type WindowMap = HashMap<u32, Vec<isize>>;

extern "system" fn core_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if class_name(hwnd) == CORE_WINDOW_CLASS {
        // SAFETY: lparam is the `&mut WindowMap` passed by `visible_windows_by_pid`.
        let map = unsafe { &mut *(lparam.0 as *mut WindowMap) };
        let pid = window_pid(hwnd);
        if pid != 0 {
            map.entry(pid).or_default().push(hwnd.0 as isize);
        }
    }
    BOOL::from(true)
}

extern "system" fn visible_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if unsafe { IsWindowVisible(hwnd) }.as_bool() && unsafe { GetWindowTextLengthW(hwnd) } > 0 && !is_cloaked(hwnd) {
        // SAFETY: lparam is the `&mut WindowMap` passed by `visible_windows_by_pid`.
        let map = unsafe { &mut *(lparam.0 as *mut WindowMap) };
        let pid = window_pid(hwnd);
        if pid != 0 {
            map.entry(pid).or_default().push(hwnd.0 as isize);
        }
        if class_name(hwnd) == FRAME_WINDOW_CLASS {
            let _ = unsafe { EnumChildWindows(Some(hwnd), Some(core_window_proc), lparam) };
        }
    }
    BOOL::from(true)
}

/// PID → visible, titled, non-cloaked top-level windows (plus UWP core windows hosted by
/// `ApplicationFrameHost`, attributed to the app's own process).
fn visible_windows_by_pid() -> WindowMap {
    let mut map = WindowMap::new();
    let _ = unsafe { EnumWindows(Some(visible_window_proc), LPARAM(&mut map as *mut WindowMap as isize)) };
    map
}

fn build_info(e: &RawEntry, windows: &WindowMap, ctx: &PlanContext) -> Option<ProcessInfo> {
    let session_id = session_of(e.pid)?;
    if session_id != ctx.current_session {
        return None;
    }
    let mut info = ProcessInfo {
        pid: e.pid,
        parent_pid: e.parent_pid,
        exe_name: e.exe_name.clone(),
        exe_path: None,
        session_id,
        is_elevated: None,
        has_visible_window: windows.contains_key(&e.pid),
        working_set_bytes: 0,
        is_protected: false,
        started: None,
    };
    if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.pid) } {
        let h = OwnedHandle(h);
        info.exe_path = image_path(h.0);
        info.working_set_bytes = working_set(h.0);
        info.started = start_time(h.0);
        info.is_elevated = token_elevated(h.0);
    }
    info.is_protected = protection_reason(&info, ctx).is_some();
    Some(info)
}

pub(super) fn list() -> Vec<ProcessInfo> {
    let entries = snapshot();
    let ctx = PlanContext::from_entries(&entries);
    let windows = visible_windows_by_pid();
    entries.iter().filter_map(|e| build_info(e, &windows, &ctx)).collect()
}

pub(super) fn foreground_process() -> Option<ProcessInfo> {
    let pid = foreground_pid()?;
    let entries = snapshot();
    let entry = entries.iter().find(|e| e.pid == pid)?;
    let ctx = PlanContext::from_entries(&entries);
    build_info(entry, &visible_windows_by_pid(), &ctx)
}

/// Pure (Windows): a window style without a full caption and without a sizing border (what borderless
/// fullscreen games use).
pub fn is_borderless_style(style: u32) -> bool {
    (style & WS_CAPTION.0) != WS_CAPTION.0 && (style & WS_THICKFRAME.0) == 0
}

fn rect_tuple(r: RECT) -> (i32, i32, i32, i32) {
    (r.left, r.top, r.right, r.bottom)
}

pub(super) fn foreground_is_fullscreen() -> bool {
    if let Ok(state) = unsafe { SHQueryUserNotificationState() }
        && matches!(state, QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
    {
        return true;
    }
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() || hwnd == unsafe { GetShellWindow() } {
        return false;
    }
    let class = class_name(hwnd);
    if class == "Progman" || class == "WorkerW" {
        return false;
    }
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    if !is_borderless_style(style) {
        return false;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        return false;
    }
    covers_monitor(rect_tuple(rect), rect_tuple(mi.rcMonitor))
}

/// What to do with one target once the graceful phase is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GracefulOutcome {
    /// It exited on `WM_CLOSE`: report killed.
    Exited,
    /// Still alive and termination is allowed.
    Terminate,
    /// Still alive and termination is not allowed: report declined.
    Decline,
}

fn graceful_outcome(exited: bool, terminate_after_timeout: bool) -> GracefulOutcome {
    match (exited, terminate_after_timeout) {
        (true, _) => GracefulOutcome::Exited,
        (false, true) => GracefulOutcome::Terminate,
        (false, false) => GracefulOutcome::Decline,
    }
}

/// Dry-run prediction: would this process be acted on at all? Without termination, a
/// process with no window to close is declined up front.
fn dry_run_would_act(has_visible_window: bool, terminate_after_timeout: bool) -> bool {
    terminate_after_timeout || has_visible_window
}

fn open_for_kill(info: &ProcessInfo) -> Result<OwnedHandle> {
    let h = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, info.pid) }
        .map_err(|e| {
            if is_win32(&e, ERROR_ACCESS_DENIED) {
                Error::AccessDenied
            } else if is_win32(&e, ERROR_INVALID_PARAMETER) {
                Error::NoSuchProcess
            } else {
                Error::Win32(e)
            }
        })?;
    let h = OwnedHandle(h);
    // The PID may have been reused since the plan was made: the path and start time must match.
    let same_path = match (&info.exe_path, image_path(h.0)) {
        (Some(planned), Some(now)) => planned.to_string_lossy().eq_ignore_ascii_case(&now.to_string_lossy()),
        _ => false,
    };
    let same_start = match (info.started, start_time(h.0)) {
        (Some(planned), Some(now)) => planned == now,
        _ => true,
    };
    if !same_path || !same_start {
        return Err(Error::PidReused);
    }
    Ok(h)
}

pub(super) fn execute(plan: &KillPlan, options: &ExecuteOptions) -> KillReport {
    let ctx = PlanContext::current();
    let mut report = KillReport::default();
    let mut targets: Vec<(&ProcessInfo, OwnedHandle)> = Vec::new();

    for info in &plan.kill {
        if let Some(reason) = protection_reason(info, &ctx) {
            report.record_failed(info, format!("protected: {reason}"));
            continue;
        }
        if options.dry_run {
            if dry_run_would_act(info.has_visible_window, options.terminate_after_timeout) {
                report.record_killed(info);
            } else {
                report.record_declined(info);
            }
            continue;
        }
        match open_for_kill(info) {
            Ok(h) => targets.push((info, h)),
            // Already gone: nothing to do, nothing freed by us.
            Err(Error::NoSuchProcess) => report.record_failed(info, Error::NoSuchProcess.to_string()),
            Err(e) => report.record_failed(info, e.to_string()),
        }
    }
    if targets.is_empty() {
        return report;
    }

    let windows = visible_windows_by_pid();
    let graceful = !options.graceful_timeout.is_zero();
    let mut posted = std::collections::HashSet::new();
    if graceful {
        for (info, _) in &targets {
            if let Some(hwnds) = windows.get(&info.pid) {
                for &h in hwnds {
                    let _ = unsafe { PostMessageW(Some(to_hwnd(h)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
                posted.insert(info.pid);
            }
        }
    }
    let deadline = Instant::now() + options.graceful_timeout;

    for (info, handle) in targets {
        let wait = if posted.contains(&info.pid) { deadline.saturating_duration_since(Instant::now()) } else { Duration::ZERO };
        let wait_ms = wait.as_millis().min(u32::MAX as u128 - 1) as u32;
        let exited = unsafe { WaitForSingleObject(handle.0, wait_ms) } == WAIT_OBJECT_0;
        match graceful_outcome(exited, options.terminate_after_timeout) {
            GracefulOutcome::Exited => {
                log::debug!("{} ({}) closed gracefully", info.exe_name, info.pid);
                report.record_killed(info);
            }
            GracefulOutcome::Decline => {
                log::debug!("{} ({}) still running after the graceful wait; left alone", info.exe_name, info.pid);
                report.record_declined(info);
            }
            GracefulOutcome::Terminate => match unsafe { TerminateProcess(handle.0, 1) } {
                Ok(()) => {
                    unsafe { WaitForSingleObject(handle.0, 1000) };
                    log::debug!("{} ({}) terminated", info.exe_name, info.pid);
                    report.record_killed(info);
                }
                Err(e) => {
                    if unsafe { WaitForSingleObject(handle.0, 0) } == WAIT_OBJECT_0 {
                        report.record_killed(info);
                    } else {
                        let err = if is_win32(&e, ERROR_ACCESS_DENIED) { Error::AccessDenied } else { Error::Win32(e) };
                        log::warn!("TerminateProcess {} ({}) failed: {err}", info.exe_name, info.pid);
                        report.record_failed(info, err.to_string());
                    }
                }
            },
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::plan::{KillOptions, plan_kill_with};

    #[test]
    fn borderless_style_detection() {
        const WS_POPUP: u32 = 0x8000_0000;
        const WS_VISIBLE: u32 = 0x1000_0000;
        const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
        const WS_BORDER: u32 = 0x0080_0000;
        const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
        assert!(is_borderless_style(WS_POPUP | WS_VISIBLE | WS_CLIPSIBLINGS));
        assert!(is_borderless_style(WS_POPUP | WS_VISIBLE | WS_BORDER), "a thin border alone is not a caption");
        assert!(!is_borderless_style(WS_OVERLAPPEDWINDOW | WS_VISIBLE));
        assert!(!is_borderless_style(WS_CAPTION.0));
        assert!(!is_borderless_style(WS_THICKFRAME.0));
    }

    #[test]
    fn graceful_outcome_matrix() {
        assert_eq!(graceful_outcome(true, true), GracefulOutcome::Exited);
        assert_eq!(graceful_outcome(true, false), GracefulOutcome::Exited);
        assert_eq!(graceful_outcome(false, true), GracefulOutcome::Terminate);
        assert_eq!(graceful_outcome(false, false), GracefulOutcome::Decline);
        assert!(dry_run_would_act(true, true));
        assert!(dry_run_would_act(false, true));
        assert!(dry_run_would_act(true, false), "a windowed app gets WM_CLOSE");
        assert!(!dry_run_would_act(false, false), "nothing to close, nothing to terminate");
    }

    /// Launches its own copy of `ping.exe` (copied out of `%WINDIR%` so the system-directory
    /// rule does not protect it), kills it through a plan containing only that process, and
    /// verifies it exited. Nothing else is touched. Run with:
    /// `cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored kill_self_launched_ping --nocapture`
    #[test]
    #[ignore = "kills a ping.exe it launched itself; run explicitly"]
    fn kill_self_launched_ping() {
        let dir = std::env::temp_dir().join(format!("sauron-gaming-kill-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("sauron-test-ping.exe");
        std::fs::copy(windir().join("System32").join("ping.exe"), &exe).expect("copy ping.exe");

        let mut child = std::process::Command::new(&exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn ping");
        let pid = child.id();
        std::thread::sleep(Duration::from_millis(300));

        let result = std::panic::catch_unwind(|| {
            let procs = list();
            let target = procs.iter().find(|p| p.pid == pid).expect("our ping is listed").clone();
            assert_eq!(target.exe_name.to_lowercase(), "sauron-test-ping.exe");
            assert!(!target.is_protected, "a copy outside %WINDIR% is not protected");
            assert!(!target.has_visible_window);
            assert_eq!(target.parent_pid, unsafe { GetCurrentProcessId() });

            let plan = plan_kill_with(std::slice::from_ref(&target), &KillOptions::default(), &PlanContext::current());
            assert_eq!(plan.kill.len(), 1, "plan must target exactly our ping");

            // Graceful-only: a windowless process has nothing to close and must be left alone.
            let gentle = execute(
                &plan,
                &ExecuteOptions { graceful_timeout: Duration::from_millis(200), dry_run: false, terminate_after_timeout: false },
            );
            println!("graceful-only execute: {gentle:?}");
            assert_eq!(gentle.declined, vec![(pid, target.exe_name.clone())]);
            assert!(gentle.killed.is_empty() && gentle.failed.is_empty());
            assert_eq!(gentle.freed_bytes_estimate, 0);

            let t = Instant::now();
            let report = execute(&plan, &ExecuteOptions { graceful_timeout: Duration::from_millis(500), ..ExecuteOptions::default() });
            println!("execute took {:.1} ms: {report:?}", t.elapsed().as_secs_f64() * 1e3);
            assert_eq!(report.killed.len(), 1, "it was still alive after the graceful-only run");
            assert_eq!(report.killed[0].0, pid);
            assert!(report.failed.is_empty() && report.declined.is_empty());
            assert!(report.freed_bytes_estimate > 0);
        });

        // Belt and braces: make sure the child is gone, then clean up.
        std::thread::sleep(Duration::from_millis(100));
        let exited = matches!(child.try_wait(), Ok(Some(_)));
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(p) = result {
            std::panic::resume_unwind(p);
        }
        assert!(exited, "ping should have exited");
        // A second attempt must report the process as gone, not kill something else.
        let stale = KillPlan {
            kill: vec![ProcessInfo {
                pid,
                parent_pid: 0,
                exe_name: "sauron-test-ping.exe".into(),
                exe_path: Some(exe.clone()),
                session_id: session_of(unsafe { GetCurrentProcessId() }).unwrap(),
                is_elevated: Some(false),
                has_visible_window: false,
                working_set_bytes: 1,
                is_protected: false,
                started: None,
            }],
            keep: vec![],
        };
        let report = execute(&stale, &ExecuteOptions::default());
        assert!(report.killed.is_empty(), "stale pid must not be reported killed: {report:?}");
    }
}
