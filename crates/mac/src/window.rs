//! Windows of all applications: listing them, the one in front, and moving, minimising, raising
//! and closing them.
//!
//! macOS has two unrelated views of windows. The *window server* lists every window with its
//! place, size and owner ([`list`], [`CgWindow`]) and needs no permission, except Screen Recording
//! for the titles. *Accessibility* can change windows ([`AxWindow`]) and needs that permission.
//! Window handles tie the two together.
//!
//! ## Window handles
//!
//! Handles are `isize`, like `HWND`s on Windows:
//!
//! * positive: a window (`CGWindowID`);
//! * negative: `-(process id)`, an application that is in front without having an ordinary window,
//!   such as the Finder when only the desktop is showing;
//! * 0 is never valid.

use std::collections::HashSet;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize, ConcreteType,
};
use objc2_core_graphics::{
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListCreateDescriptionFromArray,
    CGWindowListOption, kCGWindowAlpha, kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowLayer, kCGWindowName,
    kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};

pub use crate::Rect;
use crate::ax::{self, Element};
use crate::process::own_pid;
use crate::{Error, Result, app, display, process};

/// Windows smaller than this in either direction are helpers no user has ever seen.
const MIN_VISIBLE_SIZE: f64 = 32.0;

/// `kCGMainMenuWindowLevel`: the menu bar's layer.
pub(crate) const MENU_BAR_LAYER: i32 = 24;

/// A window as the window server knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct CgWindow {
    /// The `CGWindowID`.
    pub id: u32,
    /// Process owning the window.
    pub pid: i32,
    /// The owner's name, as macOS shows it (it may be translated). For comparing, use
    /// [`crate::process::app_name_for_path`] on the process.
    pub owner: String,
    /// The title. `None` when it is empty or when the Screen Recording permission is missing
    /// ([`AxWindow::title`] also knows titles).
    pub title: Option<String>,
    /// 0 for ordinary windows; higher for palettes, the Dock (20), the menu bar (24) and the like;
    /// negative for the desktop.
    pub layer: i32,
    /// Position and size.
    pub bounds: Rect,
    /// Whether it is on the screen now. `false` for minimised windows, hidden apps and windows on
    /// other Spaces.
    pub on_screen: bool,
    /// Opacity, 0 to 1. Some apps keep invisible windows with 0.
    pub alpha: f64,
}

impl CgWindow {
    /// The handle for [`activate`] and [`AxWindow::find`].
    pub fn handle(&self) -> isize {
        self.id as isize
    }

    /// Whether it looks like a window to a person: on the ordinary layer, not transparent and not
    /// tiny.
    pub fn is_ordinary(&self) -> bool {
        self.layer == 0
            && self.alpha > 0.0
            && self.bounds.width >= MIN_VISIBLE_SIZE
            && self.bounds.height >= MIN_VISIBLE_SIZE
    }
}

type Info = CFDictionary<CFString, CFType>;

fn field<T: ConcreteType>(info: &Info, key: &CFString) -> Option<CFRetained<T>> {
    info.get(key)?.downcast::<T>().ok()
}

fn parse(info: &Info) -> Option<CgWindow> {
    // SAFETY: constant strings exported by CoreGraphics.
    let (number, owner_pid, owner_name, name, layer, bounds, on_screen, alpha) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowOwnerName,
            kCGWindowName,
            kCGWindowLayer,
            kCGWindowBounds,
            kCGWindowIsOnscreen,
            kCGWindowAlpha,
        )
    };
    let integer = |key| field::<CFNumber>(info, key).and_then(|n| n.as_i64());
    let string = |key| field::<CFString>(info, key).map(|s| s.to_string());
    let mut rect = CGRect::default();
    // SAFETY: the value is checked to be a dictionary; `rect` is a valid place for the result.
    let has_bounds = field::<CFDictionary>(info, bounds)
        .is_some_and(|d| unsafe { CGRectMakeWithDictionaryRepresentation(Some(&d), &raw mut rect) });
    Some(CgWindow {
        id: u32::try_from(integer(number)?).ok()?,
        pid: i32::try_from(integer(owner_pid)?).ok()?,
        owner: string(owner_name).unwrap_or_default(),
        title: string(name).filter(|t| !t.is_empty()),
        layer: integer(layer).and_then(|l| i32::try_from(l).ok()).unwrap_or(0),
        bounds: if has_bounds { rect.into() } else { Rect::default() },
        on_screen: field::<CFBoolean>(info, on_screen).is_some_and(|b| b.as_bool()),
        alpha: field::<CFNumber>(info, alpha).and_then(|n| n.as_f64()).unwrap_or(1.0),
    })
}

