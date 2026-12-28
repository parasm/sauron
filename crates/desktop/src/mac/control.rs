//! Activate, close, minimize and maximize other applications' windows.
//!
//! All but [`foreground_window`] need Accessibility, and `activate` only partly. The app has to
//! answer, so unlike on Windows these calls block for as long as that takes: usually a few
//! milliseconds, at most half a second per request.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};

use sauron_mac::{Error as MacError, window};

use super::layout::LayoutWindow;
use super::{SLACK, fills, monitors};
use crate::geometry::{Layout, LayoutContext, target_rect};
use crate::layout::{History, Window, history, place};
use crate::{Error, Monitor, Rect, Result};

/// The window the user is working in, if any. Capture this *before* showing the launcher.
///
/// `-(process id)` if the app in front has no ordinary window, such as the Finder when only the
/// desktop is showing. [`activate`] takes that too; layouts then fail with a message saying so.
pub fn foreground_window() -> Option<isize> {
    window::front()
}

/// Brings the window to the front, restoring it first if minimized and showing its app if hidden.
/// macOS switches to its Space if it is on another one. Waits until the app is in front, 0.6 s at
/// most.
///
/// Without Accessibility the app comes forward with whichever window it had in front last, and
/// only while Sauron itself is in front; otherwise `Error::PermissionNeeded`.
pub fn activate(hwnd: isize) -> Result<()> {
    window::activate(hwnd).map_err(|e| match e {
        MacError::Timeout => Error::ForegroundDenied,
        e => e.into(),
    })
}

/// Presses the window's close button. The app may ask about unsaved changes instead of closing,
/// and keeps running without windows, as usual on a Mac.
pub fn close(hwnd: isize) -> Result<()> {
    // A hung app is noticed here.
    let window = LayoutWindow::open(hwnd)?;
    match window.ax().close() {
        // Some apps only answer when the user has decided what to do with unsaved changes.
        Err(MacError::Timeout) => Ok(()),
        other => Ok(other?),
    }
}

/// Minimizes the window to the Dock. [`Error::NotApplicable`] if it can't be;
/// `Error::Unsupported` in full screen.
pub fn minimize(hwnd: isize) -> Result<()> {
    let window = LayoutWindow::open(hwnd)?;
    if window.is_full_screen()? {
        return Err(Error::Unsupported("a window in full screen can't be minimized"));
    }
    window.set_minimized(true).map_err(|e| match e {
        Error::Unsupported(_) | Error::Mac(_) => Error::NotApplicable,
        e => e,
    })
}

/// Makes the window fill its display's work area, or brings it back if Sauron has already enlarged
/// it (this way or with [`Layout::Maximize`]) or it fills the work area anyway. A window in full
/// screen leaves it. Windows with a fixed size return [`Error::NotApplicable`].
///
/// Windows that can't take exactly that size, because it is limited or a terminal's, which grows by
/// whole characters, get as close as they can.
///
/// (The green button isn't used, because in most apps it means full screen.) macOS doesn't know
/// where a window was before; if Sauron doesn't either, the window gets a
/// [reasonable size](Layout::ReasonableSize) in the middle.
pub fn toggle_maximize(hwnd: isize) -> Result<()> {
    static ENLARGED: LazyLock<EnlargedWindows> = LazyLock::new(Mutex::default);

    let window = LayoutWindow::open(hwnd)?;
    if window.is_full_screen()? {
        return window.set_full_screen(false);
    }
    if !window.is_resizable()? {
        return Err(Error::NotApplicable);
    }
    toggle(&window, &ENLARGED, history(), monitors)
}

/// A window that [`toggle_maximize`] has enlarged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Enlarged {
    /// Where it was before.
    before: Rect,
    /// What became of it, which isn't always the whole work area.
    after: Rect,
    /// The last attempt to enlarge the window or to bring it back failed, usually because its app
    /// didn't answer in time. It may have done nothing, half of it or all.
    unfinished: bool,
}

/// By window handle.
type EnlargedWindows = Mutex<HashMap<isize, Enlarged>>;

fn lock(windows: &EnlargedWindows) -> MutexGuard<'_, HashMap<isize, Enlarged>> {
    windows.lock().unwrap_or_else(|e| e.into_inner())
}

fn remember<W: Window>(windows: &EnlargedWindows, key: isize, enlarged: Enlarged) {
    let mut windows = lock(windows);
    if windows.len() > 128 {
        windows.retain(|&k, _| W::exists(k));
    }
    windows.insert(key, enlarged);
}

