//! Raycast-style clipboard history for Sauron.
//!
//! [`ClipboardHistory::spawn`] starts two threads owned by the returned handle:
//!
//! - **monitor**: a message-only window registered with `AddClipboardFormatListener`.
//!   On `WM_CLIPBOARDUPDATE` (debounced) it opens the clipboard, applies the privacy
//!   rules, copies the raw formats out and hands them to the store thread.
//! - **store**: classifies and decodes captures, de-duplicates, enforces retention,
//!   and persists everything to `data_dir`, encrypted with DPAPI (current user).
//!
//! All query methods only take a short in-memory lock. Clipboard writes ([`ClipboardHistory::copy`])
//! run on the calling thread; the focus + `Ctrl+V` part of [`ClipboardHistory::paste`] runs on a
//! short-lived worker thread.
//!
//! Clipboard contents are never logged; log lines only carry kinds, sizes and app names.

#![cfg(windows)]
#![warn(missing_docs)]

mod capture;
mod classify;
mod dpapi;
mod formats;
mod history;
mod imaging;
mod persist;
mod privacy;
mod store;
mod types;
mod win;

use std::fmt;

pub use classify::parse_color;
pub use history::ClipboardHistory;
pub use privacy::DEFAULT_EXCLUDED_APPS;
pub use types::{
    ClipEntry, ClipKind, ClipboardConfig, DEFAULT_MAX_AGE, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_TEXT_BYTES, ImageMeta,
    PasteOptions,
};
pub use win::clipboard::{copy_text, read_text};

/// Maximum number of characters of an entry's text kept in memory and returned in
/// [`ClipEntry::text`]. Longer texts are stored in full on disk; use [`ClipboardHistory::full_text`].
pub const INLINE_TEXT_CHARS: usize = 4096;

/// Maximum length, in characters, of [`ClipEntry::preview`].
pub const PREVIEW_CHARS: usize = 200;

/// Maximum width/height of the thumbnails returned by [`ClipboardHistory::thumbnail_rgba`].
pub const THUMBNAIL_SIZE: u32 = 256;

/// Errors returned by this crate. Messages never contain clipboard contents.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// No history entry has this id (it may have been deleted or expired).
    NotFound(u64),
    /// Another application kept the clipboard open; try again.
    ClipboardBusy,
    /// `target_window` is not a valid window handle.
    InvalidWindow,
    /// A Win32 call failed.
    Windows(windows::core::Error),
    /// Reading or writing `data_dir` failed.
    Io(std::io::Error),
    /// Stored data could not be decrypted or parsed.
    Corrupt(&'static str),
    /// An image could not be decoded or encoded.
    Image(String),
    /// A background thread could not be started.
    Thread(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotFound(id) => write!(f, "clipboard entry {id} not found"),
            Error::ClipboardBusy => f.write_str("the clipboard is in use by another application"),
            Error::InvalidWindow => f.write_str("the target window no longer exists"),
            Error::Windows(e) => write!(f, "Windows error: {e}"),
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Corrupt(what) => write!(f, "corrupt clipboard data: {what}"),
            Error::Image(e) => write!(f, "image error: {e}"),
            Error::Thread(e) => write!(f, "could not start clipboard thread: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Windows(e) => Some(e),
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Error::Windows(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Crate-wide result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;
