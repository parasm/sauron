//! Recently used files from Spotlight, which remembers when a document was last opened
//! (`kMDItemLastUsedDate`). macOS keeps no folder of shortcuts like Windows does, and the list
//! behind the Apple menu isn't open to other apps.
//!
//! Everything shown about a file comes from Spotlight's index as well. The files themselves aren't
//! touched, so this can't make macOS ask for a permission.

use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2_core_foundation::{
    CFArray, CFDate, CFIndex, CFNumber, CFRetained, CFRunLoop, CFString, CFType, kCFRunLoopDefaultMode,
};
use objc2_core_services::{
    MDItem, MDQuery, MDQuerySortOptionFlags, kMDItemContentTypeTree, kMDItemFSContentChangeDate, kMDItemFSSize,
    kMDItemLastUsedDate, kMDItemPath, kMDQueryScopeHome,
};

use super::fs::{home_dir, quiet_thread};
use super::packages::is_package;
use super::places::{cloud_folders, library, same_path};
use crate::names::compose;
use crate::search::{FileHit, display_parent};
use crate::store::rel_components;

/// Files used in the last two months. Apps count as "used" too, but they aren't files.
const QUERY: &str = "kMDItemLastUsedDate >= $time.today(-60) && kMDItemContentTypeTree != \"com.apple.application\"";
/// The answer usually takes 20 ms, and 200 ms the first time.
const TIMEOUT: Duration = Duration::from_secs(3);
/// How often to look whether the caller wants to stop.
const SLICE: f64 = 0.05;

/// Prepares a thread for [`read_recent`]: it gets the priority of the index's other threads.
pub(crate) struct RecentThread;

impl RecentThread {
    pub(crate) fn new() -> Self {
        quiet_thread();
        Self
    }
}

/// Recently used files and folders below `home`, newest first (by the time they were last opened).
/// What is inside of packages, hidden, or in `~/Library` outside of the cloud folders is left out.
/// Empty if the user has turned Spotlight off.
///
/// Blocking: about 20 ms, and at most 3 s when Spotlight doesn't answer. It runs the calling
/// thread's run loop meanwhile, so don't call it on the main thread. `FileIndex::recent` wraps this
/// on a worker thread with a cache.
pub fn read_recent(limit: usize, home: Option<&Path>) -> Vec<FileHit> {
    read_recent_until(limit, home, &AtomicBool::new(false))
}

/// [`read_recent`] that gives up when `stop` is set.
pub(crate) fn read_recent_until(limit: usize, home: Option<&Path>, stop: &AtomicBool) -> Vec<FileHit> {
    let real_home = home_dir();
    let Some(home) = home.or(real_home.as_deref()) else { return Vec::new() };
    if limit == 0 {
        return Vec::new();
    }
    let scope = if real_home.as_deref().is_some_and(|real| same_path(real, home)) {
        // SAFETY: a constant string exported by CoreServices.
        unsafe { kMDQueryScopeHome }.map(CFRetained::from)
    } else {
        Some(CFString::from_str(&home.to_string_lossy()))
    };
    let Some(scope) = scope else { return Vec::new() };
    autoreleasepool(|_| {
        let found = query(QUERY, &scope, limit, |path| is_listed(path, home), stop);
        found.into_iter().map(|f| f.into_hit(home)).collect()
    })
}

/// What Spotlight knows about a file.
struct Found {
    path: PathBuf,
    size: Option<u64>,
    modified: Option<std::time::SystemTime>,
    is_folder: bool,
}

impl Found {
    fn into_hit(self, home: &Path) -> FileHit {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        FileHit {
            name: compose(&name).into_owned(),
            parent_display: self.path.parent().map(|p| display_parent(p, Some(home))).unwrap_or_default(),
            is_dir: self.is_folder,
            size: self.size.filter(|_| !self.is_folder),
            modified: self.modified,
            score: 0,
            highlights: Vec::new(),
            path: self.path,
        }
    }
}

/// Whether a used file belongs in the list, going by its path.
fn is_listed(path: &Path, home: &Path) -> bool {
    let Some(components) = rel_components(home, path) else { return false };
    let Some((name, folders)) = components.split_last() else { return false };
    let in_library = rel_components(&library(home), path).is_some();
    let in_cloud = cloud_folders(home).iter().any(|c| rel_components(c, path).is_some_and(|rest| !rest.is_empty()));
    (!in_library || in_cloud)
        && !name.starts_with('.')
        && !folders.iter().any(|folder| folder.starts_with('.') || is_package(folder))
}

