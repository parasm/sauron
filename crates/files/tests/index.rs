//! End-to-end tests of the `FileIndex` handle on a temporary tree: scanning, ranking,
//! live updates from the watcher, configuration changes and the on-disk cache.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sauron_files::{FileHit, FileIndex, FileIndexConfig};

fn mk(root: &Path, rel: &str) {
    let p = root.join(rel);
    if rel.ends_with('/') {
        fs::create_dir_all(&p).unwrap();
    } else {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"x").unwrap();
    }
}

fn config(root: &Path) -> FileIndexConfig {
    FileIndexConfig {
        roots: vec![root.to_path_buf()],
        rescan_interval: Duration::ZERO,
        cache_dir: None,
        ..FileIndexConfig::default()
    }
}

/// The index as the app starts it, except that nobody's home folder is involved: spawning an index also
/// asks for the recently used files in there, and what the user has been working on is no business of
/// a test.
fn spawn(config: FileIndexConfig) -> FileIndex {
    FileIndex::spawn_with_home(config, &std::env::temp_dir().join("sauron-files-tests-no-home"))
}

/// Polls until `pred` holds or `timeout` passes; returns whether it held.
fn wait_for(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if pred() {
            return true;
        }
        if start.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_scanned(index: &FileIndex) {
    assert!(
        wait_for(Duration::from_secs(20), || {
            let s = index.status();
            !s.indexing && s.last_full_scan.is_some()
        }),
        "initial scan did not finish: {:?}",
        index.status()
    );
}

fn has_path(hits: &[FileHit], path: &Path) -> bool {
    hits.iter().any(|h| h.path == path)
}

fn sample_tree(root: &Path) {
    for p in [
        "Documents/Work/Quarterly Report.pdf",
        "Documents/Work/budget.xlsx",
        "Documents/notes.md",
        "proj/sauron/src/main.rs",
        "proj/sauron/target/debug/sauron.exe",
        "proj/sauron/node_modules/left-pad/index.js",
        "Pictures/holiday.jpg",
        "empty/",
    ] {
        mk(root, p);
    }
}

#[test]
fn scans_searches_and_reports_status() {
    let t = tempfile::tempdir().unwrap();
    sample_tree(t.path());
    let index = spawn(config(t.path()));
    wait_scanned(&index);

    let status = index.status();
    assert_eq!(status.roots, vec![t.path().components().collect::<PathBuf>()]);
    assert_eq!(status.error, None);
    // Documents, Work, Quarterly Report.pdf, budget.xlsx, notes.md, proj, sauron, src,
    // main.rs, Pictures, holiday.jpg, empty = 12 (target/, node_modules/ ignored).
    assert_eq!(status.entries, 12, "{status:?}");
    assert!(index.generation() >= 1);

    let hits = index.search("quart rep", 10);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].name, "Quarterly Report.pdf");
    assert!(!hits[0].is_dir);
    assert_eq!(hits[0].size, Some(1));
    assert!(hits[0].modified.is_some());
    let folder = if cfg!(windows) { r"\Documents\Work" } else { "/Documents/Work" };
    assert!(hits[0].parent_display.ends_with(folder));
    assert_eq!(status.locked, Vec::new(), "nothing in a temporary folder needs a permission");
    assert!(!hits[0].highlights.is_empty());

    let hits = index.search("main", 10);
    assert!(has_path(&hits, &t.path().join("proj").join("sauron").join("src").join("main.rs")));
    assert!(index.search("sauron.exe", 10).is_empty(), "target/ is ignored");
    assert!(index.search("left-pad", 10).is_empty(), "node_modules/ is ignored");
    assert!(index.search("", 10).is_empty());

    let dirs = index.search("doc/", 10);
    assert!(dirs[0].is_dir && dirs[0].name == "Documents");

    let cloned = index.clone();
    assert_eq!(cloned.generation(), index.generation());
    index.shutdown();
    cloned.shutdown(); // idempotent
    let _ = cloned.status();
}

