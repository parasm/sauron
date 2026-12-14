//! The `ClipboardHistory` handle, its store thread and the monitor callback.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::capture::{Built, RawCapture, build, read_raw};
use crate::formats::{build_dib, build_dibv5, build_dropfiles};
use crate::imaging::{Rgba, decode_png};
use crate::persist::{BlobKind, Disk, Payload};
use crate::privacy::{FormatProbe, exclusion_reason, is_app_excluded, needs_dword};
use crate::store::{History, Record, to_ms};
use crate::win::clipboard::{CF_DIB, CF_DIBV5, CF_HDROP, Clipboard, format_name, formats, sequence_number, source_app};
use crate::win::input;
use crate::win::monitor::Monitor;
use crate::{ClipEntry, ClipKind, ClipboardConfig, Error, PasteOptions, Result};

/// Thumbnails kept decoded in memory (most recently used); others are loaded from disk on demand.
const THUMB_CACHE: usize = 256;
/// Quiet time before a changed index is written.
const FLUSH_DELAY: Duration = Duration::from_millis(250);
/// How often retention is re-applied without any activity.
const PRUNE_EVERY: Duration = Duration::from_secs(15 * 60);
/// How long `paste` waits for the target window to become foreground.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(300);

enum Msg {
    Capture(RawCapture),
    Dirty,
    Stop,
}

struct State {
    history: History,
    config: ClipboardConfig,
    thumbs: HashMap<u64, Arc<Rgba>>,
    thumb_order: VecDeque<u64>,
}

impl State {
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
    /// `GetClipboardSequenceNumber()` right after our last write.
    last_own_seq: AtomicU32,
    disk: Disk,
    tx: Mutex<Sender<Msg>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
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
    /// history starts empty; the error is logged, not returned.
    pub fn spawn(config: ClipboardConfig) -> Result<Self> {
        Self::spawn_inner(config, true)
    }

