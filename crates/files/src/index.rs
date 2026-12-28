//! The [`FileIndex`] handle: owns the indexer thread, the file watcher and the
//! recent-files worker; exposes non-blocking queries.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use notify::{Config as NotifyConfig, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

use crate::cache;
use crate::config::FileIndexConfig;
use crate::names::{name_key, path_key};
use crate::search::{self, FileHit};
use crate::store::{Node, Store, locate_in, rel_components};
use crate::sys::recent::{RecentThread, read_recent_until};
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
    /// macOS: folders below the roots that are indexed as entries but not opened, because macOS
    /// guards them. Always empty on Windows. Known once a scan has started.
    pub locked: Vec<LockedFolder>,
}

/// A folder whose contents aren't searched because macOS guards it, see [`IndexStatus::locked`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockedFolder {
    pub path: PathBuf,
    pub reason: LockReason,
}

/// Why a [`LockedFolder`] isn't searched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockReason {
    /// Opening it could make macOS ask the user, and
    /// [`FileIndexConfig::protected_folders`] doesn't allow that yet.
    NotAsked,
    /// The folder didn't open in time, most likely because macOS is showing its question right now
    /// (or it is on a network disk that doesn't respond). A new scan starts when that is over.
    Waiting,
    /// The user has said no, or the folder belongs to somebody else. macOS doesn't ask twice; the
    /// user can change their mind in System Settings → Privacy & Security → Files & Folders.
    Denied,
}

enum Cmd {
    Rescan,
    SetConfig(FileIndexConfig),
    Changed(Vec<PathBuf>),
    /// Changes were lost, below these folders if there are any.
    Overflow(Vec<PathBuf>),
    /// A root was moved, deleted or unmounted; the watcher may be blind now.
    #[cfg(target_os = "macos")]
    RootChanged,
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
/// How long macOS may collect events before it passes them on. The home folder includes `~/Library`,
/// where something is written all the time; without this, each write would wake Sauron up.
#[cfg(target_os = "macos")]
const FSEVENTS_LATENCY: Duration = Duration::from_secs(1);

struct RecentCache {
    hits: Arc<Vec<FileHit>>,
    at: Option<Instant>,
    limit: usize,
    refreshing: bool,
}

struct Shared {
    store: RwLock<Store>,
    config: Mutex<FileIndexConfig>,
    /// The normalised roots of `config`.
    roots: Mutex<Vec<PathBuf>>,
    locked: Mutex<Vec<LockedFolder>>,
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
    shutdown: Arc<AtomicBool>,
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
    fn new(config: FileIndexConfig, home: Option<PathBuf>, cmd_tx: Sender<Cmd>, recent_tx: Sender<RecentCmd>) -> Self {
        let roots = config.normalized_roots(home.as_deref());
        Self {
            store: RwLock::new(Store::new(roots.clone())),
            config: Mutex::new(config),
            roots: Mutex::new(roots),
            locked: Mutex::new(Vec::new()),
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
            shutdown: Arc::new(AtomicBool::new(false)),
            threads: Mutex::new(Vec::new()),
        }
    }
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
        Self::start(config, crate::sys::fs::home_dir())
    }

    /// [`spawn`](Self::spawn) for tests: another folder plays the part of the user's home folder, so
    /// that a test neither depends on the real one nor asks what the user has been working on. (On
    /// Windows recent files still come from `%APPDATA%`.)
    #[doc(hidden)]
    pub fn spawn_with_home(config: FileIndexConfig, home: &Path) -> FileIndex {
        Self::start(config, Some(home.to_path_buf()))
    }

