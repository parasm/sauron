//! Display enumeration (physical pixels, per-monitor DPI).

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;

use super::sys::{DpiGuard, rect_from};
use crate::monitor::{Monitor, in_order};

unsafe extern "system" fn collect(h: HMONITOR, _dc: HDC, _r: *mut RECT, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the `Vec<HMONITOR>` pointer passed to `EnumDisplayMonitors` below and
    // outlives the enumeration.
    let out = unsafe { &mut *(lp.0 as *mut Vec<HMONITOR>) };
    out.push(h);
    BOOL(1)
}

/// All displays, left-to-right then top-to-bottom. Rects are physical pixels regardless of
/// the calling process's DPI awareness.
pub fn monitors() -> Vec<Monitor> {
    let _dpi = DpiGuard::per_monitor_v2();
    let mut handles: Vec<HMONITOR> = Vec::with_capacity(3);
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    in_order(handles.into_iter().filter_map(describe).collect())
}

fn describe(h: HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        if !GetMonitorInfoW(h, &mut info).as_bool() {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        if GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_err() || dpi_x == 0 {
            dpi_x = 96;
        }
        Some(Monitor {
            handle: h.0 as isize,
            index: 0,
            rect: rect_from(info.rcMonitor),
            work_area: rect_from(info.rcWork),
            dpi: dpi_x,
            is_primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
        })
    }
}

/// `HMONITOR` of the display the window is (mostly) on, as an integer.
pub(crate) fn monitor_handle_for(hwnd: HWND) -> isize {
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0 as isize }
}

/// The window's display from an already-enumerated list (falls back to the primary, then
/// the first display, so callers always get one when any display exists).
pub(crate) fn monitor_of(list: &[Monitor], hwnd: HWND) -> Option<&Monitor> {
    let h = monitor_handle_for(hwnd);
    list.iter().find(|m| m.handle == h).or_else(|| list.iter().find(|m| m.is_primary)).or_else(|| list.first())
}
