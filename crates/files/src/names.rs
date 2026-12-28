//! When two file names are the same name, and how names are shown.
//!
//! Windows and macOS both ignore case but keep it. macOS also ignores how accents are encoded: `é`
//! may be one character (composed, "NFC", what keyboards and most programs produce) or `e` followed
//! by a combining accent (decomposed, "NFD", what HFS+ disks, some archives and older programs
//! produce), and APFS opens the same file for both. NTFS treats them as two names. So on macOS keys
//! are composed before they are compared, and names are composed for matching and display; paths
//! always keep the exact bytes found on disk.

use std::borrow::Cow;
use std::path::Path;

#[cfg(target_os = "macos")]
use unicode_normalization::UnicodeNormalization;

/// The characters of `name` with everything removed that the file system ignores.
fn folded(name: &str) -> impl Iterator<Item = char> + '_ {
    #[cfg(target_os = "macos")]
    {
        // Composed again after lowercasing: some letters are only composed in lower case (ǰ).
        name.nfc().flat_map(char::to_lowercase).nfc()
    }
    #[cfg(not(target_os = "macos"))]
    {
        name.chars().flat_map(char::to_lowercase)
    }
}

/// Feeds the bytes that identify `name` within its folder to `feed`, without allocating.
pub(crate) fn feed_key(name: &str, mut feed: impl FnMut(u8)) {
    if name.is_ascii() {
        name.bytes().for_each(|b| feed(b.to_ascii_lowercase()));
    } else {
        let mut buf = [0u8; 4];
        for c in folded(name) {
            c.encode_utf8(&mut buf).bytes().for_each(&mut feed);
        }
    }
}

/// The key of a name: equal for names the file system considers equal.
pub(crate) fn name_key(name: &str) -> String {
    if name.is_ascii() { name.to_ascii_lowercase() } else { folded(name).collect() }
}

/// The key of a whole path, see [`name_key`].
pub(crate) fn path_key(p: &Path) -> String {
    name_key(&p.to_string_lossy())
}

/// Whether the file system considers two names equal.
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() { a.eq_ignore_ascii_case(b) } else { folded(a).eq(folded(b)) }
}

/// The form of a name to show and to match against: composed on macOS, unchanged elsewhere.
pub(crate) fn compose(name: &str) -> Cow<'_, str> {
    #[cfg(target_os = "macos")]
    if !is_composed(name) {
        return Cow::Owned(name.nfc().collect());
    }
    Cow::Borrowed(name)
}

/// Whether [`compose`] leaves the name as it is.
pub(crate) fn is_composed(name: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        name.is_ascii() || unicode_normalization::is_nfc(name)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPOSED: &str = "Caf\u{e9} \u{dc}bersicht.txt";
    const DECOMPOSED: &str = "Cafe\u{301} U\u{308}bersicht.txt";

    #[test]
    fn case_is_ignored() {
        assert!(same_name("Report.PDF", "report.pdf"));
        assert!(same_name("ÜBERSICHT", "übersicht"));
        assert!(!same_name("report.pdf", "report.pd"));
        assert!(!same_name("u\u{308}", "u"), "accents matter");
        assert_eq!(name_key("Report.PDF"), "report.pdf");
        assert_eq!(name_key("ÜBER"), "über");
        let mut bytes = Vec::new();
        feed_key("ÜBER.Txt", |b| bytes.push(b));
        assert_eq!(bytes, "über.txt".as_bytes());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn accents_are_equal_in_both_encodings() {
        assert_ne!(COMPOSED, DECOMPOSED);
        assert!(same_name(COMPOSED, DECOMPOSED));
        assert!(same_name(&COMPOSED.to_uppercase(), DECOMPOSED));
        assert_eq!(name_key(COMPOSED), name_key(DECOMPOSED));
        assert_eq!(path_key(Path::new("/A/Cafe\u{301}")), path_key(Path::new("/a/caf\u{e9}")));
        assert_eq!(compose(DECOMPOSED), COMPOSED);
        assert!(matches!(compose(COMPOSED), Cow::Borrowed(_)));
        assert!(is_composed(COMPOSED) && !is_composed(DECOMPOSED));
        // Korean syllables, and a letter that is only composed in lower case.
        assert_eq!(compose("\u{1112}\u{1161}\u{11ab}"), "\u{d55c}");
        assert!(same_name("J\u{30c}", "\u{1f0}"));
    }

    #[test]
    #[cfg(windows)]
    fn accents_in_different_encodings_are_different_files() {
        assert!(!same_name(COMPOSED, DECOMPOSED));
        assert_eq!(compose(DECOMPOSED), DECOMPOSED);
        assert!(is_composed(DECOMPOSED));
    }
}
