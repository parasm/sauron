//! Displays: position, usable area, scale; and where the mouse is.
//!
//! ## Where the usable area comes from
//!
//! Position and scale come from CoreGraphics, which answers on any thread. The area without menu
//! bar and Dock is only known to `NSScreen`, which must be asked on the main thread. So [`list`]
//!
//! 1. asks `NSScreen` directly on the main thread, or has the main thread asked and waits up to
//!    200 ms for it (in the app the main run loop is always running);
//! 2. otherwise uses the last answer, as long as the display hasn't moved or changed size;
//! 3. otherwise works it out: the menu bar is a window in the public window list, and the Dock's
//!    frame comes from the system library that `NSScreen` uses itself.
//!
//! The third way gives the same numbers as `NSScreen` on current systems (a test compares them)
//! and is what command-line tools and tests normally see.

use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_foundation::CGRect;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayMirrorsDisplay,
    CGDisplayMode, CGError, CGEvent, CGGetActiveDisplayList, CGMainDisplayID,
};

use crate::dynamic::optional_function;
use crate::window::{self, CgWindow};
use crate::{Rect, main_thread};

/// How long to wait for the main thread.
const MAIN_THREAD_TIMEOUT: Duration = Duration::from_millis(200);

/// One display.
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    /// The `CGDirectDisplayID`. The same display keeps it while it stays connected.
    pub id: u32,
    /// Position in [`list`]; the main display is 0.
    pub index: usize,
    /// The whole display.
    pub frame: Rect,
    /// The part without menu bar and Dock, for placing windows.
    pub visible_frame: Rect,
    /// Pixels per point: 2 on Retina displays, else 1.
    pub scale: f64,
    /// The display with the coordinate origin (and the menu bar, if only one shows it).
    pub is_main: bool,
    /// The name in System Settings, such as `Built-in Retina Display`; a plain description if the
    /// main thread couldn't be asked.
    pub name: String,
}

/// What `NSScreen` knows about a display.
#[derive(Clone, Debug, PartialEq)]
struct Screen {
    id: u32,
    frame: Rect,
    visible_frame: Rect,
    name: String,
}

/// The last answer from `NSScreen`.
static SCREENS: Mutex<Vec<Screen>> = Mutex::new(Vec::new());

/// The displays in use, the main one first. Mirrored displays count once. Correct from any thread;
/// see the module documentation for how. Empty when no display is on.
pub fn list() -> Vec<Display> {
    let fresh = main_thread::call_on_main(MAIN_THREAD_TIMEOUT, query_screens).flatten();
    let screens = {
        let mut cached = SCREENS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fresh) = fresh {
            *cached = fresh;
        }
        cached.clone()
    };
    let mut bars_and_dock: Option<(Vec<CgWindow>, Option<Rect>)> = None;
    let main = CGMainDisplayID();
    active_ids()
        .into_iter()
        .enumerate()
        .map(|(index, id)| {
            let frame = Rect::from(CGDisplayBounds(id));
            let known = screens.iter().find(|s| s.id == id && s.frame.is_close_to(&frame, 0.5));
            let visible_frame = known.map(|s| s.visible_frame).unwrap_or_else(|| {
                let (windows, dock) = bars_and_dock.get_or_insert_with(|| (window::on_screen_windows(), dock_frame()));
                usable_area(&frame, windows, *dock)
            });
            let name = known.map(|s| s.name.clone()).unwrap_or_else(|| describe(id, index));
            Display { id, index, frame, visible_frame, scale: scale(id), is_main: id == main, name }
        })
        .collect()
}

/// The display containing the point, or the nearest one. `None` only when no display is on.
pub fn at(x: f64, y: f64) -> Option<Display> {
    let displays = list();
    let index = nearest(&displays, x, y)?;
    displays.into_iter().nth(index)
}

/// The display showing most of `rect`, or the one nearest to its centre.
pub fn containing(rect: &Rect) -> Option<Display> {
    let displays = list();
    let index = best_for(&displays, rect)?;
    displays.into_iter().nth(index)
}

