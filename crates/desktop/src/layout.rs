//! Applying layouts to real windows: frame compensation, gaps, cycling and restore history.
//!
//! What happens to a window is the same on Windows and macOS and lives here. How a window is
//! measured and moved is behind [`Window`], implemented with Win32 in `win/layout.rs`, with
//! Accessibility in `mac/layout.rs`, and by a pretend window in the tests.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use crate::geometry::{
    Insets, LastLayout, Layout, LayoutContext, Rect, frame_insets, next_cycle_step, outer_from_visible, reanchor,
    scale_gap, target_rect,
};
use crate::monitor::Monitor;
use crate::{Error, Result, os};

/// Settings for [`apply_layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutOptions {
    /// Gap in *logical* pixels between windows and at the work-area edges (on Windows scaled by
    /// the display's DPI; macOS coordinates are logical already). Raycast's "window gap"/"screen
    /// gap".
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
    /// Windows: `GetWindowRect`, which includes the invisible resize borders. macOS: the same
    /// as `visible`.
    pub outer: Rect,
    /// What the user sees (on Windows `DWMWA_EXTENDED_FRAME_BOUNDS`).
    pub visible: Rect,
}

impl Bounds {
    /// Invisible border on each side (always zero on macOS).
    pub fn insets(&self) -> Insets {
        frame_insets(self.outer, self.visible)
    }
}

/// A window as the layout engine sees it.
pub(crate) trait Window {
    /// The handle its history is kept under.
    fn key(&self) -> isize;

    /// Whether the window behind a key still exists.
    fn exists(key: isize) -> bool;

    /// Un-maximizes / un-minimizes the window (on macOS also: leaves full screen) and returns
    /// its normal position plus whether it was maximized.
    fn unrestore(&self) -> Result<Snapshot>;

    fn bounds(&self) -> Result<Bounds>;

    /// Moves and resizes the window. Windows may refuse the size; [`place`] checks.
    fn set_outer(&self, outer: Rect) -> Result<()>;

    /// Puts the window back into the state `unrestore` took it out of.
    fn maximize(&self);

    /// The display the window is (mostly) on, `visible` being where it is now.
    fn monitor<'a>(&self, displays: &'a [Monitor], visible: Rect) -> Option<&'a Monitor>;

    /// The size of a logical pixel in this platform's coordinates, as a DPI (96 = 1). That is
    /// the display's DPI on Windows, where coordinates are physical pixels, and always 96 on
    /// macOS, where they are points: scaling by the display there would double every gap.
    fn layout_dpi(&self, monitor: &Monitor) -> u32;
}

/// Where a window was before Sauron touched it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub visible: Rect,
    /// Maximized on Windows, in full screen on macOS.
    pub was_maximized: bool,
}

/// What Sauron remembers about a window it has moved.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// Position before Sauron's first move.
    before: Snapshot,
    last: Option<LastLayout>,
}

/// The windows Sauron has moved, by handle.
#[derive(Debug, Default)]
pub(crate) struct History(Mutex<HashMap<isize, Entry>>);

impl History {
    fn entries(&self) -> MutexGuard<'_, HashMap<isize, Entry>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records the pre-move position the first time Sauron touches a window.
    fn remember<W: Window>(&self, key: isize, before: Snapshot) {
        let mut entries = self.entries();
        if entries.len() > 128 {
            entries.retain(|&k, _| W::exists(k));
        }
        entries.entry(key).or_insert(Entry { before, last: None });
    }

    /// Where the window was before Sauron first moved it, if it has.
    pub(crate) fn before(&self, key: isize) -> Option<Snapshot> {
        self.entries().get(&key).map(|e| e.before)
    }

    fn forget(&self, key: isize) {
        self.entries().remove(&key);
    }

    /// The layout applied last, unless the window was moved freely since.
    pub(crate) fn last(&self, key: isize) -> Option<LastLayout> {
        self.entries().get(&key).and_then(|e| e.last)
    }

