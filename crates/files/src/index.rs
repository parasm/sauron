//! The [`FileIndex`] handle: owns the indexer thread, the file watcher and the
//! recent-files worker; exposes non-blocking queries.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use notify::{Config as NotifyConfig, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

use crate::cache;
use crate::config::{FileIndexConfig, path_key};
use crate::search::{self, FileHit};
use crate::store::{Node, Store, locate_in};
use crate::walk::{Collector, Item, WalkProgress, WalkSettings, full_scan, list_dir, walk_subtree};

/// Snapshot of the indexer state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexStatus {
    /// A full scan is running (search still works on the previous index).
    pub indexing: bool,
    /// Live entries; while indexing, the running count of entries discovered so far.
    pub entries: usize,
    /// When the last full scan finished (`None` before the first one completes,
    /// even when a cached index was loaded).
    pub last_full_scan: Option<SystemTime>,
    /// The roots actually indexed (normalised, nested roots removed).
    pub roots: Vec<PathBuf>,
    /// Last error worth showing (watcher failure, unreadable root...). Cleared by a
    /// successful scan.
    pub error: Option<String>,
}

enum Cmd {
    Rescan,
    SetConfig(FileIndexConfig),
    Changed(Vec<PathBuf>),
    Overflow,
    WatchError(String),
    Shutdown,
}

enum RecentCmd {
    Refresh(usize),
    Shutdown,
}

/// How long the recent-files snapshot is served before a refresh is triggered.
const RECENT_TTL: Duration = Duration::from_secs(10);
/// File-system events are coalesced until this much quiet time...
const DEBOUNCE_QUIET: Duration = Duration::from_millis(300);
/// ...or this long since the first event of the batch.
const DEBOUNCE_MAX: Duration = Duration::from_secs(2);
/// Upper bound on entries added from one newly created directory (anything bigger is
/// picked up by the next full scan).
const SUBTREE_LIMIT: usize = 250_000;

struct RecentCache {
    hits: Arc<Vec<FileHit>>,
    at: Option<Instant>,
    limit: usize,
    refreshing: bool,
}

struct Shared {
    store: RwLock<Store>,
    config: Mutex<FileIndexConfig>,
    home: Option<PathBuf>,
    generation: AtomicU64,
    indexing: AtomicBool,
    progress: AtomicUsize,
    last_full_scan: Mutex<Option<SystemTime>>,
    error: Mutex<Option<String>>,
    scan_progress: Mutex<Option<Arc<WalkProgress>>>,
    cmd_tx: Sender<Cmd>,
    recent_tx: Sender<RecentCmd>,
    recent: Mutex<RecentCache>,
    shutdown: AtomicBool,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn read<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}
fn write<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn set_error(&self, msg: impl Into<String>) {
        let msg = msg.into();
        log::warn!("file index: {msg}");
        *lock(&self.error) = Some(msg);
    }
    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }
}

/// Handle to the background file index. Cheap to clone; all methods return within a few
/// milliseconds (search within its own budget) and never touch the file system on the
/// caller's thread. Call [`FileIndex::shutdown`] before exiting to stop the worker
/// threads and flush the cache.
#[derive(Clone)]
pub struct FileIndex {
    shared: Arc<Shared>,
}

impl FileIndex {
    /// Starts the indexer. Loads the cache (if `cache_dir` is set) so search works
    /// immediately, starts watching the roots, then runs a full scan in the background.
    pub fn spawn(config: FileIndexConfig) -> FileIndex {
        let (cmd_tx, cmd_rx) = channel();
        let (recent_tx, recent_rx) = channel();
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let shared = Arc::new(Shared {
            store: RwLock::new(Store::new(config.normalized_roots())),
            config: Mutex::new(config),
            home,
            generation: AtomicU64::new(0),
            indexing: AtomicBool::new(false),
            progress: AtomicUsize::new(0),
            last_full_scan: Mutex::new(None),
            error: Mutex::new(None),
            scan_progress: Mutex::new(None),
            cmd_tx,
            recent_tx,
            recent: Mutex::new(RecentCache { hits: Arc::new(Vec::new()), at: None, limit: 0, refreshing: false }),
            shutdown: AtomicBool::new(false),
            threads: Mutex::new(Vec::new()),
        });
        let mut threads = Vec::new();
        let s = shared.clone();
        match std::thread::Builder::new().name("sauron-files-index".into()).spawn(move || control_loop(s, cmd_rx)) {
            Ok(h) => threads.push(h),
            Err(e) => shared.set_error(format!("cannot start indexer thread: {e}")),
        }
        let s = shared.clone();
        match std::thread::Builder::new().name("sauron-files-recent".into()).spawn(move || recent_loop(s, recent_rx)) {
            Ok(h) => threads.push(h),
            Err(e) => shared.set_error(format!("cannot start recent-files thread: {e}")),
        }
        *lock(&shared.threads) = threads;
        let index = FileIndex { shared };
        index.recent(30); // warm the recent-files cache
        index
    }

