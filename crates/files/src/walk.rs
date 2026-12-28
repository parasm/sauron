//! Directory walking with ignore rules, built on the `ignore` crate.
//!
//! What happens with an entry is decided by [`Judge`] from its metadata
//! (`FindNextFileW` data on Windows, `lstat` on macOS), before a directory is opened, so no file is
//! ever opened and neither are folders that must stay closed: cloud directories whose *listing* lives
//! in the cloud, and on macOS packages and folders that need a permission. Only the parallel walker
//! of `ignore` works that way round (the sequential one opens directories first), so it does all the
//! walks, with one thread for the small ones.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ignore::overrides::OverrideBuilder;
use ignore::{DirEntry, WalkBuilder, WalkState};

use crate::config::{DEFAULT_IGNORES, FileIndexConfig};
use crate::meta::Meta;
use crate::names::{name_key, path_key};
use crate::store::{Node, ROOT_BIT, Store, rel_components};
use crate::sys::fs::Judge;

/// What a walk does with an entry.
pub(crate) enum Verdict {
    /// Index it and what is inside.
    Enter(Meta),
    /// Index it, but don't look inside. Files, too.
    Leaf(Meta),
    /// Leave it out, and everything inside.
    Skip,
    /// Its metadata can't be read.
    Unreadable,
}

/// The parts of the config that affect what a walk yields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WalkSettings {
    pub include_hidden: bool,
    pub respect_ignore_files: bool,
    pub extra_ignores: Vec<String>,
    /// The user's home folder, where macOS has folders that need special treatment.
    pub home: Option<PathBuf>,
    /// Folders to index without opening them: macOS would ask the user, or has refused.
    pub closed: Vec<PathBuf>,
    /// Folders guarded by macOS that Sauron may open. The other guarded ones stay closed even if
    /// `closed` doesn't have them.
    pub open: Vec<PathBuf>,
}

impl WalkSettings {
    pub(crate) fn from_config(cfg: &FileIndexConfig, home: Option<PathBuf>) -> Self {
        Self {
            include_hidden: cfg.include_hidden,
            respect_ignore_files: cfg.respect_ignore_files,
            extra_ignores: cfg.extra_ignores.clone(),
            home,
            closed: Vec::new(),
            open: Vec::new(),
        }
    }

    /// Whether `dir`, a folder in the index root `root` or the root itself, can only be reached
    /// through a folder that must stay closed.
    pub(crate) fn is_closed(&self, root: &Path, dir: &Path) -> bool {
        // A closed folder above the root doesn't count: the root in it was opened separately.
        self.closed.iter().any(|c| rel_components(root, c).is_some() && rel_components(c, dir).is_some())
    }

    /// A configured builder for a walk of `start`, which is the index root `root` or a folder in
    /// it. A walk started deep inside a root sees the same rules as the full walk: the patterns of
    /// the configuration are relative to the root, and ignore rules from `.gitignore`/`.ignore`/
    /// `.sauronignore` files in `start`'s *ancestors* are honoured too (`parents(true)`).
    fn builder(&self, root: &Path, start: &Path, threads: usize) -> WalkBuilder {
        #[cfg(target_os = "macos")]
        let mut b = {
            // See `LineUp`.
            let mut b = WalkBuilder::new("-");
            (1..threads).for_each(|_| _ = b.add("-"));
            b.add(crate::sys::fs::walkable(start));
            b
        };
        #[cfg(not(target_os = "macos"))]
        let mut b = WalkBuilder::new(start);
        b.threads(threads)
            .hidden(!self.include_hidden)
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
        if let Some(ov) = self.overrides(root_in(root, start)) {
            b.overrides(ov);
        }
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

/// The part of `start`'s path that is the index root `root`, spelled as in `start`. File-system events
/// can report a path in another case (or with other accents) than the configuration has it, and the
/// `ignore` crate only recognises the exact spelling.
fn root_in<'a>(root: &Path, start: &'a Path) -> &'a Path {
    let depth = rel_components(root, start).map_or(0, |below| below.len());
    start.ancestors().nth(depth).unwrap_or(start)
}

/// One discovered entry.
pub(crate) struct Item {
    pub path: PathBuf,
    pub meta: Meta,
}

impl Item {
    /// The name's [`name_key`].
    pub(crate) fn key(&self) -> String {
        name_key(&self.path.file_name().unwrap_or_default().to_string_lossy())
    }
}

