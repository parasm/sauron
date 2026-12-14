//! Small Win32 helpers shared by the modules: handle conversion, UTF-16 strings, owned
//! kernel handles, FILETIME conversion and lazily initialised per-thread COM (for WMI).

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, WIN32_ERROR};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

pub(crate) fn to_hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

/// NUL-terminated UTF-16 for `PCWSTR` parameters.
pub(crate) fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// UTF-16 buffer (NUL-terminated or full) to `String`.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// A kernel handle closed on drop.
pub(crate) struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// True if `e` is `HRESULT_FROM_WIN32(code)`.
pub(crate) fn is_win32(e: &windows::core::Error, code: WIN32_ERROR) -> bool {
    (e.code().0 as u32) == (0x8007_0000 | code.0)
}

/// 100-ns ticks between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

pub(crate) fn filetime_ticks(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// FILETIME ticks (100 ns since 1601) to `SystemTime`; `None` before the Unix epoch.
pub(crate) fn filetime_to_system_time(ticks: u64) -> Option<SystemTime> {
    let since_epoch = ticks.checked_sub(FILETIME_UNIX_EPOCH_TICKS)?;
    let secs = since_epoch / 10_000_000;
    let nanos = (since_epoch % 10_000_000) * 100;
    Some(SystemTime::UNIX_EPOCH + Duration::new(secs, nanos as u32))
}

/// Per-thread COM state, dropped at thread exit to balance our `CoInitializeEx`.
struct ComThread {
    uninit: bool,
}

impl Drop for ComThread {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

thread_local! {
    static COM: RefCell<Option<ComThread>> = const { RefCell::new(None) };
}

/// Initialises COM (STA) on this thread if nobody has. A thread already in the MTA is fine
/// too (`RPC_E_CHANGED_MODE`); we then just use it.
pub(crate) fn ensure_com() {
    let _ = COM.try_with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            *c = Some(ComThread { uninit: hr.is_ok() });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_epoch_and_known_dates() {
        assert_eq!(filetime_to_system_time(FILETIME_UNIX_EPOCH_TICKS), Some(SystemTime::UNIX_EPOCH));
        assert_eq!(filetime_to_system_time(0), None);
        // 2000-01-01T00:00:00Z = 946684800 s after the epoch.
        let t = filetime_to_system_time(125_911_584_000_000_000).unwrap();
        assert_eq!(t.duration_since(SystemTime::UNIX_EPOCH).unwrap(), Duration::from_secs(946_684_800));
        // Sub-second part survives at 100 ns resolution.
        let t = filetime_to_system_time(FILETIME_UNIX_EPOCH_TICKS + 15_000_123).unwrap();
        assert_eq!(t.duration_since(SystemTime::UNIX_EPOCH).unwrap(), Duration::new(1, 500_012_300));
    }

    #[test]
    fn filetime_ticks_combines_halves() {
        let ft = FILETIME { dwLowDateTime: 0x8000_0001, dwHighDateTime: 0x1D };
        assert_eq!(filetime_ticks(ft), (0x1D << 32) | 0x8000_0001);
    }

    #[test]
    fn wide_round_trip() {
        let w = wide("abc");
        assert_eq!(w, vec![b'a' as u16, b'b' as u16, b'c' as u16, 0]);
        assert_eq!(from_wide(&w), "abc");
        assert_eq!(from_wide(&[b'x' as u16, 0, b'y' as u16]), "x");
        assert_eq!(from_wide(&[]), "");
    }

    #[test]
    fn win32_code_match() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        let e = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0005_u32 as i32));
        assert!(is_win32(&e, ERROR_ACCESS_DENIED));
        assert!(!is_win32(&e, WIN32_ERROR(122)));
    }
}
