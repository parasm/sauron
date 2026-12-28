//! Win32 file-system helpers. Nothing here opens file *contents*: metadata comes from
//! directory enumeration or `GetFileAttributesExW`, so cloud placeholders (OneDrive
//! Files On-Demand) are never hydrated.

use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ignore::DirEntry;
use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};
use windows::core::PCWSTR;

use crate::meta::{Meta, unix_secs};
use crate::walk::{Verdict, WalkSettings};

pub(crate) const ATTR_DIRECTORY: u32 = 0x10;
pub(crate) const ATTR_REPARSE_POINT: u32 = 0x400;
pub(crate) const ATTR_OFFLINE: u32 = 0x1000;
pub(crate) const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
pub(crate) const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// Any of these means the data (or listing) lives in the cloud and reading it would fetch.
pub(crate) const ATTR_CLOUD_MASK: u32 = ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS;

/// Seconds between 1601-01-01 (FILETIME epoch) and 1970-01-01.
const FILETIME_UNIX_OFFSET_SECS: u64 = 11_644_473_600;

/// The user's profile folder.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

fn meta_from_attrs(attrs: u32, size: u64, mtime: u32, link: bool) -> Meta {
    let dir = attrs & ATTR_DIRECTORY != 0;
    Meta {
        dir,
        size: if dir { 0 } else { size },
        mtime,
        link,
        cloud: attrs & ATTR_CLOUD_MASK != 0,
        closed: dir && !link && attrs & ATTR_RECALL_ON_OPEN != 0,
        package: false,
    }
}

/// From `std` metadata obtained via `read_dir` (on Windows this is the
/// `FindNextFileW` data: no extra I/O, no file handle).
fn meta_from_std(md: &std::fs::Metadata) -> Meta {
    let mtime = md.modified().map(unix_secs).unwrap_or(0);
    meta_from_attrs(md.file_attributes(), md.len(), mtime, md.file_type().is_symlink())
}

/// Decides what a walk does with the entries it finds.
pub(crate) struct Judge {
    /// Listing changed names after a file-system event, as opposed to walking a tree.
    listing: bool,
}

impl Judge {
    pub(crate) fn new(_settings: &WalkSettings, _root: &Path, listing: bool) -> Self {
        Self { listing }
    }

    pub(crate) fn verdict(&self, e: &DirEntry) -> Verdict {
        let Ok(md) = e.metadata() else { return Verdict::Unreadable };
        let meta = meta_from_std(&md);
        if meta.closed && !self.listing {
            // A directory whose contents would have to be fetched from the cloud to enumerate.
            Verdict::Skip
        } else if meta.descendable() {
            Verdict::Enter(meta)
        } else {
            // Files, and links (junctions, symlinks): indexed as entries but never followed.
            Verdict::Leaf(meta)
        }
    }
}

/// NUL-terminated UTF-16 path, `\\?\`-prefixed when it would exceed `MAX_PATH`.
pub(crate) fn to_wide(path: &Path) -> Vec<u16> {
    let os = path.as_os_str();
    let mut wide: Vec<u16> = Vec::with_capacity(os.len() + 8);
    let long = os.len() >= 248 && path.is_absolute() && !os.to_string_lossy().starts_with(r"\\");
    if long {
        wide.extend(r"\\?\".encode_utf16());
    }
    wide.extend(os.encode_wide());
    wide.push(0);
    wide
}

/// Attributes, size and modification time without opening the file.
/// `None` if the path does not exist or cannot be queried.
pub(crate) fn stat(path: &Path) -> Option<Meta> {
    let wide = to_wide(path);
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe {
        GetFileAttributesExW(PCWSTR(wide.as_ptr()), GetFileExInfoStandard, &mut data as *mut _ as *mut _).ok()?;
    }
    let attrs = data.dwFileAttributes;
    let size = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
    let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32) | data.ftLastWriteTime.dwLowDateTime as u64;
    let mut link = false;
    if attrs & ATTR_REPARSE_POINT != 0 && attrs & ATTR_CLOUD_MASK == 0 && attrs & ATTR_DIRECTORY != 0 {
        // Junction / symlink vs. a hydrated cloud folder: ask for the reparse type.
        // (Opens the directory itself with OPEN_REPARSE_POINT: no data access.)
        link = std::fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(true);
    }
    Some(meta_from_attrs(attrs, size, filetime_to_unix(ft), link))
}

fn filetime_to_unix(ft: u64) -> u32 {
    let secs = ft / 10_000_000;
    secs.checked_sub(FILETIME_UNIX_OFFSET_SECS).map(|s| s.min(u32::MAX as u64) as u32).unwrap_or(0)
}

/// Lowers the calling thread's CPU *and* I/O priority until [`leave_background_mode`].
pub(crate) fn enter_background_mode() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

pub(crate) fn leave_background_mode() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
    }
}

/// Current process working set in bytes (diagnostics only).
pub fn working_set_bytes() -> Option<usize> {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    ok.as_bool().then_some(c.WorkingSetSize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_conversion() {
        // 2020-01-01T00:00:00Z
        let unix = 1_577_836_800u64;
        let ft = (unix + FILETIME_UNIX_OFFSET_SECS) * 10_000_000 + 1234;
        assert_eq!(filetime_to_unix(ft), unix as u32);
        assert_eq!(filetime_to_unix(0), 0);
    }

    #[test]
    fn attributes_become_metadata() {
        let dir = meta_from_attrs(ATTR_DIRECTORY, 4096, 7, false);
        assert_eq!(dir, Meta { dir: true, mtime: 7, ..Meta::default() }, "directories have no size");
        assert!(dir.descendable());
        assert!(!meta_from_attrs(ATTR_DIRECTORY | ATTR_REPARSE_POINT, 0, 7, true).descendable());
        let online = meta_from_attrs(ATTR_DIRECTORY | ATTR_RECALL_ON_OPEN, 0, 7, false);
        assert!(online.cloud && online.closed && !online.descendable());
        let placeholder = meta_from_attrs(ATTR_RECALL_ON_DATA_ACCESS, 10, 7, false);
        assert!(placeholder.cloud && !placeholder.closed);
        assert_eq!(placeholder.size, 10);
        assert!(meta_from_attrs(ATTR_OFFLINE, 10, 7, false).cloud);
    }

    #[test]
    fn stat_reads_metadata_of_temp_entries() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.bin");
        std::fs::write(&f, [0u8; 1500]).unwrap();
        let m = stat(&f).unwrap();
        assert!(!m.dir);
        assert_eq!(m.size, 1500);
        assert!(m.mtime > 1_600_000_000);
        let d = stat(dir.path()).unwrap();
        assert!(d.dir && d.descendable());
        assert!(stat(&dir.path().join("missing")).is_none());
    }

    #[test]
    fn long_paths_get_verbatim_prefix() {
        let long = PathBuf::from(format!(r"C:\{}", "x".repeat(300)));
        let w = to_wide(&long);
        assert_eq!(String::from_utf16_lossy(&w[..4]), r"\\?\");
        let short = to_wide(Path::new(r"C:\a"));
        assert_eq!(short.last(), Some(&0));
        assert_eq!(String::from_utf16_lossy(&short[..short.len() - 1]), r"C:\a");
    }
}
