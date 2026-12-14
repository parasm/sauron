//! Virtual desktops through documented means only.
//!
//! Switching, creating and closing desktops is done by synthesising the shell's own
//! shortcuts (Win+Ctrl+Left/Right, Win+Ctrl+D, Win+Ctrl+F4) with `SendInput`. The number
//! of desktops and the current one are read from Explorer's registry state.
//!
//! **Moving a window to another desktop is out of scope.** The only documented API,
//! `IVirtualDesktopManager::MoveWindowToDesktop`, works for windows of the *calling*
//! process only; moving other applications' windows needs the undocumented
//! `IVirtualDesktopManagerInternal`, whose IID and vtable change between Windows builds.

use std::fmt;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::WIN32_ERROR;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_VALUE_TYPE, RRF_RT_REG_BINARY, RegGetValueW};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_D, VK_F4, VK_LCONTROL, VK_LEFT,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN,
};
use windows::core::PCWSTR;

use crate::sys::wide;
use crate::{Error, Result};

/// Which neighbouring desktop to switch to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Win+Ctrl+Left: the previous desktop.
    Left,
    /// Win+Ctrl+Right: the next desktop.
    Right,
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Direction::Left => "left",
            Direction::Right => "right",
        })
    }
}

/// `dwExtraInfo` stamped on every key event this crate injects, so a low-level keyboard
/// hook in the host can tell Sauron's synthetic Win/Ctrl presses from the user's.
pub const INJECTED_INPUT_MARKER: usize = 0x5352_4E44; // "SRND"

/// How long [`switch_desktop`] and friends wait for the user to release modifier keys.
///
/// When invoked from a global hotkey the user's own Ctrl/Alt/Shift/Win are typically still
/// down; sending Win+Ctrl+Right on top of a held Alt would mean Win+Ctrl+Alt+Right, which
/// the shell ignores. We poll until all modifiers are up, then force-release any that are
/// still held after this timeout.
pub const MODIFIER_RELEASE_TIMEOUT: Duration = Duration::from_millis(500);

/// Switches to the previous or next virtual desktop (Win+Ctrl+Left/Right). Blocks up to
/// [`MODIFIER_RELEASE_TIMEOUT`] while the user holds modifier keys.
pub fn switch_desktop(direction: Direction) -> Result<()> {
    send_shell_chord(match direction {
        Direction::Left => VK_LEFT,
        Direction::Right => VK_RIGHT,
    })
}

/// Creates a new virtual desktop and switches to it (Win+Ctrl+D).
pub fn new_desktop() -> Result<()> {
    send_shell_chord(VK_D)
}

/// Closes the current virtual desktop (Win+Ctrl+F4); its windows move to the neighbour.
/// The shell ignores this on the last remaining desktop.
pub fn close_desktop() -> Result<()> {
    send_shell_chord(VK_F4)
}

const MODIFIERS: [VIRTUAL_KEY; 8] =
    [VK_LCONTROL, VK_RCONTROL, VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN];

fn is_down(vk: VIRTUAL_KEY) -> bool {
    (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16) & 0x8000 != 0
}

fn is_extended(vk: VIRTUAL_KEY) -> bool {
    matches!(vk, VK_LWIN | VK_RWIN | VK_RCONTROL | VK_RMENU | VK_LEFT | VK_RIGHT)
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTED_INPUT_MARKER,
            },
        },
    }
}

fn send(inputs: &[INPUT]) -> Result<()> {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() { Ok(()) } else { Err(Error::InputBlocked) }
}

