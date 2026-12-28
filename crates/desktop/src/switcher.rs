//! What Switch Windows shows about a window. `win/switcher.rs` and `mac/switcher.rs` find the
//! windows.

use std::path::PathBuf;

/// A top-level window as shown by Switch Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    /// `HWND` or `CGWindowID` as an integer. Pass it back to [`crate::activate`],
    /// [`crate::apply_layout`] etc.
    pub hwnd: isize,
    /// Window title (never empty). On macOS the application's name when the window has no title
    /// or Sauron may not know it (that takes Accessibility or Screen Recording).
    pub title: String,
    /// Owning process. For Store/UWP apps this is the app's own process when it can be
    /// found, not `ApplicationFrameHost.exe`.
    pub process_id: u32,
    /// Full path of the executable, if the process could be opened.
    pub exe_path: Option<PathBuf>,
    /// Windows: file name of the executable, e.g. `Code.exe` (empty if unknown). macOS: the name
    /// used for comparing and storing apps, that of the `.app` without extension, e.g.
    /// `Google Chrome`.
    pub exe_name: String,
    /// Friendly application name. Windows: the executable's `FileDescription` version string
    /// when present, else the executable's stem, else the window class. macOS: the name shown in
    /// the menu bar, in the user's language.
    pub app_name: String,
    pub is_minimized: bool,
    /// Windows: maximized. macOS: fills its display's work area, or is in full screen.
    pub is_maximized: bool,
    /// Index into [`crate::monitors`] of the display the window is on.
    pub monitor_index: usize,
    /// False for windows that live on another virtual desktop. Activating such a window
    /// switches to its desktop.
    pub on_current_desktop: bool,
}

#[cfg(test)]
mod tests {
    use crate::list_windows;
    use std::time::Instant;

    /// Read-only: enumerates, prints counts and timing only.
    #[test]
    fn smoke_list_windows() {
        let first = Instant::now();
        let a = list_windows(None);
        let cold = first.elapsed();
        let warm_start = Instant::now();
        let b = list_windows(None);
        let warm = warm_start.elapsed();
        println!(
            "list_windows: {} windows ({} on other desktops, {} minimized) cold {:?} warm {:?}",
            a.len(),
            a.iter().filter(|w| !w.on_current_desktop).count(),
            a.iter().filter(|w| w.is_minimized).count(),
            cold,
            warm
        );
        let displays = crate::monitors().len();
        for w in &b {
            assert!(!w.title.is_empty());
            assert_ne!(w.hwnd, 0);
            assert!(!w.app_name.is_empty());
            assert!(w.monitor_index < displays.max(1));
            if cfg!(windows)
                && let Some(p) = &w.exe_path
            {
                assert_eq!(w.exe_name, p.file_name().unwrap().to_string_lossy());
            }
        }
        let mut seen = std::collections::HashSet::new();
        assert!(b.iter().all(|w| seen.insert(w.hwnd)), "no duplicate handles");
        if let Some(me) = b.first().map(|w| w.hwnd) {
            assert!(list_windows(Some(me)).iter().all(|w| w.hwnd != me));
        }
    }
}