    fn start(config: FileIndexConfig, home: Option<PathBuf>) -> FileIndex {
        let (cmd_tx, cmd_rx) = channel();
        let (recent_tx, recent_rx) = channel();
        let shared = Arc::new(Shared::new(config, home, cmd_tx, recent_tx));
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

    /// Recently used files (Explorer's Recent folder; on macOS what Spotlight knows about the home
    /// folder), newest first. Served from a snapshot refreshed in the background (at most every
    /// 10 s, on demand); the first call after startup may return an empty list until the worker has
    /// its answer (~50 ms, on macOS up to ~200 ms).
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
            roots: lock(&self.shared.roots).clone(),
            error: lock(&self.shared.error).clone(),
            locked: lock(&self.shared.locked).clone(),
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
            let name = name_key(&name.to_string_lossy());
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

/// Watches the roots. The second value is false if not all of them could be watched.
fn start_watcher(
    roots: &[PathBuf],
    tx: Sender<Cmd>,
    shared: &Shared,
) -> (Option<RecommendedWatcher>, bool) {
    #[cfg(target_os = "macos")]
    let noise = Noise::new(roots, shared.home.as_deref());
    let handler = move |res: notify::Result<notify::Event>| {
        #[cfg(target_os = "macos")]
        let res = match res {
            Ok(ev) if ev.info() == Some("root changed") => {
                let _ = tx.send(Cmd::RootChanged);
                return;
            }
            Ok(mut ev) if !ev.paths.is_empty() => {
                ev.paths.retain(|p| !noise.contains(p));
                if ev.paths.is_empty() {
                    return;
                }
                Ok(ev)
            }
            res => res,
        };
        let _ = match res {
            Ok(ev) if ev.need_rescan() => tx.send(Cmd::Overflow(ev.paths)),
            Ok(ev) => tx.send(Cmd::Changed(ev.paths)),
            Err(e) => tx.send(Cmd::WatchError(e.to_string())),
        };
    };
    let cfg = NotifyConfig::default().with_event_kinds(EventKindMask::CORE);
    #[cfg(target_os = "macos")]
    let cfg = cfg.with_fsevent_latency(FSEVENTS_LATENCY);
    let mut w = match RecommendedWatcher::new(handler, cfg) {
        Ok(w) => w,
        Err(e) => {
            shared.set_error(format!("file watcher unavailable: {e}"));
            return (None, false);
        }
    };
    let mut complete = true;
    for r in roots {
        if let Err(e) = w.watch(r, RecursiveMode::Recursive) {
            shared.set_error(format!("cannot watch {}: {e}", r.display()));
            complete = false;
        }
    }
    (Some(w), complete)
}

/// Events nobody is interested in, recognised on the watcher's thread. FSEvents always reports a
/// whole tree, and most of what happens in a home folder happens in `~/Library`, which isn't indexed.
/// This is only about speed: events for unknown folders come to nothing anyway.
#[cfg(target_os = "macos")]
struct Noise {
    library: Option<PathBuf>,
    /// The roots inside the library.
    except: Vec<PathBuf>,
}

#[cfg(target_os = "macos")]
impl Noise {
    fn new(roots: &[PathBuf], home: Option<&Path>) -> Self {
        let library = home.map(crate::sys::places::library);
        let (inside, outside): (Vec<_>, Vec<_>) =
            roots.iter().cloned().partition(|r| library.as_ref().is_some_and(|l| r.starts_with(l)));
        Self { library: library.filter(|_| !outside.is_empty()), except: inside }
    }

    fn contains(&self, path: &Path) -> bool {
        self.library.as_ref().is_some_and(|l| path.starts_with(l))
            // "Something happened below `~/Library`" can mean such a root as well.
            && !self.except.iter().any(|r| path.starts_with(r) || r.starts_with(path))
    }
}

/// Whether a folder in which changes were lost matters to the index: its contents are indexed, or it
/// contains a root. Without a folder, everything may have changed.
fn matters(store: &Store, folders: &[PathBuf]) -> bool {
    let contains_a_root = |f: &PathBuf| {
        store.roots().iter().any(|r| rel_components(f, r).is_some())
            // FSEvents only reports folders that have to do with a root. One that isn't below any is
            // above one, maybe under its real name (`/private/var` for `/var`).
            || !store.roots().iter().any(|r| rel_components(r, f).is_some())
    };
    let is_walked = |f: &PathBuf| matches!(store.find_path(f), Some(Node::Entry(i)) if store.entry(i).is_walked());
    folders.is_empty() || folders.iter().any(|f| contains_a_root(f) || is_walked(f))
}

struct Control {
    shared: Arc<Shared>,
    cfg: FileIndexConfig,
    settings: WalkSettings,
    roots: Vec<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    /// Start the watcher again before the next scan, because it doesn't see all the roots.
    rewatch: bool,
    #[cfg(target_os = "macos")]
    doorman: crate::sys::access::Doorman,
    pending: Pending,
    next_scan: Option<Instant>,
    dirty_since_save: bool,
}

fn control_loop(shared: Arc<Shared>, rx: Receiver<Cmd>) {
    #[cfg(target_os = "macos")]
    crate::sys::fs::quiet_thread();
    let mut c = Control::new(shared.clone());
    c.load_cache();
    c.start_watcher();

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
            Some(Cmd::Overflow(folders)) => {
                if matters(&read(&shared.store), &folders) {
                    log::info!("file index: watcher buffer overflowed, scheduling rescan");
                    c.pending.clear();
                    c.next_scan = Some(Instant::now() + Duration::from_secs(2));
                }
            }
            #[cfg(target_os = "macos")]
            Some(Cmd::RootChanged) => {
                log::info!("file index: a root was moved or deleted, scheduling rescan");
                c.pending.clear();
                c.rewatch = true;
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
    fn new(shared: Arc<Shared>) -> Self {
        let cfg = lock(&shared.config).clone();
        let roots = lock(&shared.roots).clone();
        Self {
            settings: WalkSettings::from_config(&cfg, shared.home.clone()),
            roots,
            shared,
            cfg,
            watcher: None,
            rewatch: false,
            #[cfg(target_os = "macos")]
            doorman: crate::sys::access::Doorman::new(),
            pending: Pending::default(),
            next_scan: Some(Instant::now()),
            dirty_since_save: false,
        }
    }

    /// Identifies what the current configuration indexes, for the cache.
    fn fingerprint(&self) -> u64 {
        self.cfg.fingerprint(self.shared.home.as_deref())
    }

    fn start_watcher(&mut self) {
        // The old one first: FSEvents limits the number of watched paths per process.
        self.watcher = None;
        let (watcher, complete) = start_watcher(&self.roots, self.shared.cmd_tx.clone(), &self.shared);
        self.watcher = watcher;
        // On macOS a root can come back, when a disk is connected. Windows keeps its watcher.
        self.rewatch = cfg!(target_os = "macos") && !complete;
    }

    /// Finds out which folders macOS keeps closed. Opens the ones that the user has agreed to, on
    /// another thread, because macOS may ask the user first.
    #[cfg(target_os = "macos")]
    fn check_access(&mut self) {
        let tx = self.shared.cmd_tx.clone();
        let late = move || _ = tx.send(Cmd::Rescan);
        let access = self.doorman.check(&self.cfg, &self.roots, self.shared.home.as_deref(), late);
        for l in &access.locked {
            log::debug!("file index: {} stays closed: {:?}", l.path.display(), l.reason);
        }
        self.settings.closed = access.locked.iter().map(|l| l.path.clone()).collect();
        self.settings.open = access.open;
        *lock(&self.shared.locked) = access.locked;
    }

    fn load_cache(&mut self) {
        let Some(dir) = &self.cfg.cache_dir else { return };
        let t = Instant::now();
        match cache::load(dir, self.fingerprint()) {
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
                cache::encode(&s.compacted(), self.fingerprint(), SystemTime::now())
            } else {
                cache::encode(&s, self.fingerprint(), SystemTime::now())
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
        let home = self.shared.home.as_deref();
        let new_roots = new.normalized_roots(home);
        let rescan = self.cfg.needs_rescan(&new, home);
        let roots_changed = new_roots != self.roots;
        let interval_changed = new.rescan_interval != self.cfg.rescan_interval;
        *lock(&self.shared.config) = new.clone();
        self.cfg = new;
        // The folders found closed stay closed until the scan has checked them again.
        let WalkSettings { closed, open, .. } = std::mem::take(&mut self.settings);
        self.settings = WalkSettings { closed, open, ..WalkSettings::from_config(&self.cfg, self.shared.home.clone()) };
        self.roots = new_roots;
        *lock(&self.shared.roots) = self.roots.clone();
        if roots_changed {
            self.start_watcher();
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
        if self.roots.is_empty() {
            self.shared.set_error("no valid roots to index");
            return;
        }
        if self.rewatch {
            self.start_watcher();
        }
        self.shared.progress.store(0, Ordering::Relaxed);
        self.shared.indexing.store(true, Ordering::Release);
        #[cfg(target_os = "macos")]
        self.check_access();
        let shared = &self.shared;
        let progress = WalkProgress::new();
        *lock(&shared.scan_progress) = Some(progress.clone());
        if shared.shutdown.load(Ordering::Acquire) {
            // Requested before there was anything to cancel.
            progress.cancel.store(true, Ordering::Relaxed);
        }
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
        // Whether a guarded folder has appeared that the last scan didn't know about.
        #[cfg(target_os = "macos")]
        let mut unasked = false;
        for (parent, names) in batch {
            if shared.shutdown.load(Ordering::Relaxed) {
                break;
            }
            let Some((root, _)) = locate_in(&self.roots, &parent) else { continue };
            let root = &self.roots[root];
            // The watcher reports changes there as well, but looking at them would open the folder,
            // and this thread would have to wait for the user's answer.
            if self.settings.is_closed(root, &parent) {
                continue;
            }
            // Only react below directories we know about: anything else is ignored or
            // not indexed, and its events are noise (e.g. a build writing into target/).
            let parent_node = {
                let s = read(&shared.store);
                match s.find_path(&parent) {
                    Some(n @ Node::Root(_)) => Some(n),
                    Some(n @ Node::Entry(i)) if s.entry(i).is_walked() => Some(n),
                    _ => None,
                }
            };
            let Some(parent_node) = parent_node else { continue };

            let Some(items) = list_dir(&self.settings, root, &parent, Some(names.clone())) else {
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
            #[cfg(target_os = "macos")]
            {
                unasked |= items.iter().any(|it| crate::sys::fs::is_unasked(it, &self.settings));
            }
            let present: HashMap<String, Item> = items.into_iter().map(|it| (it.key(), it)).collect();
            let mut new_dirs = Vec::new();
            {
                let mut s = write(&shared.store);
                for name in &names {
                    match present.get(name) {
                        Some(item) => {
                            let was_walked =
                                matches!(s.find_path(&item.path), Some(Node::Entry(i)) if s.entry(i).is_walked());
                            changed |= s.upsert_path(&item.path, &item.meta);
                            if item.meta.descendable() && !was_walked {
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
                let items = walk_subtree(&self.settings, root, &dir, SUBTREE_LIMIT, &shared.shutdown);
                #[cfg(target_os = "macos")]
                {
                    unasked |= items.iter().any(|it| crate::sys::fs::is_unasked(it, &self.settings));
                }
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
        #[cfg(target_os = "macos")]
        if unasked {
            // The scan goes through the doorman, and `IndexStatus::locked` gets to know the folder.
            log::info!("file index: a folder guarded by macOS has appeared, scheduling rescan");
            self.next_scan = Some(Instant::now() + Duration::from_secs(2));
        }
        changed
    }
}

// ---------------------------------------------------------------------------------------
// Recent-files thread (COM STA on Windows)
// ---------------------------------------------------------------------------------------

fn recent_loop(shared: Arc<Shared>, rx: Receiver<RecentCmd>) {
    let _prepared = RecentThread::new();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            RecentCmd::Shutdown => break,
            RecentCmd::Refresh(limit) => {
                let t = Instant::now();
                let hits = read_recent_until(limit, shared.home.as_deref(), &shared.shutdown);
                log::debug!("file index: {} recent files resolved in {:.1?}", hits.len(), t.elapsed());
                let mut c = lock(&shared.recent);
                c.hits = Arc::new(hits);
                c.at = Some(Instant::now());
                c.limit = limit;
                c.refreshing = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::{dir, file};
    use crate::testutil::abs;

    #[test]
    fn pending_groups_by_parent_and_orders_parents_first() {
        let roots = vec![abs("r")];
        let mut p = Pending::default();
        p.add(
            vec![
                abs("r/a/b/c.txt"),
                abs("r/A/B/D.txt"),
                abs("r/a/b"),
                abs("r"),       // a root itself: skipped
                abs("x/y.txt"), // outside: skipped
            ],
            &roots,
        );
        assert!(p.deadline().is_some());
        let batch = p.take();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].0, abs("r/a"));
        assert_eq!(batch[0].1, HashSet::from(["b".to_string()]));
        assert_eq!(batch[1].1, HashSet::from(["c.txt".to_string(), "d.txt".to_string()]));
        assert!(p.is_empty() && p.deadline().is_none());
    }

    #[test]
    #[cfg(windows)]
    fn pending_skips_other_drives() {
        let mut p = Pending::default();
        p.add(vec![PathBuf::from(r"D:\r\y.txt")], &[abs("r")]);
        assert!(p.is_empty());
    }

    #[test]
    fn lost_events_only_matter_in_indexed_folders() {
        // The second root is in a folder that isn't indexed itself.
        let mut s = Store::new(vec![abs("home/me"), abs("home/me/Library/Drive")]);
        s.upsert_path(&abs("home/me/code"), &dir());
        s.upsert_path(&abs("home/me/Documents"), &dir());
        s.upsert_path(&abs("home/me/Documents/a.txt"), &file(1, 1));
        s.upsert_path(&abs("home/me/Pictures"), &crate::meta::Meta { closed: true, ..dir() });
        assert!(matters(&s, &[]), "unknown where");
        for path in ["home/me", "home", "home/me/code", "home/me/documents", "home/me/Library", "private/home"] {
            assert!(matters(&s, &[abs(path)]), "{path}");
        }
        for path in ["home/me/code/target", "home/me/Documents/a.txt", "home/me/Pictures", "home/me/Library/Caches"] {
            assert!(!matters(&s, &[abs(path)]), "{path}");
        }
        assert!(matters(&s, &[abs("home/me/Pictures"), abs("home/me/code")]));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn events_in_the_library_are_noise() {
        let home = abs("Users/me");
        let drive = home.join("Library/Mobile Documents");
        let noise = Noise::new(&[home.clone(), drive.clone()], Some(&home));
        assert!(noise.contains(&home.join("Library/Caches/x")));
        assert!(!noise.contains(&home.join("Documents/x")));
        assert!(!noise.contains(&drive.join("com~apple~CloudDocs/x")));
        assert!(!noise.contains(&home.join("Library")), "the drive could be meant");
        assert!(Noise::new(std::slice::from_ref(&home), Some(&home)).contains(&home.join("Library")));
        assert!(!Noise::new(&[home.join("Library")], Some(&home)).contains(&home.join("Library/Fonts/x")));
        assert!(!Noise::new(&[home], None).contains(&drive));
    }

    /// The control thread's state without the thread, and without a watcher.
    fn control(config: FileIndexConfig, home: &Path) -> Control {
        let shared = Shared::new(config, Some(home.to_path_buf()), channel().0, channel().0);
        Control::new(Arc::new(shared))
    }

    /// What the watcher makes of changes to these paths.
    fn changes(c: &Control, paths: &[PathBuf]) -> Vec<(PathBuf, HashSet<String>)> {
        let mut pending = Pending::default();
        pending.add(paths.to_vec(), &c.roots);
        pending.take()
    }

    fn write_file(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    /// While macOS asks the user about a folder, whoever opens it has to wait for the answer.
    #[test]
    fn changes_in_a_closed_root_are_not_looked_at() {
        let t = tempfile::tempdir().unwrap();
        let (disk, other) = (t.path().join("disk"), t.path().join("other"));
        let files = [disk.join("new.txt"), disk.join("folder/deep.txt"), other.join("new.txt")];
        files.iter().for_each(|f| write_file(f));
        let mut c = control(
            FileIndexConfig { roots: vec![disk.clone(), other.clone()], ..Default::default() },
            &t.path().join("home"),
        );
        c.settings.closed = vec![disk.clone()];
        let batch = changes(&c, &[files[0].clone(), disk.join("folder"), files[2].clone()]);
        assert_eq!(batch.len(), 2);
        assert!(c.apply_changes(batch));
        let found = |c: &Control, path: &Path| read(&c.shared.store).find_path(path).is_some();
        assert!(found(&c, &files[2]), "the other root goes on");
        assert!(!found(&c, &files[0]) && !found(&c, &disk.join("folder")));

        // Once there is an answer, the same changes count.
        c.settings.closed.clear();
        assert!(c.apply_changes(changes(&c, &[files[0].clone(), disk.join("folder")])));
        assert!(files.iter().all(|f| found(&c, f)));
    }

    /// Folders macOS guards can appear while the index is running. They must go through the doorman,
    /// too, instead of being opened on the spot like any other new folder.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_guarded_folder_that_appears_is_left_to_the_doorman() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path();
        std::fs::create_dir_all(home.join("Library/CloudStorage")).unwrap();
        write_file(&home.join("Movies/trailer.mov"));
        let mut c = control(FileIndexConfig { roots: vec![home.to_path_buf()], ..Default::default() }, home);
        let found = |c: &Control, path: &str| read(&c.shared.store).find_path(&home.join(path)).is_some();
        let locked = |c: &Control| lock(&c.shared.locked).clone();
        let not_asked = |path: &str| LockedFolder { path: home.join(path), reason: LockReason::NotAsked };
        c.full_scan();
        c.next_scan = None;
        assert_eq!(locked(&c), [not_asked("Library/CloudStorage")]);

        // Without consent: the folder is listed, stays closed, and the next scan reports it.
        write_file(&home.join("Movies/TV/episode.mp4"));
        assert!(c.apply_changes(changes(&c, &[home.join("Movies/TV")])));
        assert!(found(&c, "Movies/TV") && !found(&c, "Movies/TV/episode.mp4"));
        assert!(c.next_scan.take().is_some(), "nobody would ever ask about it");
        c.full_scan();
        assert_eq!(locked(&c), [not_asked("Movies/TV"), not_asked("Library/CloudStorage")]);
        assert!(!found(&c, "Movies/TV/episode.mp4"));
        c.apply_changes(changes(&c, &[home.join("Movies/TV")]));
        assert!(c.next_scan.is_none(), "it is known now");

        // The same inside of a folder that is new itself.
        write_file(&home.join("Music/Music/Media/song.mp3"));
        assert!(c.apply_changes(changes(&c, &[home.join("Music")])));
        assert!(found(&c, "Music/Music") && !found(&c, "Music/Music/Media"));
        assert!(c.next_scan.take().is_some());

        // With consent: the scan has it opened by the doorman, and its contents are indexed.
        c.apply_config(FileIndexConfig { protected_folders: true, ..c.cfg.clone() });
        c.watcher = None;
        c.full_scan();
        c.next_scan = None;
        assert_eq!(locked(&c), []);
        assert!(found(&c, "Movies/TV/episode.mp4") && found(&c, "Music/Music/Media/song.mp3"));
        write_file(&home.join("Library/CloudStorage/Dropbox/plan.txt"));
        c.apply_changes(changes(&c, &[home.join("Library/CloudStorage/Dropbox")]));
        assert!(!found(&c, "Library/CloudStorage/Dropbox/plan.txt"));
        assert!(c.next_scan.take().is_some());
        c.full_scan();
        assert!(found(&c, "Library/CloudStorage/Dropbox/plan.txt"));
    }

    #[test]
    #[allow(dead_code)]
    fn handle_is_send_sync_clone() {
        fn assert_send_sync<T: Send + Sync + Clone>() {}
        assert_send_sync::<FileIndex>();
    }
}
