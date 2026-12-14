# sauron-files

Raycast-style **file search** for Sauron: a compact in-memory index of file and folder
*names* under the user's profile, built in the background, kept fresh by a file watcher plus
periodic rescans, searched with fuzzy matching in about a millisecond, with recent files and
shell icons on the side.

Standalone crate (not a workspace member), `edition = "2024"`, Windows 10 21H2+ / 11,
per-user, no admin rights. UI-agnostic: no egui, images are straight RGBA.

```
cargo test  --manifest-path crates/files/Cargo.toml            # unit + integration tests
cargo test  --manifest-path crates/files/Cargo.toml --release -- --ignored search_300k   # perf budget
cargo clippy --manifest-path crates/files/Cargo.toml --all-targets
```

## Public API

```rust
pub struct FileIndexConfig {
    pub roots: Vec<PathBuf>,            // default: [%USERPROFILE%]; nested roots are dropped
    pub extra_ignores: Vec<String>,     // gitignore-style globs, case-insensitive, relative to each root
    pub include_hidden: bool,           // default false (dot-names and FILE_ATTRIBUTE_HIDDEN)
    pub respect_ignore_files: bool,     // default true: .gitignore, .ignore, .sauronignore
    pub rescan_interval: Duration,      // default 30 min; Duration::ZERO disables
    pub cache_dir: Option<PathBuf>,     // default None; set to %APPDATA%\Sauron for instant startup
}
pub const DEFAULT_IGNORES: &[&str];     // AppData/, node_modules/, .git/, target/, .cargo/, ... (see config.rs)

pub struct FileHit {
    pub path: PathBuf,
    pub name: String,
    pub parent_display: String,         // e.g. ~\Documents\Work
    pub is_dir: bool,
    pub size: Option<u64>,              // None for directories
    pub modified: Option<SystemTime>,
    pub score: u32,                     // comparable within one query only
    pub highlights: Vec<u32>,           // sorted, unique indices into name.chars()
}

pub struct IndexStatus {
    pub indexing: bool,
    pub entries: usize,                 // live entries; running count while a scan runs
    pub last_full_scan: Option<SystemTime>,
    pub roots: Vec<PathBuf>,
    pub error: Option<String>,
}

#[derive(Clone)]                        // + Send + Sync
pub struct FileIndex;
impl FileIndex {
    pub fn spawn(config: FileIndexConfig) -> FileIndex;
    pub fn search(&self, query: &str, limit: usize) -> Vec<FileHit>;
    pub fn recent(&self, limit: usize) -> Vec<FileHit>;   // cached snapshot, never blocks
    pub fn status(&self) -> IndexStatus;
    pub fn config(&self) -> FileIndexConfig;
    pub fn rescan(&self);
    pub fn set_config(&self, config: FileIndexConfig);
    pub fn generation(&self) -> u64;                       // bumps whenever the index changes
    pub fn shutdown(&self);                                // stops threads, flushes cache; idempotent
}

pub type Rgba = (u32, u32, Vec<u8>);                       // width, height, straight RGBA
pub fn icon_rgba(path: &Path, size: u32) -> Option<Rgba>;  // COM STA thread required
pub fn clear_icon_cache();
pub fn read_recent(limit: usize, home: Option<&Path>) -> Vec<FileHit>; // blocking, COM STA thread
pub fn working_set_bytes() -> Option<usize>;               // diagnostics
```

## Integrating into the app

1. **Spawn once** at startup (any thread; the UI thread is fine, it returns immediately):

   ```rust
   let files = sauron_files::FileIndex::spawn(FileIndexConfig {
       cache_dir: Some(platform::paths::data_dir()),   // %APPDATA%\Sauron\files-index.bin
       ..FileIndexConfig::default()
   });
   ```
   With a cache present, `search` answers from the cached index right away while the fresh
   scan runs; `status().last_full_scan` stays `None` until that scan completes.