fn parse_all(array: Option<CFRetained<CFArray>>) -> Vec<CgWindow> {
    let Some(array) = array else { return Vec::new() };
    // SAFETY: both functions this is used with return arrays of dictionaries with string keys and
    // CF values.
    let array = unsafe { CFRetained::cast_unchecked::<CFArray<Info>>(array) };
    array.iter().filter_map(|info| parse(&info)).collect()
}

pub(crate) fn on_screen_windows() -> Vec<CgWindow> {
    parse_all(CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    ))
}

/// Windows from front to back, on all displays: ordinary ones and also menus, palettes, the menu
/// bar and so on (see [`CgWindow::layer`] and [`CgWindow::is_ordinary`]); the desktop is left out.
///
/// With `all_spaces`, windows that can't be seen now follow in no particular order: those on other
/// Spaces, minimised ones and those of hidden apps, but also many helper windows that are never
/// shown. Takes a few milliseconds.
pub fn list(all_spaces: bool) -> Vec<CgWindow> {
    let mut windows = on_screen_windows();
    if all_spaces {
        // The complete list isn't in front-to-back order, hence the two steps.
        let seen: HashSet<u32> = windows.iter().map(|w| w.id).collect();
        let all = parse_all(CGWindowListCopyWindowInfo(CGWindowListOption::ExcludeDesktopElements, 0));
        windows.extend(all.into_iter().filter(|w| !seen.contains(&w.id)));
    }
    windows
}

/// A single window by its `CGWindowID`, wherever it is.
pub fn get(id: u32) -> Option<CgWindow> {
    if id == 0 {
        return None;
    }
    // The function wants the bare numbers in place of pointers, in an array without callbacks.
    let mut value = id as usize as *const c_void;
    // SAFETY: one value is read from the pointer; null callbacks mean the array never looks at
    // what it holds. The array is used only for this call.
    let ids = unsafe { CFArray::new(None, &raw mut value, 1, std::ptr::null()) }?;
    // SAFETY: an array of window ids, as documented.
    let found = parse_all(unsafe { CGWindowListCreateDescriptionFromArray(Some(&ids)) });
    found.into_iter().find(|w| w.id == id)
}

/// The window the user is working in, as a handle: the topmost ordinary window of the app in
/// front, or `-(process id)` when that app has none. `None` when nothing is in front. Needs no
/// permission.
///
/// Call it *before* showing Sauron, which otherwise is the answer.
pub fn front() -> Option<isize> {
    let pid = app::frontmost_pid()?;
    Some(front_handle(pid, &on_screen_windows()))
}

fn front_handle(pid: i32, front_to_back: &[CgWindow]) -> isize {
    front_to_back.iter().find(|w| w.pid == pid && w.is_ordinary()).map_or(-(pid as isize), CgWindow::handle)
}

/// Process owning the window or application behind a handle, `None` when it is gone.
pub fn pid_of(handle: isize) -> Option<i32> {
    if handle > 0 {
        get(u32::try_from(handle).ok()?).map(|w| w.pid)
    } else {
        let pid = i32::try_from(handle.checked_neg()?).ok()?;
        (pid > 0 && process::exists(pid)).then_some(pid)
    }
}

/// Whether the window (or, for negative handles, the application) still exists.
pub fn exists(handle: isize) -> bool {
    pid_of(handle).is_some()
}