/// Progress/cancellation shared with the walk.
pub(crate) struct WalkProgress {
    pub cancel: AtomicBool,
    pub errors: AtomicUsize,
}

impl WalkProgress {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self { cancel: AtomicBool::new(false), errors: AtomicUsize::new(0) })
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What one walk is to do, apart from the ignore rules.
struct Walk<'a> {
    settings: &'a WalkSettings,
    /// The index root, for the rules that are relative to it.
    root: &'a Path,
    /// Where to start: the root or a folder in it.
    start: &'a Path,
    threads: usize,
    /// Only list what is directly in `start`, and of that only the names with these keys.
    listing: Option<Option<HashSet<String>>>,
    progress: Arc<WalkProgress>,
}

/// How a walk ended.
struct Outcome {
    start_is_dir: bool,
}

impl Walk<'_> {
    /// Runs the walk and passes every entry to `found`, on the walker's threads and in no particular
    /// order, except that a directory comes before its contents. Blocks until the walk is finished,
    /// or `progress.cancel` is set.
    fn run(self, found: impl Fn(Item) + Send + Sync + 'static) -> Outcome {
        let mut b = self.settings.builder(self.root, self.start, self.threads);
        let judge = Judge::new(self.settings, self.start, self.listing.is_some());
        let progress = self.progress.clone();
        let names = self.listing.clone().flatten();
        if self.listing.is_some() {
            b.max_depth(Some(1));
        }
        // `ignore` calls this once for every entry that its rules let pass.
        b.filter_entry(move |e| {
            if progress.cancel.load(Ordering::Relaxed) {
                return false;
            }
            if names.as_ref().is_some_and(|names| !names.contains(&name_key(&e.file_name().to_string_lossy()))) {
                return false;
            }
            let (meta, enter) = match judge.verdict(e) {
                Verdict::Enter(meta) => (meta, true),
                Verdict::Leaf(meta) => (meta, false),
                Verdict::Skip => return false,
                Verdict::Unreadable => {
                    progress.errors.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
            };
            found(Item { path: e.path().to_path_buf(), meta });
            enter
        });
        let mut visitors = VisitorBuilder {
            progress: self.progress,
            start_is_dir: Arc::new(AtomicBool::new(false)),
            #[cfg(target_os = "macos")]
            line_up: Arc::new(crate::sys::fs::LineUp::new(self.threads)),
        };
        b.build_parallel().visit(&mut visitors);
        Outcome { start_is_dir: visitors.start_is_dir.load(Ordering::Relaxed) }
    }
}

/// Counts errors and stops the walk; the entries themselves are taken care of by the filter.
#[derive(Clone)]
struct VisitorBuilder {
    progress: Arc<WalkProgress>,
    start_is_dir: Arc<AtomicBool>,
    #[cfg(target_os = "macos")]
    line_up: Arc<crate::sys::fs::LineUp>,
}

impl<'s> ignore::ParallelVisitorBuilder<'s> for VisitorBuilder {
    fn build(&mut self) -> Box<dyn ignore::ParallelVisitor + 's> {
        Box::new(self.clone())
    }
}

impl ignore::ParallelVisitor for VisitorBuilder {
    fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
        #[cfg(target_os = "macos")]
        if entry.as_ref().is_ok_and(DirEntry::is_stdin) {
            self.line_up.arrive();
        }
        if self.progress.cancel.load(Ordering::Relaxed) {
            return WalkState::Quit;
        }
        match entry {
            Ok(e) => {
                if e.depth() == 0 && e.file_type().is_some_and(|t| t.is_dir()) {
                    self.start_is_dir.store(true, Ordering::Relaxed);
                }
            }
            Err(err) => {
                self.progress.errors.fetch_add(1, Ordering::Relaxed);
                log::debug!("walk error: {err}");
            }
        }
        WalkState::Continue
    }
}

const BATCH: usize = 256;
/// More than there are walker threads, so that they rarely share a buffer.
const BUFFERS: usize = 16;

/// Gathers the entries found by the walker's threads into batches for a channel.
struct Batches {
    buffers: [Mutex<Vec<Item>>; BUFFERS],
    tx: SyncSender<Vec<Item>>,
}

impl Batches {
    fn new(tx: SyncSender<Vec<Item>>) -> Self {
        Self { buffers: std::array::from_fn(|_| Mutex::new(Vec::with_capacity(BATCH))), tx }
    }

