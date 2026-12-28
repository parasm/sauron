//! Snippets for Sauron: Raycast-compatible dynamic placeholders, a JSON snippet store and
//! system-wide keyword expansion.
//!
//! * [`placeholders`]: parse and render `{date format="…"}`, `{clipboard}`, `{argument}`, `{cursor}` …
//!   (also used by quicklinks and AI commands).
//! * [`store`]: [`store::SnippetStore`], a shared, persisted collection with fuzzy search and
//!   Raycast/Espanso import.
//! * [`expander`]: [`expander::Expander`], which listens to the keyboard and replaces typed keywords with
//!   their rendered snippet in any application, driven by the pure [`expander::Matcher`] state machine.
//!   A low-level keyboard hook on Windows, a listen-only event tap on macOS, where it needs the
//!   Accessibility permission.
//!
//! Runs on Windows and macOS with the same API. The first two modules are plain Rust; what differs is
//! in `expander::win` and `expander::mac`.

#![warn(missing_docs)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod expander;
pub mod placeholders;
pub mod store;

pub use expander::{Expander, ExpanderConfig, ExpansionMode};
pub use placeholders::{ArgumentSpec, Context, Encoding, Rendered, Template};
pub use store::{Snippet, SnippetDraft, SnippetStore};
