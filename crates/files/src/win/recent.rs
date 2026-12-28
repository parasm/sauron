//! Recently used files from `%APPDATA%\Microsoft\Windows\Recent\*.lnk`, resolved with
//! `IShellLinkW` + `IPersistFile` (no `Resolve()`, so no UI and no searching).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
    STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Interface, PCWSTR};

use super::fs::{stat, to_wide};
use crate::meta::from_unix_secs;
use crate::names::path_key;
use crate::search::{FileHit, display_parent};

/// Prepares a thread for [`read_recent`] by initialising COM (STA) for as long as it lives.
pub(crate) struct RecentThread {
    initialised: bool,
}

impl RecentThread {
    pub(crate) fn new() -> Self {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if com.is_err() {
            log::warn!("file index: CoInitializeEx failed on recent-files thread: {com}");
        }
        Self { initialised: com.is_ok() }
    }
}

impl Drop for RecentThread {
    fn drop(&mut self) {
        if self.initialised {
            unsafe { CoUninitialize() };
        }
    }
}

/// `%APPDATA%\Microsoft\Windows\Recent`.
pub(crate) fn recent_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Microsoft").join("Windows").join("Recent"))
}

/// Resolves a `.lnk` to its target path. Returns `None` for links without a file target.
pub(crate) fn resolve_lnk(link: &IShellLinkW, lnk: &Path) -> Option<PathBuf> {
    let wide = to_wide(lnk);
    unsafe {
        let pf: IPersistFile = link.cast().ok()?;
        pf.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 2048];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// Recently used files and folders, newest first (by shortcut time), with missing targets
/// skipped. Blocking (tens of ms for a full Recent folder) and **requires COM to be
/// initialised on the calling thread** (`CoInitializeEx`, STA); `FileIndex::recent`
/// wraps this on a worker thread with a cache.
pub fn read_recent(limit: usize, home: Option<&Path>) -> Vec<FileHit> {
    let Some(dir) = recent_dir() else { return Vec::new() };
    read_recent_in(&dir, limit, home)
}

/// [`read_recent`] for the index. Always quick here, so there is no need to stop early.
pub(crate) fn read_recent_until(limit: usize, home: Option<&Path>, _stop: &AtomicBool) -> Vec<FileHit> {
    read_recent(limit, home)
}

pub(crate) fn read_recent_in(dir: &Path, limit: usize, home: Option<&Path>) -> Vec<FileHit> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut links: Vec<(SystemTime, PathBuf)> = rd
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter_map(|e| e.metadata().ok().and_then(|m| m.modified().ok()).map(|t| (t, e.path())))
        .collect();
    links.sort_by_key(|(t, _)| std::cmp::Reverse(*t));

    let link: IShellLinkW = match unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) } {
        Ok(l) => l,
        Err(e) => {
            log::warn!("ShellLink unavailable (COM not initialised on this thread?): {e}");
            return Vec::new();
        }
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(limit);
    for (_, lnk) in links {
        let Some(target) = resolve_lnk(&link, &lnk) else { continue };
        if target.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) || !target.is_absolute() {
            continue;
        }
        if !seen.insert(path_key(&target)) {
            continue;
        }
        // Metadata only: cloud placeholders are listed but never hydrated.
        let Some(meta) = stat(&target) else { continue };
        let Some(name) = target.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        out.push(FileHit {
            name,
            parent_display: target.parent().map(|p| display_parent(p, home)).unwrap_or_default(),
            is_dir: meta.dir,
            size: (!meta.dir).then_some(meta.size),
            modified: from_unix_secs(meta.mtime),
            score: 0,
            highlights: Vec::new(),
            path: target,
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the real Recent folder (read-only). Run with:
    /// cargo test -- --ignored recent_folder_resolves
    #[test]
    #[ignore = "reads the real %APPDATA%\\Recent folder"]
    fn recent_folder_resolves() {
        let _com = RecentThread::new();
        let t = std::time::Instant::now();
        let hits = read_recent(30, std::env::var_os("USERPROFILE").map(PathBuf::from).as_deref());
        println!("{} recent entries resolved in {:?}", hits.len(), t.elapsed());
        for h in &hits {
            assert!(h.path.is_absolute());
            assert!(!h.name.is_empty());
        }
    }

    #[test]
    fn empty_or_missing_dir_yields_nothing() {
        let d = tempfile::tempdir().unwrap();
        assert!(read_recent_in(d.path(), 10, None).is_empty());
        assert!(read_recent_in(&d.path().join("nope"), 10, None).is_empty());
        assert!(read_recent_in(d.path(), 0, None).is_empty());
    }
}
