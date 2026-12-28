//! The `ClipboardHistory` handle, its store thread and the monitor callback.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::capture::{Built, Captured, Content, RawCapture, Rules, build};
use crate::imaging::{Rgba, decode_png};
use crate::os::{self, Board, Monitor};
use crate::persist::{BlobKind, Disk, Payload};
use crate::storage::Storage;
use crate::store::{Fate, History, Record, Removal, to_ms};
use crate::vault::{KeySource, Vault};
use crate::{ClipEntry, ClipKind, ClipboardConfig, Error, PasteOptions, Result};

/// Thumbnails kept decoded in memory (most recently used); others are loaded from disk on demand.
const THUMB_CACHE: usize = 256;
/// Quiet time before a changed index is written.
const FLUSH_DELAY: Duration = Duration::from_millis(250);
/// How often retention is re-applied without any activity.
const PRUNE_EVERY: Duration = Duration::from_secs(15 * 60);
/// How long the end of a history waits for a key that is being fetched, to save what it has.
const UNLOCK_GRACE: Duration = Duration::from_secs(1);

/// What a history works with. The operating system modules say what that is ([`os::live_parts`],
/// [`os::detached_parts`]); tests bring their own.
pub(crate) struct Parts {
    pub board: Arc<Board>,
    /// Without a key nothing is read from or written to disk.
    pub keys: Option<Arc<dyn KeySource>>,
    pub monitor: bool,
}

enum Msg {
    Capture(RawCapture),
    Dirty,
    /// The key arrived, or didn't.
    Unlocked(Result<Box<dyn Vault>>),
    Stop,
}

struct State {
    history: History,
    config: ClipboardConfig,
    thumbs: HashMap<u64, Arc<Rgba>>,
    thumb_order: VecDeque<u64>,
    /// The entry made from what was on the clipboard at start-up, until it is copied again.
    seed: Option<u64>,
    /// There is a stored history, and it isn't loaded yet.
    loading: bool,
    /// Deletions to repeat on the stored history when it is loaded.
    pending: Vec<Removal>,
}

impl State {
    fn new(history: History, config: ClipboardConfig, loading: bool) -> Self {
        Self {
            history,
            config,
            thumbs: HashMap::new(),
            thumb_order: VecDeque::new(),
            seed: None,
            loading,
            pending: Vec::new(),
        }
    }

    /// Makes an entry the newest.
    fn touch(&mut self, id: u64, at_ms: u64, source_app: Option<String>) -> bool {
        if self.seed == Some(id) {
            self.seed = None;
        }
        self.history.touch(id, at_ms, source_app)
    }

    /// Applies retention and forgets the thumbnails of what is removed.
    fn prune(&mut self) -> Vec<Record> {
        let removed = self.history.prune(to_ms(SystemTime::now()), self.config.max_age, self.config.max_entries);
        for r in &removed {
            self.forget_thumb(r.id);
        }
        removed
    }

    fn cache_thumb(&mut self, id: u64, thumb: Arc<Rgba>) {
        if self.thumbs.insert(id, thumb).is_none() {
            self.thumb_order.push_back(id);
            while self.thumb_order.len() > THUMB_CACHE {
                if let Some(old) = self.thumb_order.pop_front() {
                    self.thumbs.remove(&old);
                }
            }
        }
    }

    fn forget_thumb(&mut self, id: u64) {
        if self.thumbs.remove(&id).is_some() {
            self.thumb_order.retain(|&i| i != id);
        }
    }
}

struct Shared {
    state: Mutex<State>,
    generation: AtomicU64,
    paused: AtomicBool,
    board: Arc<Board>,
    /// Memory until there is a key, then disk. Locked only to look or to switch, never together
    /// with a lock taken inside it.
    storage: Mutex<Arc<Storage>>,
    /// Why nothing is saved, if that is so.
    not_saved: Mutex<Option<String>>,
    tx: Mutex<Sender<Msg>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn storage(&self) -> Arc<Storage> {
        self.storage.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn not_saved(&self) -> MutexGuard<'_, Option<String>> {
        self.not_saved.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn delete_blobs(&self, records: &[Record]) {
        let storage = self.storage();
        for r in records.iter().filter(|r| r.has_blobs()) {
            storage.delete_blobs(r.id);
        }
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    fn mark_dirty(&self) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(Msg::Dirty);
        }
    }

    /// Bumps the generation and schedules an index write.
    fn changed(&self) {
        self.bump();
        self.mark_dirty();
    }
}

struct Inner {
    shared: Arc<Shared>,
    monitor: Option<Monitor>,
    store_thread: Option<JoinHandle<()>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Stop the monitor first so no capture arrives after the store thread is gone.
        self.monitor.take();
        if let Ok(tx) = self.shared.tx.lock() {
            let _ = tx.send(Msg::Stop);
        }
        if let Some(t) = self.store_thread.take() {
            let _ = t.join();
        }
    }
}

/// Handle to the clipboard history. Cheap to clone; the threads stop when the last clone drops.
///
/// Query methods take a short lock on the in-memory index and return copies, so they are safe to
/// call every frame. `full_text` and `image_rgba` may read (and decrypt) a file.
#[derive(Clone)]
pub struct ClipboardHistory {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ClipboardHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardHistory")
            .field("entries", &self.inner.shared.lock().history.len())
            .field("generation", &self.generation())
            .finish()
    }
}

impl ClipboardHistory {
    /// Loads the history from `config.data_dir`, starts the store thread and the clipboard
    /// monitor, and records the clipboard's current content (unless private or excluded).
    ///
    /// An unreadable index (different Windows user, damaged file) is moved aside and the
    /// history starts empty; the error is logged, not returned. On macOS, images and long texts are
    /// moved along with it.
    ///
    /// On macOS the stored entries appear a moment after this returns, since the key comes from the
    /// Keychain, where macOS may have to ask the user first; watch [`generation`](Self::generation).
    /// Without the key the history works, but only until Sauron quits, and the files are left as
    /// they are; [`notice`](Self::notice) says so.
    pub fn spawn(config: ClipboardConfig) -> Result<Self> {
        Self::spawn_with(config, os::live_parts())
    }

