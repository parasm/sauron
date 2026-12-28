//! Which processes have a window that somebody could look at.
//!
//! The list of all windows is no help by itself: next to minimised windows, those of hidden apps
//! and those on other Spaces, it contains many that were never shown, and nothing in it tells them
//! apart. But a window that was shown is assigned to a Space and stays there while it is minimised
//! or hidden, and one that was never shown isn't on any. Only a private function knows that; if it
//! is missing, all of them count, which errs on the side of keeping apps open.
//!
//! The layer of a window says nothing about its use. A video player that stays on top, the small
//! window of a call, a question the app asks and a game that takes over the display are all above
//! the ordinary windows, and often the only one that their app has.

use std::collections::{HashMap, HashSet};
use std::ffi::c_int;
use std::ptr::NonNull;
use std::sync::OnceLock;

use objc2_core_foundation::{CFArray, CFNumber, CFRetained};
use sauron_mac::window::{self, CgWindow};

use crate::dynamic::loaded_symbol;

/// The layer of menu bar extras, which say nothing about whether an app is in use.
const MENU_BAR_EXTRA_LAYER: i32 = 25;

/// `kCGDesktopIconWindowLevel`. The desktop with its picture and icons is on this layer and below.
const DESKTOP_LAYER: i32 = i32::MIN + 45;

/// Anything smaller in either direction is a helper window that no user has ever seen, or a
/// tooltip. The same as for [`CgWindow::is_ordinary`].
const LEAST_SIZE: f64 = 32.0;

/// The pids of all processes with a window: on the screen, minimised, hidden or on another Space.
pub(super) fn owners() -> HashSet<i32> {
    owners_among(&window::list(true), on_a_space)
}

/// Whether somebody could look at the window when it is on the screen, on whichever layer.
fn can_be_seen(window: &CgWindow) -> bool {
    window.layer > DESKTOP_LAYER
        && window.layer != MENU_BAR_EXTRA_LAYER
        && window.alpha > 0.0
        && window.bounds.width >= LEAST_SIZE
        && window.bounds.height >= LEAST_SIZE
}

/// `on_a_space` says whether any of the windows is on a Space.
fn owners_among(windows: &[CgWindow], on_a_space: impl Fn(&[u32]) -> bool) -> HashSet<i32> {
    let real = || windows.iter().filter(|w| can_be_seen(w));
    let mut owners: HashSet<i32> = real().filter(|w| w.on_screen).map(|w| w.pid).collect();
    let mut unseen: HashMap<i32, Vec<u32>> = HashMap::new();
    for window in real().filter(|w| !owners.contains(&w.pid)) {
        unseen.entry(window.pid).or_default().push(window.id);
    }
    owners.extend(unseen.into_iter().filter(|(_, ids)| on_a_space(ids)).map(|(pid, _)| pid));
    owners
}

/// `CGSConnectionID CGSMainConnectionID(void)`
type MainConnection = unsafe extern "C" fn() -> c_int;
/// `CFArrayRef CGSCopySpacesForWindows(CGSConnectionID, CGSSpaceMask, CFArrayRef windowNumbers)`
type CopySpaces = unsafe extern "C" fn(c_int, c_int, *const CFArray) -> *mut CFArray;

fn functions() -> Option<(MainConnection, CopySpaces)> {
    static FUNCTIONS: OnceLock<Option<(MainConnection, CopySpaces)>> = OnceLock::new();
    *FUNCTIONS.get_or_init(|| {
        // Both are in SkyLight, which CoreGraphics brings along.
        let connection = loaded_symbol(c"CGSMainConnectionID")?;
        let spaces = loaded_symbol(c"CGSCopySpacesForWindows")?;
        // SAFETY: these are the functions' signatures.
        unsafe {
            Some((
                std::mem::transmute::<NonNull<std::ffi::c_void>, MainConnection>(connection),
                std::mem::transmute::<NonNull<std::ffi::c_void>, CopySpaces>(spaces),
            ))
        }
    })
}

/// Whether any of the windows is on a Space; true if that can't be found out.
fn on_a_space(windows: &[u32]) -> bool {
    /// The current Space and the others, those of full-screen apps included.
    const ALL_SPACES: c_int = 7;

    if windows.is_empty() {
        return false;
    }
    let Some((connection, copy_spaces)) = functions() else { return true };
    let numbers: Vec<CFRetained<CFNumber>> = windows.iter().map(|&id| CFNumber::new_i64(i64::from(id))).collect();
    let numbers = CFArray::from_retained_objects(&numbers);
    // SAFETY: the array of numbers lives through the call. The result follows the Copy rule: null,
    // or a reference that is ours to release.
    let spaces = unsafe {
        let array: *const CFArray = (&raw const *numbers).cast();
        NonNull::new(copy_spaces(connection(), ALL_SPACES, array)).map(|s| CFRetained::from_raw(s))
    };
    spaces.is_none_or(|s| s.count() > 0)
}

