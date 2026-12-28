//! Launching things through the Windows shell. Each launch runs on a short-lived
//! COM thread so a slow handler (or a UAC prompt) never freezes the Eye.

use std::time::Duration;

use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::platform::{ComGuard, wide};

/// ShellExecute on a worker thread, optionally after a delay.
pub fn execute(verb: &'static str, file: String, params: Option<String>, delay: Duration) {
    let _ = std::thread::Builder::new().name("sauron-launch".into()).spawn(move || {
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        if let Err(e) = execute_blocking(verb, &file, params.as_deref()) {
            log::warn!("{verb} {file:?} failed: {e}");
            // Files without an association (e.g. .toml) fall back to Notepad.
            if verb == "open" && params.is_none() && std::path::Path::new(&file).is_file() {
                let _ = execute_blocking("open", "notepad.exe", Some(&format!("\"{file}\"")));
            }
        }
    });
}

fn execute_blocking(verb: &str, file: &str, params: Option<&str>) -> Result<(), String> {
    let _com = ComGuard::init();
    let verb_w = wide(verb);
    let file_w = wide(file);
    let params_w = params.map(wide);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // Without an editor there is a fallback, so no error box.
        fMask: if verb == "edit" { SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI } else { SEE_MASK_NOASYNC },
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: params_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| e.message().to_string())
}

pub fn open(target: &str) {
    execute("open", target.to_owned(), None, Duration::ZERO);
}

/// Opens a script to change it. "open" would run most kinds.
pub fn edit(path: &str) {
    let is_powershell = std::path::Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("ps1"));
    if is_powershell {
        return open(path); // Windows opens these in an editor
    }
    let path = path.to_owned();
    let _ = std::thread::Builder::new().name("sauron-launch".into()).spawn(move || {
        if let Err(e) = execute_blocking("edit", &path, None) {
            log::debug!("no editor for {path:?}: {e}");
            let _ = execute_blocking("open", "notepad.exe", Some(&format!("\"{path}\"")));
        }
    });
}

pub fn run_as_admin(target: &str) {
    execute("runas", target.to_owned(), None, Duration::ZERO);
}

pub fn launch_app(app_id: &str) {
    execute("open", format!("shell:AppsFolder\\{app_id}"), None, Duration::ZERO);
}

pub fn reveal(path: &str) {
    execute("open", "explorer.exe".into(), Some(format!("/select,\"{path}\"")), Duration::ZERO);
}

/// Opens Windows Terminal (or cmd) in `dir`.
pub fn open_terminal(dir: &std::path::Path) {
    let wt = std::env::var_os("LOCALAPPDATA").map(|l| std::path::PathBuf::from(l).join("Microsoft\\WindowsApps\\wt.exe"));
    let dir_s = dir.to_string_lossy().to_string();
    match wt.filter(|p| p.exists()) {
        Some(_) => execute("open", "wt.exe".into(), Some(format!("-d \"{dir_s}\"")), Duration::ZERO),
        None => execute("open", "cmd.exe".into(), Some(format!("/K cd /d \"{dir_s}\"")), Duration::ZERO),
    }
}
