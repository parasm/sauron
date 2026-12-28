//! The text the user has selected in another app.

use objc2_core_foundation::CFString;

use crate::ax::{self, Element};
use crate::{Error, Result, app, window};

/// The text selected in the app a window handle belongs to, or in the app in front.
///
/// Reads it through Accessibility, so neither the keyboard nor the clipboard is involved. Many
/// apps answer, but not all: `Ok(None)` means that nothing is selected *or* that the app doesn't
/// tell. Copying with ⌘C is the fallback then. Password fields always give `None`.
pub fn selected_text(handle: Option<isize>) -> Result<Option<String>> {
    let pid = match handle {
        Some(handle) => window::pid_of(handle),
        None => app::frontmost_pid(),
    }
    .ok_or(Error::NotFound)?;
    ax::require_access(pid)?;
    let focused = match Element::application(pid).element(ax::FOCUSED_ELEMENT) {
        Ok(element) => element,
        Err(Error::NotSupported(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    if focused.string(ax::SUBROLE).is_ok_and(|s| s == ax::SECURE_FIELD_SUBROLE) {
        return Ok(None);
    }
    let text = match focused.string(ax::SELECTED_TEXT) {
        Err(Error::Timeout) => return Err(Error::Timeout),
        Ok(text) if !text.is_empty() => Some(text),
        // Web pages describe the selection as a range and turn that into text on request.
        _ => focused
            .attribute(ax::SELECTED_TEXT_RANGE)
            .and_then(|range| focused.attribute_for(ax::STRING_FOR_TEXT_RANGE, &range))
            .ok()
            .and_then(|text| text.downcast_ref::<CFString>().map(|s| s.to_string())),
    };
    Ok(text.filter(|t| !t.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reading a real selection is covered by tests/main_thread.rs, in a text field of its own.

    #[test]
    fn a_window_that_is_gone() {
        assert_eq!(selected_text(Some(0)), Err(Error::NotFound));
        assert_eq!(selected_text(Some(-(i32::MAX as isize))), Err(Error::NotFound));
    }
}
