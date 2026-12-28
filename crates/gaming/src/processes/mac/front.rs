//! Which app the user is working in.
//!
//! While Sauron is in front, because they are looking at the plan, that is the app they came from.
//! The windows on the screen don't tell which one that is: a window that stays on top is always the
//! next one, whichever app was used last, and a game that takes over the display may have hidden
//! its own. LaunchServices knows in which order the apps were last in front. Only a private function
//! tells; if it is missing, the next ordinary window has to do.

use std::ffi::{c_int, c_void};
use std::ptr::NonNull;

use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFArray, CFNumber, CFRetained, CFString, CFType};
use sauron_mac::app;
use sauron_mac::window::{self, CgWindow};

use crate::dynamic::loaded_symbol;

/// The app in front, or the one that was in front before Sauron.
pub(super) fn pid() -> Option<i32> {
    let me = std::process::id() as i32;
    match app::frontmost_pid() {
        Some(pid) if pid == me => before(me, &by_last_use(), || window::list(false)),
        other => other,
    }
}

/// The app that was in front before `me`. `by_last_use` starts with the latest; the windows are
/// those on the screen, from front to back.
fn before(me: i32, by_last_use: &[i32], windows: impl FnOnce() -> Vec<CgWindow>) -> Option<i32> {
    by_last_use
        .iter()
        .copied()
        .find(|&pid| pid != me)
        .or_else(|| windows().into_iter().find(|w| w.pid != me && w.is_ordinary()).map(|w| w.pid))
}

/// `CFArrayRef _LSCopyApplicationArrayInFrontToBackOrder(LSSessionID)`, an array of `LSASNRef`
type CopyApps = unsafe extern "C" fn(c_int) -> *mut CFArray;
/// `CFTypeRef _LSCopyApplicationInformationItem(LSSessionID, LSASNRef, CFStringRef key)`
type CopyItem = unsafe extern "C" fn(c_int, *const CFType, *const CFString) -> *mut CFType;

/// The pids of the running apps with a Dock icon, the one that was in front last first. Empty if
/// macOS doesn't tell. Takes less than a millisecond.
fn by_last_use() -> Vec<i32> {
    /// `kLSDefaultSessionID`
    const SESSION: c_int = -2;

    // AppKit brings LaunchServices along.
    let (Some(copy_apps), Some(copy_item), Some(pid_key)) = (
        loaded_symbol(c"_LSCopyApplicationArrayInFrontToBackOrder"),
        loaded_symbol(c"_LSCopyApplicationInformationItem"),
        loaded_symbol(c"_kLSPIDKey"),
    ) else {
        return Vec::new();
    };
    // SAFETY: these are the functions' signatures, and the key is a constant string.
    let (copy_apps, copy_item, pid_key) = unsafe {
        (
            std::mem::transmute::<NonNull<c_void>, CopyApps>(copy_apps),
            std::mem::transmute::<NonNull<c_void>, CopyItem>(copy_item),
            pid_key.cast::<*const CFString>().read(),
        )
    };
    if pid_key.is_null() {
        return Vec::new();
    }
    autoreleasepool(|_| {
        // SAFETY: the result follows the Copy rule: null, or a reference that is ours to release.
        let Some(apps) = NonNull::new(unsafe { copy_apps(SESSION) }).map(|a| unsafe { CFRetained::from_raw(a) }) else {
            return Vec::new();
        };
        // SAFETY: the elements are CF objects.
        let apps = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(apps) };
        let pid = |app: CFRetained<CFType>| {
            // SAFETY: `app` is one of the function's own objects and lives through the call. The
            // result follows the Copy rule.
            let pid =
                unsafe { NonNull::new(copy_item(SESSION, &raw const *app, pid_key)).map(|p| CFRetained::from_raw(p)) };
            pid?.downcast::<CFNumber>().ok()?.as_i64().and_then(|pid| i32::try_from(pid).ok())
        };
        apps.iter().filter_map(pid).filter(|&pid| pid > 0).collect()
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sauron_mac::Rect;

    use super::*;

    const ME: i32 = 1000;

    fn window(pid: i32, layer: i32) -> CgWindow {
        let bounds = Rect { x: 0.0, y: 0.0, width: 1512.0, height: 982.0 };
        CgWindow { id: pid as u32, pid, owner: String::new(), title: None, layer, bounds, on_screen: true, alpha: 1.0 }
    }

    #[test]
    fn the_app_the_user_came_from() {
        // A dictation app keeps a bubble above everything, and a game covers the display.
        let (bubble, game, browser) = (10, 20, 30);
        let screen = || vec![window(game, i32::MAX - 19), window(bubble, 1000), window(ME, 3), window(browser, 0)];
        assert_eq!(before(ME, &[ME, game, browser, bubble], screen), Some(game));
        assert_eq!(before(ME, &[game, browser, bubble], screen), Some(game), "Sauron without a Dock icon");
        assert_eq!(before(ME, &[ME, browser, game, bubble], screen), Some(browser));
        assert_eq!(before(ME, &[ME, bubble, browser], screen), Some(bubble), "it was really used");
        assert_eq!(before(ME, &[40, browser], screen), Some(40), "its window is hidden, or it has none");
    }

    #[test]
    fn without_the_order_the_next_ordinary_window_decides() {
        for unknown in [&[][..], &[ME]] {
            let screen = || vec![window(10, 1000), window(ME, 0), window(30, 0), window(40, 0)];
            assert_eq!(before(ME, unknown, screen), Some(30), "not what always stays on top");
            assert_eq!(before(ME, unknown, || vec![window(ME, 0)]), None);
        }
    }

    /// Read-only: the app in front is the one that was in front last.
    #[test]
    fn smoke_the_order_of_use() {
        let mut order = Vec::new();
        for _ in 0..30 {
            let front = app::frontmost_pid();
            order = by_last_use();
            assert!(!order.is_empty(), "macOS still has the functions, and Finder is always running");
            // Apps without a Dock icon aren't in the list.
            let regular = front.and_then(app::by_pid).is_some_and(|a| a.is_regular);
            if !regular || order.first().copied() == front {
                return;
            }
            // The user is switching apps right now.
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("{:?} is in front, but not the first of {order:?}", app::frontmost_pid());
    }
}
