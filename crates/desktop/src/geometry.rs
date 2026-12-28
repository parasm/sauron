//! Pure window-layout geometry: rectangles, layouts, gaps, frame insets, cycling and
//! display moves. Nothing here calls the operating system, so all of it is unit-tested.
//!
//! On Windows all coordinates are **physical screen pixels** (virtual-screen space), on macOS
//! **points**, with y growing downwards on both. They may be negative on monitors left of / above
//! the primary one. The functions don't care about the unit, except where they take a DPI or a
//! scale: that says how many units make a logical pixel, so on macOS it is always 96 or 1. A
//! [`Rect`] is half-open like a Win32 `RECT`: `right` and `bottom` are exclusive.

use std::fmt;
use std::time::{Duration, Instant};

/// A rectangle in physical screen pixels (Windows) or points (macOS); `right`/`bottom` are
/// exclusive, like Win32 `RECT`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    /// Builds a rectangle from its edges.
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    /// Builds a rectangle from its top-left corner and size.
    pub const fn from_xywh(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { left: x, top: y, right: x + width, bottom: y + height }
    }

    pub const fn width(&self) -> i32 {
        self.right - self.left
    }

    pub const fn height(&self) -> i32 {
        self.bottom - self.top
    }

    /// True when the rectangle has no area.
    pub const fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// Centre point (rounded towards the top-left).
    pub const fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }

    /// True if the point lies inside the (half-open) rectangle.
    pub const fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// The overlapping part of two rectangles, if any.
    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let r = Rect::new(
            self.left.max(other.left),
            self.top.max(other.top),
            self.right.min(other.right),
            self.bottom.min(other.bottom),
        );
        (!r.is_empty()).then_some(r)
    }

    /// The rectangle moved by `(dx, dy)`.
    pub const fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.left + dx, self.top + dy, self.right + dx, self.bottom + dy)
    }

    /// True if every edge differs by at most `tolerance` pixels.
    pub fn approx_eq(&self, other: &Rect, tolerance: i32) -> bool {
        (self.left - other.left).abs() <= tolerance
            && (self.top - other.top).abs() <= tolerance
            && (self.right - other.right).abs() <= tolerance
            && (self.bottom - other.bottom).abs() <= tolerance
    }
}

/// Thickness of a window's *invisible* frame on each side: how far the outer window rect
/// (`GetWindowRect`) extends beyond the visible frame (`DWMWA_EXTENDED_FRAME_BOUNDS`).
/// On Windows 10/11 this is typically `{7, 0, 7, 7}` at 100% scaling. On macOS there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Insets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Largest invisible border we believe; anything bigger means the DWM bounds are bogus.
const MAX_INSET: i32 = 128;

/// Computes the invisible-frame insets from the outer window rect and the visible frame
/// bounds. Returns zero insets if the numbers are implausible (negative or huge), which
/// happens for some windows DWM does not frame.
pub fn frame_insets(outer: Rect, visible: Rect) -> Insets {
    let i = Insets {
        left: visible.left - outer.left,
        top: visible.top - outer.top,
        right: outer.right - visible.right,
        bottom: outer.bottom - visible.bottom,
    };
    let plausible = |v: i32| (0..=MAX_INSET).contains(&v);
    if visible.is_empty() || ![i.left, i.top, i.right, i.bottom].into_iter().all(plausible) {
        return Insets::default();
    }
    i
}

/// The outer window rect (what `SetWindowPos` takes) whose visible frame is `visible`.
pub const fn outer_from_visible(visible: Rect, insets: Insets) -> Rect {
    Rect::new(
        visible.left - insets.left,
        visible.top - insets.top,
        visible.right + insets.right,
        visible.bottom + insets.bottom,
    )
}

/// Converts a gap in logical pixels to physical pixels for the given DPI (96 = 100%).
/// Negative gaps are treated as zero; a DPI of 0 is treated as 96. (macOS measures in points,
/// which are logical pixels: there the right DPI is 96 on every display.)
pub fn scale_gap(gap_logical: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi } as i64;
    ((gap_logical.max(0) as i64 * dpi + 48) / 96) as i32
}