2. **Search on the UI thread** on every keystroke: `files.search(query, 20)`. It takes a
   shared read lock and ranks with rayon; measured worst case 2 ms on 300k synthetic
   entries (budget 30 ms). Convert `FileHit` into the app's `Item` (`Kind::Path`, actions
   Open / Reveal / Copy path). `highlights` are char indices into `name`, like the app's
   existing `Item.highlights`.

3. **Re-query when the index changes**: poll `files.generation()` each frame (an atomic
   load) and re-run the current query when it changed; show `status()` in Settings
   (`indexing`, `entries`, `last_full_scan`, `error`).

4. **Recent files** for the empty-query state: `files.recent(10)` returns a snapshot that a
   COM worker thread owned by the handle refreshes every 10 s on demand; the very first call
   after startup can be empty for ~50 ms.

5. **Icons**: call `icon_rgba(&hit.path, 32)` on the app's existing icon worker thread,
   which must have called `CoInitializeEx(None, COINIT_APARTMENTTHREADED)`. Results are
   cached per extension (ordinary files) or per path (folders, `.exe`, `.lnk`, `.ico`,
   `.url`, `.cpl`, `.scr`, `.msc`, `.appref-ms`). Only shell *icons* are ever requested,
   never thumbnails, so cloud placeholders are not hydrated. Ordinary-file icons come from the
   system image list (max 48 px); per-path icons honour the requested size.

6. **Settings**: `set_config(cfg)` applies live. Changing roots or ignore rules rescans
   (roots also restart the watcher and clear the index); changing `rescan_interval` or
   `cache_dir` does not.

7. **Quit**: `files.shutdown()` cancels any scan, stops the watcher and saves the cache
   (typically < 100 ms). The handle is `Clone`; shut down once.

Logging goes through `log` (`info` for scan summaries, `warn` for errors, `debug` for
per-event detail).

## Threading model

```
caller threads ──search()──▶ RwLock<Store> (read)  ◀──write── sauron-files-index thread
               ──recent()──▶ Mutex<snapshot>        ◀──write── sauron-files-recent thread (COM STA)
               ──rescan()/set_config()/shutdown()──▶ mpsc ──▶ sauron-files-index thread
notify (ReadDirectoryChangesW thread) ──events──▶ mpsc ──▶ sauron-files-index thread
```

* **Full scan**: one `ignore::WalkParallel` per root (2–8 threads, `THREAD_MODE_BACKGROUND`
  priority so the walk yields CPU and disk to the user), batches of 256 entries sent to a
  collector that builds a *new* `Store`, which is swapped in under a brief write lock. The
  previous index keeps serving searches during the scan. Metadata comes from directory
  enumeration only; nothing is opened.
* **Live updates**: `notify` events are coalesced per parent directory (300 ms quiet /
  2 s max). For each dirty directory that the index knows, the directory is re-listed
  through the same ignore rules for just the changed names and the store is diffed:
  upserts, removals (subtree sweep), and a bounded walk of newly appeared directories
  (walked outside the lock, inserted in one batch). Events under unknown (ignored,
  unindexed) directories cost one hash lookup. A watcher buffer overflow schedules a full
  rescan.
* **Periodic rescan** every `rescan_interval` as the safety net; `rescan()` on demand.
* **Cache**: after each full scan (and at shutdown if dirty), the compacted store is written
  atomically to `cache_dir\files-index.bin` (magic, version, config fingerprint, FNV
  checksum). On startup it is loaded only if the fingerprint and roots match.

## Storage

One 24-byte record per entry (`name_off:u32, parent:u32, size:u64, mtime:u32,
name_len:u16, depth:u8, flags:u8`), names in one shared arena, and a `(parent, lowercase
name) → index` hash map for path lookups. Measured ~70 bytes per entry including the hash
map (300k entries ≈ 20 MB); the unit test asserts < 120 bytes. Deletes are tombstones
swept lazily; full scans and the cache file are tombstone-free.

## Ranking

