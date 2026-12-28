//! Shared macOS plumbing for Sauron.
//!
//! The feature crates and the app talk to macOS through this crate instead of declaring their
//! own FFI, so window handles, app names, coordinates and permission handling mean the same
//! thing everywhere (the conventions are in `docs/MACOS.md`):
//!
//! | Module | What it does |
//! |---|---|
//! | [`window`] | window list, [`window::front`] / [`window::activate`], [`window::AxWindow`] to move, minimise, close |
//! | [`app`] | running applications, which one is in front, activate / quit / hide |
//! | [`process`] | process list, app names from paths, terminate / kill |
//! | [`keys`] | synthetic keystrokes, typing text, media keys, keyboard layout |
//! | [`selection`] | the text selected in the app in front, without touching the clipboard |
//! | [`pasteboard`] | reading, writing, saving and restoring pasteboards |
//! | [`image`] | icons of files, apps and file types as RGBA; decoding images |
//! | [`display`] | displays with their usable area, the mouse position |
//! | [`permissions`] | privacy permissions: check, ask, open the right settings pane |
//! | [`keychain`] | secrets in the login keychain |
//! | [`script`] | AppleScript through `osascript`, with a timeout |
//! | [`main_thread`] | running code on the main thread |
//!
//! ## Rules this crate keeps
//!
//! * **Any thread.** Every function may be called from any thread unless its documentation says
//!   otherwise. What macOS only allows on the main thread is sent there with a timeout, and has
//!   a documented fallback for when the main run loop isn't running.
//! * **No surprise prompts.** Only functions named `prompt_…` ask for a permission. By the nature of
//!   what they do, three more can make macOS ask the user something: [`script::run_applescript`],
//!   when a script talks to another app for the first time; [`keychain`], when the app's signature
//!   has changed; and reading the clipboard where the user has macOS 15.4 or later ask about it
//!   ([`pasteboard::Pasteboard::read_access`]).
//! * **No endless waits.** Requests to other applications carry a timeout.
//! * **No `unsafe` for callers**, and no Objective-C types in signatures.
//!
//! On other systems the crate is empty.

#![cfg(target_os = "macos")]
#![warn(missing_docs)]

pub mod app;
mod ax;
pub mod display;
mod dynamic;
mod error;
pub mod image;
pub mod keychain;
pub mod keys;
pub mod main_thread;
pub mod pasteboard;
pub mod permissions;
pub mod process;
mod rect;
pub mod script;
pub mod selection;
mod url;
pub mod window;

pub use error::{Error, Result};
pub use rect::Rect;