/// Waits for the user's modifiers to come up, releases any still held, then taps Win+Ctrl+`vk`.
fn send_shell_chord(vk: VIRTUAL_KEY) -> Result<()> {
    let deadline = Instant::now() + MODIFIER_RELEASE_TIMEOUT;
    while MODIFIERS.iter().any(|&m| is_down(m)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let held: Vec<INPUT> = MODIFIERS.iter().filter(|&&m| is_down(m)).map(|&m| key(m, true)).collect();
    if !held.is_empty() {
        log::debug!("releasing {} held modifier(s) before desktop shortcut", held.len());
        send(&held)?;
        std::thread::sleep(Duration::from_millis(20));
    }
    let chord = [
        key(VK_LWIN, false),
        key(VK_LCONTROL, false),
        key(vk, false),
        key(vk, true),
        key(VK_LCONTROL, true),
        key(VK_LWIN, true),
    ];
    send(&chord)
}

const VD_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops";

/// Number of virtual desktops and the zero-based index of the current one, from Explorer's
/// registry state (`HKCU\...\Explorer\VirtualDesktops`, with Windows 10's per-session
/// `SessionInfo\<id>\VirtualDesktops` consulted for the current desktop). `None` if the
/// state cannot be read or the current desktop is not in the list (Explorer is mid-update).
pub fn desktops() -> Option<(usize, usize)> {
    let ids = read_binary(VD_KEY, "VirtualDesktopIDs");
    let session_key = session_id()
        .map(|s| format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{s}\VirtualDesktops"));
    let current = session_key
        .as_deref()
        .and_then(|k| read_binary(k, "CurrentVirtualDesktop"))
        .or_else(|| read_binary(VD_KEY, "CurrentVirtualDesktop"));
    let result = summarize(ids.as_deref(), current.as_deref());
    if result.is_none() {
        let known: Vec<String> = ids.as_deref().map(parse_guid_list).unwrap_or_default().iter().map(guid_string).collect();
        let cur = current.as_deref().and_then(|c| <[u8; 16]>::try_from(c).ok()).map(|g| guid_string(&g));
        log::debug!("virtual desktop state inconsistent: current {cur:?} not in {known:?}");
    }
    result
}

/// Pure half of [`desktops`]: `(count, current_index)` from the raw registry values. With no
/// list there is exactly one desktop; with a list but no recognisable current GUID the
/// index is known only when there is a single desktop.
pub(crate) fn summarize(ids: Option<&[u8]>, current: Option<&[u8]>) -> Option<(usize, usize)> {
    let ids = ids.map(parse_guid_list).unwrap_or_default();
    if ids.is_empty() {
        return Some((1, 0));
    }
    match current.filter(|c| c.len() == 16).and_then(|c| ids.iter().position(|g| g[..] == c[..])) {
        Some(i) => Some((ids.len(), i)),
        None if ids.len() == 1 => Some((1, 0)),
        None => None,
    }
}

/// Splits `VirtualDesktopIDs` (concatenated 16-byte GUIDs) into GUIDs; a trailing partial
/// GUID is ignored.
pub(crate) fn parse_guid_list(bytes: &[u8]) -> Vec<[u8; 16]> {
    bytes.as_chunks::<16>().0.to_vec()
}

/// Formats a registry GUID (little-endian `GUID` struct layout) as
/// `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`.
pub(crate) fn guid_string(g: &[u8; 16]) -> String {
    format!(
        "{{{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}}}",
        g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6], g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
    )
}

fn session_id() -> Option<u32> {
    let mut id = 0u32;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }.ok()?;
    Some(id)
}

