//! Displays, in points.

use sauron_mac::display::{self, Display};

use super::rect_from;
use crate::monitor::{Monitor, in_order};

/// All displays, left-to-right then top-to-bottom, in points with the origin at the top left of
/// the main display. `work_area` leaves out the menu bar and the Dock.
pub fn monitors() -> Vec<Monitor> {
    in_order(display::list().iter().map(describe).collect())
}

fn describe(d: &Display) -> Monitor {
    Monitor {
        handle: d.id as isize,
        index: d.index,
        rect: rect_from(d.frame),
        work_area: rect_from(d.visible_frame),
        dpi: (d.scale * 96.0).round() as u32,
        is_primary: d.is_main,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    #[test]
    fn a_retina_display_is_measured_in_points() {
        let m = describe(&Display {
            id: 7,
            index: 0,
            frame: sauron_mac::Rect::new(0.0, 0.0, 1512.0, 982.0),
            visible_frame: sauron_mac::Rect::new(0.0, 38.0, 1512.0, 895.0),
            scale: 2.0,
            is_main: true,
            name: "Built-in".into(),
        });
        assert_eq!((m.rect, m.work_area), (Rect::new(0, 0, 1512, 982), Rect::new(0, 38, 1512, 933)));
        assert_eq!((m.handle, m.dpi, m.scale(), m.is_primary), (7, 192, 2.0, true));
    }
}
