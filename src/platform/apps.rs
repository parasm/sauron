//! Installed applications and their icons.

pub use super::os::apps::{enumerate, icon_for_path, icon_rgba};

#[derive(Clone, Debug)]
pub struct AppEntry {
    /// Display name, e.g. "Visual Studio Code".
    pub name: String,
    /// What `shell::launch_app` takes: an AppUserModelID or parsing path (launched through
    /// `shell:AppsFolder\<app_id>`), or the bundle path on macOS.
    pub app_id: String,
    /// Resolved executable/shortcut target for desktop apps (None for Store apps); the bundle
    /// path on macOS.
    pub target: Option<String>,
    /// Other names people type for it (the file name or executable, when they differ).
    pub aliases: Vec<String>,
}
