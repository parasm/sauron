//! Thin Win32 helpers: registry reads, console-output decoding and a fresh `PATH`.

use std::ffi::OsString;

use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows::Win32::Globalization::{CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::core::{PCWSTR, PWSTR};

/// Converts a Rust string to a NUL-terminated UTF-16 buffer.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads a `REG_SZ` / `REG_EXPAND_SZ` value (the latter is expanded).
pub(crate) fn reg_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let subkey_w = wide(subkey);
    let value_w = wide(value);
    unsafe {
        let mut size = 0u32;
        let status = RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(value_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        );
        if status != ERROR_SUCCESS {
            return None;
        }
        // The value can grow between the two calls; retry a few times.
        for _ in 0..4 {
            let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
            let mut bytes = (buf.len() * 2) as u32;
            let status = RegGetValueW(
                root,
                PCWSTR(subkey_w.as_ptr()),
                PCWSTR(value_w.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            );
            if status == ERROR_SUCCESS {
                buf.truncate((bytes as usize) / 2);
                // For REG_EXPAND_SZ the reported size can exceed the expanded string,
                // leaving stale UTF-16 after the terminator: cut at the first NUL.
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                return Some(String::from_utf16_lossy(&buf[..end]));
            }
            if status != ERROR_MORE_DATA {
                return None;
            }
            size = bytes;
        }
        None
    }
}

/// Names of the direct subkeys of `root\subkey` (empty when the key is missing).
pub(crate) fn reg_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let subkey_w = wide(subkey);
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        for index in 0.. {
            // Registry key names are limited to 255 characters.
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let status = RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None);
            if status != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// Whether `root\subkey` exists and is readable.
pub(crate) fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    let subkey_w = wide(subkey);
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), None, KEY_READ, &mut key) == ERROR_SUCCESS {
            let _ = RegCloseKey(key);
            true
        } else {
            false
        }
    }
}

/// Decodes captured console output. Valid UTF-8 (or UTF-8 cut mid-character by the
/// capture cap) is decoded as UTF-8; anything else is assumed to be in the OEM code
/// page, which is what `cmd.exe` and Windows PowerShell write to pipes by default.
pub(crate) fn decode_output(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(e) if e.error_len().is_none() => String::from_utf8_lossy(bytes).into_owned(),
        Err(_) => oem_to_string(bytes).unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
    }
}

fn oem_to_string(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > i32::MAX as usize {
        return None;
    }
    unsafe {
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let len = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let written = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut buf));
        if written <= 0 {
            return None;
        }
        buf.truncate(written as usize);
        Some(String::from_utf16_lossy(&buf))
    }
}

/// `PATH` as a freshly started process would see it: the machine and user `Path`
/// values from the registry, followed by any extra entries from our own environment.
/// A long-running launcher otherwise never sees tools installed after it started.
pub(crate) fn fresh_path() -> OsString {
    let machine = reg_string(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        "Path",
    );
    let user = reg_string(HKEY_CURRENT_USER, "Environment", "Path");
    let current = std::env::var("PATH").unwrap_or_default();
    merge_path_lists(&[machine.as_deref().unwrap_or(""), user.as_deref().unwrap_or(""), &current]).into()
}

/// Joins `;`-separated lists, dropping empty and duplicate entries (case-insensitive,
/// ignoring trailing backslashes) while keeping the first occurrence's order.
pub(crate) fn merge_path_lists(lists: &[&str]) -> String {
    crate::util::merge_lists(lists, ';', |entry| entry.trim_end_matches('\\').to_lowercase())
}

/// macOS has to ask the user's shell for its `PATH`, which takes a moment. The registry
/// answers at once, so there is nothing to wait for here.
pub(crate) fn settle_path() {}

/// Nothing to add: Windows programs don't depend on a locale variable for their output.
pub(crate) fn prepare_environment(_command: &mut std::process::Command) {}

/// A directory entry's metadata, or `None` when it is hidden or can't be read.
pub(crate) fn visible_metadata(entry: &std::fs::DirEntry) -> Option<std::fs::Metadata> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    entry.metadata().ok().filter(|meta| meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_path_lists() {
        let merged = merge_path_lists(&[r"C:\Windows;C:\Tools\", r"c:\tools;;D:\x", r"C:\Windows\;E:\y"]);
        assert_eq!(merged, r"C:\Windows;C:\Tools\;D:\x;E:\y");
    }

    #[test]
    fn decodes_utf8_and_oem_output() {
        assert_eq!(decode_output("héllo".as_bytes()), "héllo");
        // UTF-8 cut in the middle of a character stays UTF-8 (lossy tail).
        let mut cut = "ab€".as_bytes().to_vec();
        cut.pop();
        assert_eq!(decode_output(&cut), "ab\u{FFFD}");
        // 0x82 is not valid UTF-8; every common OEM code page maps it to a letter.
        let oem = decode_output(b"caf\x82");
        assert!(oem.starts_with("caf") && !oem.contains('\u{FFFD}'), "{oem:?}");
    }

    #[test]
    fn reads_registry_values() {
        // Present on every Windows install; read-only.
        let root = reg_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "SystemRoot");
        assert!(root.is_some_and(|r| r.to_lowercase().contains("windows")));
        assert!(reg_string(HKEY_CURRENT_USER, r"Software\Sauron\DoesNotExist", "Nope").is_none());
        assert!(reg_key_exists(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft"));
        assert!(!reg_subkeys(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft").is_empty());
        assert!(reg_subkeys(HKEY_CURRENT_USER, r"Software\Sauron\DoesNotExist").is_empty());
    }

    #[test]
    fn fresh_path_contains_system32_and_no_nul() {
        let path = fresh_path().to_string_lossy().to_lowercase();
        assert!(path.contains("system32"), "{path}");
        assert!(!path.contains('\0'), "{path:?}");
        for (root, key) in [
            (HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"),
            (HKEY_CURRENT_USER, "Environment"),
        ] {
            if let Some(v) = reg_string(root, key, "Path") {
                assert!(!v.contains('\0'), "{key}: {v:?}");
            }
        }
    }
}
