//! Measuring and moving windows with Win32, for the layout engine in `crate::layout`.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsWindow, IsZoomed, SW_MAXIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
    SWP_NOZORDER, SetWindowPos, ShowWindow,
};

use super::monitor::monitor_of;
use super::sys::{DpiGuard, from_hwnd, rect_from, responsive_window, to_hwnd};
use crate::layout::{Bounds, Snapshot, Window};
use crate::{Monitor, Rect, Result};

/// The window's current bounds in physical pixels.
pub fn window_bounds(hwnd: isize) -> Result<Bounds> {
    let _dpi = DpiGuard::per_monitor_v2();
    bounds(super::sys::window(hwnd)?)
}

fn bounds(hwnd: HWND) -> Result<Bounds> {
    unsafe {
        let mut outer = RECT::default();
        GetWindowRect(hwnd, &mut outer)?;
        let outer = rect_from(outer);
        let mut frame = RECT::default();
        let visible = match DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        ) {
            Ok(()) => rect_from(frame),
            Err(_) => outer,
        };
        Ok(Bounds { outer, visible })
    }
}

/// A window being arranged. The thread stays Per-Monitor-V2 DPI aware as long as this exists, so
/// everything measured in between is in physical pixels.
pub(crate) struct LayoutWindow {
    hwnd: HWND,
    _dpi: DpiGuard,
}

impl LayoutWindow {
    /// Refuses invalid handles and hung windows.
    pub(crate) fn open(hwnd: isize) -> Result<Self> {
        let _dpi = DpiGuard::per_monitor_v2();
        Ok(Self { hwnd: responsive_window(hwnd)?, _dpi })
    }
}

impl Window for LayoutWindow {
    fn key(&self) -> isize {
        from_hwnd(self.hwnd)
    }

    fn exists(key: isize) -> bool {
        unsafe { IsWindow(Some(to_hwnd(key))).as_bool() }
    }

    fn unrestore(&self) -> Result<Snapshot> {
        unsafe {
            let was_maximized = IsZoomed(self.hwnd).as_bool();
            if was_maximized || IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let b = bounds(self.hwnd)?;
            Ok(Snapshot { visible: b.visible, was_maximized })
        }
    }

    fn bounds(&self) -> Result<Bounds> {
        bounds(self.hwnd)
    }

    fn set_outer(&self, outer: Rect) -> Result<()> {
        unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                outer.left,
                outer.top,
                outer.width().max(1),
                outer.height().max(1),
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            )?;
        }
        Ok(())
    }

    fn maximize(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_MAXIMIZE);
        }
    }

    fn monitor<'a>(&self, displays: &'a [Monitor], _visible: Rect) -> Option<&'a Monitor> {
        monitor_of(displays, self.hwnd)
    }

    fn layout_dpi(&self, monitor: &Monitor) -> u32 {
        match monitor.dpi {
            0 => unsafe { GetDpiForWindow(self.hwnd) },
            d => d,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, Layout, LayoutOptions, apply_layout, monitors};

    #[test]
    fn restore_without_history_is_an_error_before_touching_the_window() {
        // A real but never-moved window: Restore must fail before any state change.
        let Some(fg) = crate::foreground_window() else { return };
        if crate::layout::history().before(fg).is_some() {
            return;
        }
        assert!(matches!(apply_layout(fg, Layout::Restore, &LayoutOptions::default()), Err(Error::NothingToRestore)));
    }

    /// Changes state: `cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored layouts_on_notepad --nocapture`
    /// Starts Notepad and runs every layout on it, checking visible-edge alignment.
    #[test]
    #[ignore = "launches Notepad and moves it around"]
    fn layouts_on_notepad() {
        let mut child = std::process::Command::new("notepad.exe").spawn().expect("notepad");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let pid = child.id();
        let win = crate::list_windows(None).into_iter().find(|w| w.process_id == pid).expect("notepad window");
        let opts = LayoutOptions { gap: 8, cycle: true };
        let original = window_bounds(win.hwnd).unwrap().visible;
        let displays = monitors();
        for layout in Layout::ALL {
            if layout == Layout::Restore {
                continue;
            }
            match apply_layout(win.hwnd, layout, &opts) {
                Ok(()) => {
                    let b = window_bounds(win.hwnd).unwrap();
                    let m = monitor_of(&displays, to_hwnd(win.hwnd)).unwrap();
                    assert_eq!(b.visible.intersection(&m.work_area), Some(b.visible), "{layout:?} inside work area");
                    println!("{layout:<22} {:?}", b.visible);
                }
                Err(Error::NotApplicable) => println!("{layout:<22} not applicable"),
                Err(e) => panic!("{layout:?}: {e}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        // Cycling: three quick Left Halves give ½, ⅔, ⅓ widths.
        let mut widths = Vec::new();
        for _ in 0..3 {
            apply_layout(win.hwnd, Layout::LeftHalf, &opts).unwrap();
            widths.push(window_bounds(win.hwnd).unwrap().visible.width());
        }
        assert!(widths[1] > widths[0] && widths[2] < widths[0], "{widths:?}");
        apply_layout(win.hwnd, Layout::Restore, &opts).unwrap();
        let restored = window_bounds(win.hwnd).unwrap().visible;
        assert!(restored.approx_eq(&original, 2), "{restored:?} vs {original:?}");
        crate::close(win.hwnd).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let _ = child.kill();
        let _ = child.wait();
    }
}
