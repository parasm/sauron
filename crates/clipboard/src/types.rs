//! Public data types.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::privacy::DEFAULT_EXCLUDED_APPS;

/// Default retention for unpinned entries: 90 days.
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// Default maximum number of entries.
pub const DEFAULT_MAX_ENTRIES: usize = 1000;
/// Default per-entry text cap (UTF-8 bytes): 2 MiB.
pub const DEFAULT_MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// What an entry contains. Used for filtering ([`crate::ClipboardHistory::search`]) and icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipKind {
    /// Plain text that is none of the more specific kinds.
    Text,
    /// A single URL (`https://…`, `www.…`, `file:///…`, custom `scheme://…`).
    Link,
    /// A single e-mail address (optionally `mailto:`).
    Email,
    /// A single CSS-style colour: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `rgba()`, `hsl()`, `hsla()`.
    Color,
    /// A bitmap image.
    Image,
    /// One or more files/folders copied in Explorer (`CF_HDROP`) or the Finder (file URLs).
    Files,
}

impl ClipKind {
    /// True for the kinds whose content is text (Text, Link, Email, Color).
    pub fn is_text(self) -> bool {
        matches!(self, ClipKind::Text | ClipKind::Link | ClipKind::Email | ClipKind::Color)
    }
}

/// Pixel size of an image entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageMeta {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// One clipboard history entry (metadata plus the in-memory part of its content).
#[derive(Clone, Debug, PartialEq)]
pub struct ClipEntry {
    /// Stable id, unique within this history (never reused).
    pub id: u64,
    /// Content kind.
    pub kind: ClipKind,
    /// User-assigned name ([`crate::ClipboardHistory::rename`]); show it instead of the preview when set.
    pub title: Option<String>,
    /// One line, at most [`crate::PREVIEW_CHARS`] characters, whitespace collapsed.
    /// For images: `"Image 1920×1080"`; for files: the file names.
    pub preview: String,
    /// For text kinds: the text, cut to [`crate::INLINE_TEXT_CHARS`] characters.
    /// Use [`crate::ClipboardHistory::full_text`] when `char_count` is larger. `None` for images and files.
    pub text: Option<String>,
    /// For [`ClipKind::Files`]: the copied paths, in clipboard order.
    pub files: Vec<PathBuf>,
    /// For [`ClipKind::Image`]: the full image size.
    pub image: Option<ImageMeta>,
    /// The app that put the data on the clipboard: its executable name on Windows (`"chrome.exe"`), its
    /// app name on macOS (`"Google Chrome"`, or `"Universal Clipboard"` for what was copied on
    /// another device). On macOS, `None` for content that was there before Sauron started.
    pub source_app: Option<String>,
    /// When it was copied (or last re-copied / de-duplicated).
    pub copied_at: SystemTime,
    /// Pinned entries never expire and survive `clear(true)`.
    pub pinned: bool,
    /// Characters in the text as it was copied (before any truncation); 0 for images and files.
    pub char_count: usize,
    /// True when the text exceeded `max_text_bytes` and only its beginning was kept.
    pub truncated: bool,
}

/// Configuration for [`crate::ClipboardHistory`].
#[derive(Clone, Debug, PartialEq)]
pub struct ClipboardConfig {
    /// Directory for the encrypted index and blobs (created if missing).
    /// Fixed at spawn: changes through `set_config` are ignored.
    pub data_dir: PathBuf,
    /// Unpinned entries older than this are deleted. `None` keeps them forever.
    pub max_age: Option<Duration>,
    /// Maximum number of entries; the oldest unpinned ones are evicted first.
    /// Pinned entries are never evicted, so the history can exceed this when many are pinned.
    pub max_entries: usize,
    /// Apps whose copies are never recorded, ignoring case: executable names on Windows (`.exe`
    /// optional), app names or bundle identifiers on macOS.
    pub excluded_apps: Vec<String>,
    /// Per-entry text cap in UTF-8 bytes; longer text is truncated and flagged.
    pub max_text_bytes: usize,
}

impl ClipboardConfig {
    /// Defaults (90 days, 1000 entries, password managers excluded, 2 MiB text) storing in `data_dir`.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            max_age: Some(DEFAULT_MAX_AGE),
            max_entries: DEFAULT_MAX_ENTRIES,
            excluded_apps: DEFAULT_EXCLUDED_APPS.iter().map(|s| s.to_string()).collect(),
            max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
        }
    }
}

/// Options for [`crate::ClipboardHistory::paste`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PasteOptions {
    /// Paste only the text (drops HTML/RTF; files paste as their paths). Ignored for images.
    pub plain_text: bool,
    /// The window to paste into, normally the one that was in the foreground before Sauron showed
    /// itself: an `HWND` as `isize`, or on macOS a handle from `sauron_mac::window::front`. `None`
    /// pastes into whatever is foreground (on macOS, once that isn't Sauron any more).
    pub target_window: Option<isize>,
}
