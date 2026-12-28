//! Measuring and moving windows with Accessibility, for the layout engine in `crate::layout`.
//!
//! Coordinates are points on every display, whatever its scale, and windows have no invisible
//! border, so two of the engine's corrections have nothing to do here. The rest applies: apps
//! round sizes and have smallest ones.

use std::time::{Duration, Instant};

use sauron_mac::Error as MacError;
use sauron_mac::window::{self, AxWindow};

use super::spaces::Spaces;
use super::{rect_from, rect_to_mac};
use crate::layout::{Bounds, Snapshot, Window};
use crate::{Error, Monitor, Rect, Result, monitor};

/// The window's current bounds in points.
///
/// The app is asked first, since the window server lags behind by a few hundredths of a second
/// after a move. Its answer is good enough when the app hangs or the Accessibility permission is
/// missing, so this fails only for windows that don't exist, and for the negative handles of apps
/// without an ordinary window.
pub fn window_bounds(hwnd: isize) -> Result<Bounds> {
    let error = match LayoutWindow::open(hwnd).and_then(|w| w.bounds()) {
        Ok(bounds) => return Ok(bounds),
        Err(e) => e,
    };
    let window = u32::try_from(hwnd).ok().and_then(window::get).ok_or(error)?;
    let visible = rect_from(window.bounds);
    Ok(Bounds { outer: visible, visible })
}

/// A window that can be moved, minimized and closed. Every request to its app waits at most half a
/// second.
pub(crate) struct LayoutWindow {
    ax: AxWindow,
    key: isize,
}

impl LayoutWindow {
    /// Finds the window, for a negative handle the main window of the app. Asks the app, so this
    /// fails with [`Error::NotResponding`] if it hangs.
    pub(crate) fn open(hwnd: isize) -> Result<Self> {
        if !window::exists(hwnd) {
            return Err(Error::InvalidWindow);
        }
        match AxWindow::find(hwnd) {
            // Whichever handle was used, the history is kept for the window itself.
            Ok(ax) => Ok(Self { key: ax.id().and_then(|id| isize::try_from(id).ok()).unwrap_or(hwnd), ax }),
            // The handle is valid, so "no longer exists" would be wrong.
            Err(MacError::NotFound) if window::exists(hwnd) => Err(Error::Unsupported(if hwnd < 0 {
                "the app in front has no window"
            } else {
                "macOS doesn't give access to this window. Switch to it first"
            })),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn ax(&self) -> &AxWindow {
        &self.ax
    }

    pub(super) fn is_full_screen(&self) -> Result<bool> {
        flag(self.ax.is_fullscreen())
    }

    pub(super) fn is_resizable(&self) -> Result<bool> {
        flag(self.ax.is_resizable())
    }

    /// Asks the window to enter or leave full screen, without waiting for the end of the animation.
    pub(super) fn set_full_screen(&self, full_screen: bool) -> Result<()> {
        animated(self.ax.set_fullscreen(full_screen))
    }

    /// Asks the window to go to the Dock or come back, without waiting for the end of the animation.
    pub(super) fn set_minimized(&self, minimized: bool) -> Result<()> {
        animated(self.ax.set_minimized(minimized))
    }

    fn frame(&self) -> Result<Rect> {
        Ok(rect_from(self.ax.frame()?))
    }

    /// Leaves full screen and waits until macOS has finished animating it: until then the window
    /// can't be moved, and it ends where it was before, whatever it was told in between.
    fn leave_full_screen(&self) -> Result<Rect> {
        self.set_full_screen(false)?;
        settle(Duration::from_millis(200), Duration::from_millis(2500), || {
            unless_busy(match self.ax.is_fullscreen() {
                Ok(false) if !self.is_on_full_screen_space() => self.ax.frame().map(|f| Some(rect_from(f))),
                other => other.map(|_| None),
            })
        })
    }

    /// The Space made for a full-screen window goes away when the animation is over.
    fn is_on_full_screen_space(&self) -> bool {
        let id = u32::try_from(self.key).ok();
        id.zip(Spaces::read()).is_some_and(|(id, spaces)| spaces.is_on_full_screen_space(id))
    }

    /// Brings the window back from the Dock and waits for the animation.
    fn leave_dock(&self) -> Result<Rect> {
        self.set_minimized(false)?;
        settle(Duration::from_millis(50), Duration::from_millis(2000), || {
            unless_busy(match self.ax.is_minimized() {
                Ok(false) => self.ax.frame().map(|f| Some(rect_from(f))),
                other => other.map(|_| None),
            })
        })
    }
}

impl Window for LayoutWindow {
    fn key(&self) -> isize {
        self.key
    }

    fn exists(key: isize) -> bool {
        window::exists(key)
    }

    fn unrestore(&self) -> Result<Snapshot> {
        let was_maximized = self.is_full_screen()?;
        let visible = if was_maximized {
            self.leave_full_screen()?
        } else if flag(self.ax.is_minimized())? {
            self.leave_dock()?
        } else {
            self.frame()?
        };
        Ok(Snapshot { visible, was_maximized })
    }

    fn bounds(&self) -> Result<Bounds> {
        let visible = self.frame()?;
        Ok(Bounds { outer: visible, visible })
    }

    fn set_outer(&self, outer: Rect) -> Result<()> {
        self.ax.set_frame(rect_to_mac(outer)).map_err(|e| match e {
            MacError::NotSupported(_) | MacError::Ax(_) => Error::Unsupported("this window can't be moved"),
            e => e.into(),
        })?;
        // Nearly all apps have moved the window by now. A few do it a moment later, and the engine
        // would take the old size for the one the window insists on.
        settle(Duration::from_millis(30), Duration::from_millis(150), || {
            let frame = self.frame()?;
            Ok(if frame.approx_eq(&outer, 1) { Reading::Final(frame) } else { Reading::Changing(frame) })
        })?;
        Ok(())
    }

    fn maximize(&self) {
        // Back to full screen. It is only the last step of Restore: the window is in place.
        if let Err(e) = self.set_full_screen(true) {
            log::debug!("couldn't return the window to full screen: {e}");
        }
    }

    fn monitor<'a>(&self, displays: &'a [Monitor], visible: Rect) -> Option<&'a Monitor> {
        monitor::showing(displays, visible)
    }

