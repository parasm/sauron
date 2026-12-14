//! Thin, safe-ish wrappers over the Win32 clipboard, window and input APIs.

pub(crate) mod clipboard;
pub(crate) mod input;
pub(crate) mod monitor;

/// NUL-terminated UTF-16 for `PCWSTR` parameters.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
