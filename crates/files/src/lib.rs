//! # sauron-files
//!
//! Raycast-style **file search** for the Sauron launcher: a compact, in-memory index of
//! file and folder *names* under the user's home folder, built in the background, kept fresh by
//! a file watcher and periodic rescans, and searched with fuzzy matching in a few
//! milliseconds.
//!
//! The crate is UI-agnostic and runs on Windows (10 21H2+ / 11, per-user, no admin rights) and
//! macOS (13+).
//!
//! ```no_run
//! use sauron_files::{FileIndex, FileIndexConfig};
//!
//! let index = FileIndex::spawn(FileIndexConfig {
//!     // %APPDATA%\Sauron, ~/Library/Application Support/Sauron
//!     cache_dir: Some(std::path::PathBuf::from("the app's data folder")),
//!     ..FileIndexConfig::default()
//! });
//! // From the UI thread, on every keystroke:
//! for hit in index.search("report.pdf", 20) {
//!     println!("{} in {} (score {})", hit.name, hit.parent_display, hit.score);
//! }
//! // When quitting:
//! index.shutdown();
//! ```
//!
//! ## Threading model
//!
//! [`FileIndex::spawn`] starts two threads owned by the handle:
//!
//! * `sauron-files-index`: loads the cache, starts the watcher (`ReadDirectoryChangesW` or
//!   FSEvents, via `notify`), runs the parallel walk (the `ignore` crate's `WalkParallel`, up to 8
//!   threads, in Windows *background mode* priority or the macOS *utility* quality of service),
//!   applies coalesced file-system events and periodic rescans, and saves the cache.
//! * `sauron-files-recent`: gathers the recently used files into a snapshot that
//!   [`FileIndex::recent`] serves instantly. On Windows it is a COM STA thread resolving
//!   `Recent\*.lnk` shortcuts, on macOS it asks Spotlight.
//!
//! On macOS there is a third one while it is needed, `sauron-files-access`. It opens the folders for
//! which macOS may ask the user for permission, so that only it has to wait for the answer.
//!
//! Callers never block for longer than the search itself: the index lives behind an
//! `RwLock`, searches take a shared read lock and rank in parallel with rayon, while the
//! indexer swaps a freshly built store in under a brief write lock. [`FileIndex`] is
//! `Clone + Send + Sync`.
//!
//! ## Safety properties
//!
//! No file is ever opened for reading, apart from ignore files such as `.gitignore`: metadata comes
//! from directory enumeration, `GetFileAttributesExW` or `lstat`, so OneDrive placeholders stay
//! dehydrated and iCloud files aren't downloaded. Icons are file icons only (never thumbnails);
//! ordinary files are resolved by extension without touching the file. See [`icon_rgba`] for the COM
//! requirement on Windows.
//!
//! ## macOS
//!
//! * **Permissions.** Nothing here makes macOS show a permission dialog until the app sets
//!   [`FileIndexConfig::protected_folders`]. Until then Desktop, Documents, Downloads and cloud
//!   storage are listed but not opened, and [`IndexStatus::locked`] says so.
//! * **Packages** (apps, photo libraries, Xcode projects, …) are single entries that look like files,
//!   as in the Finder, and are never opened.
//! * **Names.** Upper and lower case and the two encodings of accented letters are equal, as they are
//!   to the file system. [`FileHit::path`] has the exact name, [`FileHit::name`] the composed one.
//! * `~/Library` is left out except for cloud storage; see [`FileIndexConfig::roots`].

mod cache;
mod config;
mod icon;
mod index;
#[cfg(target_os = "macos")]
mod mac;
mod meta;
mod names;
mod search;
mod store;
#[cfg(test)]
mod testutil;
mod walk;
#[cfg(windows)]
mod win;

/// The module for the system this is built for.
#[cfg(target_os = "macos")]
use mac as sys;
#[cfg(windows)]
use win as sys;

pub use config::{DEFAULT_IGNORES, FileIndexConfig};
pub use icon::{Rgba, clear_icon_cache, icon_rgba};
pub use index::{FileIndex, IndexStatus, LockReason, LockedFolder};
pub use search::FileHit;
pub use sys::fs::working_set_bytes;
pub use sys::recent::read_recent;
