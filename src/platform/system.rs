//! Power, session and appearance commands.

use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, LUID, WPARAM};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD, RRF_RT_REG_DWORD, RegCloseKey, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Shutdown::{
    EWX_LOGOFF, EWX_POWEROFF, EWX_REBOOT, EWX_SHUTDOWN, ExitWindowsEx, LockWorkStation, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_OTHER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW};
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::{PCWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemCmd {
    Lock,
    Sleep,
    Hibernate,
    SignOut,
    Restart,
    ShutDown,
    EmptyRecycleBin,
    ToggleDarkMode,
}

/// Runs a system command on a worker thread after a short delay, so the Eye
/// has closed before the screen locks or the machine sleeps.
pub fn run(cmd: SystemCmd) {
    let _ = std::thread::Builder::new().name("sauron-system".into()).spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(220));
        if let Err(e) = run_blocking(cmd) {
            log::warn!("{cmd:?} failed: {e}");
        }
    });
}

fn run_blocking(cmd: SystemCmd) -> Result<(), String> {
    let reason = SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
    unsafe {
        match cmd {
            SystemCmd::Lock => LockWorkStation().map_err(|e| e.to_string()),
            SystemCmd::Sleep | SystemCmd::Hibernate => {
                enable_shutdown_privilege();
                if SetSuspendState(cmd == SystemCmd::Hibernate, false, false) {
                    Ok(())
                } else {
                    Err("SetSuspendState failed (is hibernation enabled?)".into())
                }
            }
            SystemCmd::SignOut => ExitWindowsEx(EWX_LOGOFF, reason).map_err(|e| e.to_string()),
            SystemCmd::Restart => {
                enable_shutdown_privilege();
                ExitWindowsEx(EWX_REBOOT, reason).map_err(|e| e.to_string())
            }
            SystemCmd::ShutDown => {
                enable_shutdown_privilege();
                ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF, reason).map_err(|e| e.to_string())
            }
            SystemCmd::EmptyRecycleBin => {
                // Fails harmlessly when the bin is already empty.
                SHEmptyRecycleBinW(None, PCWSTR::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND)
                    .map_err(|e| e.to_string())
            }
            SystemCmd::ToggleDarkMode => toggle_dark_mode(),
        }
    }
}

unsafe fn enable_shutdown_privilege() {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut luid).is_ok() {
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            let _ = AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None);
        }
        let _ = CloseHandle(token);
    }
}

const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

/// Current Windows app theme: `true` when apps use dark mode.
pub fn is_dark_mode() -> bool {
    unsafe {
        let mut value: u32 = 1;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            PERSONALIZE,
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        );
        status.is_ok() && value == 0
    }
}

fn toggle_dark_mode() -> Result<(), String> {
    let light: u32 = if is_dark_mode() { 1 } else { 0 };
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_CURRENT_USER, PERSONALIZE, None, KEY_QUERY_VALUE | KEY_SET_VALUE, &mut key)
            .ok()
            .map_err(|e| e.to_string())?;
        let bytes = light.to_le_bytes();
        let a = RegSetValueExW(key, w!("AppsUseLightTheme"), None, REG_DWORD, Some(&bytes));
        let b = RegSetValueExW(key, w!("SystemUsesLightTheme"), None, REG_DWORD, Some(&bytes));
        let _ = RegCloseKey(key);
        a.ok().map_err(|e| e.to_string())?;
        b.ok().map_err(|e| e.to_string())?;
        let theme = w!("ImmersiveColorSet");
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(theme.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            200,
            None,
        );
    }
    Ok(())
}