    fn set_last(&self, key: isize, last: Option<LastLayout>) {
        if let Some(entry) = self.entries().get_mut(&key) {
            entry.last = last;
        }
    }
}

/// The history of this process.
pub(crate) fn history() -> &'static History {
    static HISTORY: OnceLock<History> = OnceLock::new();
    HISTORY.get_or_init(History::default)
}

/// Moves and resizes the window so that its *visible* frame is `visible`. Compensates the
/// invisible resize borders of Windows and records the window's original position for
/// [`Layout::Restore`].
pub fn move_resize(hwnd: isize, visible: Rect) -> Result<()> {
    let window = os::LayoutWindow::open(hwnd)?;
    move_window(&window, history(), visible, os::monitors)
}

/// Applies `layout` to the window.
///
/// * Works on the window's display's *work area* (without taskbar, or menu bar and Dock).
/// * Gaps are logical pixels. On Windows they are scaled by the display DPI (the same value
///   `GetDpiForWindow` reports for DPI-aware windows; for DPI-unaware windows the display DPI
///   is still the right scale for a visible gap).
/// * Maximized and minimized windows are restored first. On macOS, windows in full screen
///   leave it first, which macOS animates: the call then takes about a second, 2.5 at most.
/// * The invisible resize borders of Windows are compensated so visible edges align exactly.
/// * Left/Right Half cycle ½ → ⅔ → ⅓ when repeated within [`crate::CYCLE_WINDOW`] (if
///   `opts.cycle`).
/// * Next/Previous Display keep the window's relative position and size.
/// * [`Layout::Restore`] returns to where the window was before Sauron first moved it
///   (maximizing it again, or on macOS returning it to full screen, if that is how it was) and
///   then forgets the window. If it fails, for example because the app was busy, it can be tried
///   again.
///
/// Errors: [`Error::NothingToRestore`], [`Error::NotApplicable`] (one display),
/// [`Error::NotResponding`], [`Error::InvalidWindow`]; on Windows a Win32 error (an elevated
/// window cannot be moved from a non-elevated process); on macOS `Error::PermissionNeeded`
/// without Accessibility, and `Error::Unsupported` for windows that can't be moved.
pub fn apply_layout(hwnd: isize, layout: Layout, opts: &LayoutOptions) -> Result<()> {
    let window = os::LayoutWindow::open(hwnd)?;
    arrange(&window, history(), layout, opts, Instant::now(), os::monitors)
}

fn move_window<W: Window>(
    window: &W,
    history: &History,
    visible: Rect,
    displays: impl FnOnce() -> Vec<Monitor>,
) -> Result<()> {
    let before = window.unrestore()?;
    history.remember::<W>(window.key(), before);
    place(window, visible, work_area_at(&displays(), visible))?;
    // A free-form move ends any half-cycling sequence.
    history.set_last(window.key(), None);
    Ok(())
}

/// [`apply_layout`] at the time `now`. `displays` is asked after the window left its maximized
/// state.
pub(crate) fn arrange<W: Window>(
    window: &W,
    history: &History,
    layout: Layout,
    opts: &LayoutOptions,
    now: Instant,
    displays: impl FnOnce() -> Vec<Monitor>,
) -> Result<()> {
    let key = window.key();
    if layout == Layout::Restore {
        let before = history.before(key).ok_or(Error::NothingToRestore)?;
        window.unrestore()?;
        place(window, before.visible, work_area_at(&displays(), before.visible))?;
        // Not earlier: after a failure this is still the way back.
        history.forget(key);
        if before.was_maximized {
            window.maximize();
        }
        return Ok(());
    }

    let before = window.unrestore()?;
    let displays = displays();
    let monitor = window.monitor(&displays, before.visible).ok_or(Error::NotApplicable)?;
    let work_areas: Vec<Rect> = displays.iter().map(|m| m.work_area).collect();
    let dpi = window.layout_dpi(monitor);

    let step = next_cycle_step(history.last(key).as_ref(), layout, now, before.visible, opts.cycle);
    let ctx = LayoutContext { displays: &work_areas, scale: f64::from(dpi) / 96.0, cycle_step: step, restore: None };
    let target = target_rect(monitor.work_area, layout, scale_gap(opts.gap, dpi), before.visible, &ctx)
        .ok_or(Error::NotApplicable)?;

    history.remember::<W>(key, before);
    let work = if layout.is_display_move() {
        work_areas.iter().copied().find(|w| w.intersection(&target).is_some()).unwrap_or(monitor.work_area)
    } else {
        monitor.work_area
    };
    let got = place(window, target, work)?;
    history.set_last(key, Some(LastLayout { layout, step, at: now, rect: got }));
    Ok(())
}

