//! Small Win32 helpers shared by the modules: handle conversion, a thread DPI-awareness
//! guard and lazily initialised per-thread COM (for `IVirtualDesktopManager` and shell icons).

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{IsHungAppWindow, IsWindow};

use crate::{Error, Rect, Result};

pub(crate) fn to_hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

pub(crate) fn from_hwnd(h: HWND) -> isize {
    h.0 as isize
}

/// Validates a raw handle.
pub(crate) fn window(h: isize) -> Result<HWND> {
    let hwnd = to_hwnd(h);
    if h != 0 && unsafe { IsWindow(Some(hwnd)).as_bool() } { Ok(hwnd) } else { Err(Error::InvalidWindow) }
}

/// Validates a raw handle and refuses windows whose thread is hung (synchronous calls to
/// them would block us).
pub(crate) fn responsive_window(h: isize) -> Result<HWND> {
    let hwnd = window(h)?;
    if unsafe { IsHungAppWindow(hwnd).as_bool() } { Err(Error::NotResponding) } else { Ok(hwnd) }
}

pub(crate) fn rect_from(r: RECT) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

/// NUL-terminated UTF-16 for `PCWSTR` parameters.
pub(crate) fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Makes this thread Per-Monitor-V2 DPI aware for its lifetime, so window rects, DWM
/// frame bounds and monitor rects are all un-virtualised physical pixels regardless of the
/// host process's awareness. Restores the previous context on drop.
pub(crate) struct DpiGuard(DPI_AWARENESS_CONTEXT);

impl DpiGuard {
    pub(crate) fn per_monitor_v2() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for DpiGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

/// Per-thread COM state. Dropped at thread exit: releases the cached interface first,
/// then balances our `CoInitializeEx`.
struct ComThread {
    uninit: bool,
    vdm: Option<Option<IVirtualDesktopManager>>,
}

impl Drop for ComThread {
    fn drop(&mut self) {
        self.vdm = None;
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

thread_local! {
    static COM: RefCell<Option<ComThread>> = const { RefCell::new(None) };
}

/// Initialises COM (STA) on this thread if nobody has. A thread already in the MTA is
/// fine too (`RPC_E_CHANGED_MODE`); we then just use it.
pub(crate) fn ensure_com() {
    let _ = COM.try_with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            *c = Some(ComThread { uninit: hr.is_ok(), vdm: None });
        }
    });
}

/// The documented `IVirtualDesktopManager`, created once per thread.
pub(crate) fn virtual_desktop_manager() -> Option<IVirtualDesktopManager> {
    ensure_com();
    COM.try_with(|c| {
        let mut c = c.borrow_mut();
        let state = c.as_mut()?;
        state
            .vdm
            .get_or_insert_with(|| match unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) } {
                Ok(v) => Some(v),
                Err(e) => {
                    log::warn!("IVirtualDesktopManager unavailable: {e}");
                    None
                }
            })
            .clone()
    })
    .ok()
    .flatten()
}