    pub(crate) fn spawn_with(config: ClipboardConfig, parts: Parts) -> Result<Self> {
        let Parts { board, mut keys, monitor } = parts;
        let mut storage = Storage::memory();
        // Ids that no stored entry has, in case entries are recorded before the stored ones are
        // loaded: those count up from 1, or from the time of an earlier start.
        let mut history = History::starting_at(to_ms(SystemTime::now()).max(1));
        if let Some(source) = keys.take_if(|k| k.is_instant()) {
            let disk = Disk::new(&config.data_dir, source.open()?)?;
            let index = disk.read_index().unwrap_or_else(|e| {
                log::warn!("clipboard: history index unreadable ({e}); starting a new one");
                if let Err(e) = disk.quarantine() {
                    log::warn!("clipboard: could not move unreadable index aside: {e}");
                }
                None
            });
            history = index.map_or_else(History::default, |i| History::from_records(i.entries, i.next_id));
            storage = Storage::Disk(disk);
        }
        let loading = keys.is_some() && Disk::has_index(&config.data_dir);
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(State::new(history, config, loading)),
            generation: AtomicU64::new(1),
            paused: AtomicBool::new(false),
            board,
            storage: Mutex::new(Arc::new(storage)),
            not_saved: Mutex::default(),
            tx: Mutex::new(tx),
        });
        // Apply retention to what was loaded; blobs of expired entries go on the store thread.
        let removed = shared.lock().prune();
        if !removed.is_empty() {
            log::info!("clipboard: {} entries expired", removed.len());
        }
        let store_shared = shared.clone();
        let store_thread = std::thread::Builder::new()
            .name("sauron-clipboard-store".into())
            .spawn(move || store_loop(store_shared, rx, keys))
            .map_err(|e| Error::Thread(e.to_string()))?;
        let mut inner = Inner { shared: shared.clone(), monitor: None, store_thread: Some(store_thread) };
        if monitor {
            let board = shared.board.clone();
            inner.monitor = Some(board.watch(move |seed| on_clipboard_update(&shared, seed))?);
        }
        Ok(Self { inner: Arc::new(inner) })
    }

    fn shared(&self) -> &Shared {
        &self.inner.shared
    }

    /// Bumps on every change (new entry, pin, rename, delete, config…); poll it to know when to
    /// refresh a cached list.
    pub fn generation(&self) -> u64 {
        self.shared().generation.load(Ordering::Acquire)
    }

    /// Something the user should know about this history: that it isn't saved, because the key in
    /// the Keychain can't be used, or that macOS doesn't let Sauron read the clipboard. A sentence
    /// or two to show as they are. `None` when all is well, and always on Windows.
    pub fn notice(&self) -> Option<String> {
        let shared = self.shared();
        shared.board.notice().map(String::from).or_else(|| shared.not_saved().clone())
    }

    /// Stops (`true`) or resumes recording. Pausing does not touch existing entries.
    pub fn pause(&self, paused: bool) {
        self.shared().paused.store(paused, Ordering::Relaxed);
    }

    /// True while recording is paused.
    pub fn is_paused(&self) -> bool {
        self.shared().paused.load(Ordering::Relaxed)
    }

    /// The current configuration.
    pub fn config(&self) -> ClipboardConfig {
        self.shared().lock().config.clone()
    }

    /// Replaces the configuration and applies retention at once. `data_dir` cannot change
    /// after `spawn` and is ignored here.
    pub fn set_config(&self, mut config: ClipboardConfig) {
        let shared = self.shared();
        let removed = {
            let mut st = shared.lock();
            config.data_dir = st.config.data_dir.clone();
            st.config = config;
            st.prune()
        };
        shared.delete_blobs(&removed);
        shared.changed();
    }

    /// All entries, newest first.
    pub fn entries(&self) -> Vec<ClipEntry> {
        self.shared().lock().history.newest(None, 0)
    }

    /// Fuzzy search over text, title, file names and source app; best match first.
    /// An empty query lists the newest entries. `limit == 0` means no limit.
    pub fn search(&self, query: &str, kind: Option<ClipKind>, limit: usize) -> Vec<ClipEntry> {
        self.shared().lock().history.search(query, kind, limit)
    }

    /// One entry by id.
    pub fn get(&self, id: u64) -> Option<ClipEntry> {
        self.shared().lock().history.get(id).map(Record::to_entry)
    }

    /// The complete text of a text entry (reads the encrypted payload for long entries).
    /// `None` for images, files and unknown ids.
    pub fn full_text(&self, id: u64) -> Option<String> {
        let (inline, payload) = {
            let st = self.shared().lock();
            let rec = st.history.get(id)?;
            (rec.text.clone()?, rec.payload)
        };
        if !payload {
            return Some(inline);
        }
        match self.read_payload(id) {
            Ok(p) => Some(p.text),
            Err(e) => {
                log::warn!("clipboard: payload of entry {id} unreadable ({e}); using the inline text");
                Some(inline)
            }
        }
    }

    fn read_payload(&self, id: u64) -> Result<Payload> {
        Payload::decode(&self.shared().storage().read_blob(id, BlobKind::Payload)?)
    }

    /// The full image of an image entry as straight RGBA `(width, height, pixels)`.
    /// Decrypts and decodes the stored PNG, so this can take tens of milliseconds for screenshots.
    pub fn image_rgba(&self, id: u64) -> Result<(u32, u32, Vec<u8>)> {
        let shared = self.shared();
        let is_image = shared.lock().history.get(id).map(|r| r.kind == ClipKind::Image);
        match is_image {
            Some(true) => {}
            Some(false) => return Err(Error::Image("entry is not an image".into())),
            None => return Err(Error::NotFound(id)),
        }
        let png = shared.storage().read_blob(id, BlobKind::Image)?;
        decode_png(&png).map(Rgba::into_tuple)
    }

    /// The thumbnail (≤ 256 px on the long side) of an image entry as straight RGBA.
    /// Served from memory for recent entries, else loaded from disk and cached.
    pub fn thumbnail_rgba(&self, id: u64) -> Option<(u32, u32, Vec<u8>)> {
        let shared = self.shared();
        {
            let st = shared.lock();
            let rec = st.history.get(id)?;
            if rec.kind != ClipKind::Image {
                return None;
            }
            if let Some(t) = st.thumbs.get(&id) {
                return Some((t.width, t.height, t.pixels.clone()));
            }
        }
        let thumb = shared
            .storage()
            .read_blob(id, BlobKind::Thumb)
            .and_then(|png| decode_png(&png))
            .map_err(|e| log::warn!("clipboard: thumbnail of entry {id} unreadable: {e}"))
            .ok()?;
        let thumb = Arc::new(thumb);
        let mut st = shared.lock();
        if st.history.get(id).is_some() {
            st.cache_thumb(id, thumb.clone());
        }
        Some((thumb.width, thumb.height, thumb.pixels.clone()))
    }

    /// Pins or unpins an entry. Pinned entries never expire and survive `clear(true)`.
    pub fn pin(&self, id: u64, pinned: bool) -> Result<()> {
        let shared = self.shared();
        let ok = shared.lock().history.set_pinned(id, pinned);
        if !ok {
            return Err(Error::NotFound(id));
        }
        shared.changed();
        Ok(())
    }

    /// Sets or clears (`None` / blank) the user-visible title of an entry.
    pub fn rename(&self, id: u64, title: Option<String>) -> Result<()> {
        let shared = self.shared();
        let ok = shared.lock().history.set_title(id, title);
        if !ok {
            return Err(Error::NotFound(id));
        }
        shared.changed();
        Ok(())
    }

    /// Deletes one entry and its files.
    pub fn delete(&self, id: u64) -> Result<()> {
        let shared = self.shared();
        let removed = {
            let mut st = shared.lock();
            st.forget_thumb(id);
            st.history.remove(id)
        };
        let Some(rec) = removed else { return Err(Error::NotFound(id)) };
        shared.delete_blobs(&[rec]);
        shared.changed();
        Ok(())
    }

    /// Deletes the unpinned entries copied within the last `window` (Raycast's
    /// "Delete entries from last 5 min…"). Returns how many were removed.
    pub fn delete_recent(&self, window: Duration) -> usize {
        let cutoff = to_ms(SystemTime::now()).saturating_sub(window.as_millis().min(u64::MAX as u128) as u64);
        self.remove_matching(Removal::Since(cutoff))
    }

    /// Deletes everything, or everything but the pinned entries.
    pub fn clear(&self, keep_pinned: bool) {
        self.remove_matching(Removal::All { keep_pinned });
    }

    fn remove_matching(&self, removal: Removal) -> usize {
        let shared = self.shared();
        let removed = {
            let mut st = shared.lock();
            if st.loading {
                st.pending.push(removal);
            }
            let removed = st.history.remove_where(|r| removal.applies_to(r));
            for r in &removed {
                st.forget_thumb(r.id);
            }
            removed
        };
        shared.delete_blobs(&removed);
        shared.changed();
        removed.len()
    }

    /// Puts an entry back on the clipboard with its original formats and makes it the newest entry.
    /// With `plain_text` only the text is written (images are unaffected).
    ///
    /// - Windows: text + HTML/RTF, image as PNG + DIB, files as `CF_HDROP` + their paths as text;
    /// - macOS: text + HTML/RTF, image as PNG (macOS converts it to TIFF where needed), files as
    ///   file URLs, each with its path as text.
    ///
    /// Runs on the calling thread: sub-millisecond for text, longer for large images (the PNG
    /// is decrypted and, on Windows, converted to a DIB).
    ///
    /// On macOS, a history made by [`spawn_detached`](Self::spawn_detached) refuses with
    /// `Error::Detached`: it never touches the clipboard.
    pub fn copy(&self, id: u64) -> Result<()> {
        self.copy_with(id, false)
    }

    fn copy_with(&self, id: u64, plain_text: bool) -> Result<()> {
        let shared = self.shared();
        let rec = shared.lock().history.get(id).cloned().ok_or(Error::NotFound(id))?;
        shared.board.write(id, &self.content(rec, plain_text)?)?;
        let now = to_ms(SystemTime::now());
        if shared.lock().touch(id, now, None) {
            shared.changed();
        }
        Ok(())
    }

    /// What an entry looks like on the clipboard.
    fn content(&self, rec: Record, plain_text: bool) -> Result<Content> {
        Ok(match rec.kind {
            ClipKind::Image => Content::Image(self.shared().storage().read_blob(rec.id, BlobKind::Image)?),
            ClipKind::Files => Content::Files { paths: rec.files, plain_text },
            _ => {
                let stored = rec.payload.then(|| self.read_payload(rec.id)).and_then(|payload| {
                    let unreadable = |e: &Error| {
                        log::warn!("clipboard: payload of entry {} unreadable ({e}); copying inline text", rec.id)
                    };
                    payload.inspect_err(unreadable).ok()
                });
                let inline = || Payload { text: rec.text.unwrap_or_default(), ..Default::default() };
                let mut payload = stored.unwrap_or_else(inline);
                if plain_text {
                    (payload.html, payload.rtf) = (None, None);
                }
                Content::Text(payload)
            }
        })
    }

    /// Copies the entry (see [`copy`](Self::copy)), brings `target_window` to the foreground
    /// (waiting a fraction of a second) and sends Ctrl+V, or ⌘V on macOS.
    ///
    /// Returns immediately after validating the entry and window; the clipboard write, focus
    /// change and keystroke run on a short-lived worker thread so the UI can hide itself at once.
    /// Call it *before* hiding the launcher window (while Sauron still holds the foreground), or
    /// right after. Problems on the worker are logged.
    ///
    /// On macOS pressing keys in other apps needs the Accessibility permission. Without it the entry
    /// is copied and `Error::PasteNotAllowed` returned, whose message says what to do.
    pub fn paste(&self, id: u64, options: PasteOptions) -> Result<()> {
        if self.get(id).is_none() {
            return Err(Error::NotFound(id));
        }
        let board = &self.shared().board;
        board.check_target(options.target_window)?;
        if let Err(e) = board.check_permission() {
            self.copy_with(id, options.plain_text)?;
            return Err(e);
        }
        let me = self.clone();
        std::thread::Builder::new()
            .name("sauron-clipboard-paste".into())
            .spawn(move || {
                if let Err(e) = me.copy_with(id, options.plain_text) {
                    log::warn!("clipboard: paste of entry {id} failed to copy: {e}");
                    return;
                }
                if let Err(e) = me.shared().board.paste(options.target_window) {
                    log::warn!("clipboard: entry {id} is on the clipboard but was not pasted: {e}");
                }
            })
            .map_err(|e| Error::Thread(e.to_string()))?;
        Ok(())
    }

    /// Feeds a synthetic capture through the store thread (tests and [`Self::add_text`]).
    pub(crate) fn inject(&self, raw: RawCapture) {
        if let Ok(tx) = self.shared().tx.lock() {
            let _ = tx.send(Msg::Capture(raw));
        }
    }

    /// A history with the store thread but **no clipboard monitor**: nothing is ever read
    /// from the system clipboard. For demos, screenshots and tests; fill it with [`Self::add_text`].
    ///
    /// On macOS it is entirely detached: it always starts empty and stays in memory, without
    /// looking at `data_dir` (which would need the key from the Keychain), and
    /// [`copy`](Self::copy) and [`paste`](Self::paste) refuse to write the clipboard.
    pub fn spawn_detached(config: ClipboardConfig) -> Result<Self> {
        Self::spawn_with(config, os::detached_parts())
    }

    /// Records `text` as if it had just been copied from `source_app` (an app name as in
    /// [`ClipEntry::source_app`]).
    /// Entries land asynchronously; watch [`Self::generation`] to know when.
    pub fn add_text(&self, text: &str, source_app: Option<&str>) {
        self.inject(RawCapture {
            text: Some(text.to_owned()),
            source_app: source_app.map(String::from),
            at: Some(SystemTime::now()),
            ..Default::default()
        });
    }
}

