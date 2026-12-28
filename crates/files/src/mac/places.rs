//! The folders in a home folder that need special treatment.
//!
//! macOS shows a permission dialog when an app first *opens* certain folders (reading their
//! attributes is always allowed). Sauron never causes one on its own, so it has to know them. There
//! is no public way to ask macOS for the list, or whether the user has already agreed.

use std::path::{Path, PathBuf};

use crate::names::{path_key, same_name};
use crate::store::rel_components;

/// iCloud Drive proper, inside `~/Library/Mobile Documents`. The other folders there belong to apps
/// (Pages, Obsidian, …) and hold the documents the Finder shows under the app's name.
const ICLOUD_DRIVE: &str = "com~apple~CloudDocs";

/// Never entered below a root such as `/`: other disks (network shares and backups among them) are
/// indexed when they are roots themselves, and `/System/Volumes/Data` is the same disk again.
const OTHER_DISKS: &[&str] = &["/Volumes", "/System/Volumes", "/Network", "/net", "/dev"];

/// `~/Library`: apps' settings, databases and caches.
pub(crate) fn library(home: &Path) -> PathBuf {
    home.join("Library")
}

/// The parts of `~/Library` that hold the user's documents: iCloud Drive, and Dropbox, Google Drive,
/// OneDrive and the like.
pub(crate) fn cloud_folders(home: &Path) -> [PathBuf; 2] {
    [library(home).join("Mobile Documents"), library(home).join("CloudStorage")]
}

/// Folders outside of `~/Library` that macOS asks about, as far as known. The media libraries are a
/// precaution: which of the files around them macOS guards isn't documented. The Photos library is a
/// package, and those are never opened anyway.
pub(crate) fn guarded_folders(home: &Path) -> Vec<PathBuf> {
    ["Desktop", "Documents", "Downloads", "Music/Music", "Music/iTunes", "Movies/TV"].map(|f| home.join(f)).to_vec()
}

/// Recognises the folders macOS may ask about: the ones above, and each cloud service.
pub(crate) struct Guarded {
    folders: Vec<PathBuf>,
    cloud_storage: PathBuf,
}

impl Guarded {
    pub(crate) fn new(home: &Path) -> Self {
        let [mobile_documents, cloud_storage] = cloud_folders(home);
        let icloud_drive = mobile_documents.join(ICLOUD_DRIVE);
        let mut folders = guarded_folders(home);
        folders.extend([mobile_documents, cloud_storage.clone(), icloud_drive]);
        Self { folders, cloud_storage }
    }

    pub(crate) fn contains(&self, folder: &Path) -> bool {
        self.folders.iter().any(|f| same_path(f, folder))
            || folder.parent().is_some_and(|parent| same_path(parent, &self.cloud_storage))
    }
}

/// The folders inside `folder` that macOS asks about one by one: it guards each cloud service
/// separately, not the folder they are all in.
pub(crate) fn gates_inside(folder: &Path) -> Vec<PathBuf> {
    let is_cloud = |name: &str| {
        folder.file_name().is_some_and(|n| same_name(&n.to_string_lossy(), name))
            && folder.parent().and_then(Path::file_name).is_some_and(|n| same_name(&n.to_string_lossy(), "Library"))
    };
    if is_cloud("Mobile Documents") {
        return Some(folder.join(ICLOUD_DRIVE)).filter(|drive| drive.is_dir()).into_iter().collect();
    }
    if is_cloud("CloudStorage") {
        let services = std::fs::read_dir(folder).into_iter().flatten().flatten();
        return services.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    }
    Vec::new()
}

/// Whether a folder is on another disk or in a place no walk should wander into.
pub(crate) fn is_other_disk(path: &Path) -> bool {
    OTHER_DISKS.iter().any(|d| Path::new(d) == path)
}

/// Whether two paths name the same file.
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    // The last names differ nearly always, and comparing them doesn't allocate.
    let same_last_name = match (a.file_name(), b.file_name()) {
        (Some(a), Some(b)) => same_name(&a.to_string_lossy(), &b.to_string_lossy()),
        (a, b) => a == b,
    };
    same_last_name && path_key(a) == path_key(b)
}

/// What the Finder calls a folder in iCloud Drive: `iCloud Drive/Letters` for
/// `~/Library/Mobile Documents/com~apple~CloudDocs/Letters`.
pub(crate) fn icloud_display(home: &Path, folder: &Path) -> Option<String> {
    let mut name = String::from("iCloud Drive");
    for c in rel_components(&library(home).join("Mobile Documents").join(ICLOUD_DRIVE), folder)? {
        name.push('/');
        name.push_str(c);
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icloud_drive_goes_by_its_finder_name() {
        let home = Path::new("/Users/me");
        let drive = home.join("Library/Mobile Documents/com~apple~CloudDocs");
        assert_eq!(icloud_display(home, &drive).as_deref(), Some("iCloud Drive"));
        assert_eq!(icloud_display(home, &drive.join("Letters/2026")).as_deref(), Some("iCloud Drive/Letters/2026"));
        assert_eq!(icloud_display(home, &home.join("Library/Mobile Documents")), None);
        assert_eq!(icloud_display(home, &home.join("Documents")), None);
    }

    #[test]
    fn permission_is_asked_per_cloud_service() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        let [drive, storage] = cloud_folders(home);
        for folder in [&drive, &storage] {
            assert_eq!(gates_inside(folder), Vec::<PathBuf>::new(), "missing or empty");
        }
        std::fs::create_dir_all(drive.join(ICLOUD_DRIVE)).unwrap();
        std::fs::create_dir_all(drive.join("com~apple~Pages")).unwrap();
        assert_eq!(gates_inside(&drive), vec![drive.join(ICLOUD_DRIVE)]);
        std::fs::create_dir_all(storage.join("Dropbox")).unwrap();
        std::fs::write(storage.join("file"), b"").unwrap();
        assert_eq!(gates_inside(&storage), vec![storage.join("Dropbox")]);
        std::fs::create_dir_all(home.join("Documents/CloudStorage/Dropbox")).unwrap();
        assert_eq!(gates_inside(&home.join("Documents")), Vec::<PathBuf>::new());
        assert_eq!(gates_inside(&home.join("Documents/CloudStorage")), Vec::<PathBuf>::new());
    }

    #[test]
    fn guarded_folders_are_recognised_by_their_path() {
        let home = Path::new("/Users/me");
        let guarded = Guarded::new(home);
        for path in [
            "Documents", "desktop", "Movies/TV", "Library/CloudStorage", "Library/CloudStorage/Dropbox",
            "Library/Mobile Documents", "Library/Mobile Documents/com~apple~CloudDocs",
        ] {
            assert!(guarded.contains(&home.join(path)), "{path}");
        }
        for path in [
            "", "Movies", "Projects/Documents", "Documents/Work", "Library/CloudStorage/Dropbox/Work",
            "Library/Mobile Documents/com~apple~Pages",
        ] {
            assert!(!guarded.contains(&home.join(path)), "{path}");
        }
        assert!(!guarded.contains(Path::new("/Users/you/Documents")) && !guarded.contains(Path::new("/")));
    }

    #[test]
    fn paths_compare_like_the_file_system_does() {
        assert!(same_path(Path::new("/Users/me/Library"), Path::new("/users/Me/library")));
        assert!(!same_path(Path::new("/Users/me/Library"), Path::new("/Users/you/Library")));
        assert!(same_path(Path::new("/a/Caf\u{e9}"), Path::new("/a/cafe\u{301}")));
        assert!(is_other_disk(Path::new("/Volumes")) && !is_other_disk(Path::new("/Volumes/USB")));
    }
}
