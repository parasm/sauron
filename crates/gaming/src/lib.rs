//! # sauron-gaming
//!
//! Gaming-friendly system controls for the Sauron launcher. Windows 10 21H2+ / 11, per-user,
//! no admin, UI-agnostic.
//!
//! * [`mouse`] — pointer speed and "Enhance pointer precision" (acceleration), bundled as a
//!   [`mouse::MouseProfile`]. Speed 10 with acceleration off is 1:1 raw input.
//! * [`processes`] — a process list with everything a "close background apps" feature needs,
//!   a pure, unit-tested [`processes::plan_kill`] with a built-in protected list, and
//!   [`processes::execute`] (`WM_CLOSE` first, then `TerminateProcess`), plus
//!   [`processes::foreground_process`] / [`processes::foreground_is_fullscreen`].
//! * [`display`] — monitors, hardware brightness (WMI for laptop panels, DDC/CI for external
//!   monitors), software dimming + night tint via gamma ramps that works on every monitor,
//!   and a read-only Windows Night Light check.
//!
//! ## Threading
//! Everything is synchronous and thread-agnostic. Mouse, gamma and the process list are fast
//! enough for the UI thread. Anything documented as **worker thread** (WMI, DDC/CI,
//! [`display::monitors`], [`processes::execute`] with a graceful timeout) blocks for tens of
//! milliseconds to seconds. Functions that need COM initialise it (STA) on the calling
//! thread if nobody has.
//!
//! ## On exit
//! Call [`display::reset_tint`] before the process exits so the user's gamma ramps are
//! restored, and apply the user's saved [`mouse::MouseProfile`] back if you changed it
//! without `persist`.

#![warn(missing_docs)]
#[cfg(not(windows))]
compile_error!("sauron-gaming only supports Windows");

pub mod display;
pub mod mouse;
pub mod processes;
mod sys;

use std::fmt;

/// Errors from the gaming controls.
#[derive(Debug)]
pub enum Error {
    /// A value is outside its valid range; the message says which.
    OutOfRange(&'static str),
    /// The device cannot do this (no DDC/CI, no WMI brightness, no display found).
    Unsupported(&'static str),
    /// The process is protected (built-in list or a safety rule) and is never touched.
    Protected,
    /// The process has already exited.
    NoSuchProcess,
    /// The PID now belongs to a different process than the one in the plan.
    PidReused,
    /// Access denied: usually an elevated process or window (UIPI) while we are not elevated.
    AccessDenied,
    /// The display driver rejected the gamma ramp (too dark for the default gamma range);
    /// carries the display device name. See [`display::GAMMA_RANGE_REGISTRY_KEY`].
    GammaRejected(String),
    /// A WMI call failed.
    Wmi(String),
    /// A Win32 or COM call failed.
    Win32(windows::core::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::OutOfRange(what) => write!(f, "value out of range: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::Protected => f.write_str("the process is protected"),
            Error::NoSuchProcess => f.write_str("the process no longer exists"),
            Error::PidReused => f.write_str("the process id now belongs to another process"),
            Error::AccessDenied => f.write_str("access denied (elevated process?)"),
            Error::GammaRejected(dev) => write!(f, "the display driver rejected the gamma ramp on {dev}"),
            Error::Wmi(msg) => write!(f, "WMI error: {msg}"),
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