#[test]
fn watcher_applies_creates_renames_and_deletes() {
    let t = tempfile::tempdir().unwrap();
    sample_tree(t.path());
    let index = spawn(config(t.path()));
    wait_scanned(&index);
    let g0 = index.generation();
    let timeout = Duration::from_secs(6);

    // Create a file.
    let created = t.path().join("Documents").join("Zebra Plan.docx");
    fs::write(&created, b"x").unwrap();
    assert!(wait_for(timeout, || has_path(&index.search("zebra", 5), &created)), "create not seen");
    // It goes up when the whole batch of changes is in, a moment after the first one can be found.
    assert!(wait_for(timeout, || index.generation() > g0), "generation not bumped");

    // Rename it.
    let renamed = t.path().join("Documents").join("Yak Plan.docx");
    fs::rename(&created, &renamed).unwrap();
    assert!(wait_for(timeout, || has_path(&index.search("yak", 5), &renamed)), "rename-to not seen");
    assert!(wait_for(timeout, || index.search("zebra", 5).is_empty()), "rename-from not seen");

    // Delete it.
    fs::remove_file(&renamed).unwrap();
    assert!(wait_for(timeout, || index.search("yak", 5).is_empty()), "delete not seen");

    // A new directory tree is walked.
    mk(t.path(), "Downloads/archive/deep/readme.txt");
    let deep = t.path().join("Downloads").join("archive").join("deep").join("readme.txt");
    assert!(wait_for(timeout, || has_path(&index.search("readme", 5), &deep)), "new subtree not indexed");

    // Removing a directory drops its subtree.
    fs::remove_dir_all(t.path().join("Downloads")).unwrap();
    assert!(wait_for(timeout, || index.search("readme", 5).is_empty()), "subtree removal not seen");
    assert!(wait_for(timeout, || index.search("archive", 5).is_empty()));

    // Ignored locations stay out even when they change.
    mk(t.path(), "proj/sauron/node_modules/fresh/index.js");
    mk(t.path(), "proj/other/.git/config");
    let other = t.path().join("proj").join("other");
    std::thread::sleep(Duration::from_millis(1200));
    assert!(wait_for(timeout, || has_path(&index.search("other", 5), &other)));
    assert!(index.search("fresh", 5).is_empty());
    assert!(index.search("config", 5).is_empty());

    let n = index.status().entries;
    assert_eq!(n, 13, "{:?}", index.status()); // 12 + proj/other
    index.shutdown();
}

/// Rules with a slash are relative to the root, also for what the watcher reports.
#[test]
fn new_folders_are_ignored_by_rules_with_a_slash() {
    let t = tempfile::tempdir().unwrap();
    mk(t.path(), "Downloads/first.zip");
    mk(t.path(), "go/bin/tool");
    let mut cfg = config(t.path());
    cfg.extra_ignores = vec!["Downloads/old/".into(), "/Videos/raw/".into()];
    let index = spawn(cfg);
    wait_scanned(&index);
    assert_eq!(index.status().entries, 5);

    // In a folder that is known, in one that is new, and the way `go get` does it.
    for i in 0..20 {
        mk(t.path(), &format!("Downloads/old/stale{i}.zip"));
        mk(t.path(), &format!("Videos/raw/stale{i}.mp4"));
        if cfg!(target_os = "macos") {
            mk(t.path(), &format!("go/pkg/mod/stale{i}/stale.go"));
        }
    }
    mk(t.path(), "Downloads/fresh.zip");
    mk(t.path(), "Videos/fresh.mp4");
    // Changes are applied in batches. When the second marker is there, the first one's batch is done.
    for marker in ["marker one.txt", "marker two.txt"] {
        mk(t.path(), marker);
        assert!(wait_for(Duration::from_secs(8), || index.search(marker, 5).len() == 1), "{marker} not seen");
    }
    assert_eq!(index.search("fresh", 5).len(), 2);
    assert_eq!(index.search("stale", 100), Vec::new());
    // The two markers, the two fresh files and Videos.
    assert_eq!(index.status().entries, 10, "{:?}", index.status());

    // The live index is what a scan finds.
    let g = index.generation();
    index.rescan();
    assert!(wait_for(Duration::from_secs(10), || index.generation() > g && !index.status().indexing));
    assert_eq!(index.status().entries, 10);
    index.shutdown();
}

