//! Gaming controls on top of `sauron-gaming`: night mode (gamma tint, optionally hardware
//! brightness), "close background apps" plans, and mouse profiles. Remembers everything it
//! changed so [`restore_all`] can put the machine back on exit.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use sauron_gaming::display::{self, MonitorInfo, Tint};
use sauron_gaming::mouse::MouseProfile;
use sauron_gaming::processes::{self, ExecuteOptions, KillOptions, KillPlan, KillReport, ProcessInfo};

use crate::config::GamingConfig;
use crate::platform::wording::{self, per_os};

/// The pointer settings before the first profile change this session.
static SAVED_MOUSE: Mutex<Option<MouseProfile>> = Mutex::new(None);
/// Hardware brightness per monitor before night mode lowered it.
static SAVED_HW: Mutex<Option<Vec<(MonitorInfo, u32)>>> = Mutex::new(None);

// ── night mode ───────────────────────────────────────────────────────────

pub fn night_mode_on() -> bool {
    display::current_tint().is_some_and(|t| !t.is_neutral())
}

/// Warmth 0..=100 → colour temperature: 6500 K (neutral) down to 2700 K (candle).
pub fn warmth_to_kelvin(warmth: u8) -> u32 {
    let w = f32::from(warmth.min(100)) / 100.0;
    (6500.0 - w * (6500.0 - 2700.0)).round() as u32
}

/// Windows' default gamma range refuses ramps below 50 % on any channel, so night mode
/// can't dim below this by gamma alone (hardware brightness takes over from there).
/// macOS has no such floor; 20 % keeps the screen readable enough to turn it off again.
pub const MIN_NIGHT_BRIGHTNESS: u8 = per_os!(win: 50, mac: 20);
/// Whether ramps may go below the range every Windows driver accepts.
const ALLOW_DARK: bool = per_os!(win: false, mac: true);

pub fn tint_for(brightness: u8, warmth: u8) -> Tint {
    Tint { brightness: f32::from(brightness.clamp(MIN_NIGHT_BRIGHTNESS, 100)) / 100.0, temperature_k: warmth_to_kelvin(warmth) }.clamped(ALLOW_DARK)
}

/// Applies or removes the night tint on every display (gamma ramps; a few ms). `Ok(true)`
/// means the display driver floored a channel, so it's a little less dim/warm than asked.
pub fn set_night_mode(on: bool, brightness: u8, warmth: u8) -> Result<bool, String> {
    if on {
        let tint = tint_for(brightness, warmth);
        display::apply_tint(&tint).map_err(|e| e.to_string())?;
        Ok(tint.is_limited())
    } else if display::current_tint().is_some() {
        display::reset_tint().map_err(|e| e.to_string())?;
        Ok(false)
    } else {
        Ok(false)
    }
}

/// Gamma ramps are reset by display-mode changes (a game switching to exclusive fullscreen);
/// re-applying the active tint every few seconds keeps night mode on. ~2 ms, no-op when off.
pub fn reapply_tint() {
    if let Some(t) = display::current_tint()
        && let Err(e) = display::apply_tint(&t)
    {
        log::debug!("night mode re-apply: {e}");
    }
}

