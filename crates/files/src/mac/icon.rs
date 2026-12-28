//! Icons on macOS, from the shared crate; see [`crate::icon`] for the rules and the cache.

use std::path::Path;

use sauron_mac::image;

use crate::icon::Rgba;

/// Files that carry their own icon. None by extension: on macOS those are packages, which are
/// recognised as such. (A custom icon pasted onto an ordinary file isn't shown.)
pub(crate) const PER_PATH_EXTS: &[&str] = &[];

/// Icon for ordinary files with this (lowercase, possibly empty) extension.
pub(crate) fn ext_icon(ext: &str, size: u32) -> Option<Rgba> {
    image::icon_for_extension(ext, size)
}

/// The plain folder icon.
pub(crate) fn folder_icon(size: u32) -> Option<Rgba> {
    image::icon_for_folder(size)
}

/// Icon of the real item at `path`: an app's, a special folder's, a custom one.
pub(crate) fn path_icon(path: &Path, size: u32) -> Option<Rgba> {
    image::icon_for_path(path, size)
}