/// Asks Spotlight for the first `limit` files that are `wanted`, the last used ones first.
///
/// `MDQuerySetMaxCount` would be the obvious way to limit the answer, but Spotlight doesn't apply it to
/// what is in the scope: with limits from 1 to 170 it found nothing in `/System/Library/CoreServices`
/// instead of some of the 627 files (macOS 15.7). There is no need for it either, because a result is
/// only put together when it is read.
fn query(
    text: &str,
    scope: &CFString,
    limit: usize,
    wanted: impl Fn(&Path) -> bool,
    stop: &AtomicBool,
) -> Vec<Found> {
    // SAFETY: constant strings exported by CoreServices.
    let (used, size, changed, types, path) = unsafe {
        (kMDItemLastUsedDate, kMDItemFSSize, kMDItemFSContentChangeDate, kMDItemContentTypeTree, kMDItemPath)
    };
    let (Some(used), Some(size), Some(changed), Some(types), Some(path)) = (used, size, changed, types, path) else {
        return Vec::new();
    };
    let query_text = CFString::from_str(text);
    let attributes = CFArray::from_objects(&[used, size, changed, types]);
    let sorting = CFArray::from_objects(&[used]);
    // SAFETY: the arrays hold strings, as documented; the default allocator is allowed.
    let query = unsafe { MDQuery::new(None, Some(&query_text), Some(attributes.as_ref()), Some(sorting.as_ref())) };
    let Some(query) = query else {
        log::warn!("file index: Spotlight didn't accept the query for recent files");
        return Vec::new();
    };
    let scopes = CFArray::from_objects(&[scope]);
    // SAFETY: the scope is an array of strings, and 0 the only value macOS defines for its options.
    // The query was just created, so it isn't running.
    unsafe {
        query.set_search_scope(Some(scopes.as_ref()), 0);
        query.set_sort_option_flags_for_attribute(Some(used), MDQuerySortOptionFlags::ReverseSortOrderFlag.0);
    }
    let started = Instant::now();
    // SAFETY: without flags the query runs asynchronously and delivers through this thread's run
    // loop. It is stopped before it is released.
    if !unsafe { query.execute(0) } {
        log::info!("file index: Spotlight is not available, no recent files");
        return Vec::new();
    }
    // SAFETY: a plain question.
    while !unsafe { query.is_gathering_complete() } {
        if stop.load(Ordering::Relaxed) || started.elapsed() > TIMEOUT {
            log::debug!("file index: gave up on recent files after {:.1?}", started.elapsed());
            break;
        }
        // SAFETY: a constant string exported by CoreFoundation.
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, SLICE, true);
    }
    // SAFETY: stopping a query that has finished is allowed. The results stay, and no longer change.
    unsafe { query.stop() };
    // SAFETY: a plain question.
    let count = unsafe { query.result_count() };
    let paths = (0..count).filter_map(|i| Some((i, read_path(&query, i, path)?))).filter(|(_, path)| wanted(path));
    paths.take(limit).map(|(i, path)| read_result(&query, i, [size, changed, types], path)).collect()
}

/// The path of a result of a stopped query. `attribute` is the name of that attribute.
fn read_path(query: &MDQuery, index: CFIndex, attribute: &CFString) -> Option<PathBuf> {
    // SAFETY: the index is in range, and results are items because no other kind was asked for.
    let item = unsafe { NonNull::new(query.result_at_index(index).cast_mut().cast::<MDItem>())?.as_ref() };
    // SAFETY: a string is a valid attribute name.
    let path = unsafe { item.attribute(Some(attribute)) }?;
    Some(PathBuf::from(path.downcast_ref::<CFString>()?.to_string()))
}