    /// Fuzzy-searches file and folder names. Empty/blank queries return nothing.
    /// Blocks only for the duration of the ranking (< 30 ms for 300k entries in release).
    pub fn search(&self, query: &str, limit: usize) -> Vec<FileHit> {
        let store = read(&self.shared.store);
        search::search(&store, query, limit, self.shared.home.as_deref())
    }

    /// Recently used files (Explorer's Recent folder), newest first. Served from a
    /// snapshot refreshed in the background (at most every 10 s, on demand); the first
    /// call after startup may return an empty list until the worker has resolved the
    /// shortcuts (~50 ms).
    pub fn recent(&self, limit: usize) -> Vec<FileHit> {
        let mut c = lock(&self.shared.recent);
        let stale = c.at.is_none_or(|t| t.elapsed() > RECENT_TTL) || limit > c.limit;
        if stale && !c.refreshing && !self.shared.shutdown.load(Ordering::Relaxed) {
            c.refreshing = true;
            let want = limit.max(c.limit).max(30);
            let _ = self.shared.recent_tx.send(RecentCmd::Refresh(want));
        }
        c.hits.iter().take(limit).cloned().collect()
    }

    /// Current state (never blocks for long).
    pub fn status(&self) -> IndexStatus {
        let live = read(&self.shared.store).live();
        let indexing = self.shared.indexing.load(Ordering::Acquire);
        let entries = if indexing { live.max(self.shared.progress.load(Ordering::Relaxed)) } else { live };
        IndexStatus {
            indexing,
            entries,
            last_full_scan: *lock(&self.shared.last_full_scan),
            roots: lock(&self.shared.config).normalized_roots(),
            error: lock(&self.shared.error).clone(),
        }
    }

    /// The active configuration.
    pub fn config(&self) -> FileIndexConfig {
        lock(&self.shared.config).clone()
    }

    /// Requests a full rescan (runs in the background; search keeps working meanwhile).
    pub fn rescan(&self) {
        let _ = self.shared.cmd_tx.send(Cmd::Rescan);
    }

    /// Replaces the configuration. Changing roots or ignore rules triggers a rescan;
    /// changing roots also restarts the watcher.
    pub fn set_config(&self, config: FileIndexConfig) {
        let _ = self.shared.cmd_tx.send(Cmd::SetConfig(config));
    }

    /// Bumps whenever the searchable index changes (scan finished, file created, deleted,
    /// renamed or modified). Poll it to know when to re-run a query.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// Stops the watcher and worker threads, cancelling any scan in progress, and saves
    /// the cache if it is dirty. Blocks until the threads have exited (normally well
    /// under 100 ms). Safe to call more than once; other clones become inert.
    pub fn shutdown(&self) {
        if self.shared.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(p) = lock(&self.shared.scan_progress).as_ref() {
            p.cancel.store(true, Ordering::Relaxed);
        }
        let _ = self.shared.cmd_tx.send(Cmd::Shutdown);
        let _ = self.shared.recent_tx.send(RecentCmd::Shutdown);
        let threads = std::mem::take(&mut *lock(&self.shared.threads));
        for t in threads {
            let _ = t.join();
        }
    }
}

impl std::fmt::Debug for FileIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileIndex").field("status", &self.status()).field("generation", &self.generation()).finish()
    }
}

// ---------------------------------------------------------------------------------------
// Control thread
// ---------------------------------------------------------------------------------------

