//! `sauron://` deeplinks: per-user protocol registration (HKCU\Software\Classes\sauron)
//! and hand-off from a freshly launched process to the running instance.
//!
//! Supported links:
//!   sauron://open                     summon the Eye
//!   sauron://search?q=<text>          summon with <text> typed
//!   sauron://settings[/<tab>]         open Settings (appearance|shortcuts|quicklinks|widgets|general)
//!   sauron://run/<item id>            run a root item's primary action (e.g. app:…, sys:lock, ql:g)

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegGetValueW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

use super::{paths, wide};

#[derive(Debug, PartialEq, Eq)]
pub enum Deeplink {
    Open,
    Search(String),
    Settings(Option<String>),
    Run(String),
}

/// Parses a `sauron://` URL. Unknown links return `None`.
pub fn parse(url: &str) -> Option<Deeplink> {
    let rest = url.trim().strip_prefix("sauron://").or_else(|| url.trim().strip_prefix("sauron:"))?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut parts = path.trim_matches('/').splitn(2, '/');
    let host = parts.next().unwrap_or("").to_lowercase();
    let tail = parts.next().map(decode).filter(|s| !s.is_empty());
    let param = |name: &str| {
        query.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k == name).then(|| decode(v))
        })
    };
    match host.as_str() {
        "" | "open" => Some(Deeplink::Open),
        "search" => Some(Deeplink::Search(param("q").or(tail).unwrap_or_default())),
        "settings" => Some(Deeplink::Settings(tail)),
        "run" => tail.map(Deeplink::Run),
        _ => None,
    }
}

/// Percent-decoding (also `+` → space, as browsers encode query strings).
pub fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn link_for_item(id: &str) -> String {
    format!("sauron://run/{}", crate::providers::web::encode(id))
}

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

fn pending_file() -> std::path::PathBuf {
    paths::data_dir().join("pending-deeplink.txt")
}

/// Second instance: leave the link for the running Sauron to pick up.
pub fn hand_off(url: &str) {
    let _ = std::fs::write(pending_file(), url);
}

/// Running instance: take a handed-off link, if any.
pub fn take_pending() -> Option<String> {
    let path = pending_file();
    let url = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(path);
    Some(url.trim().to_owned()).filter(|u| !u.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_links() {
        assert_eq!(parse("sauron://open"), Some(Deeplink::Open));
        assert_eq!(parse("sauron://"), Some(Deeplink::Open));
        assert_eq!(parse("sauron://search?q=lord%20of+the%20rings"), Some(Deeplink::Search("lord of the rings".into())));
        assert_eq!(parse("sauron://settings/shortcuts"), Some(Deeplink::Settings(Some("shortcuts".into()))));
        assert_eq!(parse("sauron://settings"), Some(Deeplink::Settings(None)));
        assert_eq!(parse("sauron://run/sys%3Alock"), Some(Deeplink::Run("sys:lock".into())));
        assert_eq!(parse("sauron://nope"), None);
        assert_eq!(parse("https://example.com"), None);
    }

    #[test]
    fn item_links_round_trip() {
        let id = "app:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(parse(&link_for_item(id)), Some(Deeplink::Run(id.into())));
    }
}
