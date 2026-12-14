//! Directory walking with ignore rules, built on the `ignore` crate.
//!
//! Metadata comes straight from directory enumeration (`FindNextFileW`), so no file is
//! ever opened. Cloud directories whose *listing* lives in the cloud
//! (`FILE_ATTRIBUTE_RECALL_ON_OPEN`) are never descended into.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use ignore::overrides::OverrideBuilder;
use ignore::{DirEntry, WalkBuilder, WalkState};

use crate::config::{DEFAULT_IGNORES, FileIndexConfig, path_key};
use crate::store::{Node, ROOT_BIT, Store};
use crate::winfs::{ATTR_RECALL_ON_OPEN, Meta};

/// The parts of the config that affect what a walk yields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WalkSettings {
    pub include_hidden: bool,
    pub respect_ignore_files: bool,
    pub extra_ignores: Vec<String>,
}

impl WalkSettings {
    pub(crate) fn from_config(cfg: &FileIndexConfig) -> Self {
        Self {
            include_hidden: cfg.include_hidden,
            respect_ignore_files: cfg.respect_ignore_files,
            extra_ignores: cfg.extra_ignores.clone(),
        }
    }

    /// A configured builder rooted at `root`. Ignore rules from `.gitignore`/`.ignore`/
    /// `.sauronignore` files in `root`'s *ancestors* are honoured too (`parents(true)`),
    /// so a sub-walk started deep inside a root sees the same rules as the full walk.
    pub(crate) fn builder(&self, root: &Path) -> WalkBuilder {
        let mut b = WalkBuilder::new(root);
        b.hidden(!self.include_hidden)
            .parents(true)
            .ignore(self.respect_ignore_files)
            .git_ignore(self.respect_ignore_files)
            .git_global(false)
            .git_exclude(false)
            .require_git(false)
            .ignore_case_insensitive(true)
            .follow_links(false)
            .same_file_system(false);
        if self.respect_ignore_files {
            b.add_custom_ignore_filename(".sauronignore");
        }
        if let Some(ov) = self.overrides(root) {
            b.overrides(ov);
        }
        b.filter_entry(|e| !is_cloud_dir(e));
        b
    }

    /// Default + extra ignores as an `Override` (whose meaning is inverted: `!glob` ignores).
    fn overrides(&self, root: &Path) -> Option<ignore::overrides::Override> {
        let mut ob = OverrideBuilder::new(root);
        ob.case_insensitive(true).ok()?;
        for pat in DEFAULT_IGNORES.iter().copied().chain(self.extra_ignores.iter().map(String::as_str)) {
            let pat = pat.trim();
            if pat.is_empty() || pat.starts_with('#') {
                continue;
            }
            let inverted = match pat.strip_prefix('!') {
                Some(rest) => rest.to_string(),
                None => format!("!{pat}"),
            };
            if let Err(e) = ob.add(&inverted) {
                log::warn!("ignoring bad ignore glob {pat:?}: {e}");
            }
        }
        ob.build().map_err(|e| log::warn!("ignore overrides failed to build: {e}")).ok()
    }
}

/// A directory whose contents would have to be fetched from the cloud to enumerate.
fn is_cloud_dir(e: &DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    e.file_type().is_some_and(|t| t.is_dir())
        && e.metadata().is_ok_and(|m| m.file_attributes() & ATTR_RECALL_ON_OPEN != 0)
}

/// One discovered entry.
pub(crate) struct Item {
    pub path: PathBuf,
    pub meta: Meta,
}

/// Progress/cancellation shared with the walk.
pub(crate) struct WalkProgress {
    pub cancel: AtomicBool,
    pub discovered: AtomicUsize,
    pub errors: AtomicUsize,
}

impl WalkProgress {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self { cancel: AtomicBool::new(false), discovered: AtomicUsize::new(0), errors: AtomicUsize::new(0) })
    }
}

const BATCH: usize = 256;

struct Visitor {
    tx: SyncSender<Vec<Item>>,
    buf: Vec<Item>,
    progress: Arc<WalkProgress>,
}