macro_rules! layouts {
    ($( $(#[$doc:meta])* $variant:ident => $id:literal, $title:literal; )*) => {
        /// A window-management command, in the spirit of Raycast/Rectangle.
        ///
        /// Fractions refer to the *work area* (monitor minus taskbar, or minus menu bar and
        /// Dock) of the window's monitor. Thirds and fourths split vertically (rows) on portrait monitors.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Layout {
            $( $(#[$doc])* $variant, )*
        }

        impl Layout {
            /// Every layout, in menu order.
            pub const ALL: [Layout; 30] = [ $( Layout::$variant, )* ];

            /// Stable kebab-case identifier for settings, hotkeys and deeplinks, e.g. `"left-half"`.
            pub const fn id(self) -> &'static str {
                match self { $( Layout::$variant => $id, )* }
            }

            /// Human-readable command title, e.g. `"Left Half"`.
            pub const fn title(self) -> &'static str {
                match self { $( Layout::$variant => $title, )* }
            }
        }
    };
}

layouts! {
    /// Left ½ (cycles ½ → ⅔ → ⅓ when repeated).
    LeftHalf => "left-half", "Left Half";
    /// Right ½ (cycles ½ → ⅔ → ⅓ when repeated).
    RightHalf => "right-half", "Right Half";
    TopHalf => "top-half", "Top Half";
    BottomHalf => "bottom-half", "Bottom Half";
    FirstThird => "first-third", "First Third";
    CenterThird => "center-third", "Center Third";
    LastThird => "last-third", "Last Third";
    FirstTwoThirds => "first-two-thirds", "First Two Thirds";
    LastTwoThirds => "last-two-thirds", "Last Two Thirds";
    TopLeftQuarter => "top-left-quarter", "Top Left Quarter";
    TopRightQuarter => "top-right-quarter", "Top Right Quarter";
    BottomLeftQuarter => "bottom-left-quarter", "Bottom Left Quarter";
    BottomRightQuarter => "bottom-right-quarter", "Bottom Right Quarter";
    FirstFourth => "first-fourth", "First Fourth";
    SecondFourth => "second-fourth", "Second Fourth";
    ThirdFourth => "third-fourth", "Third Fourth";
    LastFourth => "last-fourth", "Last Fourth";
    /// Fills the work area (minus gaps). Not the OS "maximized" state; see `toggle_maximize`.
    Maximize => "maximize", "Maximize";
    /// 90% of the work area, centred.
    AlmostMaximize => "almost-maximize", "Almost Maximize";
    /// Full work-area height, current horizontal position and width.
    MaximizeHeight => "maximize-height", "Maximize Height";
    /// Full work-area width, current vertical position and height.
    MaximizeWidth => "maximize-width", "Maximize Width";
    /// Current size, centred.
    Center => "center", "Center";
    /// 60% of the work area, capped at 1025×900 logical px, centred.
    ReasonableSize => "reasonable-size", "Reasonable Size";
    /// Back to where the window was before Sauron first moved it.
    Restore => "restore", "Restore";
    /// Same relative position and size on the next display (left-to-right order, wrapping).
    NextDisplay => "next-display", "Next Display";
    /// Same relative position and size on the previous display.
    PreviousDisplay => "previous-display", "Previous Display";
    /// Flush with the top edge, size kept.
    MoveUp => "move-up", "Move Up";
    /// Flush with the bottom edge, size kept.
    MoveDown => "move-down", "Move Down";
    /// Flush with the left edge, size kept.
    MoveLeft => "move-left", "Move Left";
    /// Flush with the right edge, size kept.
    MoveRight => "move-right", "Move Right";
}

impl Layout {
    /// Looks a layout up by its [`id`](Self::id).
    pub fn from_id(id: &str) -> Option<Layout> {
        Layout::ALL.into_iter().find(|l| l.id() == id)
    }

    /// True for layouts that cycle sizes when repeated (Left/Right Half).
    pub const fn cycles(self) -> bool {
        matches!(self, Layout::LeftHalf | Layout::RightHalf)
    }

    /// True for Next/Previous Display.
    pub const fn is_display_move(self) -> bool {
        matches!(self, Layout::NextDisplay | Layout::PreviousDisplay)
    }
}

impl fmt::Display for Layout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// Extra inputs for [`target_rect`] beyond the work area, gap and current rect.
#[derive(Clone, Copy, Debug)]
pub struct LayoutContext<'a> {
    /// Work areas of all displays in [`monitors`](crate::monitors) order. Needed only for
    /// Next/Previous Display; `work_area` must be one of them.
    pub displays: &'a [Rect],
    /// Scale factor of the window's display (DPI / 96; always 1 on macOS, where coordinates are
    /// points). Used for the Reasonable Size cap.
    pub scale: f64,
    /// Half-cycle step for Left/Right Half: 0 = ½, 1 = ⅔, 2 = ⅓.
    pub cycle_step: u8,
    /// Visible rect to return to for [`Layout::Restore`].
    pub restore: Option<Rect>,
}

impl Default for LayoutContext<'_> {
    fn default() -> Self {
        Self { displays: &[], scale: 1.0, cycle_step: 0, restore: None }
    }
}

/// A fraction `num/den` of an axis.
type Frac = (i32, i32);
/// A span along one axis, from one fraction to another.
type Span = (Frac, Frac);

const WHOLE: Span = ((0, 1), (1, 1));

/// Position of fraction `f` along an axis starting at `start` with length `len`, rounded.
fn split(start: i32, len: i32, (num, den): Frac) -> i32 {
    let (len, num, den) = (len as i64, num as i64, den as i64);
    start + ((2 * len * num + den) / (2 * den)) as i32
}

/// Pixel span for fractions `a..b`: a full `gap` at screen edges, half a gap on each
/// side of internal edges, so neighbouring cells are exactly `gap` apart.
fn span_px(start: i32, len: i32, gap: i32, (a, b): Span) -> (i32, i32) {
    let mut lo = split(start, len, a);
    let mut hi = split(start, len, b);
    lo += if a.0 == 0 { gap } else { gap - gap / 2 };
    hi -= if b.0 == b.1 { gap } else { gap / 2 };
    (lo, hi.max(lo + 1))
}

fn cell(work: Rect, gap: i32, x: Span, y: Span) -> Rect {
    let (left, right) = span_px(work.left, work.width(), gap, x);
    let (top, bottom) = span_px(work.top, work.height(), gap, y);
    Rect::new(left, top, right, bottom)
}

/// Keeps gaps from swallowing the screen.
fn clamp_gap(gap: i32, work: Rect) -> i32 {
    gap.clamp(0, (work.width().min(work.height()) / 8).max(0))
}

/// Shrinks `r` to fit `area` if needed, then shifts it inside.
fn fit_within(r: Rect, area: Rect) -> Rect {
    let w = r.width().clamp(1, area.width().max(1));
    let h = r.height().clamp(1, area.height().max(1));
    let left = r.left.clamp(area.left, (area.right - w).max(area.left));
    let top = r.top.clamp(area.top, (area.bottom - h).max(area.top));
    Rect::from_xywh(left, top, w, h)
}