/// The work area of the display `rect` is on, or `rect` itself if it is on none.
fn work_area_at(displays: &[Monitor], rect: Rect) -> Rect {
    displays.iter().find(|m| m.rect.intersection(&rect).is_some()).map_or(rect, |m| m.work_area)
}

/// Puts the window's visible frame at `target`, in up to three passes: with the current
/// insets; again with re-measured insets (the frame changes when the window crosses to a
/// display with another DPI); and, if the window refuses the size (min/max tracking size),
/// re-anchored inside `work` at the size it accepted. Returns the final visible rect.
pub(crate) fn place(window: &impl Window, target: Rect, work: Rect) -> Result<Rect> {
    let mut b = window.bounds()?;
    window.set_outer(outer_from_visible(target, b.insets()))?;
    b = window.bounds()?;
    if b.visible.approx_eq(&target, 1) {
        return Ok(b.visible);
    }
    window.set_outer(outer_from_visible(target, b.insets()))?;
    b = window.bounds()?;
    if b.visible.approx_eq(&target, 1) {
        return Ok(b.visible);
    }
    let (w, h) = (b.visible.width(), b.visible.height());
    if (w, h) != (target.width(), target.height()) {
        let anchored = reanchor(target, w, h, work);
        window.set_outer(outer_from_visible(anchored, b.insets()))?;
        b = window.bounds()?;
    }
    Ok(b.visible)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    /// A pretend window with an invisible frame, a smallest and a largest size.
    pub(crate) struct Pretend {
        pub(crate) key: isize,
        /// The visible frame.
        pub(crate) frame: Cell<Rect>,
        pub(crate) insets: Insets,
        pub(crate) min: (i32, i32),
        pub(crate) max: (i32, i32),
        pub(crate) maximized: Cell<bool>,
        /// Whether coordinates are physical pixels, as on Windows, or points, as on macOS.
        pub(crate) physical: bool,
        /// The outer rects it was given.
        pub(crate) moves: RefCell<Vec<Rect>>,
        /// How its app misbehaves.
        pub(crate) trouble: Cell<Option<Trouble>>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Trouble {
        /// Never answers.
        Hung,
        /// Answers questions, but doesn't move.
        Stuck,
        /// Moves, but too late for the answer to be waited for.
        Late,
    }

    pub(crate) const START: Rect = Rect::new(300, 200, 1100, 800);
    const BORDER: Insets = Insets { left: 7, top: 0, right: 7, bottom: 7 };

    impl Pretend {
        pub(crate) fn on_windows() -> Self {
            Self {
                key: 1,
                frame: Cell::new(START),
                insets: BORDER,
                min: (100, 50),
                max: (i32::MAX, i32::MAX),
                maximized: Cell::new(false),
                physical: true,
                moves: RefCell::default(),
                trouble: Cell::new(None),
            }
        }

        pub(crate) fn on_macos() -> Self {
            Self { insets: Insets::default(), physical: false, ..Self::on_windows() }
        }
    }

    impl Window for Pretend {
        fn key(&self) -> isize {
            self.key
        }

        fn exists(key: isize) -> bool {
            key < 100
        }

        fn unrestore(&self) -> Result<Snapshot> {
            if self.trouble.get() == Some(Trouble::Hung) {
                return Err(Error::NotResponding);
            }
            Ok(Snapshot { visible: self.frame.get(), was_maximized: self.maximized.replace(false) })
        }

        fn bounds(&self) -> Result<Bounds> {
            Ok(Bounds { outer: outer_from_visible(self.frame.get(), self.insets), visible: self.frame.get() })
        }

        fn set_outer(&self, outer: Rect) -> Result<()> {
            if matches!(self.trouble.get(), Some(Trouble::Hung | Trouble::Stuck)) {
                return Err(Error::NotResponding);
            }
            self.moves.borrow_mut().push(outer);
            let i = self.insets;
            let visible =
                Rect::new(outer.left + i.left, outer.top + i.top, outer.right - i.right, outer.bottom - i.bottom);
            let (w, h) =
                (visible.width().clamp(self.min.0, self.max.0), visible.height().clamp(self.min.1, self.max.1));
            self.frame.set(Rect::from_xywh(visible.left, visible.top, w, h));
            if self.trouble.get() == Some(Trouble::Late) { Err(Error::NotResponding) } else { Ok(()) }
        }

        fn maximize(&self) {
            self.maximized.set(true);
        }

        fn monitor<'a>(&self, displays: &'a [Monitor], visible: Rect) -> Option<&'a Monitor> {
            crate::monitor::showing(displays, visible)
        }

        fn layout_dpi(&self, monitor: &Monitor) -> u32 {
            if self.physical { monitor.dpi } else { 96 }
        }
    }

    fn monitor(index: usize, rect: Rect, work_area: Rect, dpi: u32) -> Monitor {
        Monitor { handle: index as isize + 1, index, rect, work_area, dpi, is_primary: index == 0 }
    }

    /// A MacBook: 1512 x 982 points at two pixels each, menu bar and Dock taken off.
    pub(crate) const MAC_WORK: Rect = Rect::new(0, 38, 1512, 933);

    pub(crate) fn macbook() -> Vec<Monitor> {
        vec![monitor(0, Rect::new(0, 0, 1512, 982), MAC_WORK, 192)]
    }

    fn two_displays() -> Vec<Monitor> {
        vec![
            monitor(0, Rect::new(0, 0, 1920, 1080), Rect::new(0, 0, 1920, 1040), 96),
            monitor(1, Rect::new(1920, 0, 4480, 1440), Rect::new(1920, 0, 4480, 1400), 96),
        ]
    }

    const GAP: LayoutOptions = LayoutOptions { gap: 8, cycle: true };

    #[test]
    fn gaps_are_scaled_on_windows_and_not_on_macos() {
        // The same display at 200 %, once in physical pixels and once in points.
        let work = Rect::new(0, 76, 3024, 1866);
        let physical = vec![monitor(0, Rect::new(0, 0, 3024, 1964), work, 192)];
        let w = Pretend::on_windows();
        arrange(&w, &History::default(), Layout::Maximize, &GAP, Instant::now(), || physical).unwrap();
        assert_eq!(w.frame.get(), Rect::new(16, 92, 3008, 1850));

        let w = Pretend::on_macos();
        arrange(&w, &History::default(), Layout::Maximize, &GAP, Instant::now(), macbook).unwrap();
        assert_eq!(w.frame.get(), Rect::new(8, 46, 1504, 925), "exactly half of the above");
    }

    #[test]
    fn reasonable_size_is_capped_in_logical_pixels() {
        let size = |w: &Pretend, displays: Vec<Monitor>| {
            arrange(w, &History::default(), Layout::ReasonableSize, &LayoutOptions::default(), Instant::now(), || {
                displays
            })
            .unwrap();
            (w.frame.get().width(), w.frame.get().height())
        };
        let big = |dpi| vec![monitor(0, Rect::new(0, 0, 5120, 2880), Rect::new(0, 0, 5120, 2880), dpi)];
        assert_eq!(size(&Pretend::on_windows(), big(192)), (2050, 1728));
        assert_eq!(size(&Pretend::on_macos(), big(192)), (1025, 900), "points, whatever the display's scale");
    }

    #[test]
    fn invisible_borders_are_compensated() {
        let w = Pretend::on_windows();
        arrange(&w, &History::default(), Layout::LeftHalf, &LayoutOptions::default(), Instant::now(), two_displays)
            .unwrap();
        assert_eq!(w.frame.get(), Rect::new(0, 0, 960, 1040));
        assert_eq!(*w.moves.borrow(), [Rect::new(-7, 0, 967, 1047)], "one pass is enough");
    }

    #[test]
    fn halves_cycle_while_the_window_stays_put() {
        let (w, h) = (Pretend::on_macos(), History::default());
        let start = Instant::now();
        let width_after = |ms: u64, layout| {
            arrange(&w, &h, layout, &LayoutOptions::default(), start + Duration::from_millis(ms), macbook).unwrap();
            w.frame.get().width()
        };
        assert_eq!(width_after(0, Layout::LeftHalf), 756);
        assert_eq!(width_after(500, Layout::LeftHalf), 1008);
        assert_eq!(width_after(1000, Layout::LeftHalf), 504);
        assert_eq!(width_after(1500, Layout::LeftHalf), 756, "and round again");
        assert_eq!(width_after(4000, Layout::LeftHalf), 756, "too late: starts over");
        assert_eq!(width_after(4100, Layout::RightHalf), 756, "another layout starts at a half");
        // Moved in between, by the user or by Sauron itself.
        w.frame.set(START);
        assert_eq!(width_after(4200, Layout::RightHalf), 756);
        move_window(&w, &h, w.frame.get(), macbook).unwrap();
        assert_eq!(width_after(4300, Layout::RightHalf), 756);
        let still = LayoutOptions { gap: 0, cycle: false };
        arrange(&w, &h, Layout::RightHalf, &still, start + Duration::from_millis(4400), macbook).unwrap();
        assert_eq!(w.frame.get().width(), 756, "cycling turned off");
    }

    #[test]
    fn restore_returns_to_before_the_first_move() {
        let (w, h) = (Pretend::on_macos(), History::default());
        let go = |layout| arrange(&w, &h, layout, &GAP, Instant::now(), macbook);
        assert!(matches!(go(Layout::Restore), Err(Error::NothingToRestore)));
        assert!(w.moves.borrow().is_empty(), "nothing happened to the window");

        go(Layout::LeftHalf).unwrap();
        go(Layout::TopRightQuarter).unwrap();
        move_window(&w, &h, Rect::new(10, 50, 400, 400), macbook).unwrap();
        go(Layout::Restore).unwrap();
        assert_eq!(w.frame.get(), START);
        assert!(!w.maximized.get());
        assert!(matches!(go(Layout::Restore), Err(Error::NothingToRestore)), "forgotten");
    }

    #[test]
    fn a_failed_restore_can_be_tried_again() {
        for trouble in [Trouble::Hung, Trouble::Stuck, Trouble::Late] {
            let (w, h) = (Pretend::on_macos(), History::default());
            w.maximized.set(true);
            let go = |layout| arrange(&w, &h, layout, &GAP, Instant::now(), macbook);
            go(Layout::LeftHalf).unwrap();
            for _ in 0..2 {
                w.trouble.set(Some(trouble));
                assert!(matches!(go(Layout::Restore), Err(Error::NotResponding)), "{trouble:?}");
                assert!(!w.maximized.get(), "{trouble:?}: not before it is in place");
            }
            w.trouble.set(None);
            go(Layout::Restore).unwrap();
            assert_eq!(w.frame.get(), START, "{trouble:?}");
            assert!(w.maximized.get(), "{trouble:?}: as it was");
            assert!(matches!(go(Layout::Restore), Err(Error::NothingToRestore)), "{trouble:?}: only once");
        }
    }

    #[test]
    fn restore_maximizes_again() {
        let (w, h) = (Pretend::on_windows(), History::default());
        w.maximized.set(true);
        arrange(&w, &h, Layout::RightHalf, &GAP, Instant::now(), two_displays).unwrap();
        assert!(!w.maximized.get(), "restored before moving");
        arrange(&w, &h, Layout::Restore, &GAP, Instant::now(), two_displays).unwrap();
        assert!(w.maximized.get());
        assert_eq!(w.frame.get(), START);
    }

    #[test]
    fn stubborn_windows_keep_to_their_edge() {
        let w = Pretend { min: (900, 600), ..Pretend::on_macos() };
        let h = History::default();
        arrange(&w, &h, Layout::BottomRightQuarter, &LayoutOptions::default(), Instant::now(), macbook).unwrap();
        assert_eq!(w.frame.get(), Rect::new(612, 333, 1512, 933), "in the corner, at its own size");
        assert_eq!(h.last(1).unwrap().rect, w.frame.get(), "cycling compares with where it ended up");
    }

    #[test]
    fn moving_between_displays() {
        let (w, h) = (Pretend::on_windows(), History::default());
        let go = |layout| arrange(&w, &h, layout, &LayoutOptions::default(), Instant::now(), two_displays);
        go(Layout::LeftHalf).unwrap();
        go(Layout::NextDisplay).unwrap();
        assert_eq!(w.frame.get(), Rect::new(1920, 0, 3200, 1400), "still a left half");
        go(Layout::NextDisplay).unwrap();
        assert_eq!(w.frame.get(), Rect::new(0, 0, 960, 1040), "wraps around");

        let one = arrange(&w, &h, Layout::NextDisplay, &LayoutOptions::default(), Instant::now(), macbook);
        assert!(matches!(one, Err(Error::NotApplicable)));
        let none = arrange(&w, &h, Layout::LeftHalf, &LayoutOptions::default(), Instant::now(), Vec::new);
        assert!(matches!(none, Err(Error::NotApplicable)));
    }

    #[test]
    fn failures_are_reported() {
        let w = Pretend::on_macos();
        w.trouble.set(Some(Trouble::Stuck));
        let r = arrange(&w, &History::default(), Layout::Center, &GAP, Instant::now(), macbook);
        assert!(matches!(r, Err(Error::NotResponding)));
    }

    #[test]
    fn closed_windows_are_forgotten() {
        let h = History::default();
        let before = Snapshot { visible: START, was_maximized: false };
        for key in 0..200 {
            h.remember::<Pretend>(key, before);
        }
        // Keys from 100 on don't exist; they were dropped as soon as there were too many.
        assert_eq!(h.entries().keys().filter(|&&k| k < 100).count(), 100);
        assert!(h.entries().len() <= 130, "{}", h.entries().len());
    }

    #[test]
    fn invalid_window_is_rejected() {
        assert!(matches!(apply_layout(0, Layout::LeftHalf, &LayoutOptions::default()), Err(Error::InvalidWindow)));
        assert!(matches!(move_resize(0, Rect::new(0, 0, 10, 10)), Err(Error::InvalidWindow)));
        assert!(matches!(crate::window_bounds(0), Err(Error::InvalidWindow)));
    }

    /// Read-only. Without permission to ask (macOS) there is nothing to check.
    #[test]
    fn bounds_of_foreground_window_are_plausible() {
        let Some(fg) = crate::foreground_window() else { return };
        let Ok(b) = crate::window_bounds(fg) else { return };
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
}