/// Coalesced file-system changes, grouped by parent directory.
#[derive(Default)]
struct Pending {
    dirs: HashMap<String, (PathBuf, HashSet<String>)>,
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Pending {
    fn add(&mut self, paths: Vec<PathBuf>, roots: &[PathBuf]) {
        let now = Instant::now();
        for p in paths {
            // Only paths strictly below a root have a parent we can re-list.
            if !locate_in(roots, &p).is_some_and(|(_, comps)| !comps.is_empty()) {
                continue;
            }
            let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else { continue };
            let name = name.to_string_lossy().to_lowercase();
            self.dirs.entry(path_key(parent)).or_insert_with(|| (parent.to_path_buf(), HashSet::new())).1.insert(name);
            self.first.get_or_insert(now);
            self.last = Some(now);
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let (first, last) = (self.first?, self.last?);
        Some((first + DEBOUNCE_MAX).min(last + DEBOUNCE_QUIET))
    }

    fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    /// Drains the batch, shallowest directories first (parents before children).
    fn take(&mut self) -> Vec<(PathBuf, HashSet<String>)> {
        let mut v: Vec<_> = std::mem::take(&mut self.dirs).into_values().collect();
        v.sort_by_key(|(p, _)| p.components().count());
        self.first = None;
        self.last = None;
        v
    }
}

fn start_watcher(roots: &[PathBuf], tx: Sender<Cmd>, shared: &Shared) -> Option<RecommendedWatcher> {
    let handler = move |res: notify::Result<notify::Event>| {
        let _ = match res {
            Ok(ev) if ev.need_rescan() => tx.send(Cmd::Overflow),
            Ok(ev) => tx.send(Cmd::Changed(ev.paths)),
            Err(e) => tx.send(Cmd::WatchError(e.to_string())),
        };
    };
    let cfg = NotifyConfig::default().with_event_kinds(EventKindMask::CORE);
    let mut w = match RecommendedWatcher::new(handler, cfg) {
        Ok(w) => w,
        Err(e) => {
            shared.set_error(format!("file watcher unavailable: {e}"));
            return None;
        }
    };
    for r in roots {
        if let Err(e) = w.watch(r, RecursiveMode::Recursive) {
            shared.set_error(format!("cannot watch {}: {e}", r.display()));
        }
    }
    Some(w)
}

struct Control {
    shared: Arc<Shared>,
    cfg: FileIndexConfig,
    settings: WalkSettings,
    roots: Vec<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    pending: Pending,
    next_scan: Option<Instant>,
    dirty_since_save: bool,
}

fn control_loop(shared: Arc<Shared>, rx: Receiver<Cmd>) {
    let cfg = lock(&shared.config).clone();
    let mut c = Control {
        settings: WalkSettings::from_config(&cfg),
        roots: cfg.normalized_roots(),
        shared: shared.clone(),
        cfg,
        watcher: None,
        pending: Pending::default(),
        next_scan: Some(Instant::now()),
        dirty_since_save: false,
    };
    c.load_cache();
    c.watcher = start_watcher(&c.roots, shared.cmd_tx.clone(), &shared);

    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }
        let deadline = match (c.next_scan, c.pending.deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let msg = match deadline {
            Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };
        match msg {
            Some(Cmd::Shutdown) => break,
            Some(Cmd::Rescan) => c.next_scan = Some(Instant::now()),
            Some(Cmd::Overflow) => {
                log::info!("file index: watcher buffer overflowed, scheduling rescan");
                c.pending.clear();
                c.next_scan = Some(Instant::now() + Duration::from_secs(2));
            }
            Some(Cmd::WatchError(e)) => shared.set_error(format!("file watcher: {e}")),
            Some(Cmd::Changed(paths)) => c.pending.add(paths, &c.roots),
            Some(Cmd::SetConfig(new)) => c.apply_config(new),
            None => {}
        }
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }
        if !c.pending.is_empty() && c.pending.deadline().is_some_and(|d| d <= Instant::now()) {
            let batch = c.pending.take();
            if c.apply_changes(batch) {
                c.dirty_since_save = true;
            }
        }
        if c.next_scan.is_some_and(|t| t <= Instant::now()) {
            c.next_scan = None;
            c.full_scan();
            if !c.cfg.rescan_interval.is_zero() {
                c.next_scan = Some(Instant::now() + c.cfg.rescan_interval);
            }
        }
    }
    drop(c.watcher.take());
    if c.dirty_since_save {
        c.save_cache();
    }
    log::debug!("file index: control thread stopped");
}

