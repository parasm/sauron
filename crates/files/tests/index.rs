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
    let index = FileIndex::spawn(config(t.path()));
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
    assert!(hits[0].parent_display.ends_with(r"\Documents\Work"));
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
    let index = FileIndex::spawn(config(t.path()));
    wait_scanned(&index);
    let g0 = index.generation();
    let timeout = Duration::from_secs(6);

    // Create a file.
    let created = t.path().join("Documents").join("Zebra Plan.docx");
    fs::write(&created, b"x").unwrap();
    assert!(wait_for(timeout, || has_path(&index.search("zebra", 5), &created)), "create not seen");
    assert!(index.generation() > g0);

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
    std::thread::sleep(Duration::from_millis(1200));
    assert!(index.search("fresh", 5).is_empty());
    assert!(index.search("config", 5).is_empty());
    assert!(has_path(&index.search("other", 5), &t.path().join("proj").join("other")));

    let n = index.status().entries;
    assert_eq!(n, 13, "{:?}", index.status()); // 12 + proj/other
    index.shutdown();
}

#[test]
fn rescan_and_set_config() {
    let t = tempfile::tempdir().unwrap();
    sample_tree(t.path());
    mk(t.path(), "logs/today.log");
    let index = FileIndex::spawn(config(t.path()));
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

    let index = FileIndex::spawn(cfg.clone());
    wait_scanned(&index);
    index.shutdown();
    let file = cache.path().join("files-index.bin");
    let len = fs::metadata(&file).expect("cache written").len();
    assert!(len > 64);

    // Second start: results are available (from cache first, then the fresh scan).
    let index = FileIndex::spawn(cfg.clone());
    assert!(wait_for(Duration::from_secs(5), || index.search("budget", 5).len() == 1));
    wait_scanned(&index);
    assert_eq!(index.status().entries, 12);
    index.shutdown();

    // A corrupt cache is ignored and rewritten.
    fs::write(&file, b"garbage").unwrap();
    let index = FileIndex::spawn(cfg);
    wait_scanned(&index);
    assert_eq!(index.search("budget", 5).len(), 1);
    index.shutdown();
    assert!(fs::metadata(&file).unwrap().len() > 64);
}

#[test]
fn recent_is_non_blocking() {
    let t = tempfile::tempdir().unwrap();
    let index = FileIndex::spawn(config(t.path()));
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

/// Indexes the real user profile (read-only; names and metadata only) and prints
/// aggregate numbers. Run with:
/// `cargo test --release --manifest-path crates/files/Cargo.toml --test index -- --ignored --nocapture real_profile`
#[test]
#[ignore = "indexes the real %USERPROFILE%; slow and machine-specific"]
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
