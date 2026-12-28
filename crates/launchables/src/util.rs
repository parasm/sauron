//! Small helpers shared by the script and game modules.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// FNV-1a (64-bit). Unlike `DefaultHasher` it is stable across Rust releases,
/// so ids derived from it can be persisted (frecency, aliases, hotkeys).
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Percent-encodes like JavaScript's `encodeURIComponent` (UTF-8 bytes; the
/// unreserved set `A-Z a-z 0-9 - _ . ! ~ * ' ( )` is left alone).
pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Expands `%VAR%`, `${VAR}` and `$VAR` using `lookup`. Unknown variables are
/// left verbatim so the result stays recognisable in error messages.
pub(crate) fn expand_vars(raw: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find(['%', '$']) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let (consumed, replacement) = if let Some(body) = tail.strip_prefix('%') {
            match body.find('%') {
                Some(end) if end > 0 => {
                    let name = &body[..end];
                    (end + 2, lookup(name))
                }
                _ => (1, None),
            }
        } else if let Some(body) = tail.strip_prefix("${") {
            match body.find('}') {
                Some(end) if end > 0 => (end + 3, lookup(&body[..end])),
                _ => (1, None),
            }
        } else {
            let body = &tail[1..];
            let len = body
                .char_indices()
                .take_while(|&(i, c)| c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
                .count();
            if len == 0 { (1, None) } else { (len + 1, lookup(&body[..len])) }
        };
        match replacement {
            Some(value) => out.push_str(&value),
            None => out.push_str(&tail[..consumed]),
        }
        rest = &tail[consumed..];
    }
    out.push_str(rest);
    out
}

/// Expands `~`, environment variables and relative paths (against `base`)
/// into an absolute path.
pub(crate) fn expand_path(raw: &str, base: &Path) -> PathBuf {
    expand_path_with(raw, base, &|name| std::env::var(name).ok())
}

pub(crate) fn expand_path_with(raw: &str, base: &Path, lookup: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let raw = raw.trim();
    let home = || lookup("USERPROFILE").or_else(|| lookup("HOME"));
    let tilde = if raw == "~" {
        home()
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        home().map(|h| format!("{h}{}{rest}", std::path::MAIN_SEPARATOR))
    } else {
        None
    };
    let path = native_path(&expand_vars(tilde.as_deref().unwrap_or(raw), lookup));
    let joined = if path.is_absolute() { path } else { base.join(path) };
    // `absolute` normalises the path without touching the file system. On macOS it keeps `..`:
    // where that leads depends on symbolic links, and only the file system knows them.
    std::path::absolute(&joined).unwrap_or(joined)
}

/// A path written in a script or a launcher's data file, which may use `/` on Windows
/// too. On macOS it is taken as it is: a backslash is an ordinary character there.
pub(crate) fn native_path(raw: &str) -> PathBuf {
    if cfg!(windows) { PathBuf::from(raw.replace('/', "\\")) } else { PathBuf::from(raw) }
}

/// Joins `PATH`-like lists, dropping empty and duplicate entries while keeping the first
/// occurrence's order. `key` says what makes two entries the same folder.
pub(crate) fn merge_lists(lists: &[&str], separator: char, key: impl Fn(&str) -> String) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<&str> = Vec::new();
    for list in lists {
        for entry in list.split(separator).map(str::trim).filter(|e| !e.is_empty()) {
            if seen.insert(key(entry)) {
                out.push(entry);
            }
        }
    }
    out.join(&separator.to_string())
}

/// Locks a mutex, recovering the data if another thread panicked while holding it.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Decodes a text file that may start with a UTF-8 or UTF-16 byte-order mark
/// (Windows PowerShell 5.1 and ISE happily write UTF-16LE).
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    fn utf16(bytes: &[u8], le: bool) -> String {
        let (pairs, _odd_tail) = bytes.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|&c| if le { u16::from_le_bytes(c) } else { u16::from_be_bytes(c) }).collect();
        String::from_utf16_lossy(&units)
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        utf16(rest, true)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        utf16(rest, false)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// A folder for one test, removed when the test is over.
#[cfg(test)]
pub(crate) struct TempDir(PathBuf);