fn centered(area: Rect, w: i32, h: i32) -> Rect {
    Rect::from_xywh(area.left + (area.width() - w) / 2, area.top + (area.height() - h) / 2, w, h)
}

fn scaled(len: i32, factor: f64) -> i32 {
    (len as f64 * factor).round() as i32
}

/// Fractional cell for grid layouts, honouring the half-cycle step and portrait monitors.
fn grid_cell(layout: Layout, step: u8, portrait: bool) -> Option<(Span, Span)> {
    use Layout::*;
    const H: [Span; 2] = [((0, 1), (1, 2)), ((1, 2), (1, 1))];
    let left_cycle = [((0, 1), (1, 2)), ((0, 1), (2, 3)), ((0, 1), (1, 3))];
    let right_cycle = [((1, 2), (1, 1)), ((1, 3), (1, 1)), ((2, 3), (1, 1))];
    let step = (step % 3) as usize;
    // Thirds and fourths run along the long axis.
    let along = |s: Span| if portrait { (WHOLE, s) } else { (s, WHOLE) };
    Some(match layout {
        LeftHalf => (left_cycle[step], WHOLE),
        RightHalf => (right_cycle[step], WHOLE),
        TopHalf => (WHOLE, H[0]),
        BottomHalf => (WHOLE, H[1]),
        FirstThird => along(((0, 1), (1, 3))),
        CenterThird => along(((1, 3), (2, 3))),
        LastThird => along(((2, 3), (1, 1))),
        FirstTwoThirds => along(((0, 1), (2, 3))),
        LastTwoThirds => along(((1, 3), (1, 1))),
        TopLeftQuarter => (H[0], H[0]),
        TopRightQuarter => (H[1], H[0]),
        BottomLeftQuarter => (H[0], H[1]),
        BottomRightQuarter => (H[1], H[1]),
        FirstFourth => along(((0, 1), (1, 4))),
        SecondFourth => along(((1, 4), (2, 4))),
        ThirdFourth => along(((2, 4), (3, 4))),
        LastFourth => along(((3, 4), (1, 1))),
        Maximize => (WHOLE, WHOLE),
        _ => return None,
    })
}

/// Reasonable Size cap in logical pixels (Raycast's numbers).
const REASONABLE_MAX: (f64, f64) = (1025.0, 900.0);

/// Computes the *visible* rect a window should get for `layout`.
///
/// * `work_area` — work area of the window's display.
/// * `gap_px` — gap in the unit of the rects (see [`scale_gap`]), applied at screen edges and
///   between neighbouring cells. Clamped to ⅛ of the work area's short side.
/// * `current` — the window's current visible rect (used by size-keeping layouts).
///
/// Returns `None` when the layout cannot apply: empty work area, Restore without
/// [`LayoutContext::restore`], or a display move with fewer than two displays (or a
/// `work_area` not found in [`LayoutContext::displays`]).
pub fn target_rect(work_area: Rect, layout: Layout, gap_px: i32, current: Rect, ctx: &LayoutContext<'_>) -> Option<Rect> {
    use Layout::*;
    let work = work_area;
    if work.is_empty() {
        return None;
    }
    let gap = clamp_gap(gap_px, work);
    let inner = Rect::new(work.left + gap, work.top + gap, work.right - gap, work.bottom - gap);
    let portrait = work.height() > work.width();
    if let Some((x, y)) = grid_cell(layout, ctx.cycle_step, portrait) {
        return Some(cell(work, gap, x, y));
    }
    let kept = fit_within(current, inner);
    Some(match layout {
        AlmostMaximize => {
            centered(inner, scaled(work.width(), 0.9).min(inner.width()), scaled(work.height(), 0.9).min(inner.height()))
        }
        MaximizeHeight => Rect::new(kept.left, inner.top, kept.right, inner.bottom),
        MaximizeWidth => Rect::new(inner.left, kept.top, inner.right, kept.bottom),
        Center => centered(inner, kept.width(), kept.height()),
        ReasonableSize => {
            let scale = if ctx.scale.is_finite() && ctx.scale > 0.0 { ctx.scale } else { 1.0 };
            let w = scaled(work.width(), 0.6).min(scaled(1, REASONABLE_MAX.0 * scale)).min(inner.width());
            let h = scaled(work.height(), 0.6).min(scaled(1, REASONABLE_MAX.1 * scale)).min(inner.height());
            centered(inner, w, h)
        }
        Restore => return ctx.restore,
        NextDisplay | PreviousDisplay => {
            let from = ctx.displays.iter().position(|d| *d == work)?;
            let to = adjacent_display(ctx.displays.len(), from, layout == NextDisplay)?;
            move_to_display(current, work, ctx.displays[to])
        }
        MoveUp => kept.translate(0, inner.top - kept.top),
        MoveDown => kept.translate(0, inner.bottom - kept.bottom),
        MoveLeft => kept.translate(inner.left - kept.left, 0),
        MoveRight => kept.translate(inner.right - kept.right, 0),
        _ => return None, // grid layouts were handled above
    })
}

/// Index of the display after (or before) `current` among `count`, wrapping; `None` if
/// there is nowhere to go.
pub fn adjacent_display(count: usize, current: usize, forward: bool) -> Option<usize> {
    if count < 2 || current >= count {
        return None;
    }
    Some(if forward { (current + 1) % count } else { (current + count - 1) % count })
}

