//! Raycast-style clipboard history for Sauron, on Windows and macOS.
//!
//! [`ClipboardHistory::spawn`] starts two threads owned by the returned handle:
//!
//! - **monitor**: notices clipboard changes, applies the privacy rules, copies the raw formats out
//!   and hands them to the store thread. On Windows it is a message-only window registered with
//!   `AddClipboardFormatListener`; macOS has no such notification, so there it compares the
//!   pasteboard's change count four times a second.
//! - **store**: classifies and decodes captures, de-duplicates, enforces retention,
//!   and persists everything to `data_dir`, encrypted: with DPAPI (current user) on Windows, with
//!   AES-256-GCM and a key from the user's login keychain on macOS.
//!
//! All query methods only take a short in-memory lock. Clipboard writes ([`ClipboardHistory::copy`])
//! run on the calling thread; the focus + `Ctrl+V` / `⌘V` part of [`ClipboardHistory::paste`] runs on a
//! short-lived worker thread.
//!
//! Clipboard contents are never logged; log lines only carry kinds, sizes and app names.
//!
//! ## macOS
//!
//! - **The key** is made when there is something to save for the first time, and read back at every start.
//!   macOS asks the user before it gives the key to an app with a different code signature, which
//!   an ad-hoc signed build has after each update. That happens on a thread of its own; meanwhile the
//!   history works in memory. If the key can't be had, it stays there for the session, nothing
//!   on disk is touched, and [`ClipboardHistory::notice`] says so.
//! - **Reading the clipboard** may be restricted by the user (macOS 15.4 and later). Unless Sauron is
//!   allowed to read it without asking each time, nothing is recorded and `notice` says so.
//! - **Pasting** into other apps needs the Accessibility permission. Without it the entry is copied, and the
//!   error says what to allow.
//! - **Source apps**: macOS doesn't say who filled the clipboard. It is taken to be the app in front
//!   at the time, unless the content names its source (`org.nspasteboard.source`).

#![cfg(any(windows, target_os = "macos"))]
#![warn(missing_docs)]

mod capture;
mod classify;
#[cfg(any(windows, test))]
mod formats;
mod history;
mod imaging;
#[cfg(target_os = "macos")]
mod mac;
mod persist;
mod privacy;
mod storage;
mod store;
mod types;
mod vault;
#[cfg(windows)]
mod win;

/// The operating system's side. Both modules offer the same names.
#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

use std::fmt;

pub use classify::parse_color;
pub use history::ClipboardHistory;
#[cfg(target_os = "macos")]
pub use os::ignore_change;
pub use os::{copy_text, read_text};
pub use privacy::DEFAULT_EXCLUDED_APPS;
pub use types::{
    ClipEntry, ClipKind, ClipboardConfig, DEFAULT_MAX_AGE, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_TEXT_BYTES, ImageMeta,
    PasteOptions,
};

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
    #[cfg(windows)]
    Windows(windows::core::Error),
    /// Sauron may not press keys in other apps. The entry *is* on the clipboard; the message says so,
    /// and what to allow. Offer `sauron_mac::permissions::prompt_accessibility`.
    #[cfg(target_os = "macos")]
    PasteNotAllowed,
    /// The paste target didn't come to the front, so nothing was pasted.
    #[cfg(target_os = "macos")]
    TargetNotInFront,
    /// This history was made by [`ClipboardHistory::spawn_detached`] and never touches the clipboard.
    #[cfg(target_os = "macos")]
    Detached,
    /// A macOS call failed.
    #[cfg(target_os = "macos")]
    Mac(sauron_mac::Error),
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
            #[cfg(windows)]
            Error::Windows(e) => write!(f, "Windows error: {e}"),
            #[cfg(target_os = "macos")]
            Error::PasteNotAllowed => write!(
                f,
                "it's on the clipboard now, press ⌘V to paste it. To let Sauron do that: {}",
                sauron_mac::Error::NotTrusted
            ),
            #[cfg(target_os = "macos")]
            Error::TargetNotInFront => f.write_str("the target app did not come to the front"),
            #[cfg(target_os = "macos")]
            Error::Detached => f.write_str("this is a demo history, which leaves the clipboard alone"),
            #[cfg(target_os = "macos")]
            Error::Mac(e) => write!(f, "{e}"),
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
            #[cfg(windows)]
            Error::Windows(e) => Some(e),
            #[cfg(target_os = "macos")]
            Error::Mac(e) => Some(e),
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

#[cfg(windows)]
impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Error::Windows(e)
    }
}

#[cfg(target_os = "macos")]
impl From<sauron_mac::Error> for Error {
    fn from(e: sauron_mac::Error) -> Self {
        Error::Mac(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Crate-wide result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;