/// The rest of a result of a stopped query.
fn read_result(query: &MDQuery, index: CFIndex, attributes: [&CFString; 3], path: PathBuf) -> Found {
    let [size, changed, types] = attributes;
    let value = |name: &CFString| {
        // SAFETY: the index is in range. The value belongs to the query and stays valid as long as
        // the query, which is stopped, so it doesn't replace its values.
        unsafe { NonNull::new(query.attribute_value_of_result_at_index(Some(name), index).cast::<CFType>())?.as_ref() }
            .into()
    };
    let size: Option<&CFType> = value(size);
    let changed: Option<&CFType> = value(changed);
    let types: Option<&CFType> = value(types);
    let is_a = |wanted: &str| {
        let Some(types) = types.and_then(|t| t.downcast_ref::<CFArray>()) else { return false };
        // SAFETY: an array from Spotlight holds CoreFoundation objects.
        let types = unsafe { types.cast_unchecked::<CFType>() };
        types.iter().any(|t| t.downcast_ref::<CFString>().is_some_and(|t| t.to_string() == wanted))
    };
    let has_package_name = path.file_name().is_some_and(|name| is_package(&name.to_string_lossy()));
    let is_folder = is_a("public.folder") && !is_a("com.apple.package") && !has_package_name;
    Found {
        size: size.and_then(|s| s.downcast_ref::<CFNumber>()?.as_i64()).and_then(|s| u64::try_from(s).ok()),
        modified: changed.and_then(|c| c.downcast_ref::<CFDate>()?.to_system_time()),
        is_folder,
        path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_listed() {
        let home = Path::new("/Users/me");
        for path in [
            "Documents/Letter.pages", "Desktop/a.txt", "Pictures/Trip.photoslibrary", "file",
            "Library/Mobile Documents/com~apple~CloudDocs/Plan.pdf", "Library/CloudStorage/Dropbox/x.md",
        ] {
            assert!(is_listed(&home.join(path), home), "{path}");
        }
        for path in [
            "", "Library/Preferences/x.plist", "Library/Mobile Documents", ".Trash/old.txt", ".zshrc",
            "code/.git/config", "Pictures/Trip.photoslibrary/originals/1.jpg", "Applications/Tool.app/Contents/Info.plist",
        ] {
            assert!(!is_listed(&home.join(path), home), "{path}");
        }
        assert!(!is_listed(Path::new("/Users/you/a.txt"), home));
        assert!(!is_listed(Path::new("/tmp/a.txt"), home));
    }

    #[test]
    fn hits_look_like_the_ones_from_the_index() {
        let home = Path::new("/Users/me");
        let found = |name: &str, is_folder| Found {
            path: home.join("Documents").join(name),
            size: Some(7),
            modified: None,
            is_folder,
        };
        let hit = found("Cafe\u{301}.txt", false).into_hit(home);
        assert_eq!((hit.name.as_str(), hit.parent_display.as_str()), ("Caf\u{e9}.txt", "~/Documents"));
        assert_eq!(hit.path, home.join("Documents/Cafe\u{301}.txt"), "the path is the exact one");
        assert_eq!((hit.is_dir, hit.size), (false, Some(7)));
        let hit = found("Work", true).into_hit(home);
        assert_eq!((hit.is_dir, hit.size), (true, None));
    }

    /// Asks the real Spotlight, but about a temporary folder it doesn't index.
    #[test]
    fn a_folder_without_used_files() {
        let t = tempfile::tempdir().unwrap();
        let started = Instant::now();
        assert!(read_recent(10, Some(t.path())).is_empty());
        assert!(read_recent(0, None).is_empty());
        assert!(started.elapsed() < TIMEOUT + Duration::from_secs(1));
    }

    /// Asks Spotlight about a folder of macOS itself, where a limit once made it find nothing.
    #[test]
    fn a_limit_does_not_lose_results() {
        const FOLDER: &str = "/System/Library/CoreServices";
        let ask = |limit, wanted: &dyn Fn(&Path) -> bool| {
            query("kMDItemFSName != \"\"", &CFString::from_str(FOLDER), limit, wanted, &AtomicBool::new(false))
        };
        let all = ask(usize::MAX, &|_| true);
        if all.len() < 50 {
            println!("not tested: Spotlight is off or doesn't index {FOLDER} ({} files)", all.len());
            return;
        }
        assert!(all.iter().all(|f| f.path.starts_with(FOLDER)));
        for limit in [1, 20] {
            assert_eq!(ask(limit, &|_| true).len(), limit);
            // What is left out doesn't count towards the limit.
            let last = all.last().unwrap().path.clone();
            let found = ask(limit, &|path| path == last);
            assert_eq!(found.iter().map(|f| &f.path).collect::<Vec<_>>(), [&last]);
        }
    }

    #[test]
    fn stops_when_told_to() {
        let t = tempfile::tempdir().unwrap();
        let started = Instant::now();
        assert!(read_recent_until(10, Some(t.path()), &AtomicBool::new(true)).is_empty());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// Reads the user's real list (read-only) and prints how long it is. Run with:
    /// cargo test -- --ignored --nocapture recent_files_resolve
    #[test]
    #[ignore = "asks Spotlight for the user's recently used files"]
    fn recent_files_resolve() {
        for round in 0..3 {
            let t = Instant::now();
            let hits = read_recent(30, None);
            println!("round {round}: {} recent files in {:.1?}", hits.len(), t.elapsed());
            for h in &hits {
                assert!(h.path.is_absolute() && !h.name.is_empty() && !h.parent_display.is_empty());
                assert!(!h.is_dir || h.size.is_none());
            }
        }
    }
}
