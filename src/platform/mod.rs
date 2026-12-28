//! Everything that talks to the operating system lives here. Shared types and logic sit in
//! this folder; `windows/` and `macos/` hold the OS halves behind the same function names.

#[cfg_attr(windows, path = "windows/mod.rs")]
#[cfg_attr(target_os = "macos", path = "macos/mod.rs")]
mod os;

pub mod apps;
pub mod deeplink;
pub mod icons;
pub mod media;
pub mod paths;
pub mod selection;
pub mod stats;
pub mod system;
pub mod wording;

pub use os::{ComGuard, autostart, instance, processes, shell, window};
#[cfg(target_os = "macos")]
pub use os::{Problem, on_problem, on_terminate, stay_responsive};
#[cfg(windows)]
pub use os::wide;

/// Whether the app in front covers a whole screen (a game or a video, usually).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fullscreen {
    /// Sauron is in front, so nobody can say.
    Unknown,
    No,
    /// A number that stays the same while this window is full screen.
    Yes(isize),
}