/// [`toggle_maximize`] for a window with a changeable size that isn't in full screen.
fn toggle<W: Window>(
    window: &W,
    windows: &EnlargedWindows,
    history: &History,
    displays: impl FnOnce() -> Vec<Monitor>,
) -> Result<()> {
    let frame = window.unrestore()?.visible;
    let work_area = window.monitor(&displays(), frame).ok_or(Error::NotApplicable)?.work_area;
    let key = window.key();
    let known = lock(windows).get(&key).copied();

    // Looking at the work area isn't enough: some windows can't fill it, and layouts leave gaps.
    let is_enlarged = fills(frame, work_area)
        || known.is_some_and(|k| k.after.approx_eq(&frame, SLACK))
        || history.last(key).is_some_and(|l| l.layout == Layout::Maximize && l.rect.approx_eq(&frame, SLACK));
    if is_enlarged {
        let before = [known.map(|k| k.before), history.before(key).map(|b| b.visible)];
        let before = normal_position(before, frame, work_area);
        let result = place(window, before, work_area);
        if result.is_ok() {
            lock(windows).remove(&key);
        } else {
            remember::<W>(windows, key, Enlarged { before, after: frame, unfinished: true });
        }
        return result.map(drop);
    }

    // A window that got stuck half-way isn't where it should go back to.
    let before = known.filter(|k| k.unfinished).map_or(frame, |k| k.before);
    let result = place(window, work_area, work_area);
    let after = *result.as_ref().unwrap_or(&work_area);
    remember::<W>(windows, key, Enlarged { before, after, unfinished: result.is_err() });
    result.map(drop)
}

