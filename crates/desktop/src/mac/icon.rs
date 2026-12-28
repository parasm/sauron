//! Icons. On a Mac windows have none of their own; the app's stands for them.

use std::path::Path;

use sauron_mac::{image, process, window};

use crate::RgbaImage;

/// The icon of the app the window belongs to as straight RGBA, exactly `size`×`size` (8–256).
/// Also takes the negative handles of [`crate::foreground_window`]. `None` if the window is gone.
///
/// About 0.2 ms, or 2 ms for the first icon of a process. No other app is asked, so a hung one
/// can't delay it.
pub fn window_icon_rgba(hwnd: isize, size: u32) -> Option<RgbaImage> {
    image::icon_for_pid(window::pid_of(hwnd)?, clamped(size))
}

/// The icon the Finder shows for an app, exactly `size`×`size` (8–256). `exe` may be the `.app` or
/// the executable inside. `None` if there is nothing at the path.
pub fn exe_icon_rgba(exe: &Path, size: u32) -> Option<RgbaImage> {
    let bundle = process::bundle_path(exe);
    image::icon_for_path(bundle.as_deref().unwrap_or(exe), clamped(size))
}

/// The same limits as on Windows.
fn clamped(size: u32) -> u32 {
    size.clamp(8, 256)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_of_an_app_and_of_its_executable() {
        let app = Path::new("/System/Applications/Calculator.app");
        let icon = exe_icon_rgba(app, 32).expect("an icon");
        assert_eq!((icon.0, icon.1, icon.2.len()), (32, 32, 32 * 32 * 4));
        assert!(icon.2.as_chunks::<4>().0.iter().any(|p| p[3] == 255), "something is drawn");
        assert_eq!(exe_icon_rgba(&app.join("Contents/MacOS/Calculator"), 32), Some(icon));
        assert_eq!(exe_icon_rgba(app, 1).map(|i| i.0), Some(8), "sizes are clamped");
        assert_eq!(exe_icon_rgba(Path::new("/no/such/thing"), 32), None);
    }

    /// Read-only.
    #[test]
    fn icons_of_the_open_windows() {
        for w in crate::list_windows(None) {
            // It may have been closed since.
            if let Some((width, height, pixels)) = window_icon_rgba(w.hwnd, 32) {
                assert_eq!((width, height, pixels.len()), (32, 32, 32 * 32 * 4));
            }
        }
        assert_eq!(window_icon_rgba(0, 32), None);
    }
}
