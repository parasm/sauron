//! Showing, hiding and focusing the launcher window.
//!
//! Sauron is a menu bar app (an "accessory"): while the Eye is open it is the active app,
//! and hiding the Eye hides the whole app, which makes macOS give the focus back to the app
//! that was in front before.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSScreen, NSView, NSWindow, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::platform::Fullscreen;

/// The hidden Eye is ordered out; it is never a minimised window in the Dock.
pub const PARKS_IN_TASKBAR: bool = false;

/// The Eye's CGWindowID (0 until it exists), readable from any thread.
static OWN_WINDOW: AtomicU32 = AtomicU32::new(0);

/// Shows or hides Sauron's Dock icon at runtime.
pub fn set_in_taskbar(_window: &winit::window::Window, show: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let policy = if show { NSApplicationActivationPolicy::Regular } else { NSApplicationActivationPolicy::Accessory };
    let app = NSApplication::sharedApplication(mtm);
    let was_active = app.isActive();
    app.setActivationPolicy(policy);
    // Leaving the Dock deactivates the app, which would close Settings under the user's cursor.
    if was_active {
        activate(&app);
    }
}

#[allow(deprecated)] // `activate` alone is only a request, which macOS 14+ may ignore
fn activate(app: &NSApplication) {
    app.activateIgnoringOtherApps(true);
}

pub struct Window {
    window: Retained<NSWindow>,
    mtm: MainThreadMarker,
}

impl Window {
    /// Main thread only (`None` elsewhere).
    pub fn from_handle(handle: &impl HasWindowHandle) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(h) = handle.window_handle().ok()?.as_raw() else { return None };
        // SAFETY: the handle holds a valid NSView for as long as it is borrowed, and we are on
        // the main thread. The window is retained.
        let window = unsafe { h.ns_view.cast::<NSView>().as_ref() }.window()?;
        Some(Self { window, mtm })
    }

    pub fn prepare(&self) {
        // The window is one big transparent canvas: the system shadow would outline stale pixels.
        self.window.setHasShadow(false);
        // On whatever Space the user is, including over full-screen apps, and not in Mission Control.
        self.window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        // The Eye has its own blink.
        self.window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        if let Some(id) = self.hwnd() {
            OWN_WINDOW.store(id as u32, Ordering::Relaxed);
        }
        EYE.set(Some(self.window.clone()));
    }

    pub fn hwnd(&self) -> Option<isize> {
        let id = self.window.windowNumber();
        (id > 0).then_some(id)
    }

    pub fn is_iconic(&self) -> bool {
        self.window.isMiniaturized()
    }

    pub fn is_shown(&self) -> bool {
        self.window.isVisible()
    }

    /// Centres the window on the screen under the mouse, shows it and takes focus.
    pub fn show_on_cursor_monitor(&self, logical_w: f32, logical_h: f32) {
        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(self.mtm);
        let screen = screens.iter().find(|s| contains(s.frame(), mouse)).or_else(|| NSScreen::mainScreen(self.mtm));
        if let Some(screen) = screen {
            self.window.setFrame_display(placement(screen.visibleFrame(), logical_w.into(), logical_h.into()), true);
        }
        self.focus();
    }

    /// Makes Sauron the active app and the Eye its key window.
    pub fn focus(&self) {
        let app = NSApplication::sharedApplication(self.mtm);
        if app.isHidden() {
            app.unhideWithoutActivation();
        }
        activate(&app);
        self.window.setAlphaValue(1.0); // see `wake`
        self.window.makeKeyAndOrderFront(None);
    }

    /// Puts the Eye away and gives the focus back, unless the user already moved on.
    pub fn hide(&self, _to_taskbar: bool) {
        self.window.orderOut(None);
        // Also when another app is active already. Otherwise Sauron stays next in line, and macOS
        // would activate it when that app quits.
        NSApplication::sharedApplication(self.mtm).hide(None);
    }

    /// Like `hide`, but never activates anything (startup, settings changes).
    pub fn park(&self, _to_taskbar: bool) {
        self.window.orderOut(None);
    }
}

