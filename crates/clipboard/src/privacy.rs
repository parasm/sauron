//! Privacy rules: which clipboard contents must never be recorded. Pure functions.

/// Password managers whose copies are never recorded (in addition to the format-based rules).
pub const DEFAULT_EXCLUDED_APPS: &[&str] =
    &["1Password.exe", "KeePass.exe", "KeePassXC.exe", "Bitwarden.exe", "Dashlane.exe", "LastPass.exe", "Enpass.exe"];

/// Set by apps that do not want clipboard managers to see the data (any value).
pub(crate) const EXCLUDE_FORMAT: &str = "ExcludeClipboardContentFromMonitorProcessing";
/// Legacy "please ignore me" marker (any value).
pub(crate) const VIEWER_IGNORE_FORMAT: &str = "Clipboard Viewer Ignore";
/// Windows clipboard-history opt-out: a DWORD, 0 = do not record.
pub(crate) const CAN_INCLUDE_FORMAT: &str = "CanIncludeInClipboardHistory";
/// Windows cloud-clipboard opt-out: a DWORD, 0 = do not sync. We set it on excluded writes.
pub(crate) const CAN_UPLOAD_FORMAT: &str = "CanUploadToCloudClipboard";

/// A registered clipboard format seen on the clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FormatProbe {
    /// The registered format name.
    pub name: String,
    /// For DWORD-valued marker formats: the value, or `None` when it could not be read.
    pub dword: Option<u32>,
}

impl FormatProbe {
    #[cfg(test)]
    pub fn new(name: &str, dword: Option<u32>) -> Self {
        Self { name: name.to_string(), dword }
    }
}

/// True for format names whose DWORD value the monitor needs to read.
pub(crate) fn needs_dword(name: &str) -> bool {
    name.eq_ignore_ascii_case(CAN_INCLUDE_FORMAT)
}

/// Why this clipboard content must not be recorded, or `None` when it may be.
/// Registered format names are case-insensitive. An unreadable `CanIncludeInClipboardHistory`
/// counts as 0 (privacy first).
pub(crate) fn exclusion_reason(formats: &[FormatProbe]) -> Option<&'static str> {
    for f in formats {
        if f.name.eq_ignore_ascii_case(EXCLUDE_FORMAT) {
            return Some("ExcludeClipboardContentFromMonitorProcessing");
        }
        if f.name.eq_ignore_ascii_case(VIEWER_IGNORE_FORMAT) {
            return Some("Clipboard Viewer Ignore");
        }
        if f.name.eq_ignore_ascii_case(CAN_INCLUDE_FORMAT) && f.dword.unwrap_or(0) == 0 {
            return Some("CanIncludeInClipboardHistory = 0");
        }
    }
    None
}

/// True when `exe` (e.g. `"KeePassXC.exe"` or a full path) is in `excluded`.
/// Case-insensitive; a missing `.exe` on either side is tolerated.
pub(crate) fn is_app_excluded(exe: &str, excluded: &[String]) -> bool {
    fn norm(s: &str) -> String {
        let s = s.trim();
        let s = s.rsplit(['\\', '/']).next().unwrap_or(s).to_lowercase();
        s.strip_suffix(".exe").map(str::to_string).unwrap_or(s)
    }
    let exe = norm(exe);
    !exe.is_empty() && excluded.iter().any(|e| norm(e) == exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probes(list: &[(&str, Option<u32>)]) -> Vec<FormatProbe> {
        list.iter().map(|(n, d)| FormatProbe::new(n, *d)).collect()
    }

    #[test]
    fn ordinary_formats_are_allowed() {
        let f = probes(&[("HTML Format", None), ("Rich Text Format", None), ("PNG", None)]);
        assert_eq!(exclusion_reason(&f), None);
        assert_eq!(exclusion_reason(&[]), None);
    }

    #[test]
    fn marker_formats_exclude() {
        let f = probes(&[("HTML Format", None), ("ExcludeClipboardContentFromMonitorProcessing", None)]);
        assert!(exclusion_reason(&f).is_some());
        let f = probes(&[("clipboard viewer ignore", None)]);
        assert!(exclusion_reason(&f).is_some());
    }

    #[test]
    fn can_include_depends_on_value() {
        assert!(exclusion_reason(&probes(&[("CanIncludeInClipboardHistory", Some(0))])).is_some());
        assert!(exclusion_reason(&probes(&[("CanIncludeInClipboardHistory", None)])).is_some());
        assert_eq!(exclusion_reason(&probes(&[("CanIncludeInClipboardHistory", Some(1))])), None);
        // Cloud-upload opt-out alone does not hide the entry from local history.
        assert_eq!(exclusion_reason(&probes(&[("CanUploadToCloudClipboard", Some(0))])), None);
    }

    #[test]
    fn dword_formats() {
        assert!(needs_dword("canincludeinclipboardhistory"));
        assert!(!needs_dword("PNG"));
    }

    #[test]
    fn excluded_apps() {
        let list: Vec<String> = DEFAULT_EXCLUDED_APPS.iter().map(|s| s.to_string()).collect();
        assert!(is_app_excluded("KeePassXC.exe", &list));
        assert!(is_app_excluded("keepassxc.EXE", &list));
        assert!(is_app_excluded(r"C:\Program Files\KeePassXC\KeePassXC.exe", &list));
        assert!(is_app_excluded("1password", &list));
        assert!(!is_app_excluded("KeePass2.exe", &list));
        assert!(!is_app_excluded("notepad.exe", &list));
        assert!(!is_app_excluded("", &list));
        assert!(is_app_excluded("Code.exe", &["code".to_string()]));
    }
}
