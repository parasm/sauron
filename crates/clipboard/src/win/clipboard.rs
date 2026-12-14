//! Opening the clipboard, reading/writing formats, registered formats and the source app.

use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardFormatNameW, GetClipboardOwner,
    GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{PCWSTR, PWSTR};

use crate::formats::utf16_nul_bytes;
use crate::privacy::{CAN_INCLUDE_FORMAT, CAN_UPLOAD_FORMAT, EXCLUDE_FORMAT};
use crate::{Error, Result};

/// Standard clipboard formats (values from `winuser.h`).
pub(crate) const CF_UNICODETEXT: u32 = 13;
pub(crate) const CF_DIB: u32 = 8;
pub(crate) const CF_DIBV5: u32 = 17;
pub(crate) const CF_HDROP: u32 = 15;
/// Registered formats are numbered from here.
const FIRST_REGISTERED_FORMAT: u32 = 0xC000;
/// `DROPEFFECT_COPY`, for the "Preferred DropEffect" format.
const DROPEFFECT_COPY: u32 = 1;

/// Registered format ids used by this crate (process-wide constants once registered).
pub(crate) struct Formats {
    pub html: u32,
    pub rtf: u32,
    pub png: u32,
    pub drop_effect: u32,
    pub exclude: u32,
    pub can_include: u32,
    pub can_upload: u32,
    /// Private tag put on everything Sauron writes, so the monitor can tell our writes apart.
    pub marker: u32,
}

pub(crate) fn formats() -> &'static Formats {
    static FORMATS: OnceLock<Formats> = OnceLock::new();
    FORMATS.get_or_init(|| Formats {
        html: register_format("HTML Format"),
        rtf: register_format("Rich Text Format"),
        png: register_format("PNG"),
        drop_effect: register_format("Preferred DropEffect"),
        exclude: register_format(EXCLUDE_FORMAT),
        can_include: register_format(CAN_INCLUDE_FORMAT),
        can_upload: register_format(CAN_UPLOAD_FORMAT),
        marker: register_format("Sauron.ClipboardHistory.Marker"),
    })
}

fn register_format(name: &str) -> u32 {
    let w = super::wide(name);
    unsafe { RegisterClipboardFormatW(PCWSTR(w.as_ptr())) }
}

/// The name of a registered format, or `None` for standard/unnamed formats.
pub(crate) fn format_name(format: u32) -> Option<String> {
    if format < FIRST_REGISTERED_FORMAT {
        return None;
    }
    let mut buf = [0u16; 256];
    let n = unsafe { GetClipboardFormatNameW(format, &mut buf) };
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
}

pub(crate) fn sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// The open clipboard; closed on drop.
pub(crate) struct Clipboard(());

impl Clipboard {
    /// Opens the clipboard, retrying with back-off while another app holds it
    /// (`attempts` tries; 8 tries ≈ 350 ms worst case).
    pub fn open(attempts: u32) -> Result<Self> {
        let mut delay = Duration::from_millis(5);
        for i in 0..attempts.max(1) {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(Clipboard(()));
            }
            if i + 1 < attempts {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(100));
            }
        }
        Err(Error::ClipboardBusy)
    }

    /// All formats currently on the clipboard, in the owner's order.
    pub fn formats(&self) -> Vec<u32> {
        let mut out = Vec::new();
        let mut f = 0;
        loop {
            f = unsafe { EnumClipboardFormats(f) };
            if f == 0 || out.len() > 512 {
                break;
            }
            out.push(f);
        }
        out
    }

    /// Copies the global-memory data of `format`, or `None` when absent / not global memory.
    pub fn read_bytes(&self, format: u32) -> Option<Vec<u8>> {
        unsafe {
            let handle = GetClipboardData(format).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                return None;
            }
            let size = GlobalSize(hglobal);
            let bytes = std::slice::from_raw_parts(ptr as *const u8, size).to_vec();
            // Returns "false" with NO_ERROR when the lock count reaches zero; not an error for us.
            let _ = GlobalUnlock(hglobal);
            Some(bytes)
        }
    }

    pub fn read_dword(&self, format: u32) -> Option<u32> {
        let b = self.read_bytes(format)?;
        Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))
    }

    /// `CF_UNICODETEXT` as a `String` (cut at the first NUL).
    pub fn read_text(&self) -> Option<String> {
        let bytes = self.read_bytes(CF_UNICODETEXT)?;
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    }

    pub fn empty(&self) -> Result<()> {
        unsafe { EmptyClipboard()? };
        Ok(())
    }

    /// Puts `bytes` on the clipboard as `format` (the system takes ownership of the memory).
    pub fn set_bytes(&self, format: u32, bytes: &[u8]) -> Result<()> {
        unsafe {
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                let err = windows::core::Error::from_thread();
                let _ = GlobalFree(Some(hglobal));
                return Err(err.into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            let _ = GlobalUnlock(hglobal);
            if let Err(e) = SetClipboardData(format, Some(HANDLE(hglobal.0))) {
                let _ = GlobalFree(Some(hglobal));
                return Err(e.into());
            }
            Ok(())
        }
    }

    pub fn set_text(&self, text: &str) -> Result<()> {
        self.set_bytes(CF_UNICODETEXT, &utf16_nul_bytes(text))
    }

    pub fn set_dword(&self, format: u32, value: u32) -> Result<()> {
        self.set_bytes(format, &value.to_le_bytes())
    }

    /// Marks the current content as private: hidden from clipboard managers, Win+V history
    /// and the cloud clipboard.
    pub fn set_private(&self) -> Result<()> {
        let f = formats();
        self.set_dword(f.exclude, 0)?;
        self.set_dword(f.can_include, 0)?;
        self.set_dword(f.can_upload, 0)
    }

    /// Tells Explorer to *copy* (not move) pasted `CF_HDROP` files.
    pub fn set_copy_drop_effect(&self) -> Result<()> {
        self.set_dword(formats().drop_effect, DROPEFFECT_COPY)
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Executable file name of the process owning `hwnd`, e.g. `"chrome.exe"`.
fn process_exe(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let name = path.rsplit(['\\', '/']).next().unwrap_or(&path);
        (!name.is_empty()).then(|| name.to_string())
    }
}

/// The app that owns the clipboard content (falls back to the foreground window's process).
pub(crate) fn source_app() -> Option<String> {
    unsafe { GetClipboardOwner().ok().and_then(process_exe).or_else(|| process_exe(GetForegroundWindow())) }
}

/// Puts `text` on the clipboard, replacing its content.
///
/// With `exclude_from_history` the content is tagged so that clipboard managers (this crate,
/// Windows' Win+V history and the cloud clipboard included) do not record it; use it for
/// passwords and other secrets. Retries briefly if another app holds the clipboard.
///
/// This is a plain write: with `exclude_from_history == false` the running history records it
/// like any other copy (source app: Sauron).
pub fn copy_text(text: &str, exclude_from_history: bool) -> Result<()> {
    let cb = Clipboard::open(6)?;
    cb.empty()?;
    cb.set_text(text)?;
    if exclude_from_history {
        cb.set_private()?;
    }
    Ok(())
}

/// The clipboard's current text (`CF_UNICODETEXT`), or `None` when there is none or the
/// clipboard could not be opened. Retries briefly on contention.
pub fn read_text() -> Option<String> {
    Clipboard::open(6).ok()?.read_text()
}