    fn layout_dpi(&self, _monitor: &Monitor) -> u32 {
        // Points are logical pixels already.
        96
    }
}

/// The answer to a question that some windows don't understand; for those it is no.
fn flag(answer: sauron_mac::Result<bool>) -> Result<bool> {
    match answer {
        Err(MacError::NotSupported(_) | MacError::Ax(_)) => Ok(false),
        other => Ok(other?),
    }
}

/// The result of starting an animation. Some apps answer only when it is over, which takes longer
/// than the half second any request may. The app has just answered other questions, so being late
/// doesn't mean that it hangs.
fn animated(answer: sauron_mac::Result<()>) -> Result<()> {
    match answer {
        Err(MacError::Timeout) => Ok(()),
        other => Ok(other?),
    }
}

/// What [`settle`] reads.
enum Reading<T> {
    /// There is no value yet.
    NotYet,
    /// A value that may still change.
    Changing(T),
    /// As it should be; no need to look again.
    Final(T),
}

/// During an animation: no value means not yet, and neither does an app that is too busy to answer.
fn unless_busy<T>(answer: sauron_mac::Result<Option<T>>) -> Result<Reading<T>> {
    match answer {
        Ok(Some(value)) => Ok(Reading::Changing(value)),
        Ok(None) | Err(MacError::Timeout) => Ok(Reading::NotYet),
        Err(e) => Err(e.into()),
    }
}

