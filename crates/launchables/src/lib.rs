//! Launchable things for Sauron that are neither apps nor files:
//!
//! * [`scripts`]: Raycast-compatible Script Commands (`@raycast.*` / `@sauron.*`
//!   metadata) for `.ps1`, `.bat`, `.cmd`, `.py`, `.js` and `.sh` files, run with a
//!   hidden console inside a Job Object, with output capture, timeouts, inline
//!   refresh and ANSI colour parsing ([`ansi`]).
//! * [`games`]: read-only discovery of installed Steam, Epic, GOG and Ubisoft games
//!   as launchable protocol URLs.
//!
//! The crate is UI-agnostic and never blocks its caller on process I/O: long work
//! runs on threads the crate owns and is polled (or signalled through callbacks).
//! Windows 10 21H2+ / Windows 11, per-user, no elevation required.

#![cfg(windows)]
#![warn(missing_docs)]

pub mod ansi;
pub mod games;
pub mod scripts;
mod util;
mod win;