/// Lowers (`on`) or restores hardware brightness on every monitor that accepts commands.
/// **Slow** (WMI / DDC-CI): call on a worker thread. Returns (summary, ok); the summary is
/// empty when there was nothing to restore.
pub fn night_hardware(on: bool, percent: u8) -> (String, bool) {
    if on {
        let saved: Vec<(MonitorInfo, u32)> = display::monitors()
            .into_iter()
            .filter(|m| m.supports_ddc || m.supports_wmi)
            .filter_map(|m| display::brightness(&m).ok().map(|b| (m, b)))
            .collect();
        if saved.is_empty() {
            return ("No monitor accepts brightness commands; dimming by gamma only".into(), false);
        }
        if let Ok(mut s) = SAVED_HW.lock()
            && s.is_none()
        {
            *s = Some(saved.clone());
        }
        let ok = saved.iter().filter(|(m, _)| display::set_brightness(m, u32::from(percent.min(100))).is_ok()).count();
        (format!("Hardware brightness {percent}% on {ok} of {} monitor{}", saved.len(), plural(saved.len())), ok > 0)
    } else {
        let saved = SAVED_HW.lock().ok().and_then(|mut s| s.take());
        match saved {
            Some(list) => {
                let ok = list.iter().filter(|(m, b)| display::set_brightness(m, *b).is_ok()).count();
                (format!("Hardware brightness restored on {ok} monitor{}", plural(ok)), ok > 0)
            }
            None => (String::new(), true),
        }
    }
}

/// Sets hardware brightness on every monitor. **Slow**: worker thread.
pub fn set_brightness_all(percent: u8) -> (String, bool) {
    let results = display::set_all_brightness(u32::from(percent.min(100)));
    let ok = results.iter().filter(|(_, r)| r.is_ok()).count();
    if results.is_empty() {
        ("No monitor accepts brightness commands (Night Mode dims by gamma instead)".into(), false)
    } else if ok == 0 {
        let why = results.iter().find_map(|(_, r)| r.as_ref().err().map(|e| e.to_string())).unwrap_or_default();
        (format!("Couldn't set brightness: {why}"), false)
    } else {
        (format!("Brightness {percent}% on {ok} of {} monitor{}", results.len(), plural(results.len())), true)
    }
}

// ── mouse ────────────────────────────────────────────────────────────────

/// What the platform calls pointer acceleration.
const ACCELERATION: &str = per_os!(win: "precision", mac: "acceleration");

/// Applies a pointer profile for this session (not persisted to the user's profile); the
/// settings in force before the first change are kept for [`mouse_restore`].
pub fn mouse_apply_profile(speed: u8, acceleration: bool) -> Result<String, String> {
    let current = MouseProfile::capture().map_err(|e| e.to_string())?;
    if let Ok(mut s) = SAVED_MOUSE.lock()
        && s.is_none()
    {
        *s = Some(current);
    }
    MouseProfile { speed, acceleration }.apply(false).map_err(|e| e.to_string())?;
    Ok(format!("Mouse: speed {speed}, {ACCELERATION} {}", if acceleration { "on" } else { "off" }))
}

pub fn mouse_restore() -> Result<String, String> {
    let saved = SAVED_MOUSE.lock().ok().and_then(|mut s| s.take());
    match saved {
        Some(p) => {
            p.apply(false).map_err(|e| e.to_string())?;
            Ok(format!("Mouse restored: speed {}, {ACCELERATION} {}", p.speed, if p.acceleration { "on" } else { "off" }))
        }
        None => Ok("Mouse settings were never changed".into()),
    }
}

// ── close background apps ────────────────────────────────────────────────

pub fn kill_options(cfg: &GamingConfig, extra_keep: &[String]) -> KillOptions {
    let mut whitelist = cfg.whitelist.clone();
    whitelist.extend(extra_keep.iter().cloned());
    KillOptions { whitelist, keep_foreground: cfg.keep_foreground, only_background: cfg.only_background, keep_children_of_whitelist: true, ..KillOptions::default() }
}

/// What "Close Background Apps" would do right now (tens of ms; nothing is touched).
pub fn plan(cfg: &GamingConfig, extra_keep: &[String]) -> KillPlan {
    processes::plan_kill(&processes::list(), &kill_options(cfg, extra_keep))
}