    pub(crate) fn spawn_inner(config: ClipboardConfig, with_monitor: bool) -> Result<Self> {
        let disk = Disk::new(&config.data_dir)?;
        let history = match disk.read_index() {
            Ok(Some(index)) => History::from_records(index.entries, index.next_id),
            Ok(None) => History::default(),
            Err(e) => {
                log::warn!("clipboard: history index unreadable ({e}); starting a new one");
                disk.quarantine_index();
                History::default()
            }
        };
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(State { history, config, thumbs: HashMap::new(), thumb_order: VecDeque::new() }),
            generation: AtomicU64::new(1),
            paused: AtomicBool::new(false),
            last_own_seq: AtomicU32::new(u32::MAX),
            disk,
            tx: Mutex::new(tx),
        });
        {
            // Apply retention to what was loaded; blobs of expired entries go on the store thread.
            let mut st = shared.lock();
            let now = to_ms(SystemTime::now());
            let (age, max) = (st.config.max_age, st.config.max_entries);
            let removed = st.history.prune(now, age, max);
            if !removed.is_empty() {
                log::info!("clipboard: {} entries expired", removed.len());
            }
        }
        let store_shared = shared.clone();
        let store_thread = std::thread::Builder::new()
            .name("sauron-clipboard-store".into())
            .spawn(move || store_loop(store_shared, rx))
            .map_err(|e| Error::Thread(e.to_string()))?;
        let monitor = if with_monitor {
            let mon_shared = shared.clone();
            let mut first = true;
            let monitor = Monitor::spawn(move || {
                on_clipboard_update(&mon_shared, std::mem::take(&mut first));
            })?;
            // Seed with whatever is on the clipboard now.
            monitor.poke();
            Some(monitor)
        } else {
            None
        };
        Ok(Self { inner: Arc::new(Inner { shared, monitor, store_thread: Some(store_thread) }) })
    }

    fn shared(&self) -> &Shared {
        &self.inner.shared
    }

    /// Bumps on every change (new entry, pin, rename, delete, config…); poll it to know when to
    /// refresh a cached list.
    pub fn generation(&self) -> u64 {
        self.shared().generation.load(Ordering::Acquire)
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
            let now = to_ms(SystemTime::now());
            let (age, max) = (st.config.max_age, st.config.max_entries);
            let removed = st.history.prune(now, age, max);
            for r in &removed {
                st.forget_thumb(r.id);
            }
            removed
        };
        self.delete_blobs(&removed);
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
        Payload::decode(&self.shared().disk.read_blob(id, BlobKind::Payload)?)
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
        let png = shared.disk.read_blob(id, BlobKind::Image)?;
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
            .disk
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
        self.delete_blobs(&[rec]);
        shared.changed();
        Ok(())
    }

    /// Deletes the unpinned entries copied within the last `window` (Raycast's
    /// "Delete entries from last 5 min…"). Returns how many were removed.
    pub fn delete_recent(&self, window: Duration) -> usize {
        let cutoff = to_ms(SystemTime::now()).saturating_sub(window.as_millis().min(u64::MAX as u128) as u64);
        self.remove_matching(|r| !r.pinned && r.copied_at_ms >= cutoff)
    }

    /// Deletes everything, or everything but the pinned entries.
    pub fn clear(&self, keep_pinned: bool) {
        self.remove_matching(|r| !(keep_pinned && r.pinned));
    }

    fn remove_matching(&self, pred: impl FnMut(&Record) -> bool) -> usize {
        let shared = self.shared();
        let removed = {
            let mut st = shared.lock();
            let removed = st.history.remove_where(pred);
            for r in &removed {
                st.forget_thumb(r.id);
            }
            removed
        };
        self.delete_blobs(&removed);
        shared.changed();
        removed.len()
    }

    fn delete_blobs(&self, records: &[Record]) {
        for r in records {
            if r.payload || r.kind == ClipKind::Image {
                self.shared().disk.delete_blobs(r.id);
            }
        }
    }

    /// Puts an entry back on the clipboard with its original formats (text + HTML/RTF, image as
    /// PNG + DIB, files as `CF_HDROP` + their paths as text) and makes it the newest entry.
    /// With `plain_text` only `CF_UNICODETEXT` is written (images are unaffected).
    ///
    /// Runs on the calling thread: sub-millisecond for text, longer for large images (the PNG
    /// is decrypted and converted to a DIB).
    pub fn copy(&self, id: u64) -> Result<()> {
        self.copy_with(id, false)
    }

    fn copy_with(&self, id: u64, plain_text: bool) -> Result<()> {
        let shared = self.shared();
        let rec = shared.lock().history.get(id).cloned().ok_or(Error::NotFound(id))?;
        let f = formats();
        let cb = Clipboard::open(6)?;
        cb.empty()?;
        match rec.kind {
            ClipKind::Image => {
                let png = shared.disk.read_blob(id, BlobKind::Image)?;
                let img = decode_png(&png)?;
                cb.set_bytes(f.png, &png)?;
                cb.set_bytes(CF_DIBV5, &build_dibv5(&img))?;
                cb.set_bytes(CF_DIB, &build_dib(&img))?;
            }
            ClipKind::Files => {
                let text = rec.files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\r\n");
                cb.set_text(&text)?;
                if !plain_text {
                    cb.set_bytes(CF_HDROP, &build_dropfiles(&rec.files))?;
                    cb.set_copy_drop_effect()?;
                }
            }
            _ => {
                let payload = if rec.payload {
                    match self.read_payload(id) {
                        Ok(p) => Some(p),
                        Err(e) => {
                            log::warn!("clipboard: payload of entry {id} unreadable ({e}); copying inline text");
                            None
                        }
                    }
                } else {
                    None
                };
                let text = payload.as_ref().map(|p| p.text.as_str()).or(rec.text.as_deref()).unwrap_or("");
                cb.set_text(text)?;
                if let (false, Some(p)) = (plain_text, &payload) {
                    if let Some(h) = &p.html {
                        cb.set_bytes(f.html, h)?;
                    }
                    if let Some(r) = &p.rtf {
                        cb.set_bytes(f.rtf, r)?;
                    }
                }
            }
        }
        cb.set_bytes(f.marker, &rec.id.to_le_bytes())?;
        // The sequence number already reflects our writes; the update message only goes out on close.
        shared.last_own_seq.store(sequence_number(), Ordering::Release);
        drop(cb);
        let now = to_ms(SystemTime::now());
        if shared.lock().history.touch(id, now, None) {
            shared.changed();
        }
        Ok(())
    }

    /// Copies the entry (see [`copy`](Self::copy)), brings `target_window` to the foreground
    /// (waiting up to 300 ms) and sends Ctrl+V.
    ///
    /// Returns immediately after validating the entry and window; the clipboard write, focus
    /// change and keystroke run on a short-lived worker thread so the UI can hide itself at once.
    /// Call it *before* hiding the launcher window (while Sauron still holds the foreground), or
    /// right after. Problems on the worker are logged.
    pub fn paste(&self, id: u64, options: PasteOptions) -> Result<()> {
        if self.get(id).is_none() {
            return Err(Error::NotFound(id));
        }
        if let Some(hwnd) = options.target_window
            && !input::is_window(hwnd)
        {
            return Err(Error::InvalidWindow);
        }
        let me = self.clone();
        std::thread::Builder::new()
            .name("sauron-clipboard-paste".into())
            .spawn(move || {
                if let Err(e) = me.copy_with(id, options.plain_text) {
                    log::warn!("clipboard: paste of entry {id} failed to copy: {e}");
                    return;
                }
                if let Some(hwnd) = options.target_window
                    && !input::focus_window(hwnd, FOCUS_TIMEOUT)
                {
                    log::warn!("clipboard: target window did not come to the foreground; pasting anyway");
                }
                input::send_ctrl_v();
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
    pub fn spawn_detached(config: ClipboardConfig) -> Result<Self> {
        Self::spawn_inner(config, false)
    }

    /// Records `text` as if it had just been copied from `source_app` (an executable name).
    /// Entries land asynchronously; watch [`Self::generation`] to know when.
    pub fn add_text(&self, text: &str, source_app: Option<&str>) {
        self.inject(RawCapture { text: Some(text.to_owned()), source_app: source_app.map(String::from), at: Some(SystemTime::now()), ..Default::default() });
    }
}

/// Runs on the monitor thread after each clipboard change.
fn on_clipboard_update(shared: &Shared, seed: bool) {
    if shared.paused.load(Ordering::Relaxed) {
        return;
    }
    if sequence_number() == shared.last_own_seq.load(Ordering::Acquire) {
        return;
    }
    let excluded = shared.lock().config.excluded_apps.clone();
    let cb = match Clipboard::open(8) {
        Ok(cb) => cb,
        Err(_) => {
            log::debug!("clipboard: could not open the clipboard to record a change");
            return;
        }
    };
    let present = cb.formats();
    let f = formats();
    if present.contains(&f.marker) {
        return; // Our own write (the sequence check lost a race).
    }
    let probes: Vec<FormatProbe> = present
        .iter()
        .filter_map(|&id| {
            let name = format_name(id)?;
            let dword = if needs_dword(&name) { cb.read_dword(id) } else { None };
            Some(FormatProbe { name, dword })
        })
        .collect();
    if let Some(reason) = exclusion_reason(&probes) {
        log::debug!("clipboard: skipped private content ({reason})");
        return;
    }
    let app = source_app();
    if let Some(app) = app.as_deref().filter(|a| is_app_excluded(a, &excluded)) {
        log::debug!("clipboard: skipped content from excluded app {app}");
        return;
    }
    let raw = read_raw(&cb, &present, app, seed);
    drop(cb);
    if let Ok(tx) = shared.tx.lock() {
        let _ = tx.send(Msg::Capture(raw));
    }
}

/// The store thread: decodes captures, persists blobs, writes the index (debounced).
fn store_loop(shared: Arc<Shared>, rx: Receiver<Msg>) {
    cleanup_orphans(&shared);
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
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                if dirty_since.is_some() {
                    flush(&shared);
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if dirty_since.is_some_and(|t| t.elapsed() >= FLUSH_DELAY) {
            flush(&shared);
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

fn cleanup_orphans(shared: &Shared) {
    let live: HashSet<u64> = shared.lock().history.records().map(|r| r.id).collect();
    let n = shared.disk.cleanup(&live);
    if n > 0 {
        log::info!("clipboard: removed {n} orphaned files");
    }
}

/// Applies retention; returns true when something was removed.
fn prune(shared: &Shared) -> bool {
    let removed = {
        let mut st = shared.lock();
        let now = to_ms(SystemTime::now());
        let (age, max) = (st.config.max_age, st.config.max_entries);
        let removed = st.history.prune(now, age, max);
        for r in &removed {
            st.forget_thumb(r.id);
        }
        removed
    };
    for r in &removed {
        if r.payload || r.kind == ClipKind::Image {
            shared.disk.delete_blobs(r.id);
        }
    }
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
            st.history.touch(dup, rec.copied_at_ms, rec.source_app.take());
            drop(st);
            shared.bump();
            return true;
        }
        st.history.alloc_id()
    };
    rec.id = id;
    let disk = &shared.disk;
    let written = (|| -> Result<()> {
        if let Some(p) = &payload {
            disk.write_blob(id, BlobKind::Payload, &p.encode())?;
        }
        if let Some(img) = &image {
            disk.write_blob(id, BlobKind::Image, &img.png)?;
            disk.write_blob(id, BlobKind::Thumb, &img.thumb_png)?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        log::warn!("clipboard: could not store a {:?} entry: {e}", rec.kind);
        disk.delete_blobs(id);
        return false;
    }
    let kind = rec.kind;
    let removed = {
        let mut st = shared.lock();
        st.history.push_front(rec);
        if let Some(img) = image {
            st.cache_thumb(id, Arc::new(img.thumb));
        }
        let now = to_ms(SystemTime::now());
        let (age, max) = (st.config.max_age, st.config.max_entries);
        let removed = st.history.prune(now, age, max);
        for r in &removed {
            st.forget_thumb(r.id);
        }
        removed
    };
    for r in &removed {
        if r.payload || r.kind == ClipKind::Image {
            disk.delete_blobs(r.id);
        }
    }
    log::debug!("clipboard: recorded a {kind:?} entry");
    shared.bump();
    true
}

/// Writes the index. The records are cloned under the lock; encryption and I/O happen outside it.
fn flush(shared: &Shared) {
    let (next_id, records): (u64, Vec<Record>) = {
        let st = shared.lock();
        (st.history.next_id(), st.history.records().cloned().collect())
    };
    let result = Disk::encode_index(next_id, records.iter()).and_then(|json| shared.disk.write_index(&json));
    if let Err(e) = result {
        log::warn!("clipboard: could not write the history index: {e}");
    }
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
    fn spawn(cfg: ClipboardConfig) -> ClipboardHistory {
        ClipboardHistory::spawn_inner(cfg, false).expect("spawn")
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

    /// Real-clipboard tests. They save and restore the user's clipboard *text* (other formats of
    /// the current content are lost), so they are opt-in:
    ///
    /// `cargo test --manifest-path crates/clipboard/Cargo.toml -- --ignored --test-threads=1`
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
