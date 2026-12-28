//! Rectangles in global display points.

use objc2_core_foundation::{CGPoint, CGRect, CGSize};

/// A rectangle in the port's shared coordinates: global display points, origin at the top left
/// of the main display, y growing down. Coordinates are negative on displays to the left of or
/// above the main one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl Rect {
    /// A rectangle from its top-left corner and size.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x, y, width, height }
    }

    /// The x coordinate just past the right edge.
    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    /// The y coordinate just past the bottom edge.
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    /// The centre point.
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    /// Whether the point is inside (the right and bottom edges are outside).
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Area shared with `other`, 0 when they don't overlap.
    pub fn overlap(&self, other: &Rect) -> f64 {
        let w = self.right().min(other.right()) - self.x.max(other.x);
        let h = self.bottom().min(other.bottom()) - self.y.max(other.y);
        if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
    }

    /// Whether all four edges are within `tolerance` points of `other`'s.
    pub fn is_close_to(&self, other: &Rect, tolerance: f64) -> bool {
        (self.x - other.x).abs() <= tolerance
            && (self.y - other.y).abs() <= tolerance
            && (self.right() - other.right()).abs() <= tolerance
            && (self.bottom() - other.bottom()).abs() <= tolerance
    }

    /// Squared distance from the point to the nearest point of the rectangle (0 inside).
    pub(crate) fn distance_squared(&self, x: f64, y: f64) -> f64 {
        let dx = (self.x - x).max(x - self.right()).max(0.0);
        let dy = (self.y - y).max(y - self.bottom()).max(0.0);
        dx * dx + dy * dy
    }

    /// Converts between AppKit's coordinates (origin at the *bottom* left of the main display,
    /// y growing up) and ours. `main_height` is the height of the main display. The conversion
    /// is its own inverse.
    pub(crate) fn flipped(self, main_height: f64) -> Rect {
        Rect { y: main_height - (self.y + self.height), ..self }
    }
}

impl From<CGRect> for Rect {
    fn from(r: CGRect) -> Self {
        Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
    }
}

impl From<Rect> for CGRect {
    fn from(r: Rect) -> Self {
        CGRect { origin: CGPoint { x: r.x, y: r.y }, size: CGSize { width: r.width, height: r.height } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_and_containment() {
        let r = Rect::new(-100.0, 20.0, 300.0, 200.0);
        assert_eq!((r.right(), r.bottom()), (200.0, 220.0));
        assert_eq!(r.center(), (50.0, 120.0));
        assert!(r.contains(-100.0, 20.0));
        assert!(!r.contains(200.0, 20.0), "half-open");
        assert!(!r.contains(0.0, 220.0), "half-open");
    }

    #[test]
    fn overlap_is_an_area() {
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        assert_eq!(a.overlap(&Rect::new(50.0, 90.0, 100.0, 100.0)), 500.0);
        assert_eq!(a.overlap(&Rect::new(100.0, 0.0, 10.0, 10.0)), 0.0, "touching edges don't overlap");
        assert_eq!(a.overlap(&Rect::new(300.0, 300.0, 10.0, 10.0)), 0.0);
    }

    #[test]
    fn flipping_is_its_own_inverse() {
        // A 1512 × 982 main display with a 49 pt Dock and a 38 pt menu bar.
        let appkit = Rect::new(0.0, 49.0, 1512.0, 895.0);
        let ours = appkit.flipped(982.0);
        assert_eq!(ours, Rect::new(0.0, 38.0, 1512.0, 895.0));
        assert_eq!(ours.flipped(982.0), appkit);
        // A display standing on top of the main one has negative y in our coordinates.
        assert_eq!(Rect::new(0.0, 982.0, 1920.0, 1080.0).flipped(982.0), Rect::new(0.0, -1080.0, 1920.0, 1080.0));
    }

    #[test]
    fn distance_and_closeness() {
        let r = Rect::new(10.0, 10.0, 10.0, 10.0);
        assert_eq!(r.distance_squared(15.0, 15.0), 0.0);
        assert_eq!(r.distance_squared(7.0, 24.0), 9.0 + 16.0);
        assert!(r.is_close_to(&Rect::new(11.0, 9.5, 9.0, 10.0), 1.0));
        assert!(!r.is_close_to(&Rect::new(12.0, 10.0, 10.0, 10.0), 1.0));
    }
}