#[test]
fn rescan_and_set_config() {
    let t = tempfile::tempdir().unwrap();
    sample_tree(t.path());
    mk(t.path(), "logs/today.log");
    let index = spawn(config(t.path()));
    wait_scanned(&index);
    assert_eq!(index.search("today.log", 5).len(), 1);

    // Ignore rules change -> rescan drops the log.
    let mut cfg = index.config();
    cfg.extra_ignores.push("*.log".into());
    let g = index.generation();
    index.set_config(cfg.clone());
    assert!(wait_for(Duration::from_secs(10), || index.generation() > g && !index.status().indexing));
    assert!(index.search("today.log", 5).is_empty());
    assert_eq!(index.config().extra_ignores, vec!["*.log".to_string()]);

    // Explicit rescan picks up a change made while (hypothetically) the watcher missed it.
    let g = index.generation();
    index.rescan();
    assert!(wait_for(Duration::from_secs(10), || index.generation() > g));

    // Switching roots replaces the index.
    let t2 = tempfile::tempdir().unwrap();
    mk(t2.path(), "Other/thing.txt");
    cfg.roots = vec![t2.path().to_path_buf()];
    index.set_config(cfg);
    assert!(wait_for(Duration::from_secs(10), || {
        let s = index.status();
        !s.indexing && s.roots == vec![t2.path().components().collect::<PathBuf>()] && s.entries == 2
    }));
    assert!(index.search("notes", 5).is_empty());
    assert_eq!(index.search("thing", 5).len(), 1);
    index.shutdown();
}

#[test]
fn cache_round_trip_through_the_handle() {
    let t = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    sample_tree(t.path());
    let mut cfg = config(t.path());
    cfg.cache_dir = Some(cache.path().to_path_buf());

    let index = spawn(cfg.clone());
    wait_scanned(&index);
    index.shutdown();
    let file = cache.path().join("files-index.bin");
    let len = fs::metadata(&file).expect("cache written").len();
    assert!(len > 64);

    // Second start: results are available (from cache first, then the fresh scan).
    let index = spawn(cfg.clone());
    assert!(wait_for(Duration::from_secs(5), || index.search("budget", 5).len() == 1));
    wait_scanned(&index);
    assert_eq!(index.status().entries, 12);
    index.shutdown();

    // A corrupt cache is ignored and rewritten.
    fs::write(&file, b"garbage").unwrap();
    let index = spawn(cfg);
    wait_scanned(&index);
    assert_eq!(index.search("budget", 5).len(), 1);
    index.shutdown();
    assert!(fs::metadata(&file).unwrap().len() > 64);
}

#[test]
fn recent_is_non_blocking() {
    let t = tempfile::tempdir().unwrap();
    let index = spawn(config(t.path()));
    let start = Instant::now();
    let _ = index.recent(10);
    assert!(start.elapsed() < Duration::from_millis(50));
    // Give the worker a moment, then call again: still instant.
    std::thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    let hits = index.recent(10);
    assert!(start.elapsed() < Duration::from_millis(50));
    assert!(hits.len() <= 10);
    for h in &hits {
        assert!(h.path.is_absolute());
    }
    index.shutdown();
}

