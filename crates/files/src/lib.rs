//! # sauron-files
//!
//! Raycast-style **file search** for the Sauron launcher: a compact, in-memory index of
//! file and folder *names* under the user's profile, built in the background, kept fresh by
//! a file watcher and periodic rescans, and searched with fuzzy matching in a few
//! milliseconds.
//!
//! The crate is UI-agnostic and Windows-only (10 21H2+ / 11, per-user, no admin rights).
//!
//! ```no_run
//! use sauron_files::{FileIndex, FileIndexConfig};
//!
//! let index = FileIndex::spawn(FileIndexConfig {
//!     cache_dir: Some(std::path::PathBuf::from(r"C:\Users\me\AppData\Roaming\Sauron")),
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
//! * `sauron-files-index`: loads the cache, starts the `ReadDirectoryChangesW` watcher
//!   (via `notify`), runs the parallel walk (the `ignore` crate's `WalkParallel`, up to 8
//!   threads in Windows *background mode* priority), applies coalesced file-system events
//!   and periodic rescans, and saves the cache.
//! * `sauron-files-recent`: a COM STA thread resolving `Recent\*.lnk` shortcuts into a
//!   snapshot that [`FileIndex::recent`] serves instantly.
//!
//! Callers never block for longer than the search itself: the index lives behind an
//! `RwLock`, searches take a shared read lock and rank in parallel with rayon, while the
//! indexer swaps a freshly built store in under a brief write lock. [`FileIndex`] is
//! `Clone + Send + Sync`.
//!
//! ## Safety properties
//!
//! No file is ever opened for reading: metadata comes from directory enumeration or
//! `GetFileAttributesExW`, so OneDrive placeholders stay dehydrated. Icons are shell icons
//! only (never thumbnails); ordinary files are resolved by extension without touching the
//! file. See [`icon_rgba`] for the COM requirement.

mod cache;
mod config;
mod icon;
mod index;
mod recent;
mod search;
mod store;
mod walk;
mod winfs;

pub use config::{DEFAULT_IGNORES, FileIndexConfig};
pub use icon::{Rgba, clear_icon_cache, icon_rgba};
pub use index::{FileIndex, IndexStatus};
pub use recent::read_recent;
pub use search::FileHit;
pub use winfs::working_set_bytes;
