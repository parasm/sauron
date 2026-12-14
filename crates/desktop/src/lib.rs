//! # sauron-desktop
//!
//! Switch Windows, window management and virtual desktops for the Sauron launcher.
//! Windows 10 21H2+ / 11, per-user, no admin, UI-agnostic.
//!
//! * **Switch Windows** — [`list_windows`] returns the windows Alt+Tab would show (most
//!   recently used first), including windows on other virtual desktops (flagged with
//!   [`WindowInfo::on_current_desktop`]); [`window_icon_rgba`] gets their icons;
//!   [`activate`], [`close`], [`minimize`], [`toggle_maximize`] act on them.
//! * **Window management** — [`apply_layout`] with any [`Layout`] (halves, thirds,
//!   quarters, fourths, maximize variants, centre, displays, edges, restore), with gaps,
//!   per-monitor DPI, invisible-border compensation, ½ → ⅔ → ⅓ cycling and a restore
//!   history. The geometry is pure: see [`target_rect`].
//! * **Virtual desktops** — [`switch_desktop`], [`new_desktop`], [`close_desktop`] via the
//!   documented Win+Ctrl shortcuts, and [`desktops`] (count + current index) from the
//!   registry.
//!
//! Window handles are passed as `isize` (`HWND.0 as isize`) so callers need not depend on
//! the same `windows` crate version. Rects are physical pixels in virtual-screen space.
//!
//! ## Threading
//! Everything is synchronous and may be called from any thread. Functions that need COM
//! ([`list_windows`] for off-desktop windows, [`window_icon_rgba`]'s exe fallback)
//! initialise it as STA on the calling thread if it is not initialised yet. The virtual
//! desktop shortcuts may block up to ~0.5 s waiting for the user to release modifier keys.

#[cfg(not(windows))]
compile_error!("sauron-desktop only supports Windows");

mod control;
mod geometry;
mod icon;
mod layout;
mod monitor;
mod switcher;
mod sys;
mod vdesk;

use std::fmt;

pub use control::{activate, close, foreground_window, minimize, toggle_maximize};
pub use geometry::{
    CYCLE_WINDOW, Insets, Layout, LayoutContext, Rect, adjacent_display, display_for_rect, frame_insets,
    move_to_display, outer_from_visible, reanchor, scale_gap, target_rect,
};
pub use icon::{RgbaImage, exe_icon_rgba, window_icon_rgba};
pub use layout::{Bounds, LayoutOptions, apply_layout, move_resize, window_bounds};
pub use monitor::{Monitor, monitors};
pub use switcher::{WindowInfo, list_windows};
pub use vdesk::{Direction, INJECTED_INPUT_MARKER, MODIFIER_RELEASE_TIMEOUT, close_desktop, desktops, new_desktop, switch_desktop};

/// Errors from window and desktop operations.
#[derive(Debug)]
pub enum Error {
    /// The handle does not refer to an existing window.
    InvalidWindow,
    /// The window's thread is hung; synchronous operations on it would block.
    NotResponding,
    /// Windows refused to bring the window to the foreground.
    ForegroundDenied,
    /// [`Layout::Restore`] was requested but Sauron never moved this window.
    NothingToRestore,
    /// The command does not apply here (e.g. Next Display with one monitor, or maximizing
    /// a window that has no maximize box).
    NotApplicable,
    /// The synthetic keyboard input was not (fully) inserted.
    InputBlocked,
    /// A Win32 call failed (e.g. access denied when moving an elevated window).
    Win32(windows::core::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidWindow => f.write_str("the window no longer exists"),
            Error::NotResponding => f.write_str("the window is not responding"),
            Error::ForegroundDenied => f.write_str("Windows refused to bring the window to the foreground"),
            Error::NothingToRestore => f.write_str("there is no earlier position to restore"),
            Error::NotApplicable => f.write_str("the command does not apply to this window"),
            Error::InputBlocked => f.write_str("keyboard input could not be sent"),
            Error::Win32(e) => write!(f, "Windows error: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Win32(e) => Some(e),
            _ => None,
        }
    }
}

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Error::Win32(e)
    }
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;
