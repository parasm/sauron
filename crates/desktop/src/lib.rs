//! # sauron-desktop
//!
//! Switch Windows, window management and virtual desktops for the Sauron launcher.
//! Windows 10 21H2+ / 11 and macOS 13+, per-user, no admin, UI-agnostic.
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
//!   documented shortcuts, and [`desktops`] (count + current index).
//!
//! The functions, their types and their meaning are the same on both systems. What differs:
//!
//! | | Windows | macOS |
//! |---|---|---|
//! | window handles (`isize`) | `HWND.0 as isize` | `CGWindowID`, or `-(process id)` for an app in front without a window |
//! | coordinates ([`Rect`]) | physical pixels in virtual-screen space | points, origin at the top left of the main display |
//! | permission | none (elevated windows can't be moved) | Accessibility, for everything that changes a window or presses keys |
//! | maximized | a state of the window | fills the work area, or is in full screen |
//! | virtual desktops | switch, create, close | Spaces: switch only |
//!
//! ## Threading
//! Everything is synchronous and may be called from any thread.
//!
//! On Windows, functions that need COM ([`list_windows`] for off-desktop windows,
//! [`window_icon_rgba`]'s exe fallback) initialise it as STA on the calling thread if it is not
//! initialised yet.
//!
//! On macOS the app that owns a window has to cooperate, so the functions that change windows
//! block until it has answered, half a second per request at most ([`Error::NotResponding`]).
//! [`apply_layout`] on a window in full screen takes about a second. Prefer a worker thread for
//! both.
//!
//! The virtual desktop shortcuts may block up to ~0.5 s waiting for the user to release modifier
//! keys.

#[cfg(not(any(windows, target_os = "macos")))]
compile_error!("sauron-desktop only supports Windows and macOS");

mod geometry;
mod layout;
mod monitor;
mod switcher;
mod vdesk;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

/// This platform's half of the crate: the same names on both.
#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

use std::fmt;

pub use geometry::{
    CYCLE_WINDOW, Insets, Layout, LayoutContext, Rect, adjacent_display, display_for_rect, frame_insets,
    move_to_display, outer_from_visible, reanchor, scale_gap, target_rect,
};
pub use layout::{Bounds, LayoutOptions, apply_layout, move_resize};
pub use monitor::Monitor;
pub use os::{
    INJECTED_INPUT_MARKER, activate, close, close_desktop, desktops, exe_icon_rgba, foreground_window, list_windows,
    minimize, monitors, new_desktop, switch_desktop, toggle_maximize, window_bounds, window_icon_rgba,
};
pub use switcher::WindowInfo;
pub use vdesk::{Direction, MODIFIER_RELEASE_TIMEOUT};

/// An icon as straight (unpremultiplied) RGBA: `(width, height, pixels)`.
pub type RgbaImage = (u32, u32, Vec<u8>);

/// Errors from window and desktop operations. The messages are written for the user.
#[derive(Debug)]
pub enum Error {
    /// The handle does not refer to an existing window.
    InvalidWindow,
    /// The window's thread (Windows) or app (macOS) is hung; synchronous operations on it would
    /// block.
    NotResponding,
    /// The system refused to bring the window to the foreground.
    ForegroundDenied,
    /// [`Layout::Restore`] was requested but Sauron never moved this window.
    NothingToRestore,
    /// The command does not apply here (e.g. Next Display with one monitor, or maximizing
    /// a window that has no maximize box or a fixed size).
    NotApplicable,
    /// The synthetic keyboard input was not (fully) inserted.
    InputBlocked,
    /// A Win32 call failed (e.g. access denied when moving an elevated window).
    #[cfg(windows)]
    Win32(windows::core::Error),
    /// The user hasn't given Sauron the Accessibility permission. The message says where to do
    /// that; `sauron_mac::permissions` can open the place.
    #[cfg(target_os = "macos")]
    PermissionNeeded,
    /// macOS, or this window, can't do that. The text says why.
    #[cfg(target_os = "macos")]
    Unsupported(&'static str),
    /// Another failure reported by macOS.
    #[cfg(target_os = "macos")]
    Mac(sauron_mac::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidWindow => f.write_str("the window no longer exists"),
            Error::NotResponding => f.write_str("the window is not responding"),
            #[cfg(windows)]
            Error::ForegroundDenied => f.write_str("Windows refused to bring the window to the foreground"),
            #[cfg(target_os = "macos")]
            Error::ForegroundDenied => f.write_str("macOS didn't bring the window to the front"),
            Error::NothingToRestore => f.write_str("there is no earlier position to restore"),
            Error::NotApplicable => f.write_str("the command does not apply to this window"),
            Error::InputBlocked => f.write_str("keyboard input could not be sent"),
            #[cfg(windows)]
            Error::Win32(e) => write!(f, "Windows error: {e}"),
            // One wording for all of Sauron.
            #[cfg(target_os = "macos")]
            Error::PermissionNeeded => sauron_mac::Error::NotTrusted.fmt(f),
            #[cfg(target_os = "macos")]
            Error::Unsupported(why) => f.write_str(why),
            #[cfg(target_os = "macos")]
            Error::Mac(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(windows)]
            Error::Win32(e) => Some(e),
            #[cfg(target_os = "macos")]
            Error::Mac(e) => Some(e),
            _ => None,
        }
    }
}

#[cfg(windows)]
impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Error::Win32(e)
    }
}

#[cfg(target_os = "macos")]
impl From<sauron_mac::Error> for Error {
    fn from(e: sauron_mac::Error) -> Self {
        match e {
            sauron_mac::Error::NotTrusted => Error::PermissionNeeded,
            sauron_mac::Error::NotFound => Error::InvalidWindow,
            sauron_mac::Error::NotSupported(why) => Error::Unsupported(why),
            sauron_mac::Error::Timeout => Error::NotResponding,
            e => Error::Mac(e),
        }
    }
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "macos")]
    fn messages_say_what_to_do_on_a_mac() {
        assert_eq!(
            Error::from(sauron_mac::Error::NotTrusted).to_string(),
            "Allow Sauron under System Settings → Privacy & Security → Accessibility"
        );
        assert!(matches!(Error::from(sauron_mac::Error::NotFound), Error::InvalidWindow));
        assert!(matches!(Error::from(sauron_mac::Error::Timeout), Error::NotResponding));
        assert_eq!(Error::from(sauron_mac::Error::NotSupported("no close button")).to_string(), "no close button");
        assert_eq!(Error::from(sauron_mac::Error::Ax(-25200)).to_string(), "Accessibility error -25200");
        for e in [Error::ForegroundDenied, Error::InvalidWindow, Error::NotApplicable, Error::InputBlocked] {
            assert!(!e.to_string().contains("Windows"), "{e}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn messages_on_windows() {
        assert_eq!(Error::ForegroundDenied.to_string(), "Windows refused to bring the window to the foreground");
    }
}
