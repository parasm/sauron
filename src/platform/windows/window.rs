//! Showing, hiding and focusing the launcher window.
//!
//! "Hidden" has two forms:
//! - taskbar mode: the window is *minimised*, so Sauron keeps a taskbar button
//!   (click it, Alt+Tab to it or press Win+<n> to summon the Eye);
//! - tray-only mode: the window is fully hidden (SW_HIDE).

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::platform::Fullscreen;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_FORCE_ICONIC_REPRESENTATION, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SetFocus, VK_MENU, keybd_event,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GWL_STYLE, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, HWND_TOPMOST, IsIconic, IsWindowVisible, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    SW_SHOWMINNOACTIVE, SWP_NOACTIVATE, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WS_MINIMIZEBOX,
};

/// In taskbar mode the hidden Eye is a *minimised* window, so the taskbar can restore it.
pub const PARKS_IN_TASKBAR: bool = true;

/// Shows or hides Sauron's taskbar button at runtime.
pub fn set_in_taskbar(window: &winit::window::Window, show: bool) {
    use winit::platform::windows::WindowExtWindows;
    window.set_skip_taskbar(!show);
}

pub struct Window {
    hwnd: HWND,
}

fn set_dwm_bool(hwnd: HWND, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, value: bool) {
    let v: i32 = value.into();
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, attr, &v as *const _ as *const _, std::mem::size_of_val(&v) as u32);
    }
}

impl Window {
    pub fn from_handle(handle: &impl HasWindowHandle) -> Option<Self> {
        match handle.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(Self { hwnd: HWND(h.hwnd.get() as *mut _) }),
            _ => None,
        }
    }

    pub fn prepare(&self) {
        unsafe {
            // Windows 11 rounds and borders even borderless windows; the Eye needs neither.
            let pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                std::mem::size_of_val(&pref) as u32,
            );
            let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_BORDER_COLOR,
                &none as *const _ as *const _,
                std::mem::size_of_val(&none) as u32,
            );
            // No zoom-to-taskbar animation (the Eye has its own blink), and a taskbar
            // preview that shows the Eye icon rather than an empty transparent frame.
            set_dwm_bool(self.hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, true);
            set_dwm_bool(self.hwnd, DWMWA_FORCE_ICONIC_REPRESENTATION, true);
            // Clicking the active window's taskbar button minimises it only with this style.
            let style = GetWindowLongPtrW(self.hwnd, GWL_STYLE);
            if style & WS_MINIMIZEBOX.0 as isize == 0 {
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, style | WS_MINIMIZEBOX.0 as isize);
            }
        }
    }

    pub fn hwnd(&self) -> Option<isize> {
        Some(self.hwnd.0 as isize)
    }

    pub fn is_iconic(&self) -> bool {
        unsafe { IsIconic(self.hwnd).as_bool() }
    }

    pub fn is_shown(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    /// Centres the window (logical size) on the monitor under the mouse, shows it and takes focus.
    pub fn show_on_cursor_monitor(&self, logical_w: f32, logical_h: f32) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let scale = dpi_x as f32 / 96.0;

            let work = info.rcWork;
            let (ww, wh) = (work.right - work.left, work.bottom - work.top);
            let w = ((logical_w * scale).round() as i32).min(ww);
            let h = ((logical_h * scale).round() as i32).min(wh);
            let x = work.left + (ww - w) / 2;
            // Slightly above centre, like other launchers.
            let y = (work.top + ((wh - h) as f32 * 0.42) as i32).max(work.top);

            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            // Moving across monitors with different DPI can make winit rescale; pin it again.
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            self.force_foreground();
        }
    }

    /// Puts the Eye away: minimised to the taskbar, or fully hidden.
    pub fn hide(&self, to_taskbar: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if to_taskbar { SW_MINIMIZE } else { SW_HIDE });
        }
    }

    /// Like `hide`, but never activates anything (startup, settings changes).
    pub fn park(&self, to_taskbar: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if to_taskbar { SW_SHOWMINNOACTIVE } else { SW_HIDE });
        }
    }

    /// `SetForegroundWindow` with the usual fallbacks for when Windows refuses.
    fn force_foreground(&self) {
        unsafe {
            if SetForegroundWindow(self.hwnd).as_bool() && GetForegroundWindow() == self.hwnd {
                let _ = SetFocus(Some(self.hwnd));
                return;
            }
            let fg = GetForegroundWindow();
            let fg_thread = GetWindowThreadProcessId(fg, None);
            let me = GetCurrentThreadId();
            let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
            let _ = BringWindowToTop(self.hwnd);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
            if attached {
                let _ = AttachThreadInput(me, fg_thread, false);
            }
            if GetForegroundWindow() != self.hwnd {
                // Last resort: a synthetic Alt tap grants foreground rights.
                keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_EXTENDEDKEY, 0);
                keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, 0);
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
    }
}

/// Whether the window in front covers its whole monitor without a title bar (a game, usually).
pub fn fullscreen() -> Fullscreen {
    let mut pid = 0;
    // SAFETY: takes any handle, also null.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    if pid == std::process::id() {
        Fullscreen::Unknown
    } else if foreground_is_fullscreen() {
        Fullscreen::Yes(0)
    } else {
        Fullscreen::No
    }
}

/// Whether a window that isn't in front any more is still full screen. Not looked into on Windows.
pub fn still_fullscreen(_window: isize) -> bool {
    false
}

/// Hidden windows get their signals soon enough here, see the macOS version.
pub fn wake() {}

fn foreground_is_fullscreen() -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::MonitorFromWindow;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, WS_CAPTION, WS_THICKFRAME};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf).max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return false; // the desktop itself
        }
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        if style & (WS_CAPTION.0 | WS_THICKFRAME.0) != 0 {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(fg, &mut rect).is_err() {
            return false;
        }
        let monitor = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let m = info.rcMonitor;
        rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom
    }
}

/// The window currently in front (captured before Sauron shows itself).
pub fn foreground_hwnd() -> Option<isize> {
    let h = unsafe { GetForegroundWindow() };
    (!h.0.is_null()).then_some(h.0 as isize)
}

/// True while the user is interacting with the taskbar (e.g. clicking Sauron's button).
pub fn foreground_is_taskbar() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf).max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd"
    }
}