impl Control {
    fn load_cache(&mut self) {
        let Some(dir) = &self.cfg.cache_dir else { return };
        let t = Instant::now();
        match cache::load(dir, self.cfg.fingerprint()) {
            Some((store, saved)) if store.roots() == self.roots.as_slice() => {
                let n = store.live();
                *write(&self.shared.store) = store;
                self.shared.bump();
                let age = SystemTime::now().duration_since(saved).unwrap_or_default();
                log::info!("file index: loaded {n} cached entries in {:.1?} (cache age {:.0?})", t.elapsed(), age);
            }
            Some(_) => log::info!("file index: cache roots differ, ignoring cache"),
            None => log::debug!("file index: no usable cache"),
        }
    }

    fn save_cache(&mut self) {
        let Some(dir) = &self.cfg.cache_dir else { return };
        let t = Instant::now();
        let bytes = {
            let s = read(&self.shared.store);
            if s.dead_ratio() > 0.0 {
                cache::encode(&s.compacted(), self.cfg.fingerprint(), SystemTime::now())
            } else {
                cache::encode(&s, self.cfg.fingerprint(), SystemTime::now())
            }
        };
        match cache::write(dir, &bytes) {
            Ok(()) => {
                self.dirty_since_save = false;
                log::debug!("file index: cache saved ({} KB) in {:.1?}", bytes.len() / 1024, t.elapsed());
            }
            Err(e) => log::warn!("file index: cannot write cache in {}: {e}", dir.display()),
        }
    }

    fn apply_config(&mut self, new: FileIndexConfig) {
        let new_roots = new.normalized_roots();
        let rescan = self.cfg.needs_rescan(&new);
        let roots_changed = new_roots != self.roots;
        let interval_changed = new.rescan_interval != self.cfg.rescan_interval;
        *lock(&self.shared.config) = new.clone();
        self.cfg = new;
        self.settings = WalkSettings::from_config(&self.cfg);
        self.roots = new_roots;
        if roots_changed {
            self.watcher = start_watcher(&self.roots, self.shared.cmd_tx.clone(), &self.shared);
            self.pending.clear();
            *write(&self.shared.store) = Store::new(self.roots.clone());
            self.shared.bump();
            self.load_cache();
        }
        if rescan {
            self.next_scan = Some(Instant::now());
        } else if interval_changed {
            let base = lock(&self.shared.last_full_scan).is_some();
            self.next_scan = match (self.cfg.rescan_interval.is_zero(), base) {
                (true, _) => self.next_scan.filter(|t| *t <= Instant::now()),
                (false, true) => Some(Instant::now() + self.cfg.rescan_interval),
                (false, false) => Some(Instant::now()),
            };
        }
    }

    fn full_scan(&mut self) {
        let shared = &self.shared;
        if self.roots.is_empty() {
            shared.set_error("no valid roots to index");
            return;
        }
        let progress = WalkProgress::new();
        *lock(&shared.scan_progress) = Some(progress.clone());
        shared.progress.store(0, Ordering::Relaxed);
        shared.indexing.store(true, Ordering::Release);
        let p = shared.clone();
        let result = full_scan(&self.roots, &self.settings, progress, move |n| p.progress.store(n, Ordering::Relaxed));
        *lock(&shared.scan_progress) = None;
        match result {
            Some((store, report)) => {
                log::info!(
                    "file index: {} entries in {:.1?} ({} errors, {} orphans, ~{} MB)",
                    report.entries,
                    report.elapsed,
                    report.errors,
                    report.orphans,
                    store.heap_bytes() / (1024 * 1024)
                );
                *write(&shared.store) = store;
                shared.bump();
                *lock(&shared.last_full_scan) = Some(SystemTime::now());
                *lock(&shared.error) = None;
                shared.indexing.store(false, Ordering::Release);
                self.save_cache();
            }
            None => {
                shared.indexing.store(false, Ordering::Release);
                log::info!("file index: scan cancelled");
            }
        }
    }