/// The mouse pointer's position, in the shared coordinates.
pub fn mouse_location() -> (f64, f64) {
    // An empty event carries the current position. Creating one posts nothing.
    let point = CGEvent::location(CGEvent::new(None).as_deref());
    (point.x, point.y)
}

/// The frames of the displays in use. Cheaper than [`list`] and never waits.
pub(crate) fn frames() -> Vec<Rect> {
    active_ids().into_iter().map(|id| CGDisplayBounds(id).into()).collect()
}

fn nearest(displays: &[Display], x: f64, y: f64) -> Option<usize> {
    let distance = |d: &Display| d.frame.distance_squared(x, y);
    let contains = displays.iter().position(|d| d.frame.contains(x, y));
    contains.or_else(|| (0..displays.len()).min_by(|&a, &b| distance(&displays[a]).total_cmp(&distance(&displays[b]))))
}

fn best_for(displays: &[Display], rect: &Rect) -> Option<usize> {
    let overlap = |i: usize| displays[i].frame.overlap(rect);
    let best = (0..displays.len()).rev().max_by(|&a, &b| overlap(a).total_cmp(&overlap(b)))?;
    if overlap(best) > 0.0 {
        return Some(best);
    }
    let (x, y) = rect.center();
    nearest(displays, x, y)
}

/// Active displays, the main one first, without those that mirror another.
fn active_ids() -> Vec<CGDirectDisplayID> {
    const MAX: usize = 32;
    let mut ids = [0; MAX];
    let mut count = 0;
    // SAFETY: the array has MAX entries; the call writes at most that many and their number.
    let status = unsafe { CGGetActiveDisplayList(MAX as u32, ids.as_mut_ptr(), &raw mut count) };
    if status != CGError::Success {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let mut ids: Vec<_> = ids[..(count as usize).min(MAX)].to_vec();
    ids.retain(|&id| CGDisplayMirrorsDisplay(id) == 0);
    ids.sort_by_key(|&id| id != main);
    ids
}

fn scale(id: CGDirectDisplayID) -> f64 {
    let mode = CGDisplayCopyDisplayMode(id);
    let points = CGDisplayMode::width(mode.as_deref());
    let pixels = CGDisplayMode::pixel_width(mode.as_deref());
    if points == 0 || pixels == 0 { 1.0 } else { pixels as f64 / points as f64 }
}

fn describe(id: CGDirectDisplayID, index: usize) -> String {
    if CGDisplayIsBuiltin(id) { "Built-in Display".into() } else { format!("Display {}", index + 1) }
}

/// Asks `NSScreen`; `None` when this isn't the main thread.
fn query_screens() -> Option<Vec<Screen>> {
    let mtm = MainThreadMarker::new()?;
    let main_height = CGDisplayBounds(CGMainDisplayID()).size.height;
    let ours = |r: CGRect| Rect::from(r).flipped(main_height);
    Some(
        NSScreen::screens(mtm)
            .iter()
            .map(|s| Screen {
                id: screen_id(&s),
                frame: ours(s.frame()),
                visible_frame: ours(s.visibleFrame()),
                name: s.localizedName().to_string(),
            })
            .collect(),
    )
}

/// The display id of a screen; 0 (never valid) if it has none. `NSScreen.CGDirectDisplayID` only
/// exists since macOS 26, the entry in the device description always has.
fn screen_id(screen: &NSScreen) -> u32 {
    use objc2_foundation::{NSNumber, ns_string};
    screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))
        .and_then(|n| n.downcast::<NSNumber>().ok())
        .map_or(0, |n| n.unsignedIntValue())
}

// ---------------------------------------------------------------------------------------------
// Working out the usable area without NSScreen
// ---------------------------------------------------------------------------------------------