    fn push(&self, item: Item) {
        static THREADS: AtomicUsize = AtomicUsize::new(0);
        thread_local!(static SLOT: usize = THREADS.fetch_add(1, Ordering::Relaxed) % BUFFERS);
        let full = {
            let mut buffer = lock(&self.buffers[SLOT.with(|s| *s)]);
            buffer.push(item);
            if buffer.len() < BATCH {
                return;
            }
            std::mem::replace(&mut *buffer, Vec::with_capacity(BATCH))
        };
        // The receiver only disappears on shutdown; dropping the batch is then fine.
        let _ = self.tx.send(full);
    }

    fn flush(&self) {
        for buffer in &self.buffers {
            let rest = std::mem::take(&mut *lock(buffer));
            if !rest.is_empty() {
                let _ = self.tx.send(rest);
            }
        }
    }
}

/// Walks an index root in parallel, sending batches of items to `tx`.
/// Blocks until the walk is finished or cancelled.
pub(crate) fn walk_into(settings: &WalkSettings, root: &Path, tx: SyncSender<Vec<Item>>, progress: Arc<WalkProgress>) {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    let batches = Arc::new(Batches::new(tx));
    let sink = batches.clone();
    Walk { settings, root, start: root, threads, listing: None, progress }.run(move |item| sink.push(item));
    batches.flush();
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
            if item.meta.dir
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
            crate::sys::fs::enter_background_mode();
            for root in roots {
                if walker_progress.cancel.load(Ordering::Relaxed) {
                    break;
                }
                if walker_settings.is_closed(root, root) {
                    continue;
                }
                walk_into(&walker_settings, root, tx.clone(), walker_progress.clone());
            }
            crate::sys::fs::leave_background_mode();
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

/// Lists the direct children of `dir` (the index root `root` or a folder in it) through the ignore
/// rules, returning what the index should contain for it. With `only`, children whose
/// [`name_key`] is not in the set are skipped. `None` if `dir` is not a readable directory.
pub(crate) fn list_dir(
    settings: &WalkSettings,
    root: &Path,
    dir: &Path,
    only: Option<HashSet<String>>,
) -> Option<Vec<Item>> {
    let progress = WalkProgress::new();
    let found = Arc::new(Mutex::new(Vec::new()));
    let sink = found.clone();
    let walk = Walk { settings, root, start: dir, threads: 1, listing: Some(only), progress: progress.clone() };
    let outcome = walk.run(move |item| lock(&sink).push(item));
    let items = std::mem::take(&mut *lock(&found));
    if !outcome.start_is_dir {
        return None;
    }
    let failed = progress.errors.load(Ordering::Relaxed) > 0;
    if failed && items.is_empty() && std::fs::read_dir(dir).is_err() {
        return None;
    }
    Some(items)
}

/// Walks a newly discovered folder in the index root `root` and waits for the result, collecting at
/// most `limit` items (so they can be inserted under a lock afterwards). Stops early when `cancel` is
/// set.
pub(crate) fn walk_subtree(
    settings: &WalkSettings,
    root: &Path,
    dir: &Path,
    limit: usize,
    cancel: &Arc<AtomicBool>,
) -> Vec<Item> {
    let progress = WalkProgress::new();
    let found = Arc::new(Mutex::new(Vec::new()));
    let (sink, stop, cancel) = (found.clone(), progress.clone(), cancel.clone());
    let walk = Walk { settings, root, start: dir, threads: 1, listing: None, progress };
    walk.run(move |item| {
        let mut items = lock(&sink);
        items.push(item);
        if items.len() >= limit || cancel.load(Ordering::Relaxed) {
            stop.cancel.store(true, Ordering::Relaxed);
        }
    });
    std::mem::take(&mut *lock(&found))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ROOT_BIT;
    use crate::testutil::abs;
    use std::fs;

    fn settings() -> WalkSettings {
        WalkSettings { respect_ignore_files: true, ..WalkSettings::default() }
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
            if cfg!(windows) { "AppData/Local/x.dat" } else { "site-packages/x.dat" },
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
        assert!(!n.contains(&"AppData".into()) && !n.contains(&"site-packages".into()));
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
            ..WalkSettings::default()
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
        let listed = list_dir(&s, r, &r.join("proj"), None).unwrap();
        let mut ln: Vec<&str> = listed.iter().map(|i| i.path.file_name().unwrap().to_str().unwrap()).collect();
        ln.sort();
        assert_eq!(ln, vec!["src"], "build/ is gitignored, .gitignore itself is hidden");
        assert!(list_dir(&s, r, &r.join("proj").join("src").join("a.rs"), None).is_none());
        assert!(list_dir(&s, r, &r.join("nope"), None).is_none());
        let only: HashSet<String> = ["build".to_string(), "zzz".to_string()].into_iter().collect();
        assert!(list_dir(&s, r, &r.join("proj"), Some(only)).unwrap().is_empty());
        let only: HashSet<String> = ["a.rs".to_string()].into_iter().collect();
        assert_eq!(list_dir(&s, r, &r.join("proj").join("src"), Some(only)).unwrap().len(), 1);

        let mut store = Store::new(vec![r.to_path_buf()]);
        store.upsert(ROOT_BIT, "proj", &crate::store::tests::dir(), 1);
        let items = walk_subtree(&s, r, &r.join("proj"), usize::MAX, &Arc::default());
        assert_eq!(items.len(), 4, "src, a.rs, deep, b.rs");
        let mut c = Collector::new(&mut store);
        items.into_iter().for_each(|i| c.insert(i));
        assert_eq!(c.orphans(), 0);
        assert!(store.find_path(&r.join("proj").join("src").join("deep").join("b.rs")).is_some());
        assert_eq!(walk_subtree(&s, r, &r.join("proj"), 2, &Arc::default()).len(), 2);
        assert!(walk_subtree(&s, r, &r.join("proj"), usize::MAX, &Arc::new(AtomicBool::new(true))).len() <= 1);
    }

    /// Rules with a slash are relative to the index root (or the folder of the ignore file), wherever a
    /// walk starts.
    #[test]
    fn rules_with_a_slash_apply_to_partial_walks() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        for p in ["Downloads/old/x.zip", "Downloads/new.zip", "Downloads/Downloads/old/y.zip", "Videos/raw/clip.mp4", "Videos/z.mp4"] {
            mk(r, p);
        }
        fs::write(r.join(".sauronignore"), "/Videos/raw/\n").unwrap();
        let s = WalkSettings { extra_ignores: vec!["Downloads/old/".into()], ..settings() };
        let all = names(&scan(r, &s));
        assert_eq!(all, ["Downloads", "Downloads", "Videos", "new.zip", "old", "y.zip", "z.mp4"]);

        let sorted = |items: Vec<Item>| {
            let below = |i: Item| i.path.components().skip(r.components().count()).collect::<PathBuf>();
            let mut v: Vec<String> = items.into_iter().map(|i| below(i).to_str().unwrap().replace('\\', "/")).collect();
            v.sort();
            v
        };
        let list = |dir: PathBuf| sorted(list_dir(&s, r, &dir, None).unwrap());
        let walk = |dir: PathBuf| sorted(walk_subtree(&s, r, &dir, usize::MAX, &Arc::default()));
        assert_eq!(list(r.join("Downloads")), ["Downloads/Downloads", "Downloads/new.zip"]);
        assert_eq!(list(r.join("Videos")), ["Videos/z.mp4"]);
        assert_eq!(
            walk(r.join("Downloads")),
            ["Downloads/Downloads", "Downloads/Downloads/old", "Downloads/Downloads/old/y.zip", "Downloads/new.zip"]
        );
        assert_eq!(walk(r.join("Videos")), ["Videos/z.mp4"]);

        // The watcher may report a path in another spelling than the root has in the configuration.
        let odd_root = PathBuf::from(r.to_str().unwrap().to_uppercase());
        let listed = list_dir(&s, &odd_root, &r.join("Downloads"), None).unwrap();
        assert_eq!(sorted(listed), ["Downloads/Downloads", "Downloads/new.zip"]);
        assert_eq!(root_in(&abs("r"), &abs("R/a/b")), abs("R"));
        assert_eq!(root_in(&abs("r"), &abs("r")), abs("r"));
        assert_eq!(root_in(&abs(""), &abs("a/b")), abs(""));
    }

    #[test]
    fn what_is_in_a_closed_folder_is_closed() {
        let s = WalkSettings { closed: vec![abs("me/Documents"), abs("disk")], ..settings() };
        for (root, dir) in [("me", "me/documents"), ("me", "me/Documents/a/b"), ("me/Documents", "me/Documents"), ("disk", "disk/a")] {
            assert!(s.is_closed(&abs(root), &abs(dir)), "{dir} in {root}");
        }
        // A root inside a closed folder was asked for by name.
        for (root, dir) in [("me", "me"), ("me", "me/Documents2"), ("me/Documents/Work", "me/Documents/Work/a")] {
            assert!(!s.is_closed(&abs(root), &abs(dir)), "{dir} in {root}");
        }
    }

    #[test]
    fn collector_handles_children_before_parents() {
        let root = abs("r");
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

    /// What macOS adds to the rules.
    #[cfg(target_os = "macos")]
    mod macos {
        use super::*;
        use crate::sys::fs::is_unasked;
        use crate::sys::fs::tests::{hide, is_quiet};
        use std::os::unix::fs::{PermissionsExt, symlink};

        /// Every indexed path below the root, sorted; folders that were entered or could be end in `/`.
        fn paths(root: &Path, store: &Store) -> Vec<String> {
            let live = store.entries().iter().enumerate().filter(|(_, e)| e.is_live());
            let mut v: Vec<String> = live
                .map(|(i, e)| {
                    let path = store.full_path(i as u32);
                    let rel = path.strip_prefix(root).unwrap().to_str().unwrap().to_owned();
                    if e.is_walked() { rel + "/" } else { rel }
                })
                .collect();
            v.sort();
            v
        }

        #[test]
        fn packages_are_single_entries_and_never_opened() {
            let t = tempfile::tempdir().unwrap();
            let r = t.path();
            mk(r, "Trip.photoslibrary/originals/1.jpg");
            mk(r, "tools/Tool.app/Contents/MacOS/tool");
            mk(r, "Letter.pages");
            // Opening it would fail, and count as an error.
            let shut = r.join("Trip.photoslibrary");
            fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
            let scanned = full_scan(&[r.to_path_buf()], &settings(), WalkProgress::new(), |_| {});
            let listed = list_dir(&settings(), r, r, None).unwrap();
            let subtree = walk_subtree(&settings(), r, r, usize::MAX, &Arc::default());
            fs::set_permissions(&shut, fs::Permissions::from_mode(0o700)).unwrap();

            let (store, report) = scanned.unwrap();
            assert_eq!(report.errors, 0);
            assert_eq!(paths(r, &store), ["Letter.pages", "Trip.photoslibrary", "tools/", "tools/Tool.app"]);
            let Some(Node::Entry(i)) = store.find_path(&shut) else { panic!() };
            assert!(!store.entry(i).is_dir());
            assert_eq!(store.entry(i).known_size(), None);
            assert_eq!((listed.len(), subtree.len()), (3, 4));
            // A package that is a root was asked for.
            assert_eq!(paths(&r.join("tools/Tool.app"), &scan(&r.join("tools/Tool.app"), &settings())).len(), 3);
        }

        #[test]
        fn the_library_and_closed_folders_are_not_entered() {
            let t = tempfile::tempdir().unwrap();
            let home = t.path();
            for p in [
                "Library/Caches/x", "Documents/a.txt", "Documents/Library/book.txt", "Music/Music/song.mp3",
                "Library/Mobile Documents/com~apple~CloudDocs/plan.txt",
            ] {
                mk(home, p);
            }
            let open = ["Documents", "Music/Music", "Library/Mobile Documents/com~apple~CloudDocs"].map(|f| home.join(f));
            let mut s = WalkSettings { home: Some(home.to_path_buf()), open: open.to_vec(), ..settings() };
            assert_eq!(
                paths(home, &scan(home, &s)),
                ["Documents/", "Documents/Library/", "Documents/Library/book.txt", "Documents/a.txt", "Music/",
                    "Music/Music/", "Music/Music/song.mp3"],
                "only ~/Library is the library"
            );
            // Closed folders are there, but not what is inside, and `is_walked` knows.
            s.closed = vec![home.join("documents"), home.join("Music/Music")];
            let store = scan(home, &s);
            assert_eq!(paths(home, &store), ["Documents", "Music/", "Music/Music"]);
            let Some(Node::Entry(i)) = store.find_path(&home.join("Documents")) else { panic!() };
            assert!(store.entry(i).is_dir(), "it still is a folder");
            assert!(list_dir(&s, home, home, None).unwrap().iter().any(|i| i.path.ends_with("Documents") && i.meta.closed));

            // Without an answer from macOS a guarded folder isn't opened either.
            s.closed.clear();
            s.open.pop();
            s.open.pop();
            assert_eq!(
                paths(home, &scan(home, &s)),
                ["Documents/", "Documents/Library/", "Documents/Library/book.txt", "Documents/a.txt", "Music/", "Music/Music"]
            );
            let unasked = |s: &WalkSettings| -> Vec<PathBuf> {
                let items = walk_subtree(s, home, home, usize::MAX, &Arc::default());
                items.into_iter().filter(|i| is_unasked(i, s)).map(|i| i.path).collect()
            };
            assert_eq!(unasked(&s), [home.join("Music/Music")]);
            s.closed = vec![home.join("Music/Music")];
            assert_eq!(unasked(&s), Vec::<PathBuf>::new(), "known to be closed");
            s.open = open.to_vec();

            // iCloud Drive is a root of its own. A closed root yields nothing, the others go on.
            s.closed.clear();
            let roots = [home.to_path_buf(), home.join("Library/Mobile Documents")];
            let count = |s: &WalkSettings| full_scan(&roots, s, WalkProgress::new(), |_| {}).unwrap().0.live();
            assert_eq!(count(&s), 9);
            s.closed = vec![roots[1].clone()];
            assert_eq!(count(&s), 7);
        }

        #[test]
        fn hidden_entries() {
            let t = tempfile::tempdir().unwrap();
            let r = t.path();
            for p in ["seen.txt", "flagged.txt", "Flagged/inside.txt", ".dot", ".DS_Store", "._seen.txt", "Icon\r", "Icon"] {
                mk(r, p);
            }
            hide(&r.join("flagged.txt"));
            hide(&r.join("Flagged"));
            assert_eq!(paths(r, &scan(r, &settings())), ["Icon", "seen.txt"]);
            let all = WalkSettings { include_hidden: true, ..settings() };
            assert_eq!(
                paths(r, &scan(r, &all)),
                [".dot", "Flagged/", "Flagged/inside.txt", "Icon", "flagged.txt", "seen.txt"],
                "the system's own files stay out"
            );
        }

        #[test]
        fn links_are_not_followed_except_for_the_root() {
            let t = tempfile::tempdir().unwrap();
            let r = t.path().join("real");
            mk(&r, "folder/file.txt");
            symlink("folder", r.join("link")).unwrap();
            symlink("..", r.join("folder/up")).unwrap();
            symlink("gone", r.join("broken")).unwrap();
            let expected = ["broken", "folder/", "folder/file.txt", "folder/up", "link"];
            assert_eq!(paths(&r, &scan(&r, &settings())), expected);
            let link = t.path().join("root");
            symlink(&r, &link).unwrap();
            assert_eq!(paths(&link, &scan(&link, &settings())), expected);
            assert_eq!(list_dir(&settings(), &link, &link, None).unwrap().len(), 3);
        }

        #[test]
        fn names_are_found_in_both_encodings() {
            let t = tempfile::tempdir().unwrap();
            mk(t.path(), "Cafe\u{301}/Men\u{fc}.txt");
            let only = HashSet::from([name_key("CAF\u{c9}")]);
            let listed = list_dir(&settings(), t.path(), t.path(), Some(only)).unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].path, t.path().join("Cafe\u{301}"));
            let store = scan(t.path(), &settings());
            assert!(store.find_path(&t.path().join("caf\u{e9}/menu\u{308}.TXT")).is_some());
        }

        /// The kernel must know before a thread reads its first folder that it may not download
        /// anything on the thread's behalf.
        #[test]
        fn all_walker_threads_are_quiet_from_the_start() {
            let t = tempfile::tempdir().unwrap();
            for i in 0..300 {
                mk(t.path(), &format!("d{}/e{i}/f.txt", i % 20));
            }
            for (threads, rounds) in [(8, 20), (1, 5)] {
                for _ in 0..rounds {
                    let loud = Arc::new(AtomicUsize::new(0));
                    let seen = Arc::new(AtomicUsize::new(0));
                    let (counter, all) = (loud.clone(), seen.clone());
                    let walk = Walk {
                        settings: &settings(),
                        root: t.path(),
                        start: t.path(),
                        threads,
                        listing: None,
                        progress: WalkProgress::new(),
                    };
                    walk.run(move |_| {
                        all.fetch_add(1, Ordering::Relaxed);
                        if !is_quiet() {
                            counter.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                    assert_eq!((loud.load(Ordering::Relaxed), seen.load(Ordering::Relaxed)), (0, 620));
                }
            }
        }
    }
}