impl Visitor {
    fn flush(&mut self) {
        if !self.buf.is_empty() {
            let batch = std::mem::replace(&mut self.buf, Vec::with_capacity(BATCH));
            // The receiver only disappears on shutdown; dropping the batch is then fine.
            let _ = self.tx.send(batch);
        }
    }
}

impl ignore::ParallelVisitor for Visitor {
    fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
        if self.progress.cancel.load(Ordering::Relaxed) {
            return WalkState::Quit;
        }
        match entry {
            Ok(e) => {
                if e.depth() == 0 {
                    return WalkState::Continue;
                }
                let Ok(md) = e.metadata() else {
                    self.progress.errors.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                };
                let meta = Meta::from_std(&md);
                let is_dir = meta.is_dir();
                self.buf.push(Item { path: e.into_path(), meta });
                self.progress.discovered.fetch_add(1, Ordering::Relaxed);
                if self.buf.len() >= BATCH {
                    self.flush();
                }
                // Links (junctions, symlinks) are indexed as entries but never followed.
                if is_dir && meta.link { WalkState::Skip } else { WalkState::Continue }
            }
            Err(err) => {
                self.progress.errors.fetch_add(1, Ordering::Relaxed);
                log::debug!("walk error: {err}");
                WalkState::Continue
            }
        }
    }
}

impl Drop for Visitor {
    fn drop(&mut self) {
        self.flush();
    }
}

struct VisitorBuilder {
    tx: SyncSender<Vec<Item>>,
    progress: Arc<WalkProgress>,
}

impl<'s> ignore::ParallelVisitorBuilder<'s> for VisitorBuilder {
    fn build(&mut self) -> Box<dyn ignore::ParallelVisitor + 's> {
        Box::new(Visitor { tx: self.tx.clone(), buf: Vec::with_capacity(BATCH), progress: self.progress.clone() })
    }
}

/// Walks `root` (or a directory inside a root) in parallel, sending batches of items to `tx`.
/// Blocks until the walk is finished or cancelled.
pub(crate) fn walk_into(settings: &WalkSettings, root: &Path, tx: SyncSender<Vec<Item>>, progress: Arc<WalkProgress>) {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    let mut b = settings.builder(root);
    b.threads(threads);
    let mut vb = VisitorBuilder { tx, progress };
    b.build_parallel().visit(&mut vb);
}

/// Inserts walk items into a store, tolerating any arrival order.
pub(crate) struct Collector<'a> {
    store: &'a mut Store,
    /// Children whose parent directory has not arrived yet, by lowercase parent path.
    pending: HashMap<String, Vec<Item>>,
    last_parent: Option<(PathBuf, u32)>,
    pub inserted: usize,
    pub changed: bool,
}

impl<'a> Collector<'a> {
    pub(crate) fn new(store: &'a mut Store) -> Self {
        Self { store, pending: HashMap::new(), last_parent: None, inserted: 0, changed: false }
    }

    pub(crate) fn insert(&mut self, item: Item) {
        let mut stack = vec![item];
        while let Some(item) = stack.pop() {
            let Some(parent) = item.path.parent() else { continue };
            let Some(name) = item.path.file_name().and_then(|n| n.to_str()) else { continue };
            if name.len() > u16::MAX as usize {
                continue;
            }
            let parent_idx = match &self.last_parent {
                Some((p, idx)) if p == parent => Some(*idx),
                _ => match self.store.find_path(parent) {
                    Some(node) => {
                        let idx = node.as_parent();
                        if !matches!(node, Node::Entry(i) if !self.store.entry(i).is_dir()) {
                            self.last_parent = Some((parent.to_path_buf(), idx));
                            Some(idx)
                        } else {
                            None
                        }
                    }
                    None => None,
                },
            };
            let Some(parent_idx) = parent_idx else {
                // Parent not seen yet (another walker thread has it); park until it arrives.
                let k = path_key(parent);
                self.pending.entry(k).or_default().push(item);
                continue;
            };
            let depth = if parent_idx & ROOT_BIT != 0 {
                1
            } else {
                self.store.entry(parent_idx).depth.saturating_add(1)
            };
            let (idx, changed) = self.store.upsert(parent_idx, name, &item.meta, depth);
            self.inserted += 1;
            self.changed |= changed;
            if item.meta.is_dir()
                && !self.pending.is_empty()
                && let Some(children) = self.pending.remove(&path_key(&item.path))
            {
                self.last_parent = Some((item.path.clone(), idx));
                stack.extend(children);
            }
        }
    }

