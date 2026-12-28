//! What "close background apps" may touch on Windows: everything that isn't protected here.

use std::path::{Path, PathBuf};

use crate::processes::ProcessInfo;
use crate::processes::glob::whitelist_matches;
use crate::processes::plan::{KeepReason, PlanContext};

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

fn path_starts_with_ci(path: &Path, dir: &Path) -> bool {
    let norm = |p: &Path| PathBuf::from(p.to_string_lossy().replace('/', "\\").to_lowercase());
    norm(path).starts_with(norm(dir))
}

/// The safety rule that protects `info`, if any. These rules are evaluated before any
/// option and cannot be overridden; [`super::super::list`] uses the same function to fill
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

/// The app that a process is only a part of. Windows doesn't group processes, so there is none and
/// each is decided for itself.
pub(in crate::processes) fn app_of(_pid: u32, _ctx: &PlanContext) -> Option<u32> {
    None
}

/// Does a whitelist entry match a process?
pub(in crate::processes) fn whitelists(entry: &str, info: &ProcessInfo, _ctx: &PlanContext) -> bool {
    whitelist_matches(entry, &info.exe_name, info.exe_path.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::plan::testing::{ctx, keep_reason, kill_pids, proc};
    use crate::processes::plan::{KillOptions, plan_kill_with};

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
}
