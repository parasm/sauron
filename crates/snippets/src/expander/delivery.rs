//! How text gets into an application: the settings and rules both systems share. The keystrokes
//! themselves are made in the system-specific modules.

use std::time::Duration;

/// How the text was delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertMethod {
    /// Typed: keyboard events that carry the characters themselves, whatever the keyboard layout
    /// (`SendInput` with `KEYEVENTF_UNICODE` on Windows, `CGEventKeyboardSetUnicodeString` on macOS).
    Unicode,
    /// Pasted: put on the clipboard, sent Ctrl+V (⌘V on macOS), then restored what the clipboard
    /// had before (its text on Windows; on macOS everything, as far as up to 64 MB of it could be read
    /// within about 1.5 seconds).
    Clipboard,
}

/// Timing and routing knobs for text injection ([`paste_text`](super::paste_text) and the expander).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectOptions {
    /// Pause after each batch of keys so slow applications keep up.
    pub key_delay: Duration,
    /// Text with at least this many characters (or any line break / tab) goes through the clipboard.
    /// macOS makes an exception for long text without line breaks and tabs when the clipboard couldn't be
    /// put back as it was, or holds a password: that is typed all the same.
    pub unicode_limit: usize,
    /// How long to wait after Ctrl+V (⌘V) before restoring the previous clipboard contents.
    pub clipboard_restore_delay: Duration,
}

impl Default for InjectOptions {
    fn default() -> Self {
        Self {
            key_delay: Duration::from_millis(5),
            unicode_limit: 200,
            clipboard_restore_delay: Duration::from_millis(400),
        }
    }
}

/// True when `text` should be typed as Unicode key events rather than pasted.
pub(super) fn use_unicode(text: &str, limit: usize) -> bool {
    !has_breaks(text) && text.chars().count() < limit
}

/// True when typing `text` would press Enter or Tab, which submit forms and send messages.
pub(super) fn has_breaks(text: &str) -> bool {
    text.contains(['\n', '\r', '\t'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_routing() {
        assert!(use_unicode("short", 200));
        assert!(!use_unicode("two\nlines", 200));
        assert!(!use_unicode("tab\there", 200));
        assert!(!use_unicode("cr\rhere", 200));
        assert!(!use_unicode(&"x".repeat(200), 200));
        assert!(use_unicode(&"x".repeat(199), 200));
        assert!(use_unicode(&"😀".repeat(199), 200), "counts chars, not bytes or units");
        assert!(use_unicode("", 1));
    }

    #[test]
    fn inject_options_default() {
        let o = InjectOptions::default();
        assert_eq!(o.unicode_limit, 200);
        assert_eq!(o.clipboard_restore_delay, Duration::from_millis(400));
    }
}