#[cfg(test)]
mod tests {
    use sauron_mac::Rect;

    use super::*;

    fn window(id: u32, pid: i32) -> CgWindow {
        let bounds = Rect { x: 10.0, y: 10.0, width: 800.0, height: 600.0 };
        CgWindow { id, pid, owner: String::new(), title: None, layer: 0, bounds, on_screen: true, alpha: 1.0 }
    }

    #[test]
    fn windows_that_were_never_shown_dont_count() {
        let hidden = |id, pid| CgWindow { on_screen: false, ..window(id, pid) };
        let windows = [
            window(1, 10),
            hidden(2, 10),
            hidden(3, 20),
            hidden(4, 20),
            hidden(5, 30),
            CgWindow { layer: 25, ..window(6, 40) },
            CgWindow { alpha: 0.0, ..window(7, 50) },
        ];
        let minimised = |ids: &[u32]| ids.contains(&4);
        assert_eq!(owners_among(&windows, minimised), HashSet::from([10, 20]));
        assert_eq!(owners_among(&windows, |_| true), HashSet::from([10, 20, 30]), "when in doubt");
        assert!(owners_among(&[], |_| true).is_empty());
    }

    /// `CGShieldingWindowLevel()`
    const SHIELDING: i32 = i32::MAX - 19;

    #[test]
    fn windows_count_on_whichever_layer_they_are() {
        let on = |layer| CgWindow { layer, ..window(1, 10) };
        for (layer, what) in [
            (-1, "stays below the others"),
            (3, "stays on top"),
            (8, "a question"),
            (101, "stays on top of everything"),
            (1000, "the same"),
            (SHIELDING, "a game that takes over the display"),
        ] {
            assert_eq!(owners_among(&[on(layer)], |_| false), HashSet::from([10]), "layer {layer}: {what}");
            // The same window while it can't be seen: a full-screen app has a Space of its own.
            let elsewhere = [CgWindow { on_screen: false, ..on(layer) }];
            assert_eq!(owners_among(&elsewhere, |ids| ids == [1]), HashSet::from([10]), "layer {layer}: {what}");
            assert!(owners_among(&elsewhere, |_| false).is_empty(), "layer {layer}: never shown");
        }
        for (layer, what) in [(25, "a menu bar extra"), (DESKTOP_LAYER, "the desktop"), (i32::MIN + 25, "its image")] {
            assert!(owners_among(&[on(layer)], |_| true).is_empty(), "layer {layer}: {what}");
        }
    }

    #[test]
    fn invisible_and_tiny_windows_dont_count() {
        let sized = |width, height| Rect { x: 10.0, y: 10.0, width, height };
        for layer in [0, 3] {
            let window = CgWindow { layer, ..window(1, 10) };
            let tooltip = CgWindow { bounds: sized(237.0, 19.0), ..window.clone() };
            let line = CgWindow { bounds: sized(1.0, 600.0), ..window.clone() };
            let small = CgWindow { bounds: sized(LEAST_SIZE, LEAST_SIZE), ..window.clone() };
            assert!(can_be_seen(&small));
            for never in [tooltip, line, CgWindow { alpha: 0.0, ..window }] {
                assert!(!can_be_seen(&never), "{never:?}");
            }
        }
    }

    /// The two crates agree on what a window is.
    #[test]
    fn ordinary_windows_can_be_seen() {
        for w in window::list(true).iter().filter(|w| w.layer == 0) {
            assert_eq!(can_be_seen(w), w.is_ordinary(), "{}x{}", w.bounds.width, w.bounds.height);
        }
    }

    /// Read-only: a window number that doesn't exist is on no Space, and one on the screen is.
    #[test]
    fn smoke_spaces() {
        assert!(functions().is_some(), "macOS still has both functions");
        assert!(!on_a_space(&[u32::MAX - 1]));
        assert!(!on_a_space(&[]));
        if let Some(visible) = window::list(false).iter().find(|w| w.is_ordinary()) {
            assert!(on_a_space(&[visible.id]));
        }
        let me = std::process::id() as i32;
        assert!(!owners().contains(&me), "this test has no window");
    }
}
