# sauron-files

Raycast-style **file search** for Sauron: a compact in-memory index of file and folder
*names* under the user's home folder, built in the background, kept fresh by a file watcher plus
periodic rescans, searched with fuzzy matching in about a millisecond, with recent files and
file icons on the side.

Standalone crate (not a workspace member), `edition = "2024"`, Windows 10 21H2+ / 11 (per-user,
no admin rights) and macOS 13+. UI-agnostic: no egui, images are straight RGBA.

The index, the search, the cache and the walk are the same code on both systems. What differs is in
`src/win/` and `src/mac/`, two modules with the same functions: metadata and the decision whether to
enter a folder (`fs`), icons (`icon`) and recent files (`recent`). See [macOS](#macos) for what is
special there.

```
cargo test  --manifest-path crates/files/Cargo.toml            # unit + integration tests
cargo test  --manifest-path crates/files/Cargo.toml --release -- --ignored search_300k   # perf budget
cargo clippy --manifest-path crates/files/Cargo.toml --all-targets
scripts/check-windows.sh files                                 # type-check the Windows side on a Mac
```

## Public API

```rust
pub struct FileIndexConfig {
    pub roots: Vec<PathBuf>,            // default: [%USERPROFILE%] or [~]; nested roots are dropped
    pub extra_ignores: Vec<String>,     // gitignore-style globs, case-insensitive, relative to each root
    pub include_hidden: bool,           // default false (dot-names, FILE_ATTRIBUTE_HIDDEN, UF_HIDDEN)
    pub respect_ignore_files: bool,     // default true: .gitignore, .ignore, .sauronignore
    pub rescan_interval: Duration,      // default 30 min; Duration::ZERO disables
    pub cache_dir: Option<PathBuf>,     // default None; set to the app's data folder for instant startup
    pub protected_folders: bool,        // default false; macOS only, see "Permissions" below
}
pub const DEFAULT_IGNORES: &[&str];     // node_modules/, .git/, target/, .cargo/, ... (per system, see config.rs)

pub struct FileHit {
    pub path: PathBuf,                  // exactly as on disk
    pub name: String,                   // for display; accents are composed on macOS
    pub parent_display: String,         // e.g. ~\Documents\Work, ~/Documents/Work, iCloud Drive/Work
    pub is_dir: bool,                   // false for macOS packages
    pub size: Option<u64>,              // None for directories and packages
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
    pub locked: Vec<LockedFolder>,      // macOS: folders not searched for want of a permission
}
pub struct LockedFolder { pub path: PathBuf, pub reason: LockReason }
pub enum LockReason { NotAsked, Waiting, Denied }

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
pub fn icon_rgba(path: &Path, size: u32) -> Option<Rgba>;  // Windows: COM STA thread required
pub fn clear_icon_cache();
pub fn read_recent(limit: usize, home: Option<&Path>) -> Vec<FileHit>; // blocking, own thread (Windows: COM STA)
pub fn working_set_bytes() -> Option<usize>;               // diagnostics
```

## Integrating into the app

1. **Spawn once** at startup (any thread; the UI thread is fine, it returns immediately):

   ```rust
   let files = sauron_files::FileIndex::spawn(FileIndexConfig {
       cache_dir: Some(platform::paths::data_dir()),   // files-index.bin goes here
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
   worker thread owned by the handle refreshes every 10 s on demand; the very first call
   after startup can be empty for ~50 ms (up to ~200 ms on macOS).

5. **Icons**: call `icon_rgba(&hit.path, 32)` on the app's existing icon worker thread,
   which on Windows must have called `CoInitializeEx(None, COINIT_APARTMENTTHREADED)`. Results are
   cached per extension (ordinary files) or per path (folders, `.exe`, `.lnk`, `.ico`,
   `.url`, `.cpl`, `.scr`, `.msc`, `.appref-ms`; on macOS folders and packages). Only *icons* are
   ever requested, never thumbnails, so cloud placeholders are not hydrated. On Windows
   ordinary-file icons come from the system image list (max 48 px) and per-path icons honour the
   requested size; on macOS all icons have the requested size.

6. **Settings**: `set_config(cfg)` applies live. Changing roots or ignore rules rescans
   (roots also restart the watcher and clear the index); changing `rescan_interval` or
   `cache_dir` does not. On macOS also offer `protected_folders`, see below.

7. **Quit**: `files.shutdown()` cancels any scan, stops the watcher and saves the cache
   (typically < 100 ms). The handle is `Clone`; shut down once.

Logging goes through `log` (`info` for scan summaries, `warn` for errors, `debug` for
per-event detail).

## Threading model

```
caller threads ──search()──▶ RwLock<Store> (read)  ◀──write── sauron-files-index thread
               ──recent()──▶ Mutex<snapshot>        ◀──write── sauron-files-recent thread
               ──rescan()/set_config()/shutdown()──▶ mpsc ──▶ sauron-files-index thread
notify (ReadDirectoryChangesW / FSEvents) ──events──▶ mpsc ──▶ sauron-files-index thread
macOS: sauron-files-access thread ──"the user has answered"──▶ mpsc ──▶ sauron-files-index thread
```

* **Full scan**: one `ignore::WalkParallel` per root (2–8 threads, `THREAD_MODE_BACKGROUND`
  priority or the macOS "utility" quality of service so the walk yields CPU and disk to the user),
  batches of 256 entries sent to a
  collector that builds a *new* `Store`, which is swapped in under a brief write lock. The
  previous index keeps serving searches during the scan. Metadata comes from directory
  enumeration only; nothing is opened.
* **Live updates**: `notify` events are coalesced per parent directory (300 ms quiet /
  2 s max). For each dirty directory that the index knows, the directory is re-listed
  through the same ignore rules (relative to the index root, as in a full scan) for just the
  changed names and the store is diffed:
  upserts, removals (subtree sweep), and a bounded walk of newly appeared directories
  (walked outside the lock, inserted in one batch). Events under unknown (ignored,
  unindexed) directories cost one hash lookup. A watcher buffer overflow schedules a full
  rescan; so does FSEvents' "must scan subdirectories", unless it is about a folder that isn't
  indexed.
* **Periodic rescan** every `rescan_interval` as the safety net; `rescan()` on demand.
* **Cache**: after each full scan (and at shutdown if dirty), the compacted store is written
  atomically to `files-index.bin` in `cache_dir` (magic, version, config fingerprint, FNV
  checksum). On startup it is loaded only if the fingerprint and roots match.

## Storage

One 24-byte record per entry (`name_off:u32, parent:u32, size:u64, mtime:u32,
name_len:u16, depth:u8, flags:u8`), names in one shared arena, and a `(parent, lowercase
name) → index` hash map for path lookups (on macOS composed and case-folded, see below). Measured ~70 bytes per entry including the hash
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
`.git/`, `node_modules/`, `target/`, `.cargo/`, `.rustup/`, `.npm/`, `.cache/`, `__pycache__/`,
`.venv/`, `venv/`, IDE and package-manager caches, `desktop.ini`, `Thumbs.db`, `~$*`; on Windows
`AppData/`, `$Recycle.Bin/`, `System Volume Information/`; on macOS see below). Plus `extra_ignores`
(same syntax; a leading `!` whitelists). A pattern with a slash other than at the end
(`Downloads/old/`, `/go/pkg/`) is relative to the root. With `respect_ignore_files`: `.gitignore`,
`.ignore` and `.sauronignore` (one glob per line, `#` comments) in any directory under a
root — also in a root's ancestors — whether or not a git repository is present. Hidden
entries are skipped unless `include_hidden`. Symlinks and junctions are indexed as entries
but never followed. Cloud-only directories (`FILE_ATTRIBUTE_RECALL_ON_OPEN`) are skipped;
cloud placeholder *files* are indexed from metadata.

## macOS

**What is indexed.** The default root is the home folder, like on Windows. Left out:

* `~/Library`, whatever the settings. It is macOS's `AppData`: other apps' settings, databases, mail
  and caches, often more files than the rest of the home folder, and some of it guarded by
  permission dialogs. The parts that hold the user's own documents are roots of their own as soon as
  `protected_folders` is on: `~/Library/Mobile Documents` (iCloud Drive, shown as `iCloud Drive/…`)
  and `~/Library/CloudStorage` (Dropbox, Google Drive, OneDrive, …). To index another folder in
  there, make it a root.
* On top of the common ignore rules: `.Trash`, the hidden system folders at the top of disks
  (`.Spotlight-V100`, `.fseventsd`, …), AppleDouble files (`._*`), custom folder icons (`Icon\r`),
  `.localized`, and the toolchain folders that don't start with a dot: `DerivedData/`, `Pods/`,
  `.build/`, `site-packages/`, conda installations, `~/go/pkg/`.
* Entries with the Finder's hidden flag, unless `include_hidden`.
* Other disks, when the root is `/` or the like: `/Volumes`, network mounts, anything mounted below
  a root. A disk is indexed when it is a root itself.

**Permissions.** macOS asks the user before an app may *open* Desktop, Documents, Downloads, cloud
storage and disks that aren't built in; looking at the attributes of such a folder is always
allowed. So by default these folders are entries that can be found, but the index doesn't know
what is inside, and `status().locked` lists them as `NotAsked`. Nothing in this crate brings up a
dialog on its own.

When the user asks for these folders to be searched, set `protected_folders` and keep the setting.
The next scan opens them, on a thread of its own, and macOS shows a dialog for each it has no answer
for. The scan doesn't wait for the user: it goes ahead after half a second without the folders still
in question (`Waiting`) and is repeated when all answers are in. That includes a root added while a
dialog is up: it stays `Waiting` until the doorman, as that thread is called in the code, gets to it.
Changes the watcher reports from a waiting folder are left to that scan. Folders the user has refused are
`Denied`; macOS doesn't ask again, only System Settings → Privacy & Security → Files & Folders helps.
A folder the user has typed in as a root counts as asked for.

There is no public API to find out whether macOS would ask, so the list of folders is ours
(`src/mac/places.rs`). It includes the Music and TV libraries as a precaution. A folder on the list is
only ever entered after the doorman has opened it. One that appears while the index is running (the
folder of a new cloud service, `~/Movies/TV` when the TV app is first used) is first added as a closed
entry, and a scan two seconds later deals with it as above.

**Packages** (`.app`, `.photoslibrary`, `.bundle`, `.framework`, `.xcodeproj`, `.musiclibrary`, …) are
single entries, never opened, and look like files (`is_dir == false`, no size). They are recognised by
the extension: from a list, and otherwise by asking macOS which type the extension stands for.

**Cloud files** are indexed from their attributes and never downloaded. A folder whose listing is
only in the cloud ("dataless") is an entry that isn't entered. As a second line of defence, the
index's threads tell the kernel not to fetch anything on their behalf, because `ignore` does read
`.gitignore` files.

macOS 13 is different for iCloud Drive, which marks such files only since macOS 14. Before, a file that
isn't downloaded, `Report.pdf`, is a hidden stub with the name `.Report.pdf.icloud`. **Those files are not
found on macOS 13**; with `include_hidden` they are, but under the name of the stub. Downloaded files and
other cloud services aren't affected. (This follows from how iCloud Drive worked then. It has not been
tried on macOS 13.)

