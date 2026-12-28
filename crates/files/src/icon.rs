//! File icons as straight-alpha RGBA, with a process-wide cache.
//!
//! Ordinary files are cached per extension and resolved without touching the file itself (so cloud
//! placeholders are never downloaded). Folders, and files that carry their own icon (executables,
//! shortcuts and `.ico` files on Windows; apps and other packages on macOS), are cached per path.
//! Only icons are requested, never thumbnails. `win::icon` and `mac::icon` do the drawing.
//!
//! **Threading:** on Windows, call on a thread that has initialised COM as an STA
//! (`CoInitializeEx(None, COINIT_APARTMENTTHREADED)`), e.g. the app's icon worker. On macOS any
//! thread will do; a worker is best, because an icon can take a few milliseconds.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use crate::names::path_key;
use crate::sys::fs::stat;
use crate::sys::icon::{PER_PATH_EXTS, ext_icon, folder_icon, path_icon};

/// `(width, height, straight RGBA bytes)`.
pub type Rgba = (u32, u32, Vec<u8>);

const CACHE_CAP: usize = 4096;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum Key {
    Ext(String),
    Path(String),
    Folder,
}

type IconCache = HashMap<(Key, u32), Option<Arc<Rgba>>>;

static CACHE: LazyLock<Mutex<IconCache>> = LazyLock::new(Mutex::default);

/// The system's icon for `path` as straight (unpremultiplied) RGBA, at least `size`×`size` when
/// available (exact size is not guaranteed; scale on the caller's side). `None` when the
/// system has nothing to offer. Results are cached: per extension for ordinary files, per
/// path for folders and files with an icon of their own.
///
/// On Windows this must run on a COM-initialised STA thread. Never reads file contents of
/// ordinary files and never produces thumbnails.
pub fn icon_rgba(path: &Path, size: u32) -> Option<Rgba> {
    let size = size.clamp(8, 256);
    let key = key_for(path);
    if let Some(hit) = CACHE.lock().ok()?.get(&(key.clone(), size)) {
        return hit.as_ref().map(|a| (**a).clone());
    }
    let result = match &key {
        Key::Ext(ext) => ext_icon(ext, size),
        Key::Folder => folder_icon(size),
        Key::Path(_) => path_icon(path, size).or_else(|| ext_icon(&extension(path), size)),
    }
    .map(Arc::new);
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= CACHE_CAP {
            cache.clear();
        }
        cache.insert((key, size), result.clone());
    }
    result.map(|a| (*a).clone())
}

/// Drops every cached icon (e.g. after a theme change).
pub fn clear_icon_cache() {
    if let Ok(mut c) = CACHE.lock() {
        c.clear();
    }
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn key_for(path: &Path) -> Key {
    let ext = extension(path);
    match stat(path) {
        Some(m) if m.cloud => {
            if m.dir {
                Key::Folder
            } else {
                Key::Ext(ext)
            }
        }
        Some(m) if m.dir || m.package => Key::Path(path_key(path)),
        Some(_) if PER_PATH_EXTS.contains(&ext.as_str()) => Key::Path(path_key(path)),
        Some(_) => Key::Ext(ext),
        None if ext.is_empty() => Key::Folder,
        None => Key::Ext(ext),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_group_ordinary_files_by_extension() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.TXT");
        let b = d.path().join("b.txt");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"x").unwrap();
        assert_eq!(key_for(&a), key_for(&b));
        assert_eq!(key_for(&a), Key::Ext("txt".into()));
        assert!(matches!(key_for(d.path()), Key::Path(_)));
        assert_eq!(key_for(&d.path().join("gone.pdf")), Key::Ext("pdf".into()));
        assert_eq!(key_for(&d.path().join("gone")), Key::Folder);
    }

    #[test]
    fn items_with_their_own_icon_are_keyed_by_path() {
        let d = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        {
            let exe = d.path().join("tool.exe");
            std::fs::write(&exe, b"x").unwrap();
            assert!(matches!(key_for(&exe), Key::Path(_)));
        }
        #[cfg(target_os = "macos")]
        {
            let app = d.path().join("Tool.app");
            std::fs::create_dir(&app).unwrap();
            assert!(matches!(key_for(&app), Key::Path(_)));
            let exe = d.path().join("tool.exe");
            std::fs::write(&exe, b"x").unwrap();
            assert_eq!(key_for(&exe), Key::Ext("exe".into()), "only Windows looks into .exe files");
        }
    }

    fn check(path: &Path, size: u32) -> Rgba {
        let (w, h, px) = icon_rgba(path, size).expect("icon");
        assert!(w >= size.min(16) && h >= size.min(16), "{w}x{h} for {size}");
        assert_eq!(px.len(), (w * h * 4) as usize);
        let pixels = px.as_chunks::<4>().0;
        assert!(pixels.iter().any(|c| c[3] > 0), "fully transparent icon");
        assert!(pixels.iter().any(|c| c[3] == 0), "no transparency at all (mask lost?)");
        (w, h, px)
    }

    /// Talks to the real shell (read-only icon lookup). On Windows run it with:
    /// cargo test -- --ignored shell_icons_decode
    #[test]
    #[cfg_attr(windows, ignore = "uses the live shell icon cache")]
    fn shell_icons_decode() {
        #[cfg(windows)]
        let _com = crate::sys::recent::RecentThread::new();
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("note.txt");
        std::fs::write(&f, b"x").unwrap();
        for (p, size) in [(f.as_path(), 32u32), (d.path(), 48), (f.as_path(), 16)] {
            check(p, size);
        }
        let again = icon_rgba(&f, 32).unwrap();
        assert_eq!(again, icon_rgba(&f, 32).unwrap(), "cache is stable");
        assert_ne!(check(&f, 32), check(d.path(), 32), "files and folders look different");
        clear_icon_cache();
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn icons_have_the_requested_size() {
        let calculator = Path::new("/System/Applications/Calculator.app");
        for size in [16, 32, 64, 256] {
            let app = check(calculator, size);
            assert_eq!((app.0, app.1), (size, size));
            let gone = check(Path::new("/no/such/file.pdf"), size);
            assert_eq!((gone.0, gone.1), (size, size), "missing files get the icon of their type");
            assert_ne!(app, gone);
        }
    }
}