/// `frame` without the menu bar showing on it and without the Dock.
fn usable_area(frame: &Rect, windows: &[CgWindow], dock: Option<Rect>) -> Rect {
    let mut area = *frame;
    let menu_bar = windows.iter().find(|w| {
        w.layer == window::MENU_BAR_LAYER
            && (w.bounds.y - frame.y).abs() < 1.0
            && (w.bounds.x - frame.x).abs() < 1.0
            && (w.bounds.width - frame.width).abs() < 1.0
            && w.bounds.height < 100.0
    });
    if let Some(bar) = menu_bar {
        // NSScreen leaves one more point for the line below the bar.
        let taken = bar.bounds.height + 1.0;
        area.y += taken;
        area.height -= taken;
    }
    let Some(dock) = dock.filter(|d| d.overlap(frame) > 0.0) else { return area };
    // The Dock is a strip along one edge; the edge it touches tells which.
    let bottom = (frame.bottom() - dock.bottom()).abs() < 1.0 && dock.width >= dock.height;
    if bottom {
        area.height = (dock.y - area.y).max(0.0);
    } else if (dock.x - frame.x).abs() < 1.0 {
        let left = dock.right();
        area.width = (area.right() - left).max(0.0);
        area.x = left;
    } else if (frame.right() - dock.right()).abs() < 1.0 {
        area.width = (dock.x - area.x).max(0.0);
    }
    area
}

optional_function! {
    /// `void CoreDockGetRect(CGRect *)`: private, used by AppKit for `NSScreen.visibleFrame`.
    core_dock_get_rect = c"CoreDockGetRect" as unsafe extern "C" fn(*mut CGRect)
}
optional_function! {
    /// `Boolean CoreDockGetAutoHideEnabled(void)`: private, as above.
    core_dock_auto_hides = c"CoreDockGetAutoHideEnabled" as unsafe extern "C" fn() -> u8
}

