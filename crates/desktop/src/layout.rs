//! Applying layouts to real windows: frame compensation, DPI, cycling and restore history.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsWindow, IsZoomed, SW_MAXIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
    SWP_NOZORDER, SetWindowPos, ShowWindow,
};

use crate::geometry::{
    Insets, LastLayout, Layout, LayoutContext, Rect, frame_insets, next_cycle_step, outer_from_visible, reanchor,
    scale_gap, target_rect,
};
use crate::monitor::{monitor_of, monitors};
use crate::sys::{DpiGuard, rect_from, responsive_window, to_hwnd};
use crate::{Error, Result};

/// Settings for [`apply_layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutOptions {
    /// Gap in *logical* pixels between windows and at the work-area edges (scaled by the
    /// display's DPI). Raycast's "window gap"/"screen gap".
    pub gap: i32,
    /// Repeating Left/Right Half on the same window within [`crate::CYCLE_WINDOW`] cycles
    /// ½ → ⅔ → ⅓.
    pub cycle: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self { gap: 0, cycle: true }
    }
}

/// A window's outer rectangle and its visible frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// `GetWindowRect`: includes the invisible resize borders.
    pub outer: Rect,
    /// `DWMWA_EXTENDED_FRAME_BOUNDS`: what the user sees.
    pub visible: Rect,
}

impl Bounds {
    /// Invisible border on each side.
    pub fn insets(&self) -> Insets {
        frame_insets(self.outer, self.visible)
    }
}

