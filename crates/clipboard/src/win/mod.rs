//! Thin, safe-ish wrappers over the Win32 clipboard, window and input APIs, and DPAPI.

mod board;
pub(crate) mod clipboard;
pub(crate) mod dpapi;
pub(crate) mod input;
pub(crate) mod monitor;

use std::sync::Arc;

pub use clipboard::{copy_text, read_text};

pub(crate) use board::Board;
pub(crate) use monitor::Monitor;

use crate::history::Parts;

/// What the real history works with: the clipboard, watched, and DPAPI.
pub(crate) fn live_parts() -> Parts {
    Parts { monitor: true, ..detached_parts() }
}

/// What a detached history works with: the clipboard is written on request, but never read.
pub(crate) fn detached_parts() -> Parts {
    Parts { board: Arc::new(Board::new()), keys: Some(Arc::new(dpapi::Dpapi)), monitor: false }
}

#[cfg(test)]
pub(crate) fn test_vault() -> Box<dyn crate::vault::Vault> {
    Box::new(dpapi::Dpapi)
}

/// NUL-terminated UTF-16 for `PCWSTR` parameters.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
