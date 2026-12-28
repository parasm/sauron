//! File URLs to paths.

use std::path::PathBuf;

use objc2_foundation::NSURL;

/// The path of a file URL.
///
/// Not through `fileSystemRepresentation`, which spells accented letters in decomposed form. The
/// file system doesn't mind, but such a path is unequal to the same path from the kernel or a
/// directory listing.
pub(crate) fn file_path(url: &NSURL) -> Option<PathBuf> {
    if !url.isFileURL() {
        return None;
    }
    url.path().map(|p| PathBuf::from(p.to_string())).filter(|p| p.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSString;

    #[test]
    fn paths_keep_their_spelling() {
        let path = |s: &str| file_path(&NSURL::URLWithString(&NSString::from_str(s)).unwrap());
        assert_eq!(path("file:///a%20b/%C3%BC.txt"), Some("/a b/ü.txt".into()), "composed");
        assert_eq!(path("file:///a/u%CC%88.txt"), Some("/a/u\u{308}.txt".into()), "decomposed");
        assert_eq!(path("https://example.com/a"), None);
    }
}