fn contains(r: NSRect, p: NSPoint) -> bool {
    // AppKit's y axis points up, and the pointer at the very top of a screen has y = its maximum.
    p.x >= r.origin.x && p.x < r.origin.x + r.size.width && p.y > r.origin.y && p.y <= r.origin.y + r.size.height
}

/// Where the Eye goes in the usable part of a screen (AppKit coordinates): centred, and
/// slightly above the middle like other launchers.
fn placement(area: NSRect, w: f64, h: f64) -> NSRect {
    let (w, h) = (w.min(area.size.width), h.min(area.size.height));
    let x = area.origin.x + ((area.size.width - w) / 2.0).round();
    let from_top = ((area.size.height - h) * 0.42).round();
    NSRect::new(NSPoint::new(x, area.origin.y + area.size.height - h - from_top), NSSize::new(w, h))
}

/// The window currently in front (captured before Sauron shows itself).
pub fn foreground_hwnd() -> Option<isize> {
    let front = sauron_mac::window::front()?;
    // While the Eye is open Sauron itself is in front, whichever way that is reported.
    match OWN_WINDOW.load(Ordering::Relaxed) {
        own if own != 0 && sauron_mac::window::is_own(front) => Some(own as isize),
        _ => Some(front),
    }
}

/// There is nothing like the taskbar whose clicks minimise and restore our window.
pub fn foreground_is_taskbar() -> bool {
    false
}

/// Whether the app in front covers a whole screen (a game or video, usually). Any thread.
pub fn fullscreen() -> Fullscreen {
    if sauron_mac::app::frontmost_pid() == Some(std::process::id() as i32) {
        return Fullscreen::Unknown;
    }
    sauron_mac::window::front_fullscreen().map_or(Fullscreen::No, Fullscreen::Yes)
}

/// Whether a window that isn't in front any more is still full screen, on its own Space.
pub fn still_fullscreen(window: isize) -> bool {
    sauron_mac::window::fills_a_display(window)
}

thread_local! {
    /// The Eye's window, on the main thread only.
    static EYE: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

/// Makes the app look at its signals at once although the Eye is hidden, for which eframe
/// otherwise takes its time: up to 100 ms in which what the user types still goes to another app.
/// It only does so for windows that aren't on screen, so this puts the Eye there, but invisible
/// and without taking the focus. The app then shows it, or puts it away again. Main thread only.
pub fn wake() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    EYE.with_borrow(|eye| {
        let Some(window) = eye.as_ref().filter(|w| !w.isVisible()) else { return };
        window.setAlphaValue(0.0);
        let app = NSApplication::sharedApplication(mtm);
        if app.isHidden() {
            app.unhideWithoutActivation();
        }
        window.orderFrontRegardless();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    #[test]
    fn placed_above_the_middle() {
        // A 1512 x 982 screen with a menu bar (37) and a Dock (80).
        assert_eq!(placement(rect(0.0, 80.0, 1512.0, 865.0), 900.0, 700.0), rect(306.0, 176.0, 900.0, 700.0));
        // A second screen to the left and below.
        assert_eq!(placement(rect(-1920.0, -200.0, 1920.0, 1080.0), 900.0, 700.0).origin.x, -1410.0);
    }

    #[test]
    fn never_larger_than_the_screen() {
        assert_eq!(placement(rect(0.0, 0.0, 800.0, 600.0), 900.0, 700.0), rect(0.0, 0.0, 800.0, 600.0));
    }

    #[test]
    fn finds_the_screen_under_the_pointer() {
        let main = rect(0.0, 0.0, 1512.0, 982.0);
        assert!(contains(main, NSPoint::new(0.0, 982.0)), "top left corner");
        assert!(!contains(main, NSPoint::new(1512.0, 500.0)), "belongs to the screen on the right");
        assert!(!contains(main, NSPoint::new(10.0, 0.0)), "belongs to the screen below");
    }
}
