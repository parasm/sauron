//! Grabs the text selected in the window that was in front before Sauron opened.

pub use super::os::selection::capture;

/// What to tell the user when there is no selection.
pub const NOTHING_SELECTED: &str = "Select some text in the window you came from, then run this";