/// What is different about macOS file systems, seen through the live index.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    const TIMEOUT: Duration = Duration::from_secs(8);

    /// The paths found for a query, sorted.
    fn found(index: &FileIndex, query: &str) -> Vec<PathBuf> {
        let mut paths: Vec<_> = index.search(query, 50).into_iter().map(|h| h.path).collect();
        paths.sort();
        paths
    }

    #[test]
    fn packages_stay_single_entries_when_they_change() {
        let t = tempfile::tempdir().unwrap();
        mk(t.path(), "Trip.photoslibrary/originals/beach.jpg");
        let index = spawn(config(t.path()));
        wait_scanned(&index);
        let hits = index.search("trip", 5);
        assert_eq!((hits.len(), hits[0].is_dir, hits[0].size), (1, false, None));
        assert!(index.search("beach", 5).is_empty());

        // An app appears, and something is written into both packages.
        mk(t.path(), "Fresh.app/Contents/MacOS/engine");
        mk(t.path(), "Trip.photoslibrary/originals/harbour.jpg");
        let app = t.path().join("Fresh.app");
        assert!(wait_for(TIMEOUT, || found(&index, "fresh") == [app.clone()]), "new package not seen");
        mk(t.path(), "last.txt");
        assert!(wait_for(TIMEOUT, || index.search("last.txt", 5).len() == 1));
        assert!(index.search("engine", 5).is_empty() && index.search("harbour", 5).is_empty());
        assert_eq!(index.status().entries, 3);

        // And is deleted again.
        fs::remove_dir_all(&app).unwrap();
        assert!(wait_for(TIMEOUT, || index.search("fresh", 5).is_empty()), "deleted package still there");
        index.shutdown();
    }

    #[test]
    fn accents_match_in_both_encodings_live() {
        let t = tempfile::tempdir().unwrap();
        let (composed, decomposed) = ("caf\u{e9}", "cafe\u{301}");
        let old = t.path().join(format!("{decomposed} old.txt"));
        fs::write(&old, b"x").unwrap();
        let index = spawn(config(t.path()));
        wait_scanned(&index);
        let new = t.path().join(format!("{composed} new.txt"));
        fs::write(&new, b"x").unwrap();
        let mut both = vec![old.clone(), new.clone()];
        both.sort();
        for query in [composed, decomposed] {
            assert!(wait_for(TIMEOUT, || found(&index, query) == both), "{query:?}: {:?}", found(&index, query));
        }
        assert!(index.search(composed, 5).iter().all(|h| h.name.starts_with(composed)), "shown composed");

        // Renamed to the other encoding of the same name: still one file, and its path is exact.
        let renamed = t.path().join(format!("{composed} old.txt"));
        fs::rename(&old, &renamed).unwrap();
        assert!(wait_for(TIMEOUT, || found(&index, "old") == [renamed.clone()]), "{:?}", found(&index, "old"));
        assert_eq!(index.status().entries, 2);
        fs::remove_file(&renamed).unwrap();
        assert!(wait_for(TIMEOUT, || index.search("old", 5).is_empty()), "deleted under the other name");
        index.shutdown();
    }

    #[test]
    fn case_only_renames_and_the_hidden_flag() {
        let t = tempfile::tempdir().unwrap();
        mk(t.path(), "Notes/readme.txt");
        mk(t.path(), "secret.txt");
        let index = spawn(config(t.path()));
        wait_scanned(&index);
        fs::rename(t.path().join("Notes"), t.path().join("NOTES")).unwrap();
        let shouting = t.path().join("NOTES/readme.txt");
        assert!(wait_for(TIMEOUT, || found(&index, "readme") == [shouting.clone()]), "{:?}", found(&index, "readme"));
        assert_eq!(found(&index, "notes/").len(), 1);

        let chflags = |flag: &str| {
            let file = t.path().join("secret.txt");
            assert!(Command::new("/usr/bin/chflags").arg(flag).arg(file).status().unwrap().success());
        };
        chflags("hidden");
        assert!(wait_for(TIMEOUT, || index.search("secret", 5).is_empty()), "hidden in the Finder");
        chflags("nohidden");
        assert!(wait_for(TIMEOUT, || index.search("secret", 5).len() == 1), "and shown again");
        index.shutdown();
    }

    /// FSEvents reports real paths; the index must recognise them under the name of the root.
    #[test]
    fn a_root_that_is_a_link_is_watched() {
        let t = tempfile::tempdir().unwrap();
        mk(t.path(), "real/folder/first.txt");
        let root = t.path().join("link");
        symlink("real", &root).unwrap();
        let index = spawn(config(&root));
        wait_scanned(&index);
        assert_eq!(found(&index, "first"), [root.join("folder/first.txt")]);
        mk(t.path(), "real/folder/second.txt");
        assert!(wait_for(TIMEOUT, || found(&index, "second") == [root.join("folder/second.txt")]));
        index.shutdown();
    }

    /// A cloud service is set up while the index is running. Its folder is one that macOS guards.
    #[test]
    fn a_new_cloud_service_is_indexed_with_consent() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        mk(home, "Projects/plan.txt");
        fs::create_dir_all(home.join("Library/CloudStorage")).unwrap();
        let index = FileIndex::spawn_with_home(FileIndexConfig { protected_folders: true, ..config(home) }, home);
        wait_scanned(&index);
        assert_eq!(index.status().roots, [home.to_path_buf(), home.join("Library/CloudStorage")]);
        mk(home, "Library/CloudStorage/Dropbox/Work/budget.xlsx");
        let budget = home.join("Library/CloudStorage/Dropbox/Work/budget.xlsx");
        assert!(wait_for(Duration::from_secs(15), || found(&index, "budget") == [budget.clone()]), "{:?}", index.status());
        assert_eq!(index.status().locked, Vec::new());
        // From now on it is a folder like any other.
        mk(home, "Library/CloudStorage/Dropbox/Work/forecast.xlsx");
        assert!(wait_for(TIMEOUT, || index.search("forecast", 5).len() == 1));
        index.shutdown();
    }

    #[test]
    fn a_root_that_is_replaced_is_found_again() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        mk(&root, "before.txt");
        let index = spawn(config(&root));
        wait_scanned(&index);
        assert_eq!(index.search("before", 5).len(), 1);
        fs::rename(&root, t.path().join("moved")).unwrap();
        mk(&root, "after.txt");
        let patience = Duration::from_secs(15);
        assert!(wait_for(patience, || index.search("after", 5).len() == 1 && index.search("before", 5).is_empty()));
        // The new folder is being watched.
        mk(&root, "later.txt");
        assert!(wait_for(TIMEOUT, || index.search("later", 5).len() == 1), "blind after the root was replaced");
        index.shutdown();
    }
}

