//! Case-insensitive glob matching for whitelist entries.
//!
//! * `*` matches any run of characters **within one path component** (never `\`).
//! * `**` matches any number of components (including none); `**\` is "zero or more whole
//!   directories".
//! * `?` matches one character other than `\`.
//! * `/` and `\` are interchangeable; matching ignores case.

use std::path::Path;

/// True if the entry is meant for the full path (contains a separator or a drive colon)
/// rather than the bare executable name.
pub fn is_path_pattern(entry: &str) -> bool {
    entry.contains(['\\', '/', ':'])
}

fn normalize(s: &str) -> Vec<char> {
    s.chars().map(|c| if c == '/' { '\\' } else { c }).flat_map(char::to_lowercase).collect()
}

/// Matches `text` against the glob `pattern` (see the module docs for the syntax).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    matches(&normalize(pattern), &normalize(text))
}

fn matches(p: &[char], t: &[char]) -> bool {
    let Some(&first) = p.first() else {
        return t.is_empty();
    };
    match first {
        '*' if p.get(1) == Some(&'*') => {
            let mut rest = &p[2..];
            while rest.first() == Some(&'*') {
                rest = &rest[1..];
            }
            if rest.first() == Some(&'\\') {
                // `**\`: skip zero or more whole components.
                let rest = &rest[1..];
                (0..=t.len()).any(|i| (i == 0 || t[i - 1] == '\\') && matches(rest, &t[i..]))
            } else {
                (0..=t.len()).any(|i| matches(rest, &t[i..]))
            }
        }
        '*' => {
            let rest = &p[1..];
            let mut i = 0;
            loop {
                if matches(rest, &t[i..]) {
                    return true;
                }
                if i >= t.len() || t[i] == '\\' {
                    return false;
                }
                i += 1;
            }
        }
        '?' => !t.is_empty() && t[0] != '\\' && matches(&p[1..], &t[1..]),
        c => !t.is_empty() && t[0] == c && matches(&p[1..], &t[1..]),
    }
}

/// Does a whitelist `entry` match a process? Path patterns (anything with a separator or
/// drive colon) are matched against the full executable path; everything else against the
/// executable name, also without its extension so `steam` matches `steam.exe`.
pub fn whitelist_matches(entry: &str, exe_name: &str, exe_path: Option<&Path>) -> bool {
    let entry = entry.trim();
    if entry.is_empty() {
        return false;
    }
    if is_path_pattern(entry) {
        return exe_path.is_some_and(|p| glob_match(entry, &p.to_string_lossy()));
    }
    if glob_match(entry, exe_name) {
        return true;
    }
    let stem = exe_name.rsplit_once('.').map_or(exe_name, |(stem, _)| stem);
    glob_match(entry, stem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn literal_and_case() {
        assert!(glob_match("steam.exe", "steam.exe"));
        assert!(glob_match("STEAM.EXE", "steam.exe"));
        assert!(glob_match("steam.exe", "Steam.EXE"));
        assert!(!glob_match("steam.exe", "steam.ex"));
        assert!(!glob_match("steam.exe", "steam.exe2"));
        assert!(!glob_match("", "x"));
        assert!(glob_match("", ""));
    }

    #[test]
    fn single_star_stays_in_component() {
        assert!(glob_match("steam*", "steamwebhelper.exe"));
        assert!(glob_match("*.exe", "steam.exe"));
        assert!(glob_match(r"C:\Games\*.exe", r"C:\Games\doom.exe"));
        assert!(!glob_match(r"C:\Games\*.exe", r"C:\Games\id\doom.exe"));
        assert!(!glob_match(r"C:\*\doom.exe", r"C:\Games\id\doom.exe"));
        assert!(glob_match(r"C:\*\doom.exe", r"C:\Games\doom.exe"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("*", r"a\b"));
    }

    #[test]
    fn question_mark() {
        assert!(glob_match("doom?.exe", "doom2.exe"));
        assert!(!glob_match("doom?.exe", "doom.exe"));
        assert!(!glob_match(r"C:?Games", r"C:\Games"));
    }

    #[test]
    fn double_star_crosses_directories() {
        assert!(glob_match(r"C:\Games\**", r"C:\Games\doom.exe"));
        assert!(glob_match(r"C:\Games\**", r"C:\Games\id\doom\doom.exe"));
        assert!(glob_match(r"C:\Games\**", r"C:\Games\"));
        assert!(!glob_match(r"C:\Games\**", r"C:\Games2\doom.exe"));
        assert!(!glob_match(r"C:\Games\**", r"D:\Games\doom.exe"));
        assert!(glob_match(r"C:\Games\**\*.exe", r"C:\Games\doom.exe"));
        assert!(glob_match(r"C:\Games\**\*.exe", r"C:\Games\a\b\doom.exe"));
        assert!(!glob_match(r"C:\Games\**\*.exe", r"C:\Games\a\b\doom.dll"));
        assert!(glob_match(r"**\steam.exe", r"C:\Program Files (x86)\Steam\steam.exe"));
        assert!(glob_match(r"**\Steam\**", r"C:\Program Files (x86)\Steam\bin\x.exe"));
        assert!(glob_match("**", r"anything\at\all"));
    }

    #[test]
    fn slashes_are_interchangeable() {
        assert!(glob_match("C:/Games/**", r"C:\Games\doom.exe"));
        assert!(glob_match(r"C:\Games\**", "C:/Games/doom.exe"));
        assert!(glob_match("C:/Games/*.exe", r"C:\Games\doom.exe"));
    }

    #[test]
    fn path_pattern_detection() {
        assert!(is_path_pattern(r"C:\Games\**"));
        assert!(is_path_pattern("C:/Games"));
        assert!(is_path_pattern(r"**\steam.exe"));
        assert!(!is_path_pattern("steam.exe"));
        assert!(!is_path_pattern("steam*"));
    }

    #[test]
    fn whitelist_entries() {
        let path = PathBuf::from(r"C:\Program Files (x86)\Steam\steam.exe");
        assert!(whitelist_matches("steam.exe", "steam.exe", Some(&path)));
        assert!(whitelist_matches("STEAM", "steam.exe", Some(&path)));
        assert!(whitelist_matches("steam", "steam.exe", None));
        assert!(whitelist_matches("ste*", "steam.exe", None));
        assert!(!whitelist_matches("steamwebhelper", "steam.exe", None));
        assert!(whitelist_matches(r"C:\Program Files (x86)\Steam\**", "steam.exe", Some(&path)));
        assert!(!whitelist_matches(r"C:\Games\**", "steam.exe", Some(&path)));
        assert!(!whitelist_matches(r"C:\Games\**", "steam.exe", None), "path patterns need a path");
        assert!(!whitelist_matches("", "steam.exe", Some(&path)));
        assert!(!whitelist_matches("   ", "steam.exe", Some(&path)));
        assert!(whitelist_matches("  steam.exe  ", "steam.exe", None), "entries are trimmed");
        assert!(whitelist_matches("NVDisplay.Container", "NVDisplay.Container.exe", None));
    }
}
