//! macOS: the window server's window list, Accessibility and the Spaces shortcuts, all through
//! `sauron-mac`. Only what macOS has no public functions for is called here directly: where the
//! Spaces are (`spaces`) and which keys switch between them (`vdesk`).

mod control;
mod dynamic;
mod icon;
mod layout;
mod monitor;
mod spaces;
mod switcher;
mod vdesk;

pub use control::{activate, close, foreground_window, minimize, toggle_maximize};
pub use icon::{exe_icon_rgba, window_icon_rgba};
pub(crate) use layout::LayoutWindow;
pub use layout::window_bounds;
pub use monitor::monitors;
pub use switcher::list_windows;
pub use vdesk::{INJECTED_INPUT_MARKER, close_desktop, desktops, new_desktop, switch_desktop};

/// macOS measures in fractions of points, the layout engine in whole ones. Edges are rounded, not
/// sizes, so that windows that touch still do.
fn rect_from(r: sauron_mac::Rect) -> crate::Rect {
    // `as` saturates, and turns NaN into 0.
    let edge = |v: f64| v.round() as i32;
    crate::Rect::new(edge(r.x), edge(r.y), edge(r.right()), edge(r.bottom()))
}

fn rect_to_mac(r: crate::Rect) -> sauron_mac::Rect {
    sauron_mac::Rect::new(r.left.into(), r.top.into(), r.width().into(), r.height().into())
}

/// How far an edge may be off for a window to count as being in a certain place. AppKit takes a
/// point off windows at the bottom edge.
const SLACK: i32 = 2;

/// Whether a window fills the usable part of its display, or more (full screen). macOS knows no
/// "maximized" state.
fn fills(window: crate::Rect, work_area: crate::Rect) -> bool {
    window.left <= work_area.left + SLACK
        && window.top <= work_area.top + SLACK
        && window.right >= work_area.right - SLACK
        && window.bottom >= work_area.bottom - SLACK
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    #[test]
    fn rounding_keeps_neighbours_together() {
        let left = sauron_mac::Rect::new(0.0, 38.0, 500.5, 894.4);
        let right = sauron_mac::Rect::new(500.5, 38.0, 499.5, 894.4);
        assert_eq!(rect_from(left), Rect::new(0, 38, 501, 932));
        assert_eq!(rect_from(right), Rect::new(501, 38, 1000, 932));
        let r = Rect::new(-1920, -98, 0, 982);
        assert_eq!(rect_from(rect_to_mac(r)), r);
    }

    #[test]
    fn filling_the_work_area() {
        let work = Rect::new(0, 38, 1512, 933);
        assert!(fills(work, work));
        assert!(fills(Rect::new(0, 38, 1512, 932), work), "the point AppKit takes off");
        assert!(fills(Rect::new(0, 0, 1512, 982), work), "full screen");
        assert!(!fills(Rect::new(8, 46, 1504, 925), work), "tiled by macOS, with margins");
        assert!(!fills(Rect::new(0, 38, 756, 933), work));
    }
}
