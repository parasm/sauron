//! "Launch at login" via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//! The registry is the source of truth; `config.launch_at_login` mirrors it.

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW,
    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("Sauron");

/// The registered command line, e.g. `"C:\…\sauron.exe" --hidden`.
pub fn registered_command() -> Option<String> {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, RUN, VALUE, RRF_RT_REG_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        RegGetValueW(HKEY_CURRENT_USER, RUN, VALUE, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
            .ok()
            .ok()?;
        let s = String::from_utf16_lossy(&buf);
        Some(s.trim_end_matches('\0').to_owned())
    }
}

pub fn is_enabled() -> bool {
    registered_command().is_some()
}

/// Path of the registered executable (first quoted token).
fn registered_exe(cmd: &str) -> Option<std::path::PathBuf> {
    let cmd = cmd.trim();
    let path = match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => cmd.split_whitespace().next()?,
    };
    Some(std::path::PathBuf::from(path))
}

/// If autostart points at an executable that no longer exists (moved/rebuilt elsewhere),
/// re-point it at the running one. Leaves a valid registration alone, so dev builds
/// don't hijack an installed copy.
pub fn repair() {
    if let Some(cmd) = registered_command()
        && registered_exe(&cmd).is_some_and(|p| !p.exists())
    {
        log::info!("autostart pointed at a missing exe; re-registering");
        if let Err(e) = set(true) {
            log::warn!("autostart repair failed: {e}");
        }
    }
}

pub fn set(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_CURRENT_USER, RUN, None, KEY_QUERY_VALUE | KEY_SET_VALUE, &mut key)
            .ok()
            .map_err(|e| e.to_string())?;
        let result = if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let command = crate::platform::wide(&format!("\"{}\" --hidden", exe.display()));
            let bytes = std::slice::from_raw_parts(command.as_ptr() as *const u8, command.len() * 2);
            RegSetValueExW(key, VALUE, None, REG_SZ, Some(bytes)).ok().map_err(|e| e.to_string())
        } else {
            // Missing value is fine.
            let _ = RegDeleteValueW(key, VALUE);
            Ok(())
        };
        let _ = RegCloseKey(key);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::registered_exe;

    #[test]
    fn parses_registered_commands() {
        assert_eq!(registered_exe("\"C:\\A B\\sauron.exe\" --hidden").unwrap().to_str(), Some("C:\\A B\\sauron.exe"));
        assert_eq!(registered_exe("C:\\x\\sauron.exe --hidden").unwrap().to_str(), Some("C:\\x\\sauron.exe"));
    }
}
