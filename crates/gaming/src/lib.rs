//! # sauron-gaming
//!
//! Gaming-friendly system controls for the Sauron launcher. Windows 10 21H2+ / 11 and
//! macOS 13+, per-user, no admin, UI-agnostic. The API is the same on both systems; what one of
//! them cannot do comes back as [`Error::Unsupported`] with the reason.
//!
//! * [`mouse`] — pointer speed and acceleration ("Enhance pointer precision" on Windows,
//!   "Pointer acceleration" on macOS), bundled as a [`mouse::MouseProfile`].
//! * [`processes`] — a process list with everything a "close background apps" feature needs,
//!   a pure, unit-tested [`processes::plan_kill`] with built-in protection rules, and
//!   [`processes::execute`] (Windows: `WM_CLOSE` first, then `TerminateProcess`; macOS: a polite
//!   Quit, and only ordinary apps), plus [`processes::foreground_process`] /
//!   [`processes::foreground_is_fullscreen`].
//! * [`display`] — monitors, hardware brightness (Windows: WMI for laptop panels, DDC/CI for
//!   external monitors; macOS: built-in and Apple displays), software dimming + night tint via
//!   gamma ramps that works on every monitor, and Windows' Night Light / macOS' Night Shift
//!   settings.
//!
//! ## Threading
//! Everything is synchronous and thread-agnostic. Mouse, gamma and the process list are fast
//! enough for the UI thread. Anything documented as **worker thread** (WMI, DDC/CI,
//! [`display::monitors`], [`processes::execute`]) blocks for tens of milliseconds to seconds.
//! On Windows, functions that need COM initialise it (STA) on the calling thread if nobody has.
//!
//! ## On exit
//! Call [`display::reset_tint`] before the process exits so the user's gamma ramps are
//! restored, and apply the user's saved [`mouse::MouseProfile`] back if you changed it
//! without `persist`.

#![warn(missing_docs)]
#[cfg(not(any(windows, target_os = "macos")))]
compile_error!("sauron-gaming only supports Windows and macOS");

pub mod display;
#[cfg(target_os = "macos")]
mod dynamic;
pub mod mouse;
pub mod processes;
#[cfg(windows)]
mod sys;

use std::fmt;

/// Errors from the gaming controls.
#[derive(Debug)]
pub enum Error {
    /// A value is outside its valid range; the message says which.
    OutOfRange(&'static str),
    /// The device or the system cannot do this (no DDC/CI, no WMI brightness, no display found,
    /// a monitor macOS cannot dim); the message says what.
    Unsupported(&'static str),
    /// The process is protected (built-in list or a safety rule) and is never touched.
    Protected,
    /// The process has already exited.
    NoSuchProcess,
    /// The PID now belongs to a different process than the one in the plan.
    PidReused,
    /// Access denied: on Windows usually an elevated process or window (UIPI) while we are not
    /// elevated, on macOS another user's process.
    AccessDenied,
    /// The display driver rejected the gamma ramp (on Windows: too dark for the default gamma
    /// range, see `display::GAMMA_RANGE_REGISTRY_KEY`); carries the display device name.
    GammaRejected(String),
    /// A WMI call failed (Windows).
    Wmi(String),
    /// A Win32 or COM call failed.
    #[cfg(windows)]
    Win32(windows::core::Error),
    /// A macOS call failed.
    #[cfg(target_os = "macos")]
    Mac(sauron_mac::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::OutOfRange(what) => write!(f, "value out of range: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::Protected => f.write_str("the process is protected"),
            Error::NoSuchProcess => f.write_str("the process no longer exists"),
            Error::PidReused => f.write_str("the process id now belongs to another process"),
            #[cfg(windows)]
            Error::AccessDenied => f.write_str("access denied (elevated process?)"),
            #[cfg(target_os = "macos")]
            Error::AccessDenied => f.write_str("access denied (another user's process?)"),
            Error::GammaRejected(dev) => write!(f, "the display driver rejected the gamma ramp on {dev}"),
            Error::Wmi(msg) => write!(f, "WMI error: {msg}"),
            #[cfg(windows)]
            Error::Win32(e) => write!(f, "Windows error: {e}"),
            #[cfg(target_os = "macos")]
            Error::Mac(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(windows)]
            Error::Win32(e) => Some(e),
            // `Mac` shows the inner message as its own, so it is not repeated as the source.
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

/// For calls about a process or an app, where "not found" means that it has ended.
#[cfg(target_os = "macos")]
impl From<sauron_mac::Error> for Error {
    fn from(e: sauron_mac::Error) -> Self {
        match e {
            sauron_mac::Error::NotFound => Error::NoSuchProcess,
            sauron_mac::Error::NotSupported(why) => Error::Unsupported(why),
            sauron_mac::Error::Os(libc::EPERM, _) => Error::AccessDenied,
            other => Error::Mac(other),
        }
    }
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn errors_from_the_shared_crate_keep_their_meaning() {
        use sauron_mac::Error as Mac;
        assert!(matches!(Error::from(Mac::NotFound), Error::NoSuchProcess));
        assert!(matches!(Error::from(Mac::Os(libc::EPERM, "ending the process")), Error::AccessDenied));
        let refused = Error::from(Mac::NotSupported("this application can't be asked to quit"));
        assert_eq!(refused.to_string(), "not supported: this application can't be asked to quit");
        let other = Error::from(Mac::Timeout);
        assert_eq!(other.to_string(), Mac::Timeout.to_string());
        assert!(std::error::Error::source(&other).is_none(), "the message would appear twice");
    }
}