    /// Items still waiting for a parent (parent was ignored, vanished or unreadable).
    pub(crate) fn orphans(&self) -> usize {
        self.pending.values().map(Vec::len).sum()
    }
}

/// Result of a full scan.
pub(crate) struct ScanReport {
    pub entries: usize,
    pub errors: usize,
    pub orphans: usize,
    pub elapsed: Duration,
}

/// Builds a fresh store for `roots`. `on_progress` is called with the running entry count.
/// Returns `None` if cancelled.
pub(crate) fn full_scan(
    roots: &[PathBuf],
    settings: &WalkSettings,
    progress: Arc<WalkProgress>,
    mut on_progress: impl FnMut(usize),
) -> Option<(Store, ScanReport)> {
    let start = Instant::now();
    let mut store = Store::new(roots.to_vec());
    let (tx, rx): (SyncSender<Vec<Item>>, Receiver<Vec<Item>>) = sync_channel(64);
    let mut orphans = 0;
    std::thread::scope(|s| {
        let walker_progress = progress.clone();
        let walker_settings = settings.clone();
        s.spawn(move || {
            crate::winfs::enter_background_mode();
            for root in roots {
                if walker_progress.cancel.load(Ordering::Relaxed) {
                    break;
                }
                walk_into(&walker_settings, root, tx.clone(), walker_progress.clone());
            }
            crate::winfs::leave_background_mode();
            drop(tx);
        });
        let mut collector = Collector::new(&mut store);
        let mut last_report = Instant::now();
        for batch in rx {
            for item in batch {
                collector.insert(item);
            }
            if last_report.elapsed() > Duration::from_millis(100) {
                on_progress(collector.inserted);
                last_report = Instant::now();
            }
        }
        orphans = collector.orphans();
        on_progress(collector.inserted);
    });
    if progress.cancel.load(Ordering::Relaxed) {
        return None;
    }
    store.shrink_to_fit();
    let report = ScanReport {
        entries: store.live(),
        errors: progress.errors.load(Ordering::Relaxed),
        orphans,
        elapsed: start.elapsed(),
    };
    Some((store, report))
}

/// Lists the direct children of `dir` (which must be inside a root) through the ignore
/// rules, returning what the index should contain for it. With `only`, children whose
/// lowercase name is not in the set are skipped. `None` if `dir` is not a readable directory.
pub(crate) fn list_dir(settings: &WalkSettings, dir: &Path, only: Option<Arc<HashSet<String>>>) -> Option<Vec<Item>> {
    let mut b = settings.builder(dir);
    b.max_depth(Some(1));
    if let Some(names) = only {
        b.filter_entry(move |e| e.depth() == 0 || names.contains(&e.file_name().to_string_lossy().to_lowercase()));
    }
    let mut out = Vec::new();
    for e in b.build() {
        match e {
            Ok(e) if e.depth() == 0 => {
                if e.file_type().is_none_or(|t| !t.is_dir()) {
                    return None;
                }
            }
            Ok(e) => {
                if let Ok(md) = e.metadata() {
                    out.push(Item { path: e.into_path(), meta: Meta::from_std(&md) });
                }
            }
            Err(err) => {
                log::debug!("list error: {err}");
                if out.is_empty() && std::fs::read_dir(dir).is_err() {
                    return None;
                }
            }
        }
    }
    Some(out)
}