/// The window's current bounds in physical pixels.
pub fn window_bounds(hwnd: isize) -> Result<Bounds> {
    let _dpi = DpiGuard::per_monitor_v2();
    bounds(crate::sys::window(hwnd)?)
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

/// What Sauron remembers about a window it has moved.
#[derive(Clone, Copy, Debug)]
struct History {
    /// Visible rect before Sauron's first move.
    restore: Rect,
    /// Whether the window was maximized before Sauron's first move.
    was_maximized: bool,
    last: Option<LastLayout>,
}

fn history() -> &'static Mutex<HashMap<isize, History>> {
    static H: OnceLock<Mutex<HashMap<isize, History>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

fn prune(map: &mut HashMap<isize, History>) {
    if map.len() > 128 {
        map.retain(|&h, _| unsafe { IsWindow(Some(to_hwnd(h))).as_bool() });
    }
}

/// Moves and resizes the window so that its *visible* frame is `visible` (physical pixels).
/// Compensates the invisible resize borders and records the window's original position for
/// [`Layout::Restore`].
pub fn move_resize(hwnd: isize, visible: Rect) -> Result<()> {
    let _dpi = DpiGuard::per_monitor_v2();
    let h = responsive_window(hwnd)?;
    let before = unrestore(h)?;
    remember(hwnd, before);
    let work = monitors().into_iter().find(|m| m.rect.intersection(&visible).is_some()).map(|m| m.work_area);
    place(h, visible, work.unwrap_or(visible))?;
    // A free-form move ends any half-cycling sequence.
    if let Ok(mut map) = history().lock()
        && let Some(e) = map.get_mut(&hwnd)
    {
        e.last = None;
    }
    Ok(())
}

/// Applies `layout` to the window.
///
/// * Works on the window's display's *work area* (taskbar excluded), in physical pixels.
/// * Gaps are logical pixels scaled by the display DPI (the same value `GetDpiForWindow`
///   reports for DPI-aware windows; for DPI-unaware windows the display DPI is still the
///   right scale for a visible gap).
/// * Maximized and minimized windows are restored first.
/// * The invisible resize borders are compensated so visible edges align exactly.
/// * Left/Right Half cycle ½ → ⅔ → ⅓ when repeated within [`crate::CYCLE_WINDOW`] (if
///   `opts.cycle`).
/// * Next/Previous Display keep the window's relative position and size.
/// * [`Layout::Restore`] returns to where the window was before Sauron first moved it
///   (re-maximizing it if it was maximized) and forgets the window.
///
/// Errors: [`Error::NothingToRestore`], [`Error::NotApplicable`] (one display),
/// [`Error::NotResponding`], [`Error::InvalidWindow`], or a Win32 error (an elevated
/// window cannot be moved from a non-elevated process).
pub fn apply_layout(hwnd: isize, layout: Layout, opts: &LayoutOptions) -> Result<()> {
    let _dpi = DpiGuard::per_monitor_v2();
    let h = responsive_window(hwnd)?;
    let now = Instant::now();

    if layout == Layout::Restore {
        let entry = history().lock().ok().and_then(|mut m| m.remove(&hwnd)).ok_or(Error::NothingToRestore)?;
        unrestore(h)?;
        let work = monitors()
            .into_iter()
            .find(|m| m.rect.intersection(&entry.restore).is_some())
            .map_or(entry.restore, |m| m.work_area);
        place(h, entry.restore, work)?;
        if entry.was_maximized {
            unsafe {
                let _ = ShowWindow(h, SW_MAXIMIZE);
            }
        }
        return Ok(());
    }

    let before = unrestore(h)?;
    let displays = monitors();
    let monitor = monitor_of(&displays, h).ok_or(Error::NotApplicable)?;
    let work_areas: Vec<Rect> = displays.iter().map(|m| m.work_area).collect();
    let dpi = match monitor.dpi {
        0 => unsafe { GetDpiForWindow(h) },
        d => d,
    };
    let gap_px = scale_gap(opts.gap, dpi);

    let prev = history().lock().ok().and_then(|m| m.get(&hwnd).and_then(|e| e.last));
    let step = next_cycle_step(prev.as_ref(), layout, now, before.visible, opts.cycle);
    let ctx = LayoutContext { displays: &work_areas, scale: monitor.scale(), cycle_step: step, restore: None };
    let target = target_rect(monitor.work_area, layout, gap_px, before.visible, &ctx).ok_or(Error::NotApplicable)?;

    remember(hwnd, before);
    let work = if layout.is_display_move() {
        work_areas.iter().copied().find(|w| w.intersection(&target).is_some()).unwrap_or(monitor.work_area)
    } else {
        monitor.work_area
    };
    let got = place(h, target, work)?;
    if let Ok(mut map) = history().lock()
        && let Some(e) = map.get_mut(&hwnd)
    {
        e.last = Some(LastLayout { layout, step, at: now, rect: got });
    }
    Ok(())
}

/// Un-maximizes / un-minimizes the window and returns its (normal) bounds plus whether it
/// was maximized.
fn unrestore(h: HWND) -> Result<Snapshot> {
    unsafe {
        let was_maximized = IsZoomed(h).as_bool();
        if was_maximized || IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let b = bounds(h)?;
        Ok(Snapshot { visible: b.visible, was_maximized })
    }
}

#[derive(Clone, Copy)]
struct Snapshot {
    visible: Rect,
    was_maximized: bool,
}

/// Records the pre-move position the first time Sauron touches a window.
fn remember(hwnd: isize, before: Snapshot) {
    if let Ok(mut map) = history().lock() {
        prune(&mut map);
        map.entry(hwnd).or_insert(History {
            restore: before.visible,
            was_maximized: before.was_maximized,
            last: None,
        });
    }
}

fn set_outer(h: HWND, outer: Rect) -> Result<()> {
    unsafe {
        SetWindowPos(
            h,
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

/// Puts the window's visible frame at `target`, in up to three passes: with the current
/// insets; again with re-measured insets (the frame changes when the window crosses to a
/// display with another DPI); and, if the window refuses the size (min/max tracking size),
/// re-anchored inside `work` at the size it accepted. Returns the final visible rect.
fn place(h: HWND, target: Rect, work: Rect) -> Result<Rect> {
    let mut b = bounds(h)?;
    set_outer(h, outer_from_visible(target, b.insets()))?;
    b = bounds(h)?;
    if b.visible.approx_eq(&target, 1) {
        return Ok(b.visible);
    }
    set_outer(h, outer_from_visible(target, b.insets()))?;
    b = bounds(h)?;
    if b.visible.approx_eq(&target, 1) {
        return Ok(b.visible);
    }
    let (w, hgt) = (b.visible.width(), b.visible.height());
    if (w, hgt) != (target.width(), target.height()) {
        let anchored = reanchor(target, w, hgt, work);
        set_outer(h, outer_from_visible(anchored, b.insets()))?;
        b = bounds(h)?;
    }
    Ok(b.visible)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_window_is_rejected() {
        assert!(matches!(apply_layout(0, Layout::LeftHalf, &LayoutOptions::default()), Err(Error::InvalidWindow)));
        assert!(matches!(move_resize(0, Rect::new(0, 0, 10, 10)), Err(Error::InvalidWindow)));
        assert!(matches!(window_bounds(0), Err(Error::InvalidWindow)));
    }

    #[test]
    fn restore_without_history_is_an_error_before_touching_the_window() {
        // A real but never-moved window: Restore must fail before any state change.
        let Some(fg) = crate::foreground_window() else { return };
        if history().lock().unwrap().contains_key(&fg) {
            return;
        }
        assert!(matches!(apply_layout(fg, Layout::Restore, &LayoutOptions::default()), Err(Error::NothingToRestore)));
    }

    #[test]
    fn bounds_of_foreground_window_are_plausible() {
        let Some(fg) = crate::foreground_window() else { return };
        let Ok(b) = window_bounds(fg) else { return };
        let i = b.insets();
        assert!(i.left <= 64 && i.right <= 64 && i.bottom <= 64 && i.top <= 64, "{i:?}");
        assert_eq!(outer_from_visible(b.visible, i).width(), b.outer.width());
    }

    #[test]
    fn default_options() {
        let o = LayoutOptions::default();
        assert_eq!(o.gap, 0);
        assert!(o.cycle);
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
