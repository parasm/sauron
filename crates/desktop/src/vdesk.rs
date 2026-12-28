//! What virtual desktops (Windows) and Spaces (macOS) have in common. The rest is in
//! `win/vdesk.rs` and `mac/vdesk.rs`.

use std::fmt;
use std::time::Duration;

/// Which neighbouring desktop to switch to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// The previous desktop (Win+Ctrl+Left, or ⌃← on a Mac).
    Left,
    /// The next desktop (Win+Ctrl+Right, or ⌃→ on a Mac).
    Right,
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Direction::Left => "left",
            Direction::Right => "right",
        })
    }
}

/// How long [`switch_desktop`](crate::switch_desktop) and friends wait for the user to release
/// modifier keys.
///
/// When invoked from a global hotkey the user's own modifier keys are typically still down.
/// Windows would add them to the shortcut we send (Win+Ctrl+Right on top of a held Alt is
/// Win+Ctrl+Alt+Right, which the shell ignores), so any still held after this timeout are
/// force-released. macOS keeps the two apart; there the shortcut is sent anyway.
pub const MODIFIER_RELEASE_TIMEOUT: Duration = Duration::from_millis(500);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction_display() {
        assert_eq!(Direction::Left.to_string(), "left");
        assert_eq!(Direction::Right.to_string(), "right");
    }
}
