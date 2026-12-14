//! Win32 file-system helpers. Nothing here opens file *contents*: metadata comes from
//! directory enumeration or `GetFileAttributesExW`, so cloud placeholders (OneDrive
//! Files On-Demand) are never hydrated.

use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};
use windows::core::PCWSTR;

pub(crate) const ATTR_DIRECTORY: u32 = 0x10;
pub(crate) const ATTR_REPARSE_POINT: u32 = 0x400;
pub(crate) const ATTR_OFFLINE: u32 = 0x1000;
pub(crate) const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
pub(crate) const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// Any of these means the data (or listing) lives in the cloud and reading it would fetch.
pub(crate) const ATTR_CLOUD_MASK: u32 = ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS;

/// Seconds between 1601-01-01 (FILETIME epoch) and 1970-01-01.
const FILETIME_UNIX_OFFSET_SECS: u64 = 11_644_473_600;

/// The metadata the index keeps per entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Meta {
    /// `FILE_ATTRIBUTE_*` bits.
    pub attrs: u32,
    /// File size in bytes (0 for directories).
    pub size: u64,
    /// Last write time, seconds since the Unix epoch (0 = unknown).
    pub mtime: u32,
    /// Symlink or junction (name-surrogate reparse point): never descended into.
    pub link: bool,
}

impl Meta {
    pub(crate) fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }

    pub(crate) fn is_cloud(&self) -> bool {
        self.attrs & ATTR_CLOUD_MASK != 0
    }

    /// Whether a walker may enumerate this directory: not a link, and not a cloud
    /// directory whose listing would have to be fetched.
    pub(crate) fn descendable(&self) -> bool {
        self.is_dir() && !self.link && self.attrs & ATTR_RECALL_ON_OPEN == 0
    }

    /// From `std` metadata obtained via `read_dir` (on Windows this is the
    /// `FindNextFileW` data: no extra I/O, no file handle).
    pub(crate) fn from_std(md: &std::fs::Metadata) -> Self {
        Self {
            attrs: md.file_attributes(),
            size: if md.is_dir() { 0 } else { md.len() },
            mtime: md.modified().map(unix_secs).unwrap_or(0),
            link: md.file_type().is_symlink(),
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
    let is_dir = attrs & ATTR_DIRECTORY != 0;
    let size = if is_dir { 0 } else { ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64 };
    let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32) | data.ftLastWriteTime.dwLowDateTime as u64;
    let mut link = false;
    if attrs & ATTR_REPARSE_POINT != 0 && attrs & ATTR_CLOUD_MASK == 0 && is_dir {
        // Junction / symlink vs. a hydrated cloud folder: ask for the reparse type.
        // (Opens the directory itself with OPEN_REPARSE_POINT: no data access.)
        link = std::fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(true);
    }
    Some(Meta { attrs, size, mtime: filetime_to_unix(ft), link })
}

fn filetime_to_unix(ft: u64) -> u32 {
    let secs = ft / 10_000_000;
    secs.checked_sub(FILETIME_UNIX_OFFSET_SECS).map(|s| s.min(u32::MAX as u64) as u32).unwrap_or(0)
}

/// Seconds since the Unix epoch, saturating to `0..=u32::MAX` (0 doubles as "unknown").
pub(crate) fn unix_secs(t: SystemTime) -> u32 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs().min(u32::MAX as u64) as u32).unwrap_or(0)
}

/// Inverse of [`unix_secs`]; 0 maps to `None`.
pub(crate) fn from_unix_secs(s: u32) -> Option<SystemTime> {
    (s != 0).then(|| UNIX_EPOCH + Duration::from_secs(s as u64))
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
        assert_eq!(from_unix_secs(0), None);
        assert_eq!(unix_secs(from_unix_secs(unix as u32).unwrap()), unix as u32);
    }

    #[test]
    fn stat_reads_metadata_of_temp_entries() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.bin");
        std::fs::write(&f, [0u8; 1500]).unwrap();
        let m = stat(&f).unwrap();
        assert!(!m.is_dir());
        assert_eq!(m.size, 1500);
        assert!(m.mtime > 1_600_000_000);
        let d = stat(dir.path()).unwrap();
        assert!(d.is_dir() && d.descendable());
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

    use std::path::PathBuf;
}