Query words are split on whitespace, `/` and `\`. Primary pass: every word must fuzzy-match
the **name** (nucleo, `prefer_prefix`). Secondary pass for multi-word / path-ish queries
(`proj sauron src`, `docs/design`): the last word matches the name and each other word
matches the name or an ancestor directory name, at 75 % weight. Bonuses: exact name +500,
name prefix +150 / word prefix +50, extension equal to the query's (`report.pdf`) +200,
shallower depth up to +60, recent modification up to +80 (last hour) … +20 (last month),
directories +400 when the query ends with `/` or `\`. Ties: shorter name, then shallower.

## Ignore rules

Always: `DEFAULT_IGNORES` (gitignore syntax, case-insensitive, matched at any depth:
`AppData/`, `$Recycle.Bin/`, `System Volume Information/`, `.git/`, `node_modules/`,
`target/`, `.cargo/`, `.rustup/`, `.npm/`, `.cache/`, `__pycache__/`, `.venv/`, `venv/`,
IDE and package-manager caches, `desktop.ini`, `Thumbs.db`, `~$*`). Plus `extra_ignores`
(same syntax; a leading `!` whitelists). With `respect_ignore_files`: `.gitignore`,
`.ignore` and `.sauronignore` (one glob per line, `#` comments) in any directory under a
root — also in a root's ancestors — whether or not a git repository is present. Hidden
entries are skipped unless `include_hidden`. Symlinks and junctions are indexed as entries
but never followed. Cloud-only directories (`FILE_ATTRIBUTE_RECALL_ON_OPEN`) are skipped;
cloud placeholder *files* are indexed from metadata.

## Measured (AMD Ryzen 7 9700X, NVMe, release)

* Search over 300k synthetic entries: worst 1.98 ms, mean 1.3 ms (budget 30 ms), 20 MB heap.
* Real profile on the dev machine (21.8k entries after default ignores): full scan 253 ms,
  working-set delta ~10 MB, searches 0.4–0.6 ms, 11 recent shortcuts resolved in 15 ms.
  Reproduce with `cargo test --release --test index -- --ignored --nocapture real_profile`
  (prints entry count, index time, working-set delta and per-query latency; nothing else).

## Tests

* Unit: store (insert/lookup/remove/sweep/compact/24-byte record/bytes-per-entry), config
  normalisation and fingerprint, FILETIME conversion, walker with default ignores,
  hidden, `extra_ignores`, `.gitignore`, `.sauronignore`, out-of-order collection,
  cancellation, ranking cases (prefix, exact, extension, depth, recency, dir bias,
  multi-word, path-ish, Unicode highlights), cache encode/decode/corruption, event
  coalescing.
* Integration (`tests/index.rs`, temp trees only): scan + status + search; watcher
  create / rename / delete / new subtree / removed subtree / ignored churn observed within
  seconds; `rescan`, `set_config` (ignore change, root change); cache round trip and
  corrupt-cache recovery; `recent()` latency.
* `#[ignore]` (read-only on the real machine, run explicitly): `real_profile_index_timing`
  (prints counts/time/memory only), `shell_icons_decode`, `recent_folder_resolves`,
  `search_300k_entries_under_30ms` (release).

## Limitations

* Names only: no content search, no size/date query syntax.
* Watcher coverage is ReadDirectoryChangesW's: a burst beyond its 64 KiB buffer triggers a
  full rescan; changes while Sauron is not running are caught by the startup scan.
* A newly created directory is walked up to 250k entries per event batch; larger drops are
  completed by the next full scan.
* The ignore crate's semantics apply: a `.gitignore` in the profile root (or above) is
  honoured even outside a repository; `!` re-inclusion inside an excluded directory does not
  re-include (git behaviour).
* Extension-keyed icons are at most 48 px (system image list); per-path icons are not.
* Nothing is MFT/USN based (that needs the elevated helper planned for M3); a cold scan of a
  large profile is I/O-bound and runs at background priority.
