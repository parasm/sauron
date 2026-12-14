//! Activate, close, minimize and maximize other applications' windows.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VK_MENU, keybd_event};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GA_ROOTOWNER, GWL_STYLE, GetAncestor, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsIconic, IsZoomed, PostMessageW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    SetForegroundWindow, ShowWindow, ShowWindowAsync, WM_CLOSE, WS_MAXIMIZEBOX,
};

use crate::sys::{from_hwnd, responsive_window, window};
use crate::{Error, Result};

/// The foreground window, if any. Capture this *before* showing the launcher: it is the
/// window the user was working in and the one layouts should target.
pub fn foreground_window() -> Option<isize> {
    let h = unsafe { GetForegroundWindow() };
    (!h.0.is_null()).then(|| from_hwnd(h))
}

/// Brings the window to the foreground, restoring it first if minimized. A window on
/// another virtual desktop makes Windows switch to that desktop.
///
/// `SetForegroundWindow` succeeds when the caller is (or was just) the foreground process,
/// which is the launcher's situation; the `AttachThreadInput` and Alt-tap fallbacks cover
/// the rest. Succeeds also when an owned dialog of the window ends up in front.
pub fn activate(hwnd: isize) -> Result<()> {
    let target = responsive_window(hwnd)?;
    unsafe {
        if IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        if fg == target {
            return Ok(());
        }
        if SetForegroundWindow(target).as_bool() && in_front(target) {
            return Ok(());
        }
        // Borrow foreground rights from the current foreground thread (and the target's).
        let me = GetCurrentThreadId();
        let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let target_thread = GetWindowThreadProcessId(target, None);
        let attach = |t: u32| t != 0 && t != me && AttachThreadInput(me, t, true).as_bool();
        let attached_fg = attach(fg_thread);
        let attached_target = target_thread != fg_thread && attach(target_thread);
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
        if attached_fg {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        if attached_target {
            let _ = AttachThreadInput(me, target_thread, false);
        }
        if in_front(target) {
            return Ok(());
        }
        // Last resort: a synthetic Alt tap grants foreground rights.
        keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_EXTENDEDKEY, 0);
        keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, 0);
        let _ = SetForegroundWindow(target);
        if in_front(target) { Ok(()) } else { Err(Error::ForegroundDenied) }
    }
}

/// True once `target` (or a window it owns) is the foreground window; waits briefly for
/// desktop switches and owned dialogs to settle.
fn in_front(target: windows::Win32::Foundation::HWND) -> bool {
    let deadline = Instant::now() + Duration::from_millis(150);
    loop {
        let fg = unsafe { GetForegroundWindow() };
        if fg == target || (!fg.0.is_null() && unsafe { GetAncestor(fg, GA_ROOTOWNER) } == target) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Asks the window to close (`WM_CLOSE`, posted, so an unresponsive app cannot block us;
/// the app may show a "save changes?" prompt instead of closing).
pub fn close(hwnd: isize) -> Result<()> {
    let h = window(hwnd)?;
    unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) }?;
    Ok(())
}

/// Minimizes the window (asynchronously, so a hung app cannot block us).
pub fn minimize(hwnd: isize) -> Result<()> {
    let h = window(hwnd)?;
    unsafe {
        let _ = ShowWindowAsync(h, SW_MINIMIZE);
    }
    Ok(())
}

/// Maximizes the window, or restores it if it is already maximized. Windows without a
/// maximize box (fixed-size dialogs, tool windows) return [`Error::NotApplicable`].
pub fn toggle_maximize(hwnd: isize) -> Result<()> {
    let h = window(hwnd)?;
    unsafe {
        if IsZoomed(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
            return Ok(());
        }
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        if style & WS_MAXIMIZEBOX.0 == 0 {
            return Err(Error::NotApplicable);
        }
        let _ = ShowWindowAsync(h, SW_MAXIMIZE);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_handles_are_rejected_without_side_effects() {
        for bad in [0isize, 1, -1, 0x7fff_fff0] {
            assert!(matches!(activate(bad), Err(Error::InvalidWindow)), "{bad}");
            assert!(matches!(close(bad), Err(Error::InvalidWindow)));
            assert!(matches!(minimize(bad), Err(Error::InvalidWindow)));
            assert!(matches!(toggle_maximize(bad), Err(Error::InvalidWindow)));
        }
    }

    #[test]
    fn foreground_window_is_a_window_or_none() {
        if let Some(h) = foreground_window() {
            assert!(window(h).is_ok());
        }
    }

    /// Changes state: `cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored activate_notepad`
    /// Starts Notepad, activates it, maximizes, restores, minimizes and closes it.
    #[test]
    #[ignore = "launches and drives a Notepad window"]
    fn activate_notepad() {
        let mut child = std::process::Command::new("notepad.exe").spawn().expect("notepad");
        std::thread::sleep(Duration::from_millis(1500));
        let pid = child.id();
        let win = crate::list_windows(None).into_iter().find(|w| w.process_id == pid).expect("notepad window");
        activate(win.hwnd).unwrap();
        assert_eq!(foreground_window(), Some(win.hwnd));
        toggle_maximize(win.hwnd).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        toggle_maximize(win.hwnd).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        minimize(win.hwnd).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        activate(win.hwnd).unwrap();
        close(win.hwnd).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let _ = child.kill();
        let _ = child.wait();
    }
}