/// Closes everything in the plan. Apps with a window are only *asked* to close (WM_CLOSE, or
/// Quit on macOS; up to 4 s), so an editor can show its Save dialog instead of losing work;
/// windowless background processes are asked, then terminated after 2 s (Windows only). **Worker thread** (≤ ~8 s).
pub fn execute(plan: &KillPlan) -> (String, bool) {
    let (windowed, background): (Vec<ProcessInfo>, Vec<ProcessInfo>) = plan.kill.iter().cloned().partition(|p| p.has_visible_window);
    let mut total = KillReport::default();
    if !windowed.is_empty() {
        let opts = ExecuteOptions { graceful_timeout: Duration::from_secs(4), terminate_after_timeout: false, ..ExecuteOptions::default() };
        merge(&mut total, processes::execute(&KillPlan { kill: windowed, keep: Vec::new() }, &opts));
    }
    if !background.is_empty() {
        // Helpers of an app that just closed went with it: count them as closed, don't chase them.
        let alive: HashSet<u32> = processes::list().into_iter().map(|p| p.pid).collect();
        let (still, gone): (Vec<ProcessInfo>, Vec<ProcessInfo>) = background.into_iter().partition(|p| alive.contains(&p.pid));
        for p in gone {
            total.killed.push((p.pid, p.exe_name));
            total.freed_bytes_estimate += p.working_set_bytes;
        }
        if !still.is_empty() {
            // A Mac app without a window can still hold unsaved work, so it is only ever asked.
            let force = per_os!(win: true, mac: false);
            let opts = ExecuteOptions { graceful_timeout: Duration::from_secs(2), terminate_after_timeout: force, ..ExecuteOptions::default() };
            merge(&mut total, processes::execute(&KillPlan { kill: still, keep: Vec::new() }, &opts));
        }
    }
    summarize(&total)
}

fn merge(into: &mut KillReport, r: KillReport) {
    into.killed.extend(r.killed);
    into.declined.extend(r.declined);
    into.failed.extend(r.failed);
    into.freed_bytes_estimate += r.freed_bytes_estimate;
}

/// Distinct app names (without `.exe`), in first-seen order.
fn app_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    names
        .filter(|n| seen.insert(n.to_lowercase()))
        .map(|n| wording::program_name(n).to_owned())
        .collect()
}

fn list_names(names: &[String]) -> String {
    match names.len() {
        0 => String::new(),
        1..=3 => names.join(", "),
        n => format!("{} +{} more", names[..3].join(", "), n - 3),
    }
}

pub fn summarize(r: &KillReport) -> (String, bool) {
    let closed = app_names(r.killed.iter().map(|(_, n)| n.as_str()));
    let declined = app_names(r.declined.iter().map(|(_, n)| n.as_str()));
    let failed = app_names(r.failed.iter().map(|(_, n, _)| n.as_str()));
    let mut parts = Vec::new();
    if !closed.is_empty() {
        parts.push(format!("Closed {} app{} · ~{} freed", closed.len(), plural(closed.len()), mb(r.freed_bytes_estimate)));
    }
    if !declined.is_empty() {
        parts.push(format!("{} still open (asking to save?)", list_names(&declined)));
    }
    if !failed.is_empty() {
        let why = r.failed.first().map(|(_, _, why)| why.as_str()).unwrap_or_default();
        parts.push(format!("couldn't close {} ({why})", list_names(&failed)));
    }
    if parts.is_empty() {
        return ("Nothing to close".into(), true);
    }
    (parts.join(" · "), r.failed.is_empty())
}

