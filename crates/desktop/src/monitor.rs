//! Displays, as the layout engine sees them. `win/monitor.rs` and `mac/monitor.rs` list them.

use crate::geometry::Rect;

/// One display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// `HMONITOR` (Windows) or `CGDirectDisplayID` (macOS) as an integer. Stable while the
    /// display configuration is unchanged.
    pub handle: isize,
    /// Position in [`monitors`](crate::monitors) order: left-to-right, then top-to-bottom. This
    /// is the `monitor_index` used by [`crate::WindowInfo`] and by Next/Previous Display.
    pub index: usize,
    /// The whole display: physical pixels in virtual-screen space on Windows, points on macOS.
    pub rect: Rect,
    /// The display without the taskbar and other app bars, or without menu bar and Dock.
    pub work_area: Rect,
    /// Effective DPI (96 = 100%). On macOS 96 × the backing scale, so 192 on Retina displays;
    /// coordinates there are points and must *not* be scaled by it.
    pub dpi: u32,
    pub is_primary: bool,
}

impl Monitor {
    /// Scale factor (DPI / 96): physical pixels per logical pixel.
    pub fn scale(&self) -> f64 {
        self.dpi as f64 / 96.0
    }
}

/// Sorts displays left-to-right, then top-to-bottom, and numbers them.
pub(crate) fn in_order(mut list: Vec<Monitor>) -> Vec<Monitor> {
    list.sort_by_key(|m| (m.rect.left, m.rect.top));
    for (i, m) in list.iter_mut().enumerate() {
        m.index = i;
    }
    list
}

/// The display showing most of `rect`, else the nearest one. `None` only without displays.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn showing(list: &[Monitor], rect: Rect) -> Option<&Monitor> {
    let rects: Vec<Rect> = list.iter().map(|m| m.rect).collect();
    list.get(crate::display_for_rect(&rects, rect)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitors;

    #[test]
    fn enumerates_at_least_one_display_with_sane_geometry() {
        let list = monitors();
        assert!(!list.is_empty());
        assert_eq!(list.iter().filter(|m| m.is_primary).count(), 1, "exactly one primary");
        for (i, m) in list.iter().enumerate() {
            assert_eq!(m.index, i);
            assert!(!m.rect.is_empty() && !m.work_area.is_empty());
            assert_eq!(m.work_area.intersection(&m.rect), Some(m.work_area), "work area inside monitor");
            assert!(m.dpi >= 96 && m.dpi <= 480, "dpi {}", m.dpi);
        }
        for pair in list.windows(2) {
            assert!((pair[0].rect.left, pair[0].rect.top) <= (pair[1].rect.left, pair[1].rect.top));
        }
        println!("{} display(s)", list.len());
    }

    fn display(rect: Rect, is_primary: bool) -> Monitor {
        Monitor { handle: 0, index: 9, rect, work_area: rect, dpi: 96, is_primary }
    }

    #[test]
    fn numbered_from_left_to_right() {
        let main = Rect::new(0, 0, 1512, 982);
        let left = Rect::new(-1920, -100, 0, 980);
        let above = Rect::new(0, -1080, 1920, 0);
        let list = in_order(vec![display(main, true), display(left, false), display(above, false)]);
        assert_eq!(list.iter().map(|m| (m.index, m.rect)).collect::<Vec<_>>(), [(0, left), (1, above), (2, main)]);
        assert!(list[2].is_primary);

        assert_eq!(showing(&list, Rect::new(-300, 0, 100, 300)).map(|m| m.index), Some(0));
        assert_eq!(showing(&list, Rect::new(10, 100, 300, 300)).map(|m| m.index), Some(2));
        assert_eq!(showing(&list, Rect::new(3000, 900, 3300, 1200)).map(|m| m.index), Some(2), "off screen: nearest");
        assert_eq!(showing(&[], main), None);
    }
}