/// Indexes the real user profile (read-only; names and metadata only) and prints
/// aggregate numbers. On macOS folders that need a permission stay closed. Run with:
/// `cargo test --release --manifest-path crates/files/Cargo.toml --test index -- --ignored --nocapture real_profile`
#[test]
#[ignore = "indexes the real home folder; slow and machine-specific"]
fn real_profile_index_timing() {
    let before = sauron_files::working_set_bytes().unwrap_or(0);
    let start = Instant::now();
    let index = FileIndex::spawn(FileIndexConfig { rescan_interval: Duration::ZERO, ..FileIndexConfig::default() });
    assert!(
        wait_for(Duration::from_secs(600), || {
            let s = index.status();
            !s.indexing && s.last_full_scan.is_some()
        }),
        "scan did not finish"
    );
    let elapsed = start.elapsed();
    let status = index.status();
    let after = sauron_files::working_set_bytes().unwrap_or(0);
    println!("entries: {}", status.entries);
    println!("index time: {elapsed:.2?}");
    println!("working set delta: ~{} MB (before {} MB, after {} MB)",
        after.saturating_sub(before) / (1024 * 1024), before / (1024 * 1024), after / (1024 * 1024));
    println!("error: {:?}", status.error);
    println!("closed folders: {}", status.locked.len());
    for q in ["r", "rep", "report", "cargo.toml", "src main", "docs/", "sauron src", ".gitignore"] {
        let mut best = Duration::MAX;
        let mut n = 0;
        for _ in 0..5 {
            let t = Instant::now();
            n = index.search(q, 20).len();
            best = best.min(t.elapsed());
        }
        println!("search {q:>12}: {best:>9.2?} ({n} hits)");
    }
    let t = Instant::now();
    let recent = index.recent(20);
    println!("recent: {} hits in {:.2?} (snapshot)", recent.len(), t.elapsed());
    index.shutdown();
}