#[cfg(test)]
impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("sauron-launchables-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The temp folder can be a symbolic link (on macOS it is), but scripts print real paths.
        Self(if cfg!(windows) { dir } else { dir.canonicalize().unwrap() })
    }

    pub(crate) fn write(&self, rel: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        // A process that just exited can still hold the folder as its working
        // directory for a moment (the detached-child test); retry briefly.
        for _ in 0..60 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        eprintln!("could not remove {}", self.0.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        match name {
            "USERPROFILE" => Some(r"C:\Users\frodo".into()),
            "APPDATA" => Some(r"C:\Users\frodo\AppData\Roaming".into()),
            "ProgramFiles(x86)" => Some(r"C:\Program Files (x86)".into()),
            "PROJ" => Some("ring".into()),
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    fn mac_env(name: &str) -> Option<String> {
        match name {
            "HOME" => Some("/Users/frodo".into()),
            "PROJ" => Some("ring".into()),
            _ => None,
        }
    }

    #[test]
    fn fnv_is_stable() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn percent_encoding_matches_encode_uri_component() {
        assert_eq!(percent_encode("a b&c=d/e?"), "a%20b%26c%3Dd%2Fe%3F");
        assert_eq!(percent_encode("safe-_.!~*'()AZaz09"), "safe-_.!~*'()AZaz09");
        assert_eq!(percent_encode("é€"), "%C3%A9%E2%82%AC");
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn expands_variables() {
        assert_eq!(expand_vars("%APPDATA%\\x", &env), r"C:\Users\frodo\AppData\Roaming\x");
        assert_eq!(expand_vars("%ProgramFiles(x86)%\\Steam", &env), r"C:\Program Files (x86)\Steam");
        assert_eq!(expand_vars("$PROJ/${PROJ}-2", &env), "ring/ring-2");
        assert_eq!(expand_vars("%NOPE%/$NOPE/${NOPE}", &env), "%NOPE%/$NOPE/${NOPE}");
        assert_eq!(expand_vars("100% sure $ 5%", &env), "100% sure $ 5%");
        assert_eq!(expand_vars("$1 and $_x", &env), "$1 and $_x");
    }

    #[cfg(windows)]
    #[test]
    fn expands_paths() {
        let base = Path::new(r"C:\scripts");
        assert_eq!(expand_path_with("~", base, &env), PathBuf::from(r"C:\Users\frodo"));
        assert_eq!(expand_path_with("~/Desktop", base, &env), PathBuf::from(r"C:\Users\frodo\Desktop"));
        assert_eq!(expand_path_with("%APPDATA%/Sauron", base, &env), PathBuf::from(r"C:\Users\frodo\AppData\Roaming\Sauron"));
        assert_eq!(expand_path_with(".", base, &env), PathBuf::from(r"C:\scripts"));
        assert_eq!(expand_path_with("../other", base, &env), PathBuf::from(r"C:\other"));
        assert_eq!(expand_path_with("sub", base, &env), PathBuf::from(r"C:\scripts\sub"));
        assert_eq!(expand_path_with(r"D:\abs", base, &env), PathBuf::from(r"D:\abs"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn expands_paths() {
        let base = Path::new("/scripts");
        assert_eq!(expand_path_with("~", base, &mac_env), PathBuf::from("/Users/frodo"));
        assert_eq!(expand_path_with(" ~/Desktop ", base, &mac_env), PathBuf::from("/Users/frodo/Desktop"));
        assert_eq!(expand_path_with("$HOME/Library/${PROJ}", base, &mac_env), PathBuf::from("/Users/frodo/Library/ring"));
        assert_eq!(expand_path_with("%PROJ%/x", base, &mac_env), PathBuf::from("/scripts/ring/x"));
        assert_eq!(expand_path_with(".", base, &mac_env), PathBuf::from("/scripts"));
        assert_eq!(expand_path_with("./sub/", base, &mac_env), PathBuf::from("/scripts/sub"));
        // Left to the file system: /scripts may be a symbolic link.
        assert_eq!(expand_path_with("../other", base, &mac_env).to_str(), Some("/scripts/../other"));
        assert_eq!(expand_path_with("/abs/a b", base, &mac_env), PathBuf::from("/abs/a b"));
        assert_eq!(expand_path_with(r"odd\name", base, &mac_env).to_str(), Some(r"/scripts/odd\name"));
        assert_eq!(expand_path_with("~root/x", base, &mac_env), PathBuf::from("/scripts/~root/x"), "only our own home");
    }

    #[test]
    fn merges_lists() {
        let same = |e: &str| e.trim_end_matches('/').to_owned();
        assert_eq!(merge_lists(&["/a:/b/", "/b::/A", " /a/ :/c"], ':', same), "/a:/b/:/A:/c");
        assert_eq!(merge_lists(&["", ""], ':', same), "");
        assert_eq!(merge_lists(&["x;Y", "y;z"], ';', str::to_lowercase), "x;Y;z");
    }

    #[test]
    fn decodes_boms() {
        assert_eq!(decode_text(b"\xEF\xBB\xBFhi"), "hi");
        assert_eq!(decode_text(b"\xFF\xFEh\0i\0"), "hi");
        assert_eq!(decode_text(b"\xFE\xFF\0h\0i"), "hi");
        assert_eq!(decode_text(b"plain"), "plain");
    }
}