/// Where the enlarged window at `frame` goes back to: the first of the remembered positions that
/// makes sense on this display and makes a difference, else a reasonable size.
fn normal_position(before: [Option<Rect>; 2], frame: Rect, work_area: Rect) -> Rect {
    before
        .into_iter()
        .flatten()
        .find(|r| r.intersection(&work_area).is_some() && !fills(*r, work_area) && !r.approx_eq(&frame, SLACK))
        .or_else(|| target_rect(work_area, Layout::ReasonableSize, 0, frame, &LayoutContext::default()))
        .unwrap_or(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::tests::{MAC_WORK, Pretend, START, Trouble, macbook};
    use crate::layout::{LayoutOptions, arrange};
    use std::time::Instant;

    /// Where a window goes that nobody knows the earlier position of.
    const REASONABLE: Rect = Rect::new(302, 217, 1209, 754);

    #[test]
    fn invalid_handles_are_rejected_without_side_effects() {
        for bad in [0isize, isize::MIN, isize::MAX, u32::MAX as isize, -(i32::MAX as isize)] {
            assert!(matches!(activate(bad), Err(Error::InvalidWindow)), "{bad}");
            assert!(matches!(close(bad), Err(Error::InvalidWindow)));
            assert!(matches!(minimize(bad), Err(Error::InvalidWindow)));
            assert!(matches!(toggle_maximize(bad), Err(Error::InvalidWindow)));
        }
    }

    #[test]
    fn foreground_window_is_a_window_or_an_app_or_none() {
        if let Some(h) = foreground_window() {
            assert_ne!(h, 0);
        }
    }

    #[test]
    fn going_back_from_maximized() {
        let work = MAC_WORK;
        let was = Rect::new(100, 100, 900, 700);
        let other_display = Rect::new(2000, 100, 2800, 700);
        assert_eq!(normal_position([Some(was), Some(other_display)], work, work), was);
        assert_eq!(normal_position([None, Some(was)], work, work), was);
        assert_eq!(normal_position([Some(work), Some(was)], work, work), was, "was maximized then as well");
        assert_eq!(normal_position([None, None], work, work), REASONABLE);
        assert_eq!(normal_position([Some(other_display), None], work, work), REASONABLE);
        let narrow = Rect::new(406, 38, 1106, 933);
        assert_eq!(normal_position([Some(narrow), Some(was)], narrow, work), was, "that's where it is already");
    }

    #[test]
    fn enlarging_and_back() {
        let (w, windows, history) = (Pretend::on_macos(), EnlargedWindows::default(), History::default());
        for _ in 0..2 {
            toggle(&w, &windows, &history, macbook).unwrap();
            assert_eq!(w.frame.get(), MAC_WORK);
            toggle(&w, &windows, &history, macbook).unwrap();
            assert_eq!(w.frame.get(), START);
        }
        assert!(lock(&windows).is_empty(), "nothing is kept once the window is back");

        // Enlarged by somebody else.
        w.frame.set(MAC_WORK);
        toggle(&w, &windows, &history, macbook).unwrap();
        assert_eq!(w.frame.get(), REASONABLE);
        assert!(matches!(toggle(&w, &windows, &history, Vec::new), Err(Error::NotApplicable)), "no display");
    }

    #[test]
    fn a_window_too_small_for_the_screen_goes_back_too() {
        let w = Pretend { max: (700, 5000), ..Pretend::on_macos() };
        let (windows, history) = (EnlargedWindows::default(), History::default());
        let (start, large) = (Rect::new(230, 190, 830, 590), Rect::new(406, 38, 1106, 933));
        w.frame.set(start);
        for _ in 0..2 {
            toggle(&w, &windows, &history, macbook).unwrap();
            assert_eq!(w.frame.get(), large, "as large as it gets");
            toggle(&w, &windows, &history, macbook).unwrap();
            assert_eq!(w.frame.get(), start);
        }

        // Moved by the user in between: enlarged again, and back to the new place.
        toggle(&w, &windows, &history, macbook).unwrap();
        let elsewhere = Rect::new(50, 100, 600, 500);
        w.frame.set(elsewhere);
        toggle(&w, &windows, &history, macbook).unwrap();
        assert_eq!(w.frame.get(), large);
        toggle(&w, &windows, &history, macbook).unwrap();
        assert_eq!(w.frame.get(), elsewhere);

        // As large as it gets, but not Sauron's doing: that shows only when enlarging changes nothing.
        w.frame.set(large);
        toggle(&w, &windows, &history, macbook).unwrap();
        assert_eq!(w.frame.get(), large);
        toggle(&w, &windows, &history, macbook).unwrap();
        assert_eq!(w.frame.get(), Rect::new(405, 217, 1105, 754), "a reasonable height");
    }

    #[test]
    fn an_app_that_answers_too_late_does_not_lose_the_way_back() {
        for max in [Pretend::on_macos().max, (700, 5000)] {
            let w = Pretend { max, ..Pretend::on_macos() };
            let (windows, history) = (EnlargedWindows::default(), History::default());
            let start = Rect::new(230, 190, 830, 590);
            w.frame.set(start);
            let go = |trouble| {
                w.trouble.set(trouble);
                toggle(&w, &windows, &history, macbook)
            };
            let fails = |trouble| assert!(matches!(go(Some(trouble)), Err(Error::NotResponding)), "{trouble:?}");
            fails(Trouble::Hung);
            fails(Trouble::Stuck);
            assert_eq!(w.frame.get(), start);

            // It gets larger, but nobody hears of it, and one that can't fill the screen isn't in its
            // place yet. The user tries again.
            fails(Trouble::Late);
            assert_eq!((w.frame.get().left, w.frame.get().width()), (0, max.0.min(1512)));
            if w.frame.get() != MAC_WORK {
                go(None).unwrap();
            }
            let large = w.frame.get();

            // The same on the way back.
            fails(Trouble::Hung);
            fails(Trouble::Stuck);
            assert_eq!(w.frame.get(), large);
            fails(Trouble::Late);
            w.frame.set(Rect::from_xywh(large.left, large.top, 600, 400));
            go(None).unwrap();
            assert_eq!(w.frame.get(), large, "it was no longer enlarged");
            go(None).unwrap();
            assert_eq!(w.frame.get(), start, "largest size {max:?}");
            assert!(lock(&windows).is_empty());
        }
    }

    /// Whether with or without gaps, and whatever the layouts before it were.
    #[test]
    fn the_maximize_layout_counts_as_enlarged() {
        let go = |w: &Pretend, history: &History, layout, gap| {
            let options = LayoutOptions { gap, cycle: false };
            arrange(w, history, layout, &options, Instant::now(), macbook).unwrap();
        };
        for (max, gap) in [((5000, 5000), 0), ((5000, 5000), 10), ((700, 5000), 0), ((700, 5000), 10)] {
            let w = Pretend { max, ..Pretend::on_macos() };
            let (windows, history) = (EnlargedWindows::default(), History::default());
            let start = Rect::new(230, 190, 830, 590);
            w.frame.set(start);
            go(&w, &history, Layout::LeftHalf, gap);
            go(&w, &history, Layout::Maximize, gap);
            toggle(&w, &windows, &history, macbook).unwrap();
            assert_eq!(w.frame.get(), start, "largest size {max:?}, gap {gap}");
        }

        // No other layout does.
        let (w, windows, history) = (Pretend::on_macos(), EnlargedWindows::default(), History::default());
        go(&w, &history, Layout::AlmostMaximize, 0);
        toggle(&w, &windows, &history, macbook).unwrap();
        assert_eq!(w.frame.get(), MAC_WORK);
    }
}
