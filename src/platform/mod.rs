//! Everything that talks to Win32 lives here.

pub mod apps;
pub mod autostart;
pub mod deeplink;
pub mod icons;
pub mod instance;
pub mod media;
pub mod paths;
pub mod processes;
pub mod selection;
pub mod shell;
pub mod stats;
pub mod system;
pub mod window;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};

/// Initialises COM (STA) for the current thread for the guard's lifetime.
pub struct ComGuard {
    owned: bool,
}

impl ComGuard {
    pub fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self { owned: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            unsafe { CoUninitialize() };
        }
    }
}

/// Converts a Rust string to a NUL-terminated UTF-16 buffer.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