    /// Applies a batch of coalesced changes. Returns true if the index changed.
    fn apply_changes(&mut self, batch: Vec<(PathBuf, HashSet<String>)>) -> bool {
        let shared = &self.shared;
        let mut changed = false;
        for (parent, names) in batch {
            if shared.shutdown.load(Ordering::Relaxed) {
                break;
            }
            // Only react below directories we know about: anything else is ignored or
            // not indexed, and its events are noise (e.g. a build writing into target/).
            let parent_node = {
                let s = read(&shared.store);
                match s.find_path(&parent) {
                    Some(n @ Node::Root(_)) => Some(n),
                    Some(n @ Node::Entry(i)) if s.entry(i).is_dir() => Some(n),
                    _ => None,
                }
            };
            let Some(parent_node) = parent_node else { continue };

            let Some(items) = list_dir(&self.settings, &parent, Some(Arc::new(names.clone()))) else {
                // The directory itself is gone (or unreadable).
                if let Node::Entry(_) = parent_node {
                    let mut s = write(&shared.store);
                    if s.remove_path(&parent) {
                        s.sweep();
                        changed = true;
                    }
                }
                continue;
            };
            let present: HashMap<String, Item> =
                items.into_iter().map(|it| (it.path.file_name().unwrap_or_default().to_string_lossy().to_lowercase(), it)).collect();
            let mut new_dirs = Vec::new();
            {
                let mut s = write(&shared.store);
                for name in &names {
                    match present.get(name) {
                        Some(item) => {
                            let was_dir = matches!(s.find_path(&item.path), Some(Node::Entry(i)) if s.entry(i).is_dir());
                            changed |= s.upsert_path(&item.path, &item.meta);
                            if item.meta.descendable() && !was_dir {
                                new_dirs.push(item.path.clone());
                            }
                        }
                        None => changed |= s.remove_path(&parent.join(name)),
                    }
                }
                s.sweep();
            }
            // New directories (created, moved in, renamed): walk them outside the lock.
            for dir in new_dirs {
                let items = walk_subtree(&self.settings, &dir, SUBTREE_LIMIT, &shared.shutdown);
                if !items.is_empty() {
                    let mut s = write(&shared.store);
                    let mut c = Collector::new(&mut s);
                    for it in items {
                        c.insert(it);
                    }
                    changed |= c.changed;
                }
            }
        }
        if changed {
            shared.bump();
        }
        changed
    }
}

// ---------------------------------------------------------------------------------------
// Recent-files thread (COM STA)
// ---------------------------------------------------------------------------------------

fn recent_loop(shared: Arc<Shared>, rx: Receiver<RecentCmd>) {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if com.is_err() {
        log::warn!("file index: CoInitializeEx failed on recent-files thread: {com}");
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            RecentCmd::Shutdown => break,
            RecentCmd::Refresh(limit) => {
                let t = Instant::now();
                let hits = crate::recent::read_recent(limit, shared.home.as_deref());
                log::debug!("file index: {} recent files resolved in {:.1?}", hits.len(), t.elapsed());
                let mut c = lock(&shared.recent);
                c.hits = Arc::new(hits);
                c.at = Some(Instant::now());
                c.limit = limit;
                c.refreshing = false;
            }
        }
    }
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_groups_by_parent_and_orders_parents_first() {
        let roots = vec![PathBuf::from(r"C:\r")];
        let mut p = Pending::default();
        p.add(
            vec![
                PathBuf::from(r"C:\r\a\b\c.txt"),
                PathBuf::from(r"C:\r\A\B\D.txt"),
                PathBuf::from(r"C:\r\a\b"),
                PathBuf::from(r"C:\r"),       // a root itself: skipped
                PathBuf::from(r"D:\x\y.txt"), // outside: skipped
            ],
            &roots,
        );
        assert!(p.deadline().is_some());
        let batch = p.take();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].0, PathBuf::from(r"C:\r\a"));
        assert_eq!(batch[0].1, HashSet::from(["b".to_string()]));
        assert_eq!(batch[1].1, HashSet::from(["c.txt".to_string(), "d.txt".to_string()]));
        assert!(p.is_empty() && p.deadline().is_none());
    }

    #[test]
    #[allow(dead_code)]
    fn handle_is_send_sync_clone() {
        fn assert_send_sync<T: Send + Sync + Clone>() {}
        assert_send_sync::<FileIndex>();
    }
}
