//! Per-user registration of the `sauron://` protocol (HKCU\Software\Classes\sauron).

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegGetValueW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

use crate::platform::wide;

const CLASSES_KEY: PCWSTR = w!("Software\\Classes\\sauron");
const COMMAND_KEY: PCWSTR = w!("Software\\Classes\\sauron\\shell\\open\\command");

fn read_command() -> Option<String> {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, COMMAND_KEY, PCWSTR::null(), RRF_RT_REG_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        RegGetValueW(HKEY_CURRENT_USER, COMMAND_KEY, PCWSTR::null(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
            .ok()
            .ok()?;
        Some(String::from_utf16_lossy(&buf).trim_end_matches('\0').to_owned())
    }
}

fn set_string(subkey: PCWSTR, name: PCWSTR, value: &str) -> Result<(), String> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(HKEY_CURRENT_USER, subkey, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None)
            .ok()
            .map_err(|e| e.to_string())?;
        let data = wide(value);
        let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
        let r = RegSetValueExW(key, name, None, REG_SZ, Some(bytes)).ok().map_err(|e| e.to_string());
        let _ = RegCloseKey(key);
        r
    }
}

/// Registers `sauron://` for the current user if it's missing or points at an
/// executable that no longer exists. Leaves a valid registration alone.
pub fn ensure_registered() {
    let current = read_command();
    let valid = current.as_deref().and_then(|c| c.strip_prefix('"')).and_then(|c| c.split('"').next()).is_some_and(|p| std::path::Path::new(p).exists());
    if valid {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    let result = set_string(CLASSES_KEY, PCWSTR::null(), "URL:Sauron Protocol")
        .and_then(|_| set_string(CLASSES_KEY, w!("URL Protocol"), ""))
        .and_then(|_| set_string(w!("Software\\Classes\\sauron\\DefaultIcon"), PCWSTR::null(), &format!("\"{exe}\",0")))
        .and_then(|_| set_string(COMMAND_KEY, PCWSTR::null(), &format!("\"{exe}\" --deeplink \"%1\"")));
    match result {
        Ok(()) => log::info!("registered sauron:// protocol"),
        Err(e) => log::warn!("could not register sauron://: {e}"),
    }
}