/// Runs on the monitor thread after each clipboard change. Returns true when the content isn't
/// complete yet and should be looked at again.
fn on_clipboard_update(shared: &Shared, seed: bool) -> bool {
    if shared.paused.load(Ordering::Relaxed) {
        return false;
    }
    let rules = {
        let config = &shared.lock().config;
        Rules { excluded_apps: config.excluded_apps.clone(), max_text_bytes: config.max_text_bytes }
    };
    let notice = shared.board.notice();
    let captured = shared.board.capture(&rules, seed);
    if shared.board.notice() != notice {
        shared.bump();
    }
    match captured {
        Captured::Content(raw) => {
            if let Ok(tx) = shared.tx.lock() {
                let _ = tx.send(Msg::Capture(raw));
            }
            false
        }
        Captured::Nothing => false,
        #[cfg(target_os = "macos")]
        Captured::Unsettled => true,
    }
}

/// The store thread: decodes captures, persists blobs, writes the index (debounced).
///
/// `keys` is where the key comes from if it takes time to get. It is fetched at once when there is
/// a stored history, else when there is something to save for the first time. Until then, and
/// when it can't be had, everything stays in memory.
fn store_loop(shared: Arc<Shared>, rx: Receiver<Msg>, mut keys: Option<Arc<dyn KeySource>>) {
    let mut unlocking = false;
    if shared.storage().disk().is_some() {
        cleanup_orphans(&shared);
    } else if shared.lock().loading {
        unlocking = unlock(&shared, keys.take());
    }
    let mut dirty_since: Option<Instant> = None;
    let mut next_prune = Instant::now() + PRUNE_EVERY;
    loop {
        let now = Instant::now();
        let wait = match dirty_since {
            Some(t) => (t + FLUSH_DELAY).saturating_duration_since(now),
            None => next_prune.saturating_duration_since(now),
        };
        match rx.recv_timeout(wait) {
            Ok(Msg::Capture(raw)) => {
                if ingest(&shared, raw) {
                    dirty_since.get_or_insert_with(Instant::now);
                }
            }
            Ok(Msg::Dirty) => {
                dirty_since.get_or_insert_with(Instant::now);
            }
            Ok(Msg::Unlocked(result)) => {
                unlocking = false;
                if unlocked(&shared, result) {
                    dirty_since.get_or_insert_with(Instant::now);
                }
            }
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                if dirty_since.is_some() || unlocking {
                    save_at_exit(&shared, &rx, unlocking || unlock(&shared, keys.take()));
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if dirty_since.is_some_and(|t| t.elapsed() >= FLUSH_DELAY) {
            if !flush(&shared) && !unlocking {
                unlocking = unlock(&shared, keys.take());
            }
            dirty_since = None;
        }
        if Instant::now() >= next_prune {
            next_prune = Instant::now() + PRUNE_EVERY;
            if prune(&shared) {
                dirty_since.get_or_insert_with(Instant::now);
            }
        }
    }
}

/// The last chance to save. When the key is only just being fetched, it gets a moment to arrive.
fn save_at_exit(shared: &Shared, rx: &Receiver<Msg>, unlocking: bool) {
    let deadline = Instant::now() + UNLOCK_GRACE;
    // Nothing to wait for if the stored history is all there is.
    let mut waiting = unlocking && {
        let st = shared.lock();
        st.history.len() > 0 || !st.pending.is_empty()
    };
    while waiting && let Ok(msg) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if let Msg::Unlocked(result) = msg {
            unlocked(shared, result);
            waiting = false;
        }
    }
    flush(shared);
}

/// Fetches the key on a thread of its own, since that may wait for the user. The thread is not
/// waited for either; it sends [`Msg::Unlocked`]. Returns whether that is to be expected.
fn unlock(shared: &Shared, keys: Option<Arc<dyn KeySource>>) -> bool {
    let (Some(keys), Ok(tx)) = (keys, shared.tx.lock().map(|tx| tx.clone())) else { return false };
    let thread = std::thread::Builder::new().name("sauron-clipboard-key".into()).spawn(move || {
        let _ = tx.send(Msg::Unlocked(keys.open()));
    });
    if let Err(e) = thread {
        stay_in_memory(shared, &Error::Thread(e.to_string()));
        return false;
    }
    true
}

/// The key arrived or not: moves to the disk, or settles for memory. Returns true when the index
/// has to be written.
fn unlocked(shared: &Shared, result: Result<Box<dyn Vault>>) -> bool {
    match result.and_then(|vault| attach(shared, vault)) {
        Ok(changed) => changed,
        Err(e) => {
            stay_in_memory(shared, &e);
            false
        }
    }
}

/// For the rest of the session. What is on disk isn't touched; it may be readable next time.
fn stay_in_memory(shared: &Shared, reason: &Error) {
    log::warn!("clipboard: the history is not saved in this session: {reason}");
    *shared.not_saved() = Some(format!(
        "Clipboard history isn't being saved: {reason}. New entries are kept until Sauron quits, and what was saved \
         earlier is left alone."
    ));
    {
        let mut st = shared.lock();
        st.loading = false;
        st.pending.clear();
    }
    shared.bump();
}

/// Moves the history from memory to `data_dir`: loads the stored entries and puts those of this
/// session in front of them. Returns whether the result differs from the stored index.
///
/// Runs on the store thread, the only one that adds entries. Others may delete and change some
/// in the meantime.
fn attach(shared: &Shared, vault: Box<dyn Vault>) -> Result<bool> {
    let dir = shared.lock().config.data_dir.clone();
    let disk = Disk::new(&dir, vault)?;
    let index = match disk.read_index() {
        Ok(index) => index,
        // The disk or the permissions are the problem, not the content: hands off.
        Err(e @ Error::Io(_)) => return Err(e),
        Err(e) => {
            log::warn!("clipboard: history index unreadable ({e}); starting a new one");
            disk.quarantine()?;
            None
        }
    };
    let had_index = index.is_some();
    let (mut stored, next_id) = index.map_or((Vec::new(), 1), |i| (i.entries, i.next_id));
    let stored_len = stored.len();

    let memory = shared.storage();
    let (mut plan, with_blobs) = {
        let mut st = shared.lock();
        let pending = std::mem::take(&mut st.pending);
        stored.retain(|r| !pending.iter().any(|p| p.applies_to(r)));
        let with_blobs: Vec<u64> = st.history.records().filter(|r| r.has_blobs()).map(|r| r.id).collect();
        (st.history.plan_merge(&stored, next_id, st.seed), with_blobs)
    };
    for id in with_blobs {
        let Some(Fate::Keep(new_id)) = plan.get(&id).copied() else { continue };
        for kind in BlobKind::ALL {
            // Not every entry has every kind.
            let Ok(blob) = memory.read_blob(id, kind) else { continue };
            if let Err(e) = disk.write_blob(new_id, kind, &blob) {
                log::warn!("clipboard: could not store an entry: {e}");
                plan.insert(id, Fate::Drop);
                break;
            }
        }
    }

    let changed = {
        let mut st = shared.lock();
        // Whatever was deleted while the blobs were written.
        let pending = std::mem::take(&mut st.pending);
        stored.retain(|r| !pending.iter().any(|p| p.applies_to(r)));
        let changed = !had_index || st.history.len() > 0 || stored.len() != stored_len;
        st.history.merge(stored, next_id, &plan);
        for (id, _) in plan.iter().filter(|(id, fate)| **fate != Fate::Keep(**id)) {
            st.forget_thumb(*id);
        }
        st.seed = None;
        st.loading = false;
        *shared.storage.lock().unwrap_or_else(|p| p.into_inner()) = Arc::new(Storage::Disk(disk));
        !st.prune().is_empty() || changed
    };
    // Also takes care of the blobs of everything that was dropped above.
    cleanup_orphans(shared);
    shared.bump();
    Ok(changed)
}

fn cleanup_orphans(shared: &Shared) {
    let storage = shared.storage();
    let Some(disk) = storage.disk() else { return };
    let live: HashSet<u64> = shared.lock().history.records().map(|r| r.id).collect();
    let n = disk.cleanup(&live);
    if n > 0 {
        log::info!("clipboard: removed {n} orphaned files");
    }
}

/// Applies retention; returns true when something was removed.
fn prune(shared: &Shared) -> bool {
    let removed = shared.lock().prune();
    shared.delete_blobs(&removed);
    if removed.is_empty() {
        false
    } else {
        shared.bump();
        true
    }
}

/// Decodes and stores one capture. Returns true when the index changed.
fn ingest(shared: &Shared, raw: RawCapture) -> bool {
    let max_text = shared.lock().config.max_text_bytes;
    let Some(Built { mut rec, payload, image, seed }) = build(raw, max_text) else { return false };
    let id = {
        let mut st = shared.lock();
        if let Some(dup) = st.history.find_duplicate(&rec) {
            if seed {
                return false;
            }
            st.touch(dup, rec.copied_at_ms, rec.source_app.take());
            drop(st);
            shared.bump();
            return true;
        }
        st.history.alloc_id()
    };
    rec.id = id;
    let storage = shared.storage();
    let written = (|| -> Result<()> {
        if let Some(p) = &payload {
            let bytes = p.encode();
            make_room(shared, &storage, bytes.len());
            storage.write_blob(id, BlobKind::Payload, &bytes)?;
        }
        if let Some(img) = &image {
            make_room(shared, &storage, img.png.len() + img.thumb_png.len());
            storage.write_blob(id, BlobKind::Image, &img.png)?;
            storage.write_blob(id, BlobKind::Thumb, &img.thumb_png)?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        log::warn!("clipboard: could not store a {:?} entry: {e}", rec.kind);
        storage.delete_blobs(id);
        return false;
    }
    let kind = rec.kind;
    let removed = {
        let mut st = shared.lock();
        st.history.push_front(rec);
        if seed {
            st.seed = Some(id);
        }
        if let Some(img) = image {
            st.cache_thumb(id, Arc::new(img.thumb));
        }
        st.prune()
    };
    shared.delete_blobs(&removed);
    log::debug!("clipboard: recorded a {kind:?} entry");
    shared.bump();
    true
}

/// In memory, space is limited: the oldest entries with blobs go until `bytes` fit.
fn make_room(shared: &Shared, storage: &Storage, bytes: usize) {
    while storage.is_full_for(bytes) {
        let mut st = shared.lock();
        let Some(old) = st.history.evict_oldest_with_blobs() else { return };
        st.forget_thumb(old.id);
        storage.delete_blobs(old.id);
    }
}

/// Writes the index. The records are cloned under the lock; encryption and I/O happen outside it.
/// Returns false when there is no disk to write to.
fn flush(shared: &Shared) -> bool {
    let storage = shared.storage();
    let Some(disk) = storage.disk() else { return false };
    let (next_id, records): (u64, Vec<Record>) = {
        let st = shared.lock();
        (st.history.next_id(), st.history.records().cloned().collect())
    };
    let result = Disk::encode_index(next_id, records.iter()).and_then(|json| disk.write_index(&json));
    if let Err(e) = result {
        log::warn!("clipboard: could not write the history index: {e}");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::tests::{image_capture, text_capture};
    use crate::persist::tests::TempDir;

    fn config(dir: &TempDir) -> ClipboardConfig {
        ClipboardConfig::new(&dir.0)
    }

    /// A handle with the store thread but no clipboard monitor (tests never touch the clipboard).
    #[cfg(windows)]
    fn spawn(cfg: ClipboardConfig) -> ClipboardHistory {
        ClipboardHistory::spawn_detached(cfg).expect("spawn")
    }

    /// The same, with a key that doesn't come from the Keychain, and with the stored history loaded.
    #[cfg(target_os = "macos")]
    fn spawn(cfg: ClipboardConfig) -> ClipboardHistory {
        let board = os::test_board(&os::FakeDesk::default()).0;
        let h = macos::spawn_on(cfg, board, os::Secrets::fixed(), false);
        macos::wait_until_loaded(&h);
        h
    }

    fn wait_for(h: &ClipboardHistory, gen_before: u64) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(5);
        while h.generation() == gen_before {
            assert!(Instant::now() < deadline, "store thread did not react");
            std::thread::sleep(Duration::from_millis(5));
        }
        h.generation()
    }

    fn add_text(h: &ClipboardHistory, text: &str) -> u64 {
        let g = h.generation();
        h.inject(text_capture(text));
        wait_for(h, g)
    }

    #[test]
    fn records_dedupes_and_persists() {
        let dir = TempDir::new("history");
        let h = spawn(config(&dir));
        assert!(h.entries().is_empty());
        add_text(&h, "first synthetic");
        add_text(&h, "https://example.org/second");
        let mut raw = text_capture("first synthetic");
        raw.source_app = Some("code.exe".into());
        let g = h.generation();
        h.inject(raw);
        wait_for(&h, g);

        let entries = h.entries();
        assert_eq!(entries.len(), 2, "duplicate must not add an entry");
        assert_eq!(entries[0].text.as_deref(), Some("first synthetic"));
        assert_eq!(entries[0].source_app.as_deref(), Some("code.exe"));
        assert_eq!(entries[1].kind, ClipKind::Link);
        let first_id = entries[0].id;
        let link_id = entries[1].id;

        h.pin(link_id, true).unwrap();
        h.rename(link_id, Some("Docs".into())).unwrap();
        assert!(matches!(h.pin(999, true), Err(Error::NotFound(999))));
        assert_eq!(h.get(link_id).unwrap().title.as_deref(), Some("Docs"));
        assert_eq!(h.full_text(first_id).as_deref(), Some("first synthetic"));
        assert_eq!(h.search("docs", None, 0).first().map(|e| e.id), Some(link_id));
        assert_eq!(h.search("", Some(ClipKind::Text), 0).len(), 1);
        drop(h);

        // Everything survives a restart, decrypted for the same user.
        let h = spawn(config(&dir));
        let entries = h.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, first_id);
        assert!(entries[1].pinned);
        assert_eq!(entries[1].title.as_deref(), Some("Docs"));
        // Ids keep increasing after a reload.
        let g = add_text(&h, "third");
        assert!(h.entries()[0].id > first_id);
        assert!(g > 1);
    }

    #[test]
    fn images_round_trip_through_disk() {
        let dir = TempDir::new("images");
        let h = spawn(config(&dir));
        let g = h.generation();
        h.inject(image_capture(700, 350));
        wait_for(&h, g);
        let e = &h.entries()[0];
        assert_eq!(e.kind, ClipKind::Image);
        assert_eq!(e.image.map(|m| (m.width, m.height)), Some((700, 350)));
        let id = e.id;
        let (tw, th, tp) = h.thumbnail_rgba(id).unwrap();
        assert_eq!((tw, th, tp.len()), (256, 128, 256 * 128 * 4));
        let (w, hh, px) = h.image_rgba(id).unwrap();
        assert_eq!((w, hh, px.len()), (700, 350, 700 * 350 * 4));
        assert!(h.full_text(id).is_none());
        // The same pixels again: deduped, not re-added.
        let g = h.generation();
        h.inject(image_capture(700, 350));
        wait_for(&h, g);
        assert_eq!(h.entries().len(), 1);
        drop(h);

        let h = spawn(config(&dir));
        // Thumbnail cache is cold after a restart: loaded from the encrypted blob.
        assert_eq!(h.thumbnail_rgba(id).map(|t| (t.0, t.1)), Some((256, 128)));
        assert!(matches!(h.image_rgba(42), Err(Error::NotFound(42))));
        h.delete(id).unwrap();
        assert!(h.thumbnail_rgba(id).is_none());
        assert!(h.image_rgba(id).is_err());
        let blobs = std::fs::read_dir(dir.0.join("blobs")).unwrap().count();
        assert_eq!(blobs, 0);
    }

    #[test]
    fn long_text_payload_and_full_text() {
        let dir = TempDir::new("payload");
        let h = spawn(config(&dir));
        let text = "lorem ".repeat(2000);
        add_text(&h, &text);
        let e = h.entries().remove(0);
        assert!(e.text.as_ref().unwrap().len() < text.len());
        assert_eq!(e.char_count, text.chars().count());
        assert!(!e.truncated);
        assert_eq!(h.full_text(e.id).as_deref(), Some(text.as_str()));
        drop(h);
        let h = spawn(config(&dir));
        assert_eq!(h.full_text(e.id).as_deref(), Some(text.as_str()));
    }

    #[test]
    fn retention_delete_recent_and_clear() {
        let dir = TempDir::new("retention");
        let mut cfg = config(&dir);
        cfg.max_entries = 3;
        let h = spawn(cfg.clone());
        for t in ["a", "b", "c", "d"] {
            add_text(&h, t);
        }
        let texts = |h: &ClipboardHistory| h.entries().into_iter().map(|e| e.text.unwrap()).collect::<Vec<_>>();
        assert_eq!(texts(&h), vec!["d", "c", "b"]);
        let b = h.entries()[2].id;
        h.pin(b, true).unwrap();
        cfg.max_entries = 2;
        h.set_config(cfg.clone());
        assert_eq!(texts(&h), vec!["d", "b"], "oldest unpinned entry is evicted first");
        assert_eq!(h.config().max_entries, 2);
        // Pinned entries never count as evictable, even below the cap.
        cfg.max_entries = 1;
        h.set_config(cfg.clone());
        assert_eq!(texts(&h), vec!["b"]);
        cfg.max_entries = 10;
        h.set_config(cfg.clone());
        add_text(&h, "d");
        // Everything was copied "just now"; pinned entries survive delete_recent.
        assert_eq!(h.delete_recent(Duration::from_secs(3600)), 1);
        assert_eq!(texts(&h), vec!["b"]);
        add_text(&h, "e");
        h.clear(true);
        assert_eq!(texts(&h), vec!["b"]);
        h.clear(false);
        assert!(h.entries().is_empty());
        drop(h);
        assert!(spawn(config(&dir)).entries().is_empty());
    }

    #[test]
    fn seed_capture_does_not_reorder() {
        let dir = TempDir::new("seed");
        let h = spawn(config(&dir));
        add_text(&h, "old");
        add_text(&h, "new");
        let mut raw = text_capture("old");
        raw.seed = true;
        h.inject(raw);
        // A seed duplicate changes nothing; give the store thread a moment, then check order.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(h.entries()[0].text.as_deref(), Some("new"));
        // A seed of unseen content is recorded.
        let mut raw = text_capture("fresh");
        raw.seed = true;
        let g = h.generation();
        h.inject(raw);
        wait_for(&h, g);
        assert_eq!(h.entries()[0].text.as_deref(), Some("fresh"));
    }

    #[test]
    fn paused_is_a_flag_only() {
        let dir = TempDir::new("pause");
        let h = spawn(config(&dir));
        assert!(!h.is_paused());
        h.pause(true);
        assert!(h.is_paused());
        let h2 = h.clone();
        h2.pause(false);
        assert!(!h.is_paused());
        assert!(matches!(h.paste(1, PasteOptions::default()), Err(Error::NotFound(1))));
        add_text(&h, "x");
        let id = h.entries()[0].id;
        let opts = PasteOptions { plain_text: false, target_window: Some(0x7FFF_FFF1) };
        assert!(matches!(h.paste(id, opts), Err(Error::InvalidWindow)));
    }

    #[test]
    fn corrupt_index_starts_fresh() {
        let dir = TempDir::new("fresh");
        std::fs::write(dir.0.join("history.idx"), b"SCH1nonsense").unwrap();
        let h = spawn(config(&dir));
        assert!(h.entries().is_empty());
        add_text(&h, "after");
        drop(h);
        assert_eq!(spawn(config(&dir)).entries().len(), 1);
    }

    #[test]
    fn deleting_reaches_stored_entries() {
        let dir = TempDir::new("clear");
        let h = spawn(config(&dir));
        add_text(&h, "synthetic");
        drop(h);
        let h = spawn(config(&dir));
        assert_eq!(h.delete_recent(Duration::from_secs(60)), 1);
        drop(h);
        assert!(spawn(config(&dir)).entries().is_empty());
        assert_eq!(spawn(config(&dir)).notice(), None);
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use super::*;
        use crate::ImageMeta;
        use crate::os::{FakeDesk, Secrets, test_board, test_vault};
        use sauron_mac::pasteboard::{HTML, Pasteboard, UTF8_TEXT};
        use std::path::Path;
        use std::sync::atomic::AtomicU32;

        /// A history on a private pasteboard, with a key from memory.
        pub fn spawn_on(cfg: ClipboardConfig, board: Arc<Board>, secrets: Secrets, monitor: bool) -> ClipboardHistory {
            let keys = os::StoredKey(Arc::new(secrets));
            ClipboardHistory::spawn_with(cfg, Parts { board, keys: Some(Arc::new(keys)), monitor }).expect("spawn")
        }

        fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        pub fn wait_until_loaded(h: &ClipboardHistory) {
            wait_until("the stored history is loaded", || !h.shared().lock().loading);
        }

        fn texts(h: &ClipboardHistory) -> Vec<String> {
            h.entries().into_iter().map(|e| e.text.unwrap_or(e.preview)).collect()
        }

        /// Everything in a folder, to see that nothing touched it.
        fn contents(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
            let mut all: Vec<_> = [dir.to_path_buf(), dir.join("blobs")]
                .iter()
                .flat_map(|d| std::fs::read_dir(d).unwrap().flatten())
                .filter(|e| e.path().is_file())
                .map(|e| (e.path(), std::fs::read(e.path()).unwrap()))
                .collect();
            all.sort();
            all
        }

        /// What was set aside in a folder, as [`contents`] listed it before.
        fn set_aside(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
            let find = |prefix: &str| {
                let all = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path());
                let mut found = all.filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with(prefix));
                let path = found.next().unwrap_or_else(|| panic!("no {prefix}…"));
                assert!(found.next().is_none(), "set aside once");
                path
            };
            let blobs = std::fs::read_dir(find("blobs.bad-")).unwrap().flatten().map(|e| e.path());
            let mut all: Vec<_> = blobs
                .map(|p| (dir.join("blobs").join(p.file_name().unwrap()), std::fs::read(&p).unwrap()))
                .chain([(dir.join("history.idx"), std::fs::read(find("history.idx.bad-")).unwrap())])
                .collect();
            all.sort();
            all
        }

        /// A key source that waits to be told, as when macOS asks the user.
        struct Question(Mutex<Receiver<bool>>);

        impl KeySource for Question {
            fn is_instant(&self) -> bool {
                false
            }

            fn open(&self) -> Result<Box<dyn Vault>> {
                match self.0.lock().unwrap().recv() {
                    Ok(true) => Ok(test_vault()),
                    _ => Err(Error::Mac(sauron_mac::Error::Os(-128, "reading from the Keychain"))),
                }
            }
        }

        /// A history whose key is still being asked for; send the answer to the returned channel.
        fn spawn_asking(cfg: ClipboardConfig) -> (ClipboardHistory, Sender<bool>) {
            let (answer, question) = channel();
            let board = test_board(&FakeDesk::default()).0;
            let keys = Some(Arc::new(Question(Mutex::new(question))) as Arc<dyn KeySource>);
            (ClipboardHistory::spawn_with(cfg, Parts { board, keys, monitor: false }).unwrap(), answer)
        }

        /// A stored history: a long text, an image and a pinned short text, the newest last.
        fn stored(dir: &TempDir) -> String {
            let long = "long ".repeat(2000);
            let h = spawn(config(dir));
            add_text(&h, &long);
            let g = h.generation();
            h.inject(image_capture(40, 20));
            wait_for(&h, g);
            add_text(&h, "pinned");
            h.pin(h.entries()[0].id, true).unwrap();
            long
        }

        #[test]
        fn records_from_the_pasteboard_end_to_end() {
            let dir = TempDir::new("end-to-end");
            let desk = FakeDesk::default();
            desk.set_front(Some(501));
            let (board, p) = test_board(&desk);
            let copy = |text: &str| p.write(&[(UTF8_TEXT, text.as_bytes().to_vec())]).unwrap();
            copy("there before");
            let h = spawn_on(config(&dir), board, Secrets::fixed(), true);
            wait_until("seed", || texts(&h) == ["there before"]);
            assert_eq!(h.entries()[0].source_app, None);

            p.write(&[(HTML, b"<b>rich</b>".to_vec()), (UTF8_TEXT, b"rich".to_vec())]).unwrap();
            wait_until("copy", || texts(&h) == ["rich", "there before"]);
            assert_eq!(h.entries()[0].source_app.as_deref(), Some("TextEdit"));

            p.write_text("synthetic secret", true).unwrap();
            std::thread::sleep(Duration::from_millis(500));
            h.pause(true);
            copy("while paused");
            std::thread::sleep(Duration::from_millis(500));
            h.pause(false);
            copy("after the pause");
            wait_until("resumed", || h.entries().len() == 3);
            assert_eq!(texts(&h), ["after the pause", "rich", "there before"]);

            // Copying an entry brings back its formats, and doesn't record it again.
            let rich = h.entries()[1].id;
            h.copy(rich).unwrap();
            assert_eq!(p.read_text().as_deref(), Some("rich"));
            assert_eq!(p.read_data(HTML).as_deref(), Some(b"<b>rich</b>".as_slice()));
            std::thread::sleep(Duration::from_millis(500));
            let entries = h.entries();
            assert_eq!((entries.len(), entries[0].id), (3, rich));
            assert_eq!(entries[0].source_app.as_deref(), Some("TextEdit"), "keeps its source");
            assert_eq!(h.notice(), None);
        }

        #[test]
        fn images_and_files_come_back() {
            let dir = TempDir::new("copy-back");
            let (board, p) = test_board(&FakeDesk::default());
            let h = spawn_on(config(&dir), board, Secrets::fixed(), false);
            let g = h.generation();
            h.inject(image_capture(40, 20));
            let g = wait_for(&h, g);
            h.copy(h.entries()[0].id).unwrap();
            let png = p.read_data(sauron_mac::pasteboard::PNG).unwrap();
            let img = decode_png(&png).unwrap();
            assert_eq!((img.width, img.height), (40, 20));

            let files = vec![std::path::PathBuf::from("/tmp/synthetic a.txt")];
            wait_until("touched", || h.generation() != g);
            let g = h.generation();
            h.inject(RawCapture { files: files.clone(), ..Default::default() });
            wait_for(&h, g);
            h.copy(h.entries()[0].id).unwrap();
            assert_eq!(p.read_file_urls(), files);
        }

        #[test]
        fn paste_goes_to_the_target() {
            let dir = TempDir::new("paste");
            let desk = FakeDesk::default();
            let (board, p) = test_board(&desk);
            let h = spawn_on(config(&dir), board, Secrets::fixed(), false);
            let g = h.generation();
            h.inject(RawCapture { html: Some(b"<i>x</i>".to_vec()), ..text_capture("x") });
            wait_for(&h, g);
            let id = h.entries()[0].id;
            h.paste(id, PasteOptions { plain_text: true, target_window: Some(502) }).unwrap();
            wait_until("pasted", || desk.log().last().is_some_and(|l| l == "cmd-v to 502"));
            assert_eq!(p.read_text().as_deref(), Some("x"));
            assert!(!p.has_type(HTML), "plain text only");
        }

        #[test]
        fn paste_without_permission_copies_and_explains() {
            let dir = TempDir::new("no-permission");
            let desk = FakeDesk::default();
            desk.with(|s| s.no_permission = true);
            let (board, p) = test_board(&desk);
            let h = spawn_on(config(&dir), board, Secrets::fixed(), false);
            add_text(&h, "synthetic");
            let id = h.entries()[0].id;
            let e = h.paste(id, PasteOptions { plain_text: false, target_window: Some(501) }).unwrap_err();
            assert!(matches!(e, Error::PasteNotAllowed));
            assert!(
                e.to_string().ends_with("Allow Sauron under System Settings → Privacy & Security → Accessibility"),
                "{e}"
            );
            assert_eq!(p.read_text().as_deref(), Some("synthetic"));
            assert!(desk.log().is_empty(), "nothing is activated or pressed");
            let gone = PasteOptions { plain_text: false, target_window: Some(77) };
            assert!(matches!(h.paste(id, gone), Err(Error::InvalidWindow)));
        }

        #[test]
        fn the_key_is_made_when_there_is_something_to_save() {
            let dir = TempDir::new("lazy-key");
            let secrets = Arc::new(Secrets::default());
            let parts = || Parts {
                board: test_board(&FakeDesk::default()).0,
                keys: Some(Arc::new(os::StoredKey(secrets.clone()))),
                monitor: false,
            };
            let h = ClipboardHistory::spawn_with(config(&dir), parts()).unwrap();
            std::thread::sleep(FLUSH_DELAY * 2);
            assert_eq!(secrets.gets.load(Ordering::SeqCst), 0, "nothing to save, nothing asked");
            add_text(&h, "one");
            wait_until("saved", || Disk::has_index(&dir.0));
            add_text(&h, "two");
            drop(h);
            assert_eq!(secrets.sets.load(Ordering::SeqCst), 1);
            assert_eq!(secrets.gets.load(Ordering::SeqCst), 2, "looked for it, and read it back");

            let h = ClipboardHistory::spawn_with(config(&dir), parts()).unwrap();
            wait_until_loaded(&h);
            assert_eq!(texts(&h), ["two", "one"]);
            assert_eq!(secrets.sets.load(Ordering::SeqCst), 1);
            assert_eq!(secrets.gets.load(Ordering::SeqCst), 3);
        }

        #[test]
        fn a_short_session_is_saved() {
            let dir = TempDir::new("short");
            let (h, answer) = spawn_asking(config(&dir));
            add_text(&h, "just in time");
            // The end comes before the first save, and the key a moment after that.
            std::thread::scope(|s| {
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    answer.send(true).unwrap();
                });
                drop(h);
            });
            assert_eq!(texts(&spawn(config(&dir))), ["just in time"]);
        }

        #[test]
        fn without_the_key_the_session_works_and_the_files_stay() {
            let dir = TempDir::new("denied");
            stored(&dir);
            let before = contents(&dir.0);
            assert!(before.len() >= 4, "index, text, image and thumbnail");

            let board = test_board(&FakeDesk::default()).0;
            let secrets = Secrets { denied: true, ..Secrets::fixed() };
            let h = spawn_on(config(&dir), board, secrets, false);
            wait_until("denied", || h.notice().is_some());
            let notice = h.notice().unwrap();
            assert!(notice.contains("access was denied") && notice.contains("isn't being saved"), "{notice}");

            // Everything works, in memory.
            let long = "session ".repeat(2000);
            add_text(&h, &long);
            let g = h.generation();
            h.inject(image_capture(600, 300));
            wait_for(&h, g);
            let (image, text) = (h.entries()[0].id, h.entries()[1].id);
            assert_eq!(h.full_text(text).as_deref(), Some(long.as_str()));
            assert_eq!(h.image_rgba(image).map(|(w, h, _)| (w, h)).unwrap(), (600, 300));
            assert_eq!(h.thumbnail_rgba(image).map(|(w, h, _)| (w, h)), Some((256, 128)));
            h.copy(text).unwrap();
            h.delete(image).unwrap();
            assert!(h.image_rgba(image).is_err());
            std::thread::sleep(FLUSH_DELAY * 2);
            h.clear(false);
            assert!(h.entries().is_empty());
            drop(h);
            assert_eq!(contents(&dir.0), before, "the stored history wasn't touched");
            assert_eq!(spawn(config(&dir)).entries().len(), 3, "and is there again with the key");
        }

        #[test]
        fn entries_copied_before_the_key_arrives_are_merged() {
            let dir = TempDir::new("merge");
            let long = stored(&dir);
            let (h, answer) = spawn_asking(config(&dir));
            // What was on the clipboard at start-up: the newest stored entry, usually.
            let g = h.generation();
            h.inject(RawCapture { seed: true, ..text_capture("pinned") });
            wait_for(&h, g);
            let new_long = "new ".repeat(3000);
            add_text(&h, &new_long);
            let g = h.generation();
            h.inject(image_capture(300, 300));
            wait_for(&h, g);
            add_text(&h, &long); // copied again
            assert_eq!(h.entries().len(), 4);
            let ids: Vec<u64> = h.entries().iter().map(|e| e.id).collect();
            answer.send(true).unwrap();
            wait_until_loaded(&h);

            let check = |h: &ClipboardHistory| {
                let e = h.entries();
                assert_eq!(e.len(), 5, "{e:?}");
                assert_eq!(h.full_text(e[0].id).as_deref(), Some(long.as_str()));
                assert_eq!(h.image_rgba(e[1].id).map(|(w, h, _)| (w, h)).unwrap(), (300, 300));
                assert_eq!(h.full_text(e[2].id).as_deref(), Some(new_long.as_str()));
                assert_eq!((e[3].text.as_deref(), e[3].pinned), (Some("pinned"), true));
                assert_eq!(e[4].image, Some(ImageMeta { width: 40, height: 20 }));
                assert!(h.thumbnail_rgba(e[4].id).is_some());
                e.iter().map(|e| e.id).collect::<Vec<_>>()
            };
            let merged = check(&h);
            assert_eq!(merged[1..3], ids[1..3], "entries keep the ids the user interface knows");
            assert_eq!(h.notice(), None);
            drop(h);
            assert_eq!(check(&spawn(config(&dir))), merged);
        }

        #[test]
        fn deletions_before_the_key_arrives_count() {
            let dir = TempDir::new("pending");
            stored(&dir);
            let (h, answer) = spawn_asking(config(&dir));
            add_text(&h, "session");
            h.clear(true);
            add_text(&h, "after");
            answer.send(true).unwrap();
            wait_until_loaded(&h);
            assert_eq!(texts(&h), ["after", "pinned"]);
            drop(h);
            assert_eq!(texts(&spawn(config(&dir))), ["after", "pinned"]);
            assert_eq!(contents(&dir.0).len(), 1, "the blobs are gone, too");
        }

        #[test]
        fn a_lost_key_sets_the_old_store_aside() {
            let dir = TempDir::new("lost-key");
            stored(&dir);
            let old = contents(&dir.0);
            let board = test_board(&FakeDesk::default()).0;
            // The Keychain works but knows no key: it was reset, or this is another Mac.
            let h = spawn_on(config(&dir), board, Secrets::default(), false);
            wait_until_loaded(&h);
            assert!(h.entries().is_empty());
            assert_eq!(h.notice(), None);
            add_text(&h, "new");
            drop(h);
            assert_eq!(set_aside(&dir.0), old);
        }

        /// Nothing of a store that can't be read is deleted, whatever the reason.
        #[test]
        fn a_damaged_or_newer_store_is_set_aside_whole() {
            let damage = |index: &Path| {
                let mut bytes = std::fs::read(index).unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                std::fs::write(index, bytes).unwrap();
            };
            // Same key, same encryption, but an index this version doesn't know.
            let upgrade = |index: &Path| {
                let json = test_vault().unseal("history.idx", &std::fs::read(index).unwrap()).unwrap();
                let json = String::from_utf8(json).unwrap().replacen("\"version\":1", "\"version\":2", 1);
                assert!(json.contains("\"version\":2"));
                std::fs::write(index, test_vault().seal("history.idx", json.as_bytes()).unwrap()).unwrap();
            };
            for change in [&damage as &dyn Fn(&Path), &upgrade] {
                let dir = TempDir::new("aside");
                stored(&dir);
                change(&dir.0.join("history.idx"));
                let old = contents(&dir.0);
                assert_eq!(old.len(), 4, "index, text, image and thumbnail");

                let h = spawn(config(&dir));
                assert!(h.entries().is_empty());
                add_text(&h, &"new ".repeat(2000));
                drop(h);
                assert_eq!(set_aside(&dir.0), old);
                let h = spawn(config(&dir));
                assert_eq!(h.full_text(h.entries()[0].id).as_deref(), Some("new ".repeat(2000).as_str()));
            }
        }

        /// What can't be set aside isn't written over either.
        #[test]
        fn a_store_that_cannot_be_moved_is_left_alone() {
            use std::os::unix::fs::PermissionsExt;
            let dir = TempDir::new("stuck");
            stored(&dir);
            std::fs::write(dir.0.join("history.idx"), b"SCM1 damaged").unwrap();
            let before = contents(&dir.0);
            let set_mode = |mode| std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(mode)).unwrap();
            set_mode(0o500);
            let board = test_board(&FakeDesk::default()).0;
            let h = spawn_on(config(&dir), board, Secrets::fixed(), false);
            wait_until("given up", || !h.shared().lock().loading);
            let notice = h.notice();
            add_text(&h, "session");
            drop(h);
            set_mode(0o700);
            assert!(notice.is_some_and(|n| n.contains("isn't being saved")));
            assert_eq!(contents(&dir.0), before);
        }

        #[test]
        fn an_unreadable_folder_is_left_alone() {
            use std::os::unix::fs::PermissionsExt;
            let dir = TempDir::new("no-access");
            stored(&dir);
            let index = dir.0.join("history.idx");
            let set_mode = |mode| std::fs::set_permissions(&index, std::fs::Permissions::from_mode(mode)).unwrap();
            set_mode(0o000);
            let board = test_board(&FakeDesk::default()).0;
            let h = spawn_on(config(&dir), board, Secrets::fixed(), false);
            wait_until("given up", || h.notice().is_some());
            add_text(&h, "session");
            drop(h);
            set_mode(0o600);
            assert_eq!(spawn(config(&dir)).entries().len(), 3);
        }

        #[test]
        fn detached_histories_touch_nothing() {
            let dir = TempDir::new("detached");
            stored(&dir);
            let before = contents(&dir.0);
            let h = ClipboardHistory::spawn_detached(config(&dir)).unwrap();
            assert!(h.entries().is_empty());
            let g = h.generation();
            h.add_text("demo", Some("Figma"));
            wait_for(&h, g);
            let e = h.entries().remove(0);
            assert_eq!((e.text.as_deref(), e.source_app.as_deref()), (Some("demo"), Some("Figma")));
            assert!(matches!(h.copy(e.id), Err(Error::Detached)));
            assert!(matches!(h.paste(e.id, PasteOptions::default()), Err(Error::Detached)));
            assert_eq!(h.notice(), None);
            drop(h);
            assert_eq!(contents(&dir.0), before);

            // Not even the folder is made.
            let missing = dir.0.join("missing");
            let h = ClipboardHistory::spawn_detached(ClipboardConfig::new(&missing)).unwrap();
            let g = h.generation();
            h.add_text(&"x".repeat(5000), None);
            wait_for(&h, g);
            drop(h);
            assert!(!missing.exists());
        }

        #[test]
        fn memory_makes_room_for_new_entries() {
            let dir = TempDir::new("room");
            let h = ClipboardHistory::spawn_detached(config(&dir)).unwrap();
            for i in 0..3 {
                let g = h.generation();
                h.inject(image_capture(100 + i, 10));
                wait_for(&h, g);
            }
            h.pin(h.entries()[2].id, true).unwrap();
            let storage = h.shared().storage();
            let used = storage.read_blob(h.entries()[0].id, BlobKind::Image).unwrap().len();
            let all = 256 * 1024 * 1024;
            make_room(h.shared(), &storage, all + 1);
            assert_eq!(h.entries().len(), 3, "nothing goes for what will never fit");
            make_room(h.shared(), &storage, all - used);
            let left: Vec<_> = h.entries().iter().map(|e| e.image.unwrap().width).collect();
            assert_eq!(left, [100], "unpinned images go, the oldest first; pinned ones stay");
        }

        /// Pasteboard and key work when the handle is used from several threads, as the app does.
        #[test]
        fn handles_are_shared_between_threads() {
            fn assert_sync<T: Send + Sync>() {}
            assert_sync::<ClipboardHistory>();
            let dir = TempDir::new("threads");
            let (board, p): (_, Arc<Pasteboard>) = test_board(&FakeDesk::default());
            let h = spawn_on(config(&dir), board, Secrets::fixed(), true);
            add_text(&h, "a");
            add_text(&h, "b");
            let ids: Vec<u64> = h.entries().iter().map(|e| e.id).collect();
            let copies = AtomicU32::new(0);
            std::thread::scope(|s| {
                for id in &ids {
                    s.spawn(|| {
                        for _ in 0..20 {
                            h.copy(*id).unwrap();
                            copies.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
            assert_eq!(copies.into_inner(), 40);
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(h.entries().len(), 2, "none of our own writes is recorded");
            assert!(p.read_text().is_some());
        }
    }

    /// The one test that uses the user's clipboard. What is on it is saved and put back, but other
    /// clipboard managers may record the test's texts, and macOS may ask about reading it. The key
    /// doesn't come from the Keychain here either.
    ///
    /// `cargo test --manifest-path crates/clipboard/Cargo.toml -- --ignored`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "writes the real clipboard"]
    fn real_clipboard() {
        use sauron_mac::pasteboard::{Pasteboard, Snapshot};

        struct Restore(Option<Snapshot>);

        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(saved) = self.0.take() {
                    let _ = Pasteboard::general().restore(saved);
                }
            }
        }

        let _restore = Restore(Some(Pasteboard::general().snapshot()));
        let dir = TempDir::new("real");
        let h = macos::spawn_on(config(&dir), Arc::new(Board::general()), os::Secrets::fixed(), true);
        std::thread::sleep(Duration::from_millis(800)); // what is there now
        let g = h.generation();
        crate::copy_text("sauron synthetic text ✓", false).unwrap();
        assert_eq!(crate::read_text().as_deref(), Some("sauron synthetic text ✓"));
        wait_for(&h, g);
        let newest = h.entries().remove(0);
        assert_eq!(newest.text.as_deref(), Some("sauron synthetic text ✓"));
        assert_eq!(newest.source_app.as_deref(), Some("Sauron"));
        let n = h.entries().len();
        crate::copy_text("sauron private synthetic", true).unwrap();
        std::thread::sleep(Duration::from_millis(800));
        let change = Pasteboard::general().write_text("sauron borrowed the clipboard", false).unwrap();
        crate::ignore_change(change);
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(h.entries().len(), n, "neither private nor ignored content is recorded");
    }

    /// Real-clipboard tests. They save and restore the user's clipboard *text* (other formats of
    /// the current content are lost), so they are opt-in:
    ///
    /// `cargo test --manifest-path crates/clipboard/Cargo.toml -- --ignored --test-threads=1`
    ///
    /// On macOS the tests above do the same on private pasteboards.
    #[cfg(windows)]
    mod real_clipboard {
        use super::*;
        use crate::win::clipboard;

        struct Restore(Option<String>);

        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(t) = &self.0 {
                    let _ = clipboard::copy_text(t, true);
                }
            }
        }

        #[test]
        #[ignore = "writes the real clipboard"]
        fn copy_text_and_read_text() {
            let _restore = Restore(clipboard::read_text());
            clipboard::copy_text("sauron synthetic text ✓", false).unwrap();
            assert_eq!(clipboard::read_text().as_deref(), Some("sauron synthetic text ✓"));
            clipboard::copy_text("private", true).unwrap();
            assert_eq!(clipboard::read_text().as_deref(), Some("private"));
        }

        #[test]
        #[ignore = "writes the real clipboard"]
        fn monitor_records_and_skips_private() {
            let _restore = Restore(clipboard::read_text());
            let dir = TempDir::new("real");
            let h = ClipboardHistory::spawn(config(&dir)).unwrap();
            std::thread::sleep(Duration::from_millis(300)); // seed capture
            let g = h.generation();
            clipboard::copy_text("sauron monitor synthetic", false).unwrap();
            wait_for(&h, g);
            assert_eq!(h.entries()[0].text.as_deref(), Some("sauron monitor synthetic"));
            let n = h.entries().len();
            clipboard::copy_text("sauron private synthetic", true).unwrap();
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(h.entries().len(), n, "excluded content must not be recorded");
            // copy() must not create a duplicate; it moves the entry to the top.
            let id = h.entries()[n - 1].id;
            let g = h.generation();
            h.copy(id).unwrap();
            wait_for(&h, g);
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(h.entries().len(), n);
            assert_eq!(h.entries()[0].id, id);
        }
    }
}