**Names.** The file system ignores case and doesn't distinguish `é` as one character (NFC) from `e`
plus an accent (NFD); some apps and file servers write the latter. Lookups treat them as equal, a
query finds both whichever way it is typed, and hits show the composed form, so that `highlights`
fit. `FileHit::path` has the bytes on disk. (A volume formatted as case-sensitive can hold two files
whose names only differ in case. The index then keeps one of them.)

**Watcher.** FSEvents watches a whole tree with one stream and collects events for a second before it
reports them. Events in `~/Library` are dropped right away. If FSEvents loses track, or a root is
moved or deleted, everything is scanned again after two seconds. A root that can't be watched because
it is missing (a disk that isn't connected) is tried again at each full scan.

**Recent files** come from Spotlight: files in the home folder that were opened in the last 60 days,
newest first, without apps, hidden files, the insides of packages and `~/Library` (cloud storage is
included). The query has no limit of its own, because Spotlight's loses results in a folder; entries are
read one by one until there are enough. Only Spotlight's index is read, so files in Documents show up without a permission. The
list is empty if Spotlight is turned off, and doesn't have files that were opened by programs which
don't tell macOS, such as command-line tools.

**Priority.** All threads of the index run with the "utility" quality of service. The one below,
"background", can be throttled so much that a search would have to wait for the index's lock.

## Measured (AMD Ryzen 7 9700X, NVMe, release)

* Search over 300k synthetic entries: worst 1.98 ms, mean 1.3 ms (budget 30 ms), 20 MB heap.
* Real profile on the dev machine (21.8k entries after default ignores): full scan 253 ms,
  working-set delta ~10 MB, searches 0.4–0.6 ms, 11 recent shortcuts resolved in 15 ms.
  Reproduce with `cargo test --release --test index -- --ignored --nocapture real_profile`
  (prints entry count, index time, working-set delta and per-query latency; nothing else).

On a Mac (release): the same search over 300k synthetic entries takes 1.7 ms at worst, 1.2 ms on
average. A scan of 23.5k entries in `/usr` and `/System/Library/Frameworks` takes 0.2 s, and 0.09 s
when repeated; Spotlight answers with 30 recent files in 30–65 ms.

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
* macOS: packages (never opened), `~/Library`, closed folders and the permission thread (with a
  stand-in for the dialog), settings changed while a dialog is up, guarded folders that appear later,
  Spotlight's answer for a folder of macOS itself, the hidden flag, links, both encodings of accents, case-only renames, a
  root that is a link or is replaced, and that every walker thread has its settings before it opens a
  folder.
* A temporary folder plays the part of the home folder (`FileIndex::spawn_with_home`, hidden from the
  docs), so that no test asks for the user's recent files, except on Windows, where the list comes from
  `%APPDATA%`.
* `#[ignore]` (read-only on the real machine, run explicitly): `real_profile_index_timing`
  (prints counts/time/memory only), on Windows `shell_icons_decode` and `recent_folder_resolves`, on
  macOS `recent_files_resolve` (prints counts/time only), `search_300k_entries_under_30ms` (release).

## Limitations

* Names only: no content search, no size/date query syntax.
* Watcher coverage on Windows is ReadDirectoryChangesW's: a burst beyond its 64 KiB buffer triggers a
  full rescan; changes while Sauron is not running are caught by the startup scan.
* A newly created directory is walked up to 250k entries per event batch; larger drops are
  completed by the next full scan.
* The ignore crate's semantics apply: a `.gitignore` in the profile root (or above) is
  honoured even outside a repository; `!` re-inclusion inside an excluded directory does not
  re-include (git behaviour).
* Extension-keyed icons are at most 48 px on Windows (system image list); per-path icons are not.
* macOS: folders that need a permission aren't searched until `protected_folders` is set; a custom
  icon pasted onto an ordinary file isn't shown; a folder that becomes available again (a
  reconnected disk) is noticed at the next full scan. If the very first cloud service is set up while
  the index is running, `~/Library/CloudStorage` becomes a root at the next start or `set_config`.
* macOS 13: files in iCloud Drive that aren't downloaded are not found, see "Cloud files" above.
* Nothing is MFT/USN based (that needs the elevated helper planned for M3); a cold scan of a
  large profile is I/O-bound and runs at background priority.