/// Brings a window to the front: its app is activated and, when Accessibility is granted, exactly
/// this window raised (and restored if it was minimised). Without the permission the app comes
/// forward with whichever window it had in front last. A negative handle activates the app.
///
/// Waits until the app is in front, normally a few hundredths of a second and at most about half a
/// second (longer only if the app hangs). A window on another Space makes macOS switch to that
/// Space. See [`app::activate_pid`] for when macOS refuses.
pub fn activate(handle: isize) -> Result<()> {
    let pid = pid_of(handle).ok_or(Error::NotFound)?;
    // Raising is a refinement: what counts is that the app gets to the front.
    let target = if handle > 0 { AxWindow::find(handle).ok() } else { None };
    if let Some(window) = &target {
        if window.is_minimized().unwrap_or(false) {
            let _ = window.set_minimized(false);
        }
        let _ = window.raise();
    }
    app::activate_pid(pid)?;
    if let Some(window) = &target
        && front() != Some(handle)
    {
        // Some apps bring back their own idea of the main window when they are activated.
        let _ = window.raise();
    }
    Ok(())
}

/// Whether the app in front fills a whole display (a full-screen window, a game, a presentation).
/// The desktop itself never counts. Needs no permission.
pub fn front_is_fullscreen() -> bool {
    front_fullscreen().is_some()
}

/// The window behind [`front_is_fullscreen`], as a handle.
pub fn front_fullscreen() -> Option<isize> {
    let pid = app::frontmost_pid()?;
    let windows = on_screen_windows();
    let Some(window) = windows.iter().find(|w| w.pid == pid && w.is_ordinary()) else {
        // Games that take over the display put their window above everything else.
        let covers = |w: &&CgWindow| {
            w.pid == pid && w.layer > 0 && w.alpha > 0.0 && {
                display::frames().iter().any(|f| fills_display(&w.bounds, f, false))
            }
        };
        return windows.iter().find(covers).map(CgWindow::handle);
    };
    let full = display::frames().iter().any(|frame| {
        let menu_bar =
            windows.iter().any(|w| w.layer == MENU_BAR_LAYER && w.alpha > 0.0 && w.bounds.overlap(frame) > 0.0);
        fills_display(&window.bounds, frame, menu_bar)
    });
    full.then(|| window.handle())
}

/// Whether a window still has the size of a whole display, on whatever Space it is. A window that
/// left full screen, or is gone, hasn't.
pub fn fills_a_display(handle: isize) -> bool {
    let window = u32::try_from(handle).ok().and_then(get);
    window.is_some_and(|w| display::frames().iter().any(|f| fills_display(&w.bounds, f, false)))
}

/// A full-screen window covers the display, except that on notched displays it may start below the
/// notch. A merely maximised window can cover the same area when the Dock is hidden, but then the
/// menu bar is showing above it.
fn fills_display(window: &Rect, display: &Rect, menu_bar_showing: bool) -> bool {
    /// More than any notch or menu bar.
    const TOP_GAP: f64 = 44.0;

    let gap = window.y - display.y;
    let top = gap <= 0.5 || (!menu_bar_showing && gap <= TOP_GAP);
    top && window.x <= display.x + 0.5
        && window.right() >= display.right() - 0.5
        && window.bottom() >= display.bottom() - 0.5
}

// ---------------------------------------------------------------------------------------------
// Accessibility
// ---------------------------------------------------------------------------------------------

/// A window that can be moved, resized, minimised and closed, through Accessibility.
///
/// Every request goes to the window's app and waits at most half a second for it
/// ([`Error::Timeout`]). Once the window is closed, requests fail with [`Error::NotFound`]. The
/// value stays on the thread that made it; keep the handle to refer to a window elsewhere.
///
/// Sauron's own windows need no permission. Requests about them are answered by the main thread,
/// wherever they are made.
#[derive(Clone, Debug, PartialEq)]
pub struct AxWindow {
    window: Element,
    pid: i32,
}