fn read_binary(subkey: &str, value: &str) -> Option<Vec<u8>> {
    let k = wide(subkey);
    let v = wide(value);
    unsafe {
        let mut len = 0u32;
        let mut ty = REG_VALUE_TYPE(0);
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_BINARY,
            Some(&mut ty),
            None,
            Some(&mut len),
        );
        if r != WIN32_ERROR(0) || len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        );
        if r != WIN32_ERROR(0) {
            return None;
        }
        buf.truncate(len as usize);
        Some(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [u8; 16] = [1; 16];
    const B: [u8; 16] = [2; 16];
    const C: [u8; 16] = [3; 16];

    fn cat(ids: &[[u8; 16]]) -> Vec<u8> {
        ids.iter().flatten().copied().collect()
    }

    #[test]
    fn parses_concatenated_guids_and_ignores_partial_tail() {
        assert_eq!(parse_guid_list(&cat(&[A, B, C])), vec![A, B, C]);
        let mut bytes = cat(&[A, B]);
        bytes.extend_from_slice(&[9; 7]);
        assert_eq!(parse_guid_list(&bytes), vec![A, B]);
        assert!(parse_guid_list(&[]).is_empty());
        assert!(parse_guid_list(&[0; 15]).is_empty());
    }

    #[test]
    fn summarize_count_and_index() {
        let ids = cat(&[A, B, C]);
        assert_eq!(summarize(Some(&ids), Some(&A)), Some((3, 0)));
        assert_eq!(summarize(Some(&ids), Some(&C)), Some((3, 2)));
        assert_eq!(summarize(Some(&ids), Some(&[7; 16])), None, "unknown current");
        assert_eq!(summarize(Some(&ids), None), None, "unknown current, several desktops");
        assert_eq!(summarize(Some(&ids), Some(&[1; 15])), None, "malformed current");
        assert_eq!(summarize(Some(&cat(&[B])), None), Some((1, 0)), "single desktop needs no current");
        assert_eq!(summarize(Some(&cat(&[B])), Some(&A)), Some((1, 0)));
        assert_eq!(summarize(None, None), Some((1, 0)), "value absent = one desktop");
        assert_eq!(summarize(Some(&[]), Some(&A)), Some((1, 0)));
    }

    #[test]
    fn guid_formatting_matches_registry_layout() {
        // {4a5b6c7d-0102-0304-0506-0708090a0b0c} as stored (Data1..3 little-endian).
        let g = [0x7d, 0x6c, 0x5b, 0x4a, 0x02, 0x01, 0x04, 0x03, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c];
        assert_eq!(guid_string(&g), "{4a5b6c7d-0102-0304-0506-0708090a0b0c}");
    }

    #[test]
    fn key_events_carry_marker_and_extended_flags() {
        let k = key(VK_LWIN, false);
        let ki = unsafe { k.Anonymous.ki };
        assert_eq!(ki.wVk, VK_LWIN);
        assert_eq!(ki.dwExtraInfo, INJECTED_INPUT_MARKER);
        assert_ne!(ki.dwFlags & KEYEVENTF_EXTENDEDKEY, KEYBD_EVENT_FLAGS(0));
        assert_eq!(ki.dwFlags & KEYEVENTF_KEYUP, KEYBD_EVENT_FLAGS(0));
        let k = key(VK_D, true);
        let ki = unsafe { k.Anonymous.ki };
        assert_eq!(ki.dwFlags & KEYEVENTF_EXTENDEDKEY, KEYBD_EVENT_FLAGS(0));
        assert_ne!(ki.dwFlags & KEYEVENTF_KEYUP, KEYBD_EVENT_FLAGS(0));
        assert_ne!(ki.wScan, 0, "scan code resolved");
    }

    #[test]
    fn direction_display() {
        assert_eq!(Direction::Left.to_string(), "left");
        assert_eq!(Direction::Right.to_string(), "right");
    }

    /// Read-only: prints the desktop count and current index.
    #[test]
    fn smoke_desktops() {
        match desktops() {
            Some((count, current)) => {
                assert!(count >= 1 && current < count, "{count} desktops, current {current}");
                println!("{count} virtual desktop(s), current index {current}");
            }
            None => println!("virtual desktop state unreadable (Explorer mid-update?)"),
        }
        if let Some(ids) = read_binary(VD_KEY, "VirtualDesktopIDs") {
            let list = parse_guid_list(&ids);
            assert_eq!(ids.len() % 16, 0, "registry value is whole GUIDs");
            for g in &list {
                assert_eq!(guid_string(g).len(), 38);
            }
        }
    }

    /// Changes state: `cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored desktop_round_trip --nocapture`
    /// Switches right and back left (no-op when there is only one desktop).
    #[test]
    #[ignore = "switches the user's virtual desktop"]
    fn desktop_round_trip() {
        let before = desktops();
        switch_desktop(Direction::Right).unwrap();
        std::thread::sleep(Duration::from_millis(800));
        switch_desktop(Direction::Left).unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(desktops(), before);
    }
}
