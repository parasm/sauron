//! Display enumeration (physical pixels, per-monitor DPI).

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;

use crate::geometry::Rect;
use crate::sys::{DpiGuard, rect_from};

/// One display, as the layout engine sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// `HMONITOR` as an integer (stable while the display configuration is unchanged).
    pub handle: isize,
    /// Position in [`monitors`] order: left-to-right, then top-to-bottom. This is the
    /// `monitor_index` used by [`crate::WindowInfo`] and by Next/Previous Display.
    pub index: usize,
    /// Full monitor rectangle, physical pixels in virtual-screen space.
    pub rect: Rect,
    /// Monitor rectangle minus the taskbar and other app bars.
    pub work_area: Rect,
    /// Effective DPI (96 = 100%).
    pub dpi: u32,
    pub is_primary: bool,
}

impl Monitor {
    /// Scale factor (DPI / 96).
    pub fn scale(&self) -> f64 {
        self.dpi as f64 / 96.0
    }
}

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
    let mut list: Vec<Monitor> = handles.into_iter().filter_map(|h| describe(h, 0)).collect();
    list.sort_by_key(|m| (m.rect.left, m.rect.top));
    for (i, m) in list.iter_mut().enumerate() {
        m.index = i;
    }
    list
}

fn describe(h: HMONITOR, index: usize) -> Option<Monitor> {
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
            index,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_at_least_one_display_with_sane_geometry() {
        let list = monitors();
        assert!(!list.is_empty());
        assert_eq!(list.iter().filter(|m| m.is_primary).count(), 1, "exactly one primary");
        for (i, m) in list.iter().enumerate() {
            assert_eq!(m.index, i);
            assert!(!m.rect.is_empty() && !m.work_area.is_empty());
            assert_eq!(m.work_area.intersection(&m.rect), Some(m.work_area), "work area inside monitor");
            assert!(m.dpi >= 96 && m.dpi <= 480, "dpi {}", m.dpi);
        }
        for pair in list.windows(2) {
            assert!((pair[0].rect.left, pair[0].rect.top) <= (pair[1].rect.left, pair[1].rect.top));
        }
        println!("{} display(s)", list.len());
    }
}