impl AxWindow {
    /// Finds the window behind a handle. A negative handle gives the app's focused or main window,
    /// if it has one.
    ///
    /// Apps only list their windows on the current Space. For windows elsewhere, the app's
    /// elements are searched for the right one, which takes up to a fifth of a second and may
    /// come up empty ([`Error::NotFound`]).
    pub fn find(handle: isize) -> Result<AxWindow> {
        let pid = pid_of(handle).ok_or(Error::NotFound)?;
        ax::require_access(pid)?;
        if handle < 0 {
            return Self::main_of(pid);
        }
        let id = u32::try_from(handle).map_err(|_| Error::NotFound)?;
        let windows = Self::for_pid(pid)?;
        let ids: Vec<Option<u32>> = windows.iter().map(AxWindow::id).collect();
        if let Some(i) = ids.iter().position(|w| *w == Some(id)) {
            return windows.into_iter().nth(i).ok_or(Error::NotFound);
        }
        if ids.iter().all(Option::is_none)
            && let Some(target) = get(id)
        {
            // The private function that gives the ids is gone, or this app doesn't support it.
            let looks: Vec<(Option<String>, Rect)> =
                windows.iter().map(|w| (w.title().ok(), w.frame().unwrap_or_default())).collect();
            if let Some(i) = best_match(&target, &looks) {
                return windows.into_iter().nth(i).ok_or(Error::NotFound);
            }
        }
        Self::search_elements(pid, id).ok_or(Error::NotFound)
    }

