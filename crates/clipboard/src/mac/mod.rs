//! The macOS side: the pasteboard, watching it, pasting into other apps, and the encryption key.
//! System calls go through `sauron-mac`; there is no unsafe code here.

mod board;
mod monitor;
mod paste;
mod vault;

use std::sync::Arc;

pub use board::{copy_text, ignore_change, read_text};

pub(crate) use board::Board;
pub(crate) use monitor::Monitor;
#[cfg(test)]
pub(crate) use {
    board::tests::{FakeDesk, test_board},
    vault::StoredKey,
    vault::tests::{Secrets, test_vault},
};

use crate::history::Parts;

/// What the real history works with: the clipboard and a key in the Keychain.
pub(crate) fn live_parts() -> Parts {
    Parts { board: Arc::new(Board::general()), keys: Some(Arc::new(vault::StoredKey(vault::Keychain))), monitor: true }
}

/// What a detached history works with: nothing outside this process. Without a key it can't read
/// or write files either, so it lives in memory.
pub(crate) fn detached_parts() -> Parts {
    Parts { board: Arc::new(Board::detached()), keys: None, monitor: false }
}