/// Reads a value until it holds still, that is, has been the same for `quiet`. When `limit` is
/// over, the last value has to do; without one, the error is [`Error::NotResponding`].
fn settle<T: PartialEq>(quiet: Duration, limit: Duration, mut read: impl FnMut() -> Result<Reading<T>>) -> Result<T> {
    const STEP: Duration = Duration::from_millis(10);

    let start = Instant::now();
    let mut last: Option<(T, Instant)> = None;
    loop {
        let reading = read()?;
        let now = Instant::now();
        let out_of_time = now - start >= limit;
        last = match reading {
            Reading::Final(value) => return Ok(value),
            Reading::Changing(value) => {
                let since = last.filter(|(old, _)| *old == value).map_or(now, |(_, since)| since);
                if out_of_time || now - since >= quiet {
                    return Ok(value);
                }
                Some((value, since))
            }
            Reading::NotYet if out_of_time => return Err(Error::NotResponding),
            Reading::NotYet => None,
        };
        std::thread::sleep(STEP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Moving a real window, one of our own, is in tests/own_window.rs.

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn invalid_handles_are_rejected() {
        for bad in [0isize, isize::MIN, isize::MAX, u32::MAX as isize, -(i32::MAX as isize)] {
            assert!(matches!(LayoutWindow::open(bad), Err(Error::InvalidWindow)), "{bad}");
            assert!(matches!(window_bounds(bad), Err(Error::InvalidWindow)), "{bad}");
        }
    }

    /// Read-only: opening a window only asks questions, and without the permission not even that.
    #[test]
    fn other_apps_need_the_permission_but_their_bounds_do_not() {
        for w in crate::list_windows(None) {
            let opened = LayoutWindow::open(w.hwnd);
            if !sauron_mac::permissions::accessibility() {
                // It may have been closed since.
                assert!(matches!(opened, Err(Error::PermissionNeeded | Error::InvalidWindow)));
            }
            match window_bounds(w.hwnd) {
                Ok(b) => assert!(!b.visible.is_empty() && b.outer == b.visible),
                Err(e) => assert!(!window::exists(w.hwnd), "{e}"),
            }
        }
    }

    #[test]
    fn waits_until_a_value_holds_still() {
        let mut reads = 0;
        let start = Instant::now();
        let got = settle(MS(60), MS(5000), || {
            reads += 1;
            // Nothing at first, then an animation, then the end of it.
            Ok(if reads < 3 { Reading::NotYet } else { Reading::Changing(reads.min(8)) })
        });
        assert!(matches!(got, Ok(8)), "{got:?}");
        assert!(start.elapsed() >= MS(60), "the last value was watched for a while");
    }

    #[test]
    fn takes_what_was_hoped_for_at_once() {
        let mut reads = 0;
        let got = settle(MS(1000), MS(5000), || {
            reads += 1;
            Ok(if reads == 2 { Reading::Final(reads) } else { Reading::Changing(reads) })
        });
        assert!(matches!(got, Ok(2)));
        assert_eq!(reads, 2);
    }

    #[test]
    fn gives_up_in_time() {
        let mut reads = 0;
        let start = Instant::now();
        let restless = settle(MS(50), MS(80), || {
            reads += 1;
            Ok(Reading::Changing(reads))
        });
        assert!(restless.is_ok(), "never still, but better than nothing");
        assert!(matches!(settle::<i32>(MS(50), MS(80), || Ok(Reading::NotYet)), Err(Error::NotResponding)));
        assert!(start.elapsed() < MS(2000));
        let failed = settle::<i32>(MS(50), MS(80), || Err(Error::InvalidWindow));
        assert!(matches!(failed, Err(Error::InvalidWindow)), "errors aren't waited out");
    }

    #[test]
    fn a_late_answer_during_an_animation_is_no_error() {
        assert!(animated(Err(MacError::Timeout)).is_ok());
        assert!(matches!(animated(Err(MacError::NotFound)), Err(Error::InvalidWindow)));
        assert!(matches!(unless_busy::<i32>(Err(MacError::Timeout)), Ok(Reading::NotYet)));
        assert!(matches!(unless_busy(Ok(Some(1))), Ok(Reading::Changing(1))));
        assert!(matches!(unless_busy::<i32>(Err(MacError::NotFound)), Err(Error::InvalidWindow)));
    }

    #[test]
    fn unknown_attributes_mean_no() {
        assert!(matches!(flag(Err(MacError::NotSupported("?"))), Ok(false)));
        assert!(matches!(flag(Err(MacError::Ax(-25200))), Ok(false)));
        assert!(matches!(flag(Ok(true)), Ok(true)));
        assert!(matches!(flag(Err(MacError::Timeout)), Err(Error::NotResponding)));
    }
}