    /// The windows an application lists: those on the current Space and minimised ones, front to
    /// back in most apps. Fails with [`Error::NotTrusted`] without Accessibility.
    pub fn for_pid(pid: i32) -> Result<Vec<AxWindow>> {
        if pid <= 0 {
            return Err(Error::NotFound);
        }
        ax::require_access(pid)?;
        let windows = match Element::application(pid).elements(ax::WINDOWS) {
            Ok(windows) => windows,
            // What apps without a user interface answer.
            Err(Error::NotSupported(_)) => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(windows.into_iter().map(|window| AxWindow { window, pid }).collect())
    }

    fn main_of(pid: i32) -> Result<AxWindow> {
        let app = Element::application(pid);
        match app.element(ax::FOCUSED_WINDOW).or_else(|_| app.element(ax::MAIN_WINDOW)) {
            Ok(window) => Ok(AxWindow { window, pid }),
            Err(Error::NotSupported(_)) => Err(Error::NotFound),
            Err(e) => Err(e),
        }
    }

    /// Tries the app's elements by number: the only way to get at a window on another Space.
    fn search_elements(pid: i32, id: u32) -> Option<AxWindow> {
        /// Windows are created early and get low numbers.
        const HIGHEST: u64 = 1000;
        const BUDGET: Duration = Duration::from_millis(200);

        let deadline = Instant::now() + BUDGET;
        (0..HIGHEST)
            .take_while(|_| Instant::now() < deadline)
            .filter_map(|number| Element::from_number(pid, number))
            // Everything inside the window reports its id too, so the role matters.
            .find(|e| e.window_id() == Some(id) && e.string(ax::ROLE).is_ok_and(|r| r == ax::WINDOW_ROLE))
            .map(|window| AxWindow { window, pid })
    }

    /// Finds a window only by going through the app's elements. For tests, which can't put a window
    /// on another Space.
    #[doc(hidden)]
    pub fn find_by_number(handle: isize) -> Result<AxWindow> {
        let pid = pid_of(handle).ok_or(Error::NotFound)?;
        ax::require_access(pid)?;
        u32::try_from(handle).ok().and_then(|id| Self::search_elements(pid, id)).ok_or(Error::NotFound)
    }

    /// Process owning the window.
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// The `CGWindowID`, if the app tells.
    pub fn id(&self) -> Option<u32> {
        self.window.window_id()
    }

    /// The window's title; may be empty.
    pub fn title(&self) -> Result<String> {
        self.window.string(ax::TITLE)
    }

    /// The accessibility role, `AXWindow` for windows proper.
    pub fn role(&self) -> Result<String> {
        self.window.string(ax::ROLE)
    }

    /// The accessibility subrole: `AXStandardWindow` for main windows, `AXDialog`,
    /// `AXFloatingWindow`, `AXSystemDialog`, …
    pub fn subrole(&self) -> Result<String> {
        self.window.string(ax::SUBROLE)
    }

    /// Position and size.
    pub fn frame(&self) -> Result<Rect> {
        let position = self.window.point(ax::POSITION)?;
        let size = self.window.size(ax::SIZE)?;
        Ok(Rect::new(position.x, position.y, size.width, size.height))
    }

    /// Moves and resizes the window.
    ///
    /// Apps may adjust the size: terminals round to whole characters, many windows have a minimum,
    /// some can't be resized at all, and macOS itself takes off a point here and there. That is not
    /// an error; read [`AxWindow::frame`] to see what became of it. Only a window that can't even be moved gives one.
    pub fn set_frame(&self, frame: Rect) -> Result<()> {
        let _pause = PausedEnhancedUi::new(self.pid);
        let origin = CGPoint { x: frame.x, y: frame.y };
        let size = CGSize { width: frame.width.max(1.0), height: frame.height.max(1.0) };
        let resize = || match self.window.set_size(ax::SIZE, size) {
            Ok(()) | Err(Error::NotSupported(_) | Error::Ax(_)) => Ok(()),
            Err(e) => Err(e),
        };
        // First the size, because AppKit treats resizing at the edge of the screen like dragging
        // that edge, where it sticks: a tall window moved to the bottom couldn't be made shorter.
        resize()?;
        self.window.set_point(ax::POSITION, origin)?;
        // In the old place there may have been less room, on a smaller display for example.
        let got = self.window.size(ax::SIZE)?;
        if (got.width - size.width).abs() > 0.5 || (got.height - size.height).abs() > 0.5 {
            resize()?;
            self.window.set_point(ax::POSITION, origin)?;
        }
        Ok(())
    }

    /// Whether the window is minimised to the Dock.
    pub fn is_minimized(&self) -> Result<bool> {
        self.window.bool(ax::MINIMIZED)
    }

    /// Minimises the window to the Dock or brings it back.
    pub fn set_minimized(&self, minimized: bool) -> Result<()> {
        self.window.set_bool(ax::MINIMIZED, minimized)
    }

    /// Whether the window is in full screen, on a Space of its own. `false` for windows that don't
    /// know full screen.
    pub fn is_fullscreen(&self) -> Result<bool> {
        match self.window.bool(ax::FULL_SCREEN) {
            Err(Error::NotSupported(_)) => Ok(false),
            other => other,
        }
    }

    /// Enters or leaves full screen. macOS animates this for about a second; the window can't be
    /// moved until that is over.
    pub fn set_fullscreen(&self, fullscreen: bool) -> Result<()> {
        self.window.set_bool(ax::FULL_SCREEN, fullscreen)
    }

    /// Whether the size can be changed.
    pub fn is_resizable(&self) -> Result<bool> {
        self.window.is_settable(ax::SIZE)
    }

    /// Whether the position can be changed.
    pub fn is_movable(&self) -> Result<bool> {
        self.window.is_settable(ax::POSITION)
    }

    /// Presses the green button. In apps that support full screen this toggles full screen, as a
    /// click does; elsewhere it zooms the window to fit its content or the screen. To merely fill
    /// the screen, use [`AxWindow::set_frame`] with [`crate::display::Display::visible_frame`].
    pub fn zoom(&self) -> Result<()> {
        self.press(ax::ZOOM_BUTTON, "this window can't be zoomed")
    }

    /// Presses the close button. The app may ask about unsaved changes instead of closing, and
    /// usually keeps running.
    pub fn close(&self) -> Result<()> {
        self.press(ax::CLOSE_BUTTON, "this window can't be closed")
    }

    fn press(&self, button: &'static str, otherwise: &'static str) -> Result<()> {
        match self.window.element(button).and_then(|b| b.perform(ax::PRESS)) {
            Err(Error::NotSupported(_)) => Err(Error::NotSupported(otherwise)),
            other => other,
        }
    }

    /// Makes it the app's main window and puts it in front of the app's other windows. The app
    /// itself isn't activated; [`activate`] does both.
    pub fn raise(&self) -> Result<()> {
        // Not all windows can be main; raising is what matters.
        let _ = self.window.set_bool(ax::MAIN, true);
        self.window.perform(ax::RAISE)
    }
}

/// Turns off an app's `AXEnhancedUserInterface` for as long as it lives.
///
/// Screen readers (and some window tools) switch it on in Chromium, Electron and other apps. Those
/// then animate every move, so that quick changes of position and size end up in the wrong place.
struct PausedEnhancedUi(Option<Element>);

impl PausedEnhancedUi {
    fn new(pid: i32) -> Self {
        let app = Element::application(pid);
        let was_on = app.bool(ax::ENHANCED_USER_INTERFACE).unwrap_or(false);
        Self((was_on && app.set_bool(ax::ENHANCED_USER_INTERFACE, false).is_ok()).then_some(app))
    }
}

impl Drop for PausedEnhancedUi {
    fn drop(&mut self) {
        if let Some(app) = &self.0 {
            let _ = app.set_bool(ax::ENHANCED_USER_INTERFACE, true);
        }
    }
}

/// Picks the window that is `target` by its looks: the frame has to match; among several, the
/// title decides, else the frontmost. Only used when the app doesn't give window ids.
fn best_match(target: &CgWindow, candidates: &[(Option<String>, Rect)]) -> Option<usize> {
    let same_title = |title: &Option<String>| title.is_some() && *title == target.title;
    let same_place = |frame: &Rect| frame.is_close_to(&target.bounds, 2.0);
    if let Some(i) = candidates.iter().position(|(title, frame)| same_place(frame) && same_title(title)) {
        return Some(i);
    }
    if let Some(i) = candidates.iter().position(|(_, frame)| same_place(frame)) {
        return Some(i);
    }
    // The window is being moved: a title nobody else has is good enough.
    let mut titled = candidates.iter().enumerate().filter(|(_, (title, _))| same_title(title));
    match (titled.next(), titled.next()) {
        (Some((i, _)), None) => Some(i),
        _ => None,
    }
}

/// Whether the handle belongs to Sauron itself.
pub fn is_own(handle: isize) -> bool {
    pid_of(handle) == Some(own_pid())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Moving, resizing and closing are covered by tests/main_thread.rs, with a window of its own.

    fn window(id: u32, pid: i32) -> CgWindow {
        CgWindow {
            id,
            pid,
            owner: "Test".into(),
            title: Some("Untitled".into()),
            layer: 0,
            bounds: Rect::new(10.0, 40.0, 800.0, 600.0),
            on_screen: true,
            alpha: 1.0,
        }
    }

    #[test]
    fn front_window_skips_what_nobody_sees() {
        let windows = [
            CgWindow { layer: 25, ..window(1, 7) },
            window(2, 8),
            CgWindow { alpha: 0.0, ..window(3, 7) },
            CgWindow { bounds: Rect::new(0.0, 0.0, 1.0, 1.0), ..window(4, 7) },
            CgWindow { bounds: Rect::new(0.0, 0.0, 1512.0, 20.0), ..window(5, 7) },
            window(6, 7),
            window(9, 7),
        ];
        assert_eq!(front_handle(7, &windows), 6);
        assert_eq!(front_handle(8, &windows), 2);
        assert_eq!(front_handle(99, &windows), -99, "in front, but without a window");
        assert_eq!(front_handle(99, &[]), -99);
    }

    #[test]
    fn listing_the_real_windows() {
        let visible = list(false);
        assert!(visible.iter().all(|w| w.on_screen && w.id != 0 && w.pid > 0));
        let all = list(true);
        assert!(all.len() >= visible.len());
        let ids: HashSet<u32> = all.iter().map(|w| w.id).collect();
        assert_eq!(ids.len(), all.len(), "no window twice");
        let first_hidden = all.iter().position(|w| !w.on_screen).unwrap_or(all.len());
        assert!(all[first_hidden..].iter().all(|w| !w.on_screen), "visible windows come first");
        // Looking up a window alone gives the same answer (it may just have closed or moved).
        let looked_up = visible.iter().filter_map(|w| get(w.id).map(|again| (w, again)));
        for (listed, again) in looked_up {
            assert_eq!((listed.id, listed.pid, listed.layer), (again.id, again.pid, again.layer));
            assert_eq!(pid_of(listed.handle()), Some(listed.pid));
        }
    }

    #[test]
    fn front_is_a_valid_handle() {
        // `None` or a window that is gone again is possible while the user switches apps.
        if let Some(handle) = front() {
            assert_ne!(handle, 0);
            if let Some(pid) = pid_of(handle) {
                assert!(process::exists(pid));
            }
        }
        let _ = front_is_fullscreen();
    }

    #[test]
    fn invalid_handles_are_rejected_without_side_effects() {
        for bad in [0isize, isize::MIN, isize::MAX, i32::MAX as isize, -(i32::MAX as isize), u32::MAX as isize] {
            assert_eq!(pid_of(bad), None, "{bad}");
            assert!(!exists(bad) && !is_own(bad));
            assert_eq!(activate(bad), Err(Error::NotFound), "{bad}");
            assert_eq!(AxWindow::find(bad).err(), Some(Error::NotFound), "{bad}");
        }
        assert_eq!(AxWindow::for_pid(0).err(), Some(Error::NotFound));
        assert_eq!(get(0), None);
    }

    #[test]
    fn negative_handles_name_processes() {
        let me = own_pid();
        assert_eq!(pid_of(-(me as isize)), Some(me));
        assert!(exists(-(me as isize)) && is_own(-(me as isize)));
    }

    #[test]
    fn matching_by_looks() {
        let target = window(1, 7);
        let there = target.bounds;
        let elsewhere = Rect::new(500.0, 500.0, 300.0, 200.0);
        let title = |s: &str| Some(s.to_owned());
        assert_eq!(best_match(&target, &[(title("Other"), there), (title("Untitled"), there)]), Some(1));
        assert_eq!(best_match(&target, &[(title("Untitled"), elsewhere), (title("Other"), there)]), Some(1));
        assert_eq!(best_match(&target, &[(None, elsewhere), (title("Untitled"), elsewhere)]), Some(1));
        assert_eq!(best_match(&target, &[(title("Untitled"), elsewhere), (title("Untitled"), elsewhere)]), None);
        assert_eq!(best_match(&target, &[(title("Other"), elsewhere)]), None);
        // Without Screen Recording the title is unknown; unknown titles must not match each other.
        let untitled = CgWindow { title: None, ..window(1, 7) };
        assert_eq!(best_match(&untitled, &[(None, elsewhere)]), None);
        assert_eq!(best_match(&untitled, &[(None, there)]), Some(0));
    }

    #[test]
    fn full_screen_or_merely_large() {
        let display = Rect::new(0.0, 0.0, 1512.0, 982.0);
        assert!(fills_display(&display, &display, true), "covers the menu bar");
        let below_notch = Rect::new(0.0, 32.0, 1512.0, 950.0);
        assert!(fills_display(&below_notch, &display, false));
        assert!(!fills_display(&below_notch, &display, true), "maximised below a visible menu bar");
        assert!(!fills_display(&Rect::new(0.0, 38.0, 1512.0, 895.0), &display, false), "stops above the Dock");
        assert!(!fills_display(&Rect::new(0.0, 0.0, 756.0, 982.0), &display, false), "half the display");
        let second = Rect::new(1512.0, -200.0, 1920.0, 1080.0);
        assert!(fills_display(&second, &second, false) && !fills_display(&second, &display, false));
    }
}