/// The Dock's frame in our coordinates, `None` when it hides itself or can't be asked. The question
/// goes to the Dock's process, so it is asked on a helper thread and given up after 200 ms.
fn dock_frame() -> Option<Rect> {
    let (get_rect, auto_hides) = (core_dock_get_rect()?, core_dock_auto_hides()?);
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("sauron-dock-frame".into())
        .spawn(move || {
            let mut rect = CGRect::default();
            // SAFETY: the signatures are as declared above; `rect` is a valid place for the result.
            let hidden = unsafe {
                get_rect(&raw mut rect);
                auto_hides() != 0
            };
            let _ = tx.send((!hidden).then(|| Rect::from(rect)));
        })
        .ok()?;
    rx.recv_timeout(Duration::from_millis(200)).ok().flatten().filter(|r| r.width > 0.0 && r.height > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(x: f64, y: f64, width: f64, height: f64) -> CgWindow {
        CgWindow {
            id: 1,
            pid: 1,
            owner: "Window Server".into(),
            title: None,
            layer: window::MENU_BAR_LAYER,
            bounds: Rect::new(x, y, width, height),
            on_screen: true,
            alpha: 1.0,
        }
    }

    fn display(index: usize, frame: Rect) -> Display {
        Display {
            id: index as u32 + 1,
            index,
            frame,
            visible_frame: frame,
            scale: 1.0,
            is_main: index == 0,
            name: String::new(),
        }
    }

    #[test]
    fn menu_bar_and_dock_are_taken_off() {
        let frame = Rect::new(0.0, 0.0, 1512.0, 982.0);
        let bars = [bar(0.0, 0.0, 1512.0, 37.0)];
        // Numbers from a MacBook with a notch and the Dock at the bottom.
        let dock = Rect::new(439.0, 933.0, 634.0, 49.0);
        assert_eq!(usable_area(&frame, &bars, Some(dock)), Rect::new(0.0, 38.0, 1512.0, 895.0));
        assert_eq!(usable_area(&frame, &bars, None), Rect::new(0.0, 38.0, 1512.0, 944.0));
        assert_eq!(usable_area(&frame, &[], None), frame, "full screen, Dock hidden");
        let left = Rect::new(0.0, 200.0, 60.0, 600.0);
        assert_eq!(usable_area(&frame, &bars, Some(left)), Rect::new(60.0, 38.0, 1452.0, 944.0));
        let right = Rect::new(1452.0, 200.0, 60.0, 600.0);
        assert_eq!(usable_area(&frame, &bars, Some(right)), Rect::new(0.0, 38.0, 1452.0, 944.0));
    }

    #[test]
    fn each_display_has_its_own_bar_and_only_one_the_dock() {
        let second = Rect::new(1512.0, -98.0, 1920.0, 1080.0);
        let bars = [bar(0.0, 0.0, 1512.0, 37.0), bar(1512.0, -98.0, 1920.0, 24.0)];
        let dock = Some(Rect::new(439.0, 933.0, 634.0, 49.0));
        assert_eq!(usable_area(&second, &bars, dock), Rect::new(1512.0, -73.0, 1920.0, 1055.0));
        // "Displays have separate Spaces" turned off: no bar on the second display.
        assert_eq!(usable_area(&second, &bars[..1], dock), second);
    }

    #[test]
    fn choosing_a_display() {
        let displays =
            [display(0, Rect::new(0.0, 0.0, 1512.0, 982.0)), display(1, Rect::new(1512.0, -98.0, 1920.0, 1080.0))];
        assert_eq!(nearest(&displays, 10.0, 10.0), Some(0));
        assert_eq!(nearest(&displays, 1512.0, 0.0), Some(1), "the shared edge belongs to the right one");
        assert_eq!(nearest(&displays, 3000.0, 5000.0), Some(1));
        assert_eq!(nearest(&displays, -50.0, 2000.0), Some(0));
        assert_eq!(nearest(&[], 0.0, 0.0), None);
        assert_eq!(best_for(&displays, &Rect::new(1400.0, 100.0, 800.0, 600.0)), Some(1));
        assert_eq!(best_for(&displays, &Rect::new(1400.0, 100.0, 150.0, 600.0)), Some(0));
        assert_eq!(best_for(&displays, &Rect::new(-900.0, 100.0, 200.0, 200.0)), Some(0), "off screen");
        let twins = [displays[0].clone(), display(1, displays[0].frame)];
        assert_eq!(best_for(&twins, &Rect::new(0.0, 0.0, 10.0, 10.0)), Some(0), "the first of equals");
    }

    #[test]
    fn the_real_displays() {
        // A test thread, without a main run loop: this is the worked-out area.
        let displays = list();
        for (i, d) in displays.iter().enumerate() {
            println!("{d:?}");
            assert_eq!(d.index, i);
            assert_eq!(d.is_main, i == 0);
            assert!(d.frame.width > 0.0 && d.frame.height > 0.0);
            assert!((1.0..=4.0).contains(&d.scale), "{}", d.scale);
            assert!(d.visible_frame.x >= d.frame.x && d.visible_frame.right() <= d.frame.right());
            assert!(d.visible_frame.y >= d.frame.y && d.visible_frame.bottom() <= d.frame.bottom());
            assert!(d.visible_frame.height > d.frame.height / 2.0);
            assert!(!d.name.is_empty());
        }
        if let Some(main) = displays.first() {
            assert_eq!((main.frame.x, main.frame.y), (0.0, 0.0));
            assert_eq!(at(1.0, 1.0).map(|d| d.id), Some(main.id));
            assert_eq!(containing(&Rect::new(5.0, 5.0, 50.0, 50.0)).map(|d| d.id), Some(main.id));
        }
    }

    #[test]
    fn the_mouse_is_near_a_display() {
        let (x, y) = mouse_location();
        assert!(x.is_finite() && y.is_finite());
        if !frames().is_empty() {
            assert!(frames().iter().any(|f| f.distance_squared(x, y) <= 4.0), "({x}, {y})");
        }
    }
}
