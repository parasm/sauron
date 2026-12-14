//! Bringing the paste target to the foreground and sending Ctrl+V.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow,
    SW_RESTORE, SetForegroundWindow, ShowWindow,
};

pub(crate) fn is_window(hwnd: isize) -> bool {
    unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
}

/// True when `hwnd` or a window it owns (dialog, popup) is in the foreground.
fn is_foreground(hwnd: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        fg == hwnd || (!fg.is_invalid() && GetAncestor(fg, GA_ROOTOWNER) == GetAncestor(hwnd, GA_ROOTOWNER))
    }
}

/// Activates `hwnd` and waits (at most `timeout`) until it is the foreground window.
/// Uses the usual escalation: `SetForegroundWindow`, then `AttachThreadInput`, then an Alt tap.
pub(crate) fn focus_window(hwnd: isize, timeout: Duration) -> bool {
    let hwnd = HWND(hwnd as *mut _);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return false;
    }
    let deadline = Instant::now() + timeout;
    let mut attempt = 0u32;
    loop {
        if is_foreground(hwnd) {
            return true;
        }
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            match attempt {
                0 => {
                    let _ = SetForegroundWindow(hwnd);
                }
                1 => {
                    let fg = GetForegroundWindow();
                    let fg_thread = GetWindowThreadProcessId(fg, None);
                    let me = GetCurrentThreadId();
                    let attached =
                        fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
                    let _ = BringWindowToTop(hwnd);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(Some(hwnd));
                    if attached {
                        let _ = AttachThreadInput(me, fg_thread, false);
                    }
                }
                _ => {
                    // A synthetic Alt tap grants foreground rights to the calling thread.
                    tap(VK_MENU);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
        attempt += 1;
        if is_foreground(hwnd) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if scan != 0 {
        flags |= KEYEVENTF_SCANCODE;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn tap(vk: VIRTUAL_KEY) {
    let inputs = [key(vk, false), key(vk, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn is_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0 }
}

/// Sends Ctrl+V. Modifier keys the user still holds (the hotkey that opened Sauron, say) are
/// released first so the target sees a clean Ctrl+V instead of Ctrl+Shift+V or Alt+Ctrl+V.
pub(crate) fn send_ctrl_v() {
    let mut inputs = Vec::with_capacity(12);
    for vk in [VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN] {
        if is_down(vk) {
            inputs.push(key(vk, true));
        }
    }
    for vk in [VK_SHIFT, VK_MENU] {
        if is_down(vk) && !inputs.iter().any(|i| unsafe { i.Anonymous.ki.wVk } == vk) {
            inputs.push(key(vk, true));
        }
    }
    // If Ctrl is physically held (a Ctrl+… hotkey), the down is a repeat and the physical
    // release later is a harmless duplicate key-up.
    inputs.extend([key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)]);
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}
