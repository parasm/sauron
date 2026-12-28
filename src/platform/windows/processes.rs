//! Lightweight process enumeration for automation triggers ("when X starts").

use std::collections::HashSet;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};

/// What is running at one moment.
pub struct Running(HashSet<String>);

impl Running {
    pub fn now() -> Self {
        Self(running_exes())
    }

    /// Whether the program the user means (`Steam`, `steam.exe`, a path) is running.
    pub fn has(&self, wanted: &str) -> bool {
        self.0.contains(&normalize_exe(wanted))
    }
}

/// Lower-cased executable names of every running process (e.g. `steam.exe`).
fn running_exes() -> HashSet<String> {
    let mut out = HashSet::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                out.insert(String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase());
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Processes Sauron never terminates from the Performance view.
const PROTECTED: &[&str] = &[
    "system", "registry", "memory compression", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe",
    "lsass.exe", "svchost.exe", "dwm.exe", "explorer.exe", "fontdrvhost.exe", "sihost.exe", "taskhostw.exe", "ctfmon.exe",
    "conhost.exe", "runtimebroker.exe", "searchhost.exe", "searchindexer.exe", "shellexperiencehost.exe",
    "startmenuexperiencehost.exe", "textinputhost.exe", "audiodg.exe", "spoolsv.exe", "wmiprvse.exe", "dllhost.exe",
    "msmpeng.exe", "securityhealthservice.exe", "nvdisplay.container.exe", "sauron.exe",
];

pub fn is_protected(exe: &str) -> bool {
    PROTECTED.contains(&exe.to_lowercase().as_str())
}

/// Terminates every process with this executable name (except protected ones), and says what came
/// of it.
pub fn end(name: &str) -> String {
    match terminate_by_name(name) {
        (0, 0) => format!("{name} is already gone"),
        (n, 0) => format!("Ended {n} process{}", if n == 1 { "" } else { "es" }),
        (n, f) => format!("Ended {n}, couldn't end {f} (elevated?)"),
    }
}

/// Returns (terminated, failed).
fn terminate_by_name(exe: &str) -> (usize, usize) {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    let target = normalize_exe(exe);
    if target.is_empty() || is_protected(&target) {
        return (0, 0);
    }
    let (mut ok, mut failed) = (0, 0);
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return (0, 1) };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut pids = Vec::new();
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                if String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase() == target && entry.th32ProcessID != std::process::id() {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        for pid in pids {
            match OpenProcess(PROCESS_TERMINATE, false, pid) {
                Ok(h) => {
                    if TerminateProcess(h, 1).is_ok() { ok += 1 } else { failed += 1 }
                    let _ = CloseHandle(h);
                }
                Err(_) => failed += 1,
            }
        }
    }
    (ok, failed)
}

/// Normalises a user-typed app name for comparison: `Steam`, `steam.exe`, `C:\x\Steam.exe` → `steam.exe`.
pub fn normalize_exe(name: &str) -> String {
    let base = name.trim().rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    if base.is_empty() {
        return base;
    }
    if base.ends_with(".exe") { base } else { format!("{base}.exe") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_names() {
        assert_eq!(normalize_exe("Steam"), "steam.exe");
        assert_eq!(normalize_exe("C:\\Games\\Game.EXE"), "game.exe");
        assert_eq!(normalize_exe(" code.exe "), "code.exe");
    }

    #[test]
    fn sees_itself() {
        // The test binary is always running.
        let exes = running_exes();
        assert!(!exes.is_empty());
        let me = std::env::current_exe().unwrap();
        assert!(exes.contains(&normalize_exe(&me.to_string_lossy())));
    }
}