/// Walks a newly discovered subtree on the calling thread, collecting at most `limit`
/// items (so they can be inserted under a lock afterwards). Stops early when `cancel` is set.
pub(crate) fn walk_subtree(settings: &WalkSettings, dir: &Path, limit: usize, cancel: &AtomicBool) -> Vec<Item> {
    let mut items = Vec::new();
    for e in settings.builder(dir).build() {
        let Ok(e) = e else { continue };
        if e.depth() == 0 {
            continue;
        }
        if let Ok(md) = e.metadata() {
            items.push(Item { path: e.into_path(), meta: Meta::from_std(&md) });
        }
        if items.len() >= limit || cancel.load(Ordering::Relaxed) {
            break;
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ROOT_BIT;
    use std::fs;

    fn settings() -> WalkSettings {
        WalkSettings { include_hidden: false, respect_ignore_files: true, extra_ignores: Vec::new() }
    }

    fn mk(root: &Path, rel: &str) {
        let p = root.join(rel);
        if rel.ends_with('/') {
            fs::create_dir_all(&p).unwrap();
        } else {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, b"x").unwrap();
        }
    }

    fn scan(root: &Path, s: &WalkSettings) -> Store {
        let (store, rep) = full_scan(&[root.to_path_buf()], s, WalkProgress::new(), |_| {}).unwrap();
        assert_eq!(rep.orphans, 0);
        assert_eq!(rep.entries, store.live());
        store
    }

    fn names(store: &Store) -> Vec<String> {
        let mut v: Vec<String> =
            store.entries().iter().filter(|e| e.is_live()).map(|e| store.name(e).to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn indexes_a_temp_tree_with_default_ignores() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        for p in [
            "Documents/Work/report.pdf",
            "Documents/notes.md",
            "proj/src/main.rs",
            "proj/target/debug/app.exe",
            "proj/node_modules/x/index.js",
            "proj/.git/HEAD",
            "AppData/Local/x.dat",
            ".hidden/secret.txt",
            "empty/",
        ] {
            mk(r, p);
        }
        let store = scan(r, &settings());
        let n = names(&store);
        assert!(n.contains(&"report.pdf".into()));
        assert!(n.contains(&"main.rs".into()));
        assert!(n.contains(&"empty".into()));
        assert!(n.contains(&"src".into()));
        assert!(!n.contains(&"target".into()));
        assert!(!n.contains(&"app.exe".into()));
        assert!(!n.contains(&"index.js".into()));
        assert!(!n.contains(&"HEAD".into()));
        assert!(!n.contains(&"AppData".into()));
        assert!(!n.contains(&"secret.txt".into()), "dot-directories are hidden by default");
        let main = store.find_path(&r.join("proj").join("src").join("main.rs")).unwrap();
        let Node::Entry(i) = main else { panic!() };
        assert_eq!(store.entry(i).depth, 3);
        assert!(store.entry(store.entry(i).parent).is_dir());
        let docs = store.find_path(&r.join("Documents")).unwrap();
        assert_eq!(store.entry(docs.as_parent()).parent, ROOT_BIT);
    }

    #[test]
    fn include_hidden_and_extra_ignores() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        mk(r, ".hidden/secret.txt");
        mk(r, "logs/a.log");
        mk(r, "logs/keep.txt");
        mk(r, "Downloads/old/x.zip");
        mk(r, "Downloads/new.zip");
        let s = WalkSettings {
            include_hidden: true,
            respect_ignore_files: true,
            extra_ignores: vec!["*.log".into(), "Downloads/old/".into()],
        };
        let n = names(&scan(r, &s));
        assert!(n.contains(&"secret.txt".into()));
        assert!(n.contains(&"keep.txt".into()));
        assert!(!n.contains(&"a.log".into()));
        assert!(!n.contains(&"old".into()));
        assert!(!n.contains(&"x.zip".into()));
        assert!(n.contains(&"new.zip".into()));
    }

    #[test]
    fn gitignore_and_sauronignore_are_respected() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        mk(r, "proj/build/out.bin");
        mk(r, "proj/src/lib.rs");
        mk(r, "proj/scratch.tmp");
        mk(r, "Videos/raw/clip.mp4");
        mk(r, "Videos/final.mp4");
        fs::write(r.join("proj").join(".gitignore"), "build/\n").unwrap();
        fs::write(r.join(".sauronignore"), "# comment\n*.tmp\nVideos/raw/\n").unwrap();
        let n = names(&scan(r, &settings()));
        assert!(!n.contains(&"out.bin".into()));
        assert!(!n.contains(&"build".into()));
        assert!(n.contains(&"lib.rs".into()));
        assert!(!n.contains(&"scratch.tmp".into()));
        assert!(!n.contains(&"clip.mp4".into()));
        assert!(n.contains(&"final.mp4".into()));

        let s = WalkSettings { respect_ignore_files: false, ..settings() };
        let n = names(&scan(r, &s));
        assert!(n.contains(&"out.bin".into()));
        assert!(n.contains(&"scratch.tmp".into()));
        assert!(n.contains(&"clip.mp4".into()));
    }

    #[test]
    fn list_dir_and_subtree_walk_apply_the_same_rules() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        mk(r, "proj/build/out.bin");
        mk(r, "proj/src/a.rs");
        mk(r, "proj/src/deep/b.rs");
        fs::write(r.join("proj").join(".gitignore"), "build/\n").unwrap();
        let s = settings();
        let listed = list_dir(&s, &r.join("proj"), None).unwrap();
        let mut ln: Vec<&str> = listed.iter().map(|i| i.path.file_name().unwrap().to_str().unwrap()).collect();
        ln.sort();
        assert_eq!(ln, vec!["src"], "build/ is gitignored, .gitignore itself is hidden");
        assert!(list_dir(&s, &r.join("proj").join("src").join("a.rs"), None).is_none());
        assert!(list_dir(&s, &r.join("nope"), None).is_none());
        let only: HashSet<String> = ["build".to_string(), "zzz".to_string()].into_iter().collect();
        assert!(list_dir(&s, &r.join("proj"), Some(Arc::new(only))).unwrap().is_empty());
        let only: HashSet<String> = ["a.rs".to_string()].into_iter().collect();
        assert_eq!(list_dir(&s, &r.join("proj").join("src"), Some(Arc::new(only))).unwrap().len(), 1);

        let mut store = Store::new(vec![r.to_path_buf()]);
        store.upsert(ROOT_BIT, "proj", &crate::store::tests::dir(), 1);
        let items = walk_subtree(&s, &r.join("proj"), usize::MAX, &AtomicBool::new(false));
        assert_eq!(items.len(), 4, "src, a.rs, deep, b.rs");
        let mut c = Collector::new(&mut store);
        items.into_iter().for_each(|i| c.insert(i));
        assert_eq!(c.orphans(), 0);
        assert!(store.find_path(&r.join("proj").join("src").join("deep").join("b.rs")).is_some());
        assert_eq!(walk_subtree(&s, &r.join("proj"), 2, &AtomicBool::new(false)).len(), 2);
        assert!(walk_subtree(&s, &r.join("proj"), usize::MAX, &AtomicBool::new(true)).len() <= 1);
    }

    #[test]
    fn collector_handles_children_before_parents() {
        let root = PathBuf::from(r"C:\r");
        let mut store = Store::new(vec![root.clone()]);
        let mut c = Collector::new(&mut store);
        let f = crate::store::tests::file(1, 1);
        let d = crate::store::tests::dir();
        c.insert(Item { path: root.join("a").join("b").join("c.txt"), meta: f });
        c.insert(Item { path: root.join("a").join("b"), meta: d });
        assert_eq!(c.orphans(), 2);
        c.insert(Item { path: root.join("a"), meta: d });
        assert_eq!(c.orphans(), 0);
        assert_eq!(store.live(), 3);
        let Node::Entry(i) = store.find_path(&root.join("a").join("b").join("c.txt")).unwrap() else { panic!() };
        assert_eq!(store.entry(i).depth, 3);
    }

    #[test]
    fn cancellation_stops_the_scan() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..50 {
            mk(t.path(), &format!("d{i}/f.txt"));
        }
        let progress = WalkProgress::new();
        progress.cancel.store(true, Ordering::Relaxed);
        assert!(full_scan(&[t.path().to_path_buf()], &settings(), progress, |_| {}).is_none());
    }
}