/// Maps `rect` from work area `from` to work area `to`, keeping its relative position and
/// size (edges are mapped proportionally, so a left half stays a left half), then makes
/// sure it fits inside `to`.
pub fn move_to_display(rect: Rect, from: Rect, to: Rect) -> Rect {
    if from.is_empty() || to.is_empty() {
        return rect;
    }
    let map = |v: i32, f0: i32, flen: i32, t0: i32, tlen: i32| {
        t0 + ((v - f0) as f64 * tlen as f64 / flen as f64).round() as i32
    };
    let mapped = Rect::new(
        map(rect.left, from.left, from.width(), to.left, to.width()),
        map(rect.top, from.top, from.height(), to.top, to.height()),
        map(rect.right, from.left, from.width(), to.left, to.width()),
        map(rect.bottom, from.top, from.height(), to.top, to.height()),
    );
    fit_within(mapped, to)
}

/// Index of the display (by full monitor rect or work area) that best contains `r`:
/// largest overlap, else the one whose centre is nearest.
pub fn display_for_rect(displays: &[Rect], r: Rect) -> Option<usize> {
    let overlap = |d: &Rect| d.intersection(&r).map_or(0i64, |i| i.width() as i64 * i.height() as i64);
    let best = (0..displays.len()).max_by_key(|&i| overlap(&displays[i]))?;
    if overlap(&displays[best]) > 0 {
        return Some(best);
    }
    let (cx, cy) = r.center();
    (0..displays.len()).min_by_key(|&i| {
        let (dx, dy) = displays[i].center();
        let (ex, ey) = ((dx - cx) as i64, (dy - cy) as i64);
        ex * ex + ey * ey
    })
}

/// When a window refuses the target size (minimum/maximum track size), places a
/// `width`×`height` rect anchored like `target` was — left-, right- or centre-aligned per
/// axis, judged by which work-area edge `target` was closer to — and keeps it inside
/// `work` when it fits.
pub fn reanchor(target: Rect, width: i32, height: i32, work: Rect) -> Rect {
    fn axis(lo: i32, hi: i32, len: i32, wlo: i32, whi: i32) -> i32 {
        let (before, after) = (lo - wlo, whi - hi);
        let start = if (before - after).abs() <= 2 {
            lo + (hi - lo - len) / 2
        } else if before < after {
            lo
        } else {
            hi - len
        };
        if len >= whi - wlo { wlo } else { start.clamp(wlo, whi - len) }
    }
    let left = axis(target.left, target.right, width, work.left, work.right);
    let top = axis(target.top, target.bottom, height, work.top, work.bottom);
    Rect::from_xywh(left, top, width, height)
}

/// How long a repeated Left/Right Half keeps cycling.
pub const CYCLE_WINDOW: Duration = Duration::from_millis(1500);

/// The last layout Sauron applied to a window (for half cycling).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LastLayout {
    pub layout: Layout,
    pub step: u8,
    pub at: Instant,
    /// Visible rect the window ended up with.
    pub rect: Rect,
}