pub fn mb(bytes: u64) -> String {
    let m = bytes as f32 / (1024.0 * 1024.0);
    if m >= 1024.0 { format!("{:.1} GB", m / 1024.0) } else { format!("{m:.0} MB") }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A made-up plan for screenshots (`--demo`): nothing here is read from this machine.
pub fn demo_plan() -> KillPlan {
    use sauron_gaming::processes::KeepReason;
    let mut pid = 4000u32;
    let mut proc_ = |exe: &str, dir: &str, mb: u64, window: bool| {
        pid += 8;
        ProcessInfo {
            pid,
            parent_pid: 1,
            exe_name: exe.into(),
            exe_path: Some(std::path::Path::new(dir).join(exe)),
            session_id: 1,
            is_elevated: Some(false),
            has_visible_window: window,
            working_set_bytes: mb * 1024 * 1024,
            is_protected: false,
            started: None,
        }
    };
    #[cfg(windows)]
    let (kill, keep) = {
        let mut kill = vec![proc_("chrome.exe", r"C:\Program Files\Google\Chrome\Application", 1180, true)];
        for mb in [310, 240, 220, 180, 150, 95] {
            kill.push(proc_("chrome.exe", r"C:\Program Files\Google\Chrome\Application", mb, false));
        }
        kill.push(proc_("slack.exe", r"C:\Users\frodo\AppData\Local\slack\app-4.41", 420, true));
        kill.push(proc_("slack.exe", r"C:\Users\frodo\AppData\Local\slack\app-4.41", 260, false));
        kill.push(proc_("Teams.exe", r"C:\Program Files\WindowsApps\MSTeams", 610, true));
        kill.push(proc_("Code.exe", r"C:\Users\frodo\AppData\Local\Programs\Microsoft VS Code", 540, true));
        kill.push(proc_("Code.exe", r"C:\Users\frodo\AppData\Local\Programs\Microsoft VS Code", 390, false));
        kill.push(proc_("OneDrive.exe", r"C:\Users\frodo\AppData\Local\Microsoft\OneDrive", 88, false));
        kill.push(proc_("Dropbox.exe", r"C:\Program Files (x86)\Dropbox\Client", 140, false));
        kill.push(proc_("Adobe Desktop Service.exe", r"C:\Program Files (x86)\Common Files\Adobe\Adobe Desktop Common\ADS", 120, false));
        let keep = vec![
            (proc_("BaradDur.exe", r"C:\Games\Barad-dur", 5214, true), KeepReason::Foreground),
            (proc_("steam.exe", r"C:\Program Files (x86)\Steam", 540, true), KeepReason::Whitelisted),
            (proc_("steamwebhelper.exe", r"C:\Program Files (x86)\Steam\bin\cef\cef.win7x64", 480, false), KeepReason::ChildOfWhitelisted),
            (proc_("Discord.exe", r"C:\Users\frodo\AppData\Local\Discord\app-1.0.9", 612, true), KeepReason::Whitelisted),
            (proc_("Spotify.exe", r"C:\Users\frodo\AppData\Roaming\Spotify", 360, true), KeepReason::Whitelisted),
            (proc_("explorer.exe", r"C:\Windows", 210, true), KeepReason::ProtectedName),
            (proc_("sauron.exe", r"C:\Users\frodo\AppData\Local\Programs\Sauron", 96, true), KeepReason::CurrentProcess),
        ];
        (kill, keep)
    };
    #[cfg(target_os = "macos")]
    let (kill, keep) = {
        let mut kill = vec![proc_("Google Chrome", "/Applications/Google Chrome.app/Contents/MacOS", 1180, true)];
        for mb in [310, 240, 220, 180, 150, 95] {
            kill.push(proc_("Google Chrome", "/Applications/Google Chrome.app/Contents/Frameworks", mb, false));
        }
        kill.push(proc_("Slack", "/Applications/Slack.app/Contents/MacOS", 420, true));
        kill.push(proc_("Slack", "/Applications/Slack.app/Contents/Frameworks", 260, false));
        kill.push(proc_("Microsoft Teams", "/Applications/Microsoft Teams.app/Contents/MacOS", 610, true));
        kill.push(proc_("Visual Studio Code", "/Applications/Visual Studio Code.app/Contents/MacOS", 540, true));
        kill.push(proc_("Visual Studio Code", "/Applications/Visual Studio Code.app/Contents/Frameworks", 390, false));
        kill.push(proc_("OneDrive", "/Applications/OneDrive.app/Contents/MacOS", 88, false));
        kill.push(proc_("Dropbox", "/Applications/Dropbox.app/Contents/MacOS", 140, false));
        let keep = vec![
            (proc_("Barad-dur", "/Applications/Games/Barad-dur.app/Contents/MacOS", 5214, true), KeepReason::Foreground),
            (proc_("Steam", "/Applications/Steam.app/Contents/MacOS", 540, true), KeepReason::Whitelisted),
            (proc_("Discord", "/Applications/Discord.app/Contents/MacOS", 612, true), KeepReason::Whitelisted),
            (proc_("Spotify", "/Applications/Spotify.app/Contents/MacOS", 360, true), KeepReason::Whitelisted),
            (proc_("Finder", "/System/Library/CoreServices/Finder.app/Contents/MacOS", 210, true), KeepReason::ProtectedName),
            (proc_("Sauron", "/Applications/Sauron.app/Contents/MacOS", 96, true), KeepReason::CurrentProcess),
        ];
        (kill, keep)
    };
    KillPlan { kill, keep }
}

/// Undo every system change still in force: gamma tint, hardware brightness, mouse profile.
pub fn restore_all() {
    if display::current_tint().is_some()
        && let Err(e) = display::reset_tint()
    {
        log::warn!("gamma restore: {e}");
    }
    if let Ok(mut s) = SAVED_MOUSE.lock()
        && let Some(p) = s.take()
        && let Err(e) = p.apply(false)
    {
        log::warn!("mouse restore: {e}");
    }
    if let Ok(mut s) = SAVED_HW.lock()
        && let Some(list) = s.take()
    {
        for (m, b) in list {
            let _ = display::set_brightness(&m, b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warmth_maps_to_kelvin() {
        assert_eq!(warmth_to_kelvin(0), 6500);
        assert_eq!(warmth_to_kelvin(100), 2700);
        assert!((4000..=4700).contains(&warmth_to_kelvin(60)));
        let t = tint_for(70, 60);
        assert!((t.brightness - 0.7).abs() < 1e-5);
        assert_eq!(t.temperature_k, warmth_to_kelvin(60));
        // Below the safe floor gets clamped, never rejected.
        assert!(tint_for(0, 0).brightness >= f32::from(MIN_NIGHT_BRIGHTNESS) / 100.0 - 1e-5);
        assert!(tint_for(50, 0).effective_multipliers(ALLOW_DARK).iter().all(|m| (*m - 0.5).abs() < 1e-5));
    }

    #[test]
    fn summaries() {
        let mut r = KillReport::default();
        assert_eq!(summarize(&r).0, "Nothing to close");
        // Processes are counted as apps: a browser's helpers are one app.
        r.killed = vec![(1, "a.exe".into()), (2, "b.exe".into()), (3, "B.EXE".into())];
        r.freed_bytes_estimate = 300 * 1024 * 1024;
        assert_eq!(summarize(&r), ("Closed 2 apps · ~300 MB freed".into(), true));
        r.declined = vec![(4, "notepad.exe".into())];
        assert_eq!(summarize(&r), ("Closed 2 apps · ~300 MB freed · notepad still open (asking to save?)".into(), true));
        r.failed = vec![(5, "c.exe".into(), "access denied".into())];
        assert_eq!(summarize(&r), ("Closed 2 apps · ~300 MB freed · notepad still open (asking to save?) · couldn't close c (access denied)".into(), false));
        assert_eq!(list_names(&["a".into(), "b".into(), "c".into(), "d".into(), "e".into()]), "a, b, c +2 more");
    }

    #[test]
    fn whitelist_merges_config_and_step() {
        let cfg = GamingConfig { whitelist: vec!["steam.exe".into()], ..Default::default() };
        let o = kill_options(&cfg, &["obs64.exe".into()]);
        assert_eq!(o.whitelist, vec!["steam.exe", "obs64.exe"]);
        assert!(o.keep_foreground);
    }
}
