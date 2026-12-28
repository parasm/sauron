//! Launchable things for Sauron that are neither apps nor files:
//!
//! * [`scripts`]: Raycast-compatible Script Commands (`@raycast.*` / `@sauron.*`
//!   metadata), run in the background with output capture, timeouts, inline refresh and
//!   ANSI colour parsing ([`ansi`]). Windows runs `.ps1`, `.bat`, `.cmd`, `.py`, `.js`
//!   and `.sh` files with a hidden console inside a Job Object; macOS runs `.sh`, `.py`,
//!   `.js`, `.rb`, `.swift`, `.applescript` and executables with a `#!` line in a
//!   session of their own.
//! * [`games`]: read-only discovery of installed Steam and Epic games (on Windows GOG
//!   and Ubisoft too) as launchable protocol URLs.
//!
//! The crate is UI-agnostic and never blocks its caller on process I/O: long work
//! runs on threads the crate owns and is polled (or signalled through callbacks).
//! Windows 10 21H2+ / Windows 11 and macOS 13+, per-user, no elevation required.
//!
//! What differs between the systems sits in `win.rs` and `mac.rs` files next to each
//! other (here, in `scripts/interpreter` and in `scripts/runner`) behind the same names.

#![cfg(any(windows, target_os = "macos"))]
#![warn(missing_docs)]

pub mod ansi;
pub mod games;
#[cfg(target_os = "macos")]
mod mac;
pub mod scripts;
mod util;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;