/// Cycle step for applying `layout` now: advances when the same cycling layout was applied
/// to this window within [`CYCLE_WINDOW`] and the window has not moved since; else 0.
pub(crate) fn next_cycle_step(prev: Option<&LastLayout>, layout: Layout, now: Instant, current: Rect, cycle: bool) -> u8 {
    if !cycle || !layout.cycles() {
        return 0;
    }
    match prev {
        Some(p)
            if p.layout == layout
                && now.saturating_duration_since(p.at) <= CYCLE_WINDOW
                && p.rect.approx_eq(&current, 2) =>
        {
            (p.step + 1) % 3
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Layout::*;

    const FHD: Rect = Rect::new(0, 0, 1920, 1040); // 1080p minus a 40 px taskbar
    const CTX: LayoutContext<'static> = LayoutContext { displays: &[], scale: 1.0, cycle_step: 0, restore: None };
    const WIN: Rect = Rect::new(300, 200, 1100, 800);

    fn t(work: Rect, layout: Layout, gap: i32) -> Rect {
        target_rect(work, layout, gap, WIN, &CTX).unwrap()
    }

    fn step(work: Rect, layout: Layout, gap: i32, cycle_step: u8) -> Rect {
        target_rect(work, layout, gap, WIN, &LayoutContext { cycle_step, ..CTX }).unwrap()
    }

    // ---- Rect / insets ----

    #[test]
    fn rect_basics() {
        let r = Rect::from_xywh(-100, -50, 300, 200);
        assert_eq!(r, Rect::new(-100, -50, 200, 150));
        assert_eq!((r.width(), r.height()), (300, 200));
        assert_eq!(r.center(), (50, 50));
        assert!(r.contains(-100, -50) && !r.contains(200, 0));
        assert!(Rect::new(5, 5, 5, 10).is_empty());
        assert_eq!(r.translate(10, -10), Rect::new(-90, -60, 210, 140));
        assert_eq!(r.intersection(&Rect::new(0, 0, 500, 500)), Some(Rect::new(0, 0, 200, 150)));
        assert_eq!(r.intersection(&Rect::new(200, 0, 300, 10)), None);
        assert!(r.approx_eq(&r.translate(2, -2), 2) && !r.approx_eq(&r.translate(3, 0), 2));
    }

    #[test]
    fn insets_typical_win10_frame() {
        let outer = Rect::new(93, 100, 907, 707);
        let visible = Rect::new(100, 100, 900, 700);
        let i = frame_insets(outer, visible);
        assert_eq!(i, Insets { left: 7, top: 0, right: 7, bottom: 7 });
        assert_eq!(outer_from_visible(visible, i), outer);
    }

    #[test]
    fn insets_roundtrip_negative_coords_and_high_dpi() {
        let visible = Rect::new(-2560, -300, -1280, 900);
        let i = Insets { left: 11, top: 0, right: 11, bottom: 11 }; // 150%
        let outer = outer_from_visible(visible, i);
        assert_eq!(outer, Rect::new(-2571, -300, -1269, 911));
        assert_eq!(frame_insets(outer, visible), i);
    }

    #[test]
    fn insets_reject_implausible_bounds() {
        let outer = Rect::new(0, 0, 800, 600);
        assert_eq!(frame_insets(outer, Rect::new(-5, 0, 800, 600)), Insets::default());
        assert_eq!(frame_insets(outer, Rect::new(300, 0, 500, 600)), Insets::default());
        assert_eq!(frame_insets(outer, Rect::default()), Insets::default());
        assert_eq!(frame_insets(outer, outer), Insets::default());
    }

    #[test]
    fn gap_scaling_by_dpi() {
        assert_eq!(scale_gap(8, 96), 8);
        assert_eq!(scale_gap(8, 120), 10);
        assert_eq!(scale_gap(8, 144), 12);
        assert_eq!(scale_gap(8, 192), 16);
        assert_eq!(scale_gap(5, 120), 6); // 6.25
        assert_eq!(scale_gap(7, 144), 11); // 10.5 rounds up
        assert_eq!(scale_gap(8, 0), 8);
        assert_eq!(scale_gap(-4, 144), 0);
    }

    // ---- Layout metadata ----

    #[test]
    fn layout_ids_and_titles_are_unique_and_kebab() {
        let mut ids: Vec<_> = Layout::ALL.iter().map(|l| l.id()).collect();
        let mut titles: Vec<_> = Layout::ALL.iter().map(|l| l.title()).collect();
        ids.sort();
        titles.sort();
        ids.dedup();
        titles.dedup();
        assert_eq!(ids.len(), 30);
        assert_eq!(titles.len(), 30);
        for l in Layout::ALL {
            assert!(l.id().chars().all(|c| c.is_ascii_lowercase() || c == '-'), "{}", l.id());
            assert_eq!(Layout::from_id(l.id()), Some(l));
            let derived = l.title().to_lowercase().replace(' ', "-");
            assert_eq!(derived, l.id(), "title/id mismatch");
        }
        assert_eq!(LeftHalf.title(), "Left Half");
        assert_eq!(LeftHalf.id(), "left-half");
        assert_eq!(BottomRightQuarter.to_string(), "Bottom Right Quarter");
        assert_eq!(Layout::from_id("nope"), None);
        assert!(LeftHalf.cycles() && RightHalf.cycles() && !TopHalf.cycles());
        assert!(NextDisplay.is_display_move() && !Restore.is_display_move());
    }

    // ---- Grid layouts ----

    #[test]
    fn halves_without_gap() {
        assert_eq!(t(FHD, LeftHalf, 0), Rect::new(0, 0, 960, 1040));
        assert_eq!(t(FHD, RightHalf, 0), Rect::new(960, 0, 1920, 1040));
        assert_eq!(t(FHD, TopHalf, 0), Rect::new(0, 0, 1920, 520));
        assert_eq!(t(FHD, BottomHalf, 0), Rect::new(0, 520, 1920, 1040));
        assert_eq!(t(FHD, Maximize, 0), FHD);
    }

    #[test]
    fn halves_with_gap() {
        assert_eq!(t(FHD, LeftHalf, 8), Rect::new(8, 8, 956, 1032));
        assert_eq!(t(FHD, RightHalf, 8), Rect::new(964, 8, 1912, 1032));
        assert_eq!(t(FHD, Maximize, 8), Rect::new(8, 8, 1912, 1032));
    }

    #[test]
    fn odd_gap_splits_exactly() {
        let l = t(FHD, LeftHalf, 7);
        let r = t(FHD, RightHalf, 7);
        assert_eq!(r.left - l.right, 7);
        assert_eq!((l.left, r.right), (7, 1913));
    }

    #[test]
    fn odd_sized_work_area() {
        let work = Rect::new(0, 0, 1919, 1047);
        let (l, r) = (t(work, LeftHalf, 0), t(work, RightHalf, 0));
        assert_eq!(l.right, r.left);
        assert_eq!(l.width() + r.width(), 1919);
        assert!((l.width() - r.width()).abs() <= 1);
        let (top, bottom) = (t(work, TopHalf, 0), t(work, BottomHalf, 0));
        assert_eq!(top.height() + bottom.height(), 1047);
    }

    #[test]
    fn thirds_and_fourths() {
        let work = Rect::new(0, 0, 3000, 1200);
        assert_eq!(t(work, FirstThird, 0), Rect::new(0, 0, 1000, 1200));
        assert_eq!(t(work, CenterThird, 0), Rect::new(1000, 0, 2000, 1200));
        assert_eq!(t(work, LastThird, 0), Rect::new(2000, 0, 3000, 1200));
        assert_eq!(t(work, FirstTwoThirds, 0), Rect::new(0, 0, 2000, 1200));
        assert_eq!(t(work, LastTwoThirds, 0), Rect::new(1000, 0, 3000, 1200));
        assert_eq!(t(work, FirstFourth, 0), Rect::new(0, 0, 750, 1200));
        assert_eq!(t(work, SecondFourth, 0), Rect::new(750, 0, 1500, 1200));
        assert_eq!(t(work, ThirdFourth, 0), Rect::new(1500, 0, 2250, 1200));
        assert_eq!(t(work, LastFourth, 0), Rect::new(2250, 0, 3000, 1200));
    }

    #[test]
    fn quarters() {
        assert_eq!(t(FHD, TopLeftQuarter, 0), Rect::new(0, 0, 960, 520));
        assert_eq!(t(FHD, TopRightQuarter, 0), Rect::new(960, 0, 1920, 520));
        assert_eq!(t(FHD, BottomLeftQuarter, 0), Rect::new(0, 520, 960, 1040));
        assert_eq!(t(FHD, BottomRightQuarter, 10), Rect::new(965, 525, 1910, 1030));
    }

    #[test]
    fn portrait_monitor_splits_thirds_into_rows() {
        let work = Rect::new(1920, -400, 3000, 1480); // 1080×1880 portrait, offset
        assert_eq!(t(work, FirstThird, 0), Rect::new(1920, -400, 3000, 227));
        assert_eq!(t(work, LastThird, 0), Rect::new(1920, 853, 3000, 1480));
        assert_eq!(t(work, FirstFourth, 0), Rect::new(1920, -400, 3000, 70));
        // Halves keep their literal meaning.
        assert_eq!(t(work, LeftHalf, 0), Rect::new(1920, -400, 2460, 1480));
    }

    #[test]
    fn negative_coordinates_monitor() {
        let work = Rect::new(-1920, -200, 0, 880);
        assert_eq!(t(work, LeftHalf, 0), Rect::new(-1920, -200, -960, 880));
        assert_eq!(t(work, RightHalf, 10), Rect::new(-955, -190, -10, 870));
        assert_eq!(t(work, TopRightQuarter, 0), Rect::new(-960, -200, 0, 340));
        assert_eq!(t(work, Maximize, 6), Rect::new(-1914, -194, -6, 874));
    }

    /// Every tiling set must cover the work area with exact gaps on all sides.
    #[test]
    fn tiling_sets_have_exact_gaps_everywhere() {
        let works = [
            FHD,
            Rect::new(0, 0, 1919, 1047),
            Rect::new(-1920, -200, 0, 880),
            Rect::new(-2561, 37, -1, 1437),
            Rect::new(3840, 0, 7680, 2120),
            Rect::new(0, 0, 1366, 728),
        ];
        let rows: &[&[Layout]] = &[
            &[LeftHalf, RightHalf],
            &[FirstThird, CenterThird, LastThird],
            &[FirstTwoThirds, LastThird],
            &[FirstThird, LastTwoThirds],
            &[FirstFourth, SecondFourth, ThirdFourth, LastFourth],
            &[TopLeftQuarter, TopRightQuarter],
            &[BottomLeftQuarter, BottomRightQuarter],
        ];
        let cols: &[&[Layout]] = &[&[TopHalf, BottomHalf], &[TopLeftQuarter, BottomLeftQuarter], &[
            TopRightQuarter,
            BottomRightQuarter,
        ]];
        for work in works {
            for gap in [0, 1, 4, 7, 8, 13, 20] {
                for set in rows {
                    let cells: Vec<Rect> = set.iter().map(|&l| t(work, l, gap)).collect();
                    assert_eq!(cells[0].left, work.left + gap, "{work:?} {set:?} gap {gap}");
                    assert_eq!(cells.last().unwrap().right, work.right - gap);
                    for pair in cells.windows(2) {
                        assert_eq!(pair[1].left - pair[0].right, gap, "{work:?} {set:?} gap {gap}");
                        assert_eq!(pair[0].top, pair[1].top);
                    }
                    let total: i32 = cells.iter().map(|c| c.width()).sum();
                    assert_eq!(total, work.width() - gap * (cells.len() as i32 + 1));
                }
                for set in cols {
                    let cells: Vec<Rect> = set.iter().map(|&l| t(work, l, gap)).collect();
                    assert_eq!(cells[0].top, work.top + gap);
                    assert_eq!(cells.last().unwrap().bottom, work.bottom - gap);
                    for pair in cells.windows(2) {
                        assert_eq!(pair[1].top - pair[0].bottom, gap);
                    }
                }
                for l in Layout::ALL {
                    if let Some(r) = target_rect(work, l, gap, WIN, &CTX) {
                        assert!(!r.is_empty(), "{l:?}");
                        if !matches!(l, Restore) {
                            assert_eq!(r.intersection(&work), Some(r), "{l:?} escapes {work:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn huge_gap_is_clamped() {
        let r = t(FHD, Maximize, 10_000);
        assert_eq!(r, Rect::new(130, 130, 1790, 910)); // 1040 / 8 = 130
        assert!(!t(Rect::new(0, 0, 3, 3), LeftHalf, 50).is_empty());
    }

    // ---- Cycling ----

    #[test]
    fn half_cycle_steps() {
        assert_eq!(step(FHD, LeftHalf, 0, 0), Rect::new(0, 0, 960, 1040));
        assert_eq!(step(FHD, LeftHalf, 0, 1), Rect::new(0, 0, 1280, 1040));
        assert_eq!(step(FHD, LeftHalf, 0, 2), Rect::new(0, 0, 640, 1040));
        assert_eq!(step(FHD, LeftHalf, 0, 3), Rect::new(0, 0, 960, 1040));
        assert_eq!(step(FHD, RightHalf, 0, 1), Rect::new(640, 0, 1920, 1040));
        assert_eq!(step(FHD, RightHalf, 0, 2), Rect::new(1280, 0, 1920, 1040));
        // Steps do not affect non-cycling layouts.
        assert_eq!(step(FHD, TopHalf, 0, 2), t(FHD, TopHalf, 0));
        // ⅔ left + ⅓ right tile with the gap.
        let (l, r) = (step(FHD, LeftHalf, 8, 1), step(FHD, RightHalf, 8, 2));
        assert_eq!(r.left - l.right, 8);
    }

    #[test]
    fn cycle_sequence_and_resets() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut last: Option<LastLayout> = None;
        let mut steps = Vec::new();
        let mut now = t0;
        for _ in 0..5 {
            let current = last.map_or(WIN, |l| l.rect);
            let s = next_cycle_step(last.as_ref(), LeftHalf, now, current, true);
            let rect = step(FHD, LeftHalf, 0, s);
            last = Some(LastLayout { layout: LeftHalf, step: s, at: now, rect });
            steps.push(s);
            now += ms(400);
        }
        assert_eq!(steps, [0, 1, 2, 0, 1]);

        let prev = LastLayout { layout: LeftHalf, step: 0, at: t0, rect: Rect::new(0, 0, 960, 1040) };
        let here = prev.rect;
        assert_eq!(next_cycle_step(Some(&prev), LeftHalf, t0 + ms(1500), here, true), 1);
        assert_eq!(next_cycle_step(Some(&prev), LeftHalf, t0 + ms(1501), here, true), 0, "too late");
        assert_eq!(next_cycle_step(Some(&prev), RightHalf, t0 + ms(100), here, true), 0, "other layout");
        assert_eq!(next_cycle_step(Some(&prev), LeftHalf, t0 + ms(100), here.translate(30, 0), true), 0, "moved");
        assert_eq!(next_cycle_step(Some(&prev), LeftHalf, t0 + ms(100), here.translate(1, 2), true), 1, "jitter ok");
        assert_eq!(next_cycle_step(Some(&prev), LeftHalf, t0 + ms(100), here, false), 0, "disabled");
        assert_eq!(next_cycle_step(None, LeftHalf, t0, here, true), 0);
        let top = LastLayout { layout: TopHalf, ..prev };
        assert_eq!(next_cycle_step(Some(&top), TopHalf, t0 + ms(100), here, true), 0, "non-cycling");
    }

    // ---- Size-keeping layouts ----

    #[test]
    fn center_keeps_size_and_clamps() {
        assert_eq!(t(FHD, Center, 0), Rect::new(560, 220, 1360, 820));
        let big = Rect::new(-50, -50, 3000, 2000);
        let r = target_rect(FHD, Center, 10, big, &CTX).unwrap();
        assert_eq!(r, Rect::new(10, 10, 1910, 1030));
    }

    #[test]
    fn almost_maximize_is_ninety_percent_centered() {
        let r = t(FHD, AlmostMaximize, 0);
        assert_eq!(r, Rect::new(96, 52, 1824, 988));
        assert_eq!((r.width(), r.height()), (1728, 936));
        let neg = t(Rect::new(-1920, 0, 0, 1040), AlmostMaximize, 0);
        assert_eq!(neg, Rect::new(-1824, 52, -96, 988));
    }

    #[test]
    fn reasonable_size_caps_scale_with_dpi() {
        // 1080p at 100%: 60% = 1152×624, width capped at 1025.
        assert_eq!(t(FHD, ReasonableSize, 0), Rect::new(447, 208, 1472, 832));
        // 4K at 150%: 60% = 2304×1238, capped at 1538×1350 → 1538×1238.
        let work = Rect::new(0, 0, 3840, 2064);
        let ctx = LayoutContext { scale: 1.5, ..CTX };
        let r = target_rect(work, ReasonableSize, 0, WIN, &ctx).unwrap();
        assert_eq!((r.width(), r.height()), (1538, 1238));
        assert_eq!(r.center(), work.center());
        // Small screen: 60% wins.
        let small = Rect::new(0, 0, 1366, 728);
        let r = t(small, ReasonableSize, 0);
        assert_eq!((r.width(), r.height()), (820, 437));
        // Garbage scale falls back to 1.0.
        let ctx = LayoutContext { scale: f64::NAN, ..CTX };
        assert_eq!(target_rect(FHD, ReasonableSize, 0, WIN, &ctx), Some(t(FHD, ReasonableSize, 0)));
    }

    #[test]
    fn maximize_one_axis() {
        assert_eq!(t(FHD, MaximizeHeight, 0), Rect::new(300, 0, 1100, 1040));
        assert_eq!(t(FHD, MaximizeWidth, 0), Rect::new(0, 200, 1920, 800));
        assert_eq!(t(FHD, MaximizeHeight, 8), Rect::new(300, 8, 1100, 1032));
        // A window hanging off the left edge is pulled in.
        let off = Rect::new(-200, 100, 400, 500);
        assert_eq!(target_rect(FHD, MaximizeHeight, 0, off, &CTX), Some(Rect::new(0, 0, 600, 1040)));
    }

    #[test]
    fn move_to_edges() {
        assert_eq!(t(FHD, MoveLeft, 0), Rect::new(0, 200, 800, 800));
        assert_eq!(t(FHD, MoveRight, 0), Rect::new(1120, 200, 1920, 800));
        assert_eq!(t(FHD, MoveUp, 0), Rect::new(300, 0, 1100, 600));
        assert_eq!(t(FHD, MoveDown, 0), Rect::new(300, 440, 1100, 1040));
        assert_eq!(t(FHD, MoveRight, 10), Rect::new(1110, 200, 1910, 800));
        let neg = Rect::new(-1920, 0, 0, 1040);
        let cur = Rect::new(-1500, 900, -700, 1300); // hangs off the bottom
        assert_eq!(target_rect(neg, MoveLeft, 0, cur, &CTX), Some(Rect::new(-1920, 640, -1120, 1040)));
    }

    #[test]
    fn restore_returns_saved_rect() {
        let saved = Rect::new(-5, 7, 900, 777);
        let ctx = LayoutContext { restore: Some(saved), ..CTX };
        assert_eq!(target_rect(FHD, Restore, 8, WIN, &ctx), Some(saved));
        assert_eq!(target_rect(FHD, Restore, 8, WIN, &CTX), None);
        assert_eq!(target_rect(Rect::default(), LeftHalf, 0, WIN, &CTX), None);
    }

    // ---- Displays ----

    #[test]
    fn adjacent_display_wraps() {
        assert_eq!(adjacent_display(1, 0, true), None);
        assert_eq!(adjacent_display(0, 0, true), None);
        assert_eq!(adjacent_display(3, 0, true), Some(1));
        assert_eq!(adjacent_display(3, 2, true), Some(0));
        assert_eq!(adjacent_display(3, 0, false), Some(2));
        assert_eq!(adjacent_display(2, 5, false), None);
    }

    #[test]
    fn display_move_keeps_proportions() {
        let a = Rect::new(-1920, 0, 0, 1040); // left 1080p
        let b = Rect::new(0, 0, 2560, 1400); // primary 1440p
        let displays = [a, b];
        let ctx = LayoutContext { displays: &displays, ..CTX };
        let left_half_a = Rect::new(-1920, 0, -960, 1040);
        assert_eq!(target_rect(a, NextDisplay, 0, left_half_a, &ctx), Some(Rect::new(0, 0, 1280, 1400)));
        let back = target_rect(b, NextDisplay, 0, Rect::new(0, 0, 1280, 1400), &ctx);
        assert_eq!(back, Some(left_half_a), "wraps around");
        assert_eq!(target_rect(b, PreviousDisplay, 0, Rect::new(0, 0, 1280, 1400), &ctx), Some(left_half_a));
        // A centred window stays centred, scaled.
        let centred = Rect::new(-1440, 260, -480, 780);
        let moved = move_to_display(centred, a, b);
        assert_eq!(moved, Rect::new(640, 350, 1920, 1050));
        assert_eq!(moved.center(), b.center());
    }

    #[test]
    fn display_move_three_monitors_and_vertical_stack() {
        let displays = [Rect::new(-1280, 200, 0, 1184), Rect::new(0, 0, 1920, 1040), Rect::new(1920, -1080, 3840, 0)];
        let ctx = LayoutContext { displays: &displays, ..CTX };
        let cur = Rect::new(100, 100, 500, 400);
        let next = target_rect(displays[1], NextDisplay, 0, cur, &ctx).unwrap();
        assert_eq!(next.intersection(&displays[2]), Some(next));
        assert_eq!(next, Rect::new(2020, -976, 2420, -665));
        let prev = target_rect(displays[1], PreviousDisplay, 0, cur, &ctx).unwrap();
        assert_eq!(prev.intersection(&displays[0]), Some(prev));
        // Unknown work area → not applicable.
        assert_eq!(target_rect(FHD.translate(1, 0), NextDisplay, 0, cur, &ctx), None);
        // Single display → not applicable.
        let one = [FHD];
        let ctx1 = LayoutContext { displays: &one, ..CTX };
        assert_eq!(target_rect(FHD, NextDisplay, 0, cur, &ctx1), None);
    }

    #[test]
    fn display_move_clamps_partially_offscreen_window() {
        let from = Rect::new(0, 0, 1920, 1040);
        let to = Rect::new(1920, 0, 3200, 1024);
        let off = Rect::new(1500, 600, 2400, 1300);
        let r = move_to_display(off, from, to);
        assert_eq!(r.intersection(&to), Some(r));
    }

    #[test]
    fn display_for_rect_prefers_overlap_then_distance() {
        let displays = [Rect::new(-1920, 0, 0, 1080), Rect::new(0, 0, 2560, 1440)];
        assert_eq!(display_for_rect(&displays, Rect::new(-100, 10, 1000, 500)), Some(1));
        assert_eq!(display_for_rect(&displays, Rect::new(-1000, 10, 100, 500)), Some(0));
        assert_eq!(display_for_rect(&displays, Rect::new(-3000, 0, -2500, 100)), Some(0));
        assert_eq!(display_for_rect(&displays, Rect::new(5000, 5000, 5100, 5100)), Some(1));
        assert_eq!(display_for_rect(&[], Rect::new(0, 0, 1, 1)), None);
    }

    // ---- Min-size re-anchoring ----

    #[test]
    fn reanchor_respects_alignment() {
        let right = t(FHD, RightHalf, 0); // 960..1920
        assert_eq!(reanchor(right, 1200, 1040, FHD), Rect::new(720, 0, 1920, 1040));
        let left = t(FHD, LeftHalf, 0);
        assert_eq!(reanchor(left, 1200, 1040, FHD), Rect::new(0, 0, 1200, 1040));
        let center = t(FHD, CenterThird, 0);
        assert_eq!(reanchor(center, 800, 1040, FHD), Rect::new(560, 0, 1360, 1040));
        let br = t(FHD, BottomRightQuarter, 8);
        let r = reanchor(br, 1000, 600, FHD);
        assert_eq!((r.right, r.bottom), (1912, 1032));
        // Bigger than the whole work area → pinned to the top-left.
        assert_eq!(reanchor(right, 2500, 1200, FHD), Rect::new(0, 0, 2500, 1200));
        // Negative coordinates.
        let neg = Rect::new(-1920, 0, 0, 1040);
        let r = reanchor(t(neg, LastThird, 0), 900, 1040, neg);
        assert_eq!(r, Rect::new(-900, 0, 0, 1040));
    }
}
