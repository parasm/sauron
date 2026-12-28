//! Reads the selection of another window by sending it Ctrl+C and reading the clipboard
//! (the way most launchers do it).

use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_C,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};

use crate::platform::selection::NOTHING_SELECTED;

fn key(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

/// Releases modifiers the user may still hold, then taps Ctrl+C.
fn send_copy() {
    let up = |vk| key(vk, KEYEVENTF_KEYUP);
    let seq = [
        up(VK_MENU),
        up(VK_SHIFT),
        up(VK_LWIN),
        up(VK_RWIN),
        key(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        key(VK_C, KEYBD_EVENT_FLAGS(0)),
        key(VK_C, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Copies the selection of `target` (an HWND) and returns it. Blocks up to ~600 ms;
/// call from a worker thread. The clipboard keeps the copied text afterwards.
/// The error is meant for the user.
pub fn capture(target: Option<isize>) -> Result<String, String> {
    copy_selection(target).ok_or_else(|| NOTHING_SELECTED.to_owned())
}

fn copy_selection(target: Option<isize>) -> Option<String> {
    let before = sauron_clipboard::read_text();
    if let Some(h) = target {
        if let Err(e) = sauron_desktop::activate(h) {
            log::debug!("selection: activate failed: {e}");
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    send_copy();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(40));
        let now = sauron_clipboard::read_text();
        if now.is_some() && now != before {
            return now.filter(|s| !s.trim().is_empty());
        }
    }
    // Same text as before: either nothing was selected or the selection was already on the clipboard.
    before.filter(|s| !s.trim().is_empty())
}
