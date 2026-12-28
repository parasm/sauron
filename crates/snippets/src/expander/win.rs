//! The thin Win32 layer of the expander: the hook thread, key translation, foreground-window
//! queries, `SendInput` and a minimal clipboard set/restore.
//!
//! Nothing in here is unit-tested beyond read-only queries and pure helpers; the hook and the
//! injection paths are covered by the `#[ignore]`d manual tests in the parent module.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::mpsc::Sender;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, ToUnicodeEx,
    VIRTUAL_KEY, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_INSERT,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_PRIOR, VK_RCONTROL, VK_RETURN,
    VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_TAB, VK_UP, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION, HHOOK,
    KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
};
use windows::core::{PWSTR, w};

use super::delivery::{InjectOptions, InsertMethod, use_unicode};
use super::matcher::{Delimiter, Input};
use super::tracker::{Foreground, Tracker};
use super::{ExpanderError, Job, Shared, SkipReason};
use crate::placeholders::Rendered;

const CF_UNICODETEXT: u32 = 13;
/// `ToUnicodeEx` flag: do not change the keyboard state (Windows 10 1607+), so dead keys keep working
/// in the target application.
const TOUNICODE_NO_STATE_CHANGE: u32 = 0x4;

// ---------------------------------------------------------------------------------------------
// Foreground window / process queries
// ---------------------------------------------------------------------------------------------

/// Queries the foreground window and its process (a few syscalls; call sparingly).
pub fn foreground() -> Foreground {
    let hwnd = unsafe { GetForegroundWindow() };
    let mut pid = 0u32;
    let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    let (exe, elevated) = process_info(pid);
    Foreground { hwnd: hwnd.0 as isize, pid, thread_id, exe, elevated }
}

fn process_info(pid: u32) -> (String, Option<bool>) {
    if pid == 0 {
        return (String::new(), None);
    }
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return (String::new(), None);
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let exe =
        match unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &raw mut len) }
        {
            Ok(()) => {
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                path.rsplit(['\\', '/']).next().unwrap_or("").to_owned()
            }
            Err(_) => String::new(),
        };
    let elevated = token_elevated(process);
    let _ = unsafe { CloseHandle(process) };
    (exe, elevated)
}

fn token_elevated(process: HANDLE) -> Option<bool> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) }.ok()?;
    let mut info = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    let r = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut info).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &raw mut returned,
        )
    };
    let _ = unsafe { CloseHandle(token) };
    r.ok().map(|()| info.TokenIsElevated != 0)
}

/// True when Sauron itself runs elevated (then UIPI never blocks our injected input).
pub fn current_process_elevated() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false))
}

/// Whether `hwnd`, where a keyword was typed, is the window in `fg`.
pub(super) fn is_target(hwnd: isize, fg: &Foreground) -> bool {
    fg.hwnd == hwnd
}

/// Whether the application is in a list of executable names. Always known here; macOS can't always say.
pub(super) fn app_listed(fg: &Foreground, names: &[String]) -> Option<bool> {
    Some(names.iter().any(|name| same_app(name, &fg.exe)))
}

/// Why nothing may be typed into this window, if so.
pub(super) fn obstacle(fg: &Foreground) -> Option<SkipReason> {
    (fg.elevated == Some(true) && !current_process_elevated()).then_some(SkipReason::ElevatedTarget)
}

/// Windows asks for no permission.
pub(super) fn check_permission() -> Result<(), ExpanderError> {
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Hook thread
// ---------------------------------------------------------------------------------------------

/// The running hook thread, seen from the outside.
#[derive(Debug)]
pub(super) struct HookHandle {
    thread_id: u32,
}

impl HookHandle {
    /// Asks the thread to unhook and end.
    pub(super) fn stop(&self) {
        if let Err(e) = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) } {
            log::warn!("snippets: could not signal the hook thread: {e}");
        }
    }
}

struct HookState {
    tracker: Tracker,
    caps_lock: bool,
}

thread_local! {
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Body of the hook thread: installs the hooks, reports readiness, pumps messages until `WM_QUIT`,
/// then unhooks. `ready` receives the thread's handle on success or the `SetWindowsHookExW` error.
pub(super) fn hook_thread_main(
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    ready: Sender<Result<HookHandle, ExpanderError>>,
) {
    let module = unsafe { GetModuleHandleW(None) }.map(|m| HINSTANCE(m.0)).ok();
    let keyboard: HHOOK = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(ExpanderError::Hook(e)));
            return;
        }
    };
    let mouse = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) } {
        Ok(h) => Some(h),
        Err(e) => {
            log::warn!("snippets: mouse hook unavailable ({e}); clicks will not reset the typed word");
            None
        }
    };
    let caps_lock = unsafe { GetKeyState(i32::from(VK_CAPITAL.0)) } & 1 != 0;
    STATE.with(|s| {
        *s.borrow_mut() = Some(HookState { tracker: Tracker::new(shared, jobs), caps_lock });
    });
    let _ = ready.send(Ok(HookHandle { thread_id: unsafe { GetCurrentThreadId() } }));

    let mut msg = MSG::default();
    // GetMessageW returns 0 on WM_QUIT and -1 on error; both end the loop.
    while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
    }

    unsafe {
        if let Err(e) = UnhookWindowsHookEx(keyboard) {
            log::warn!("snippets: unhooking the keyboard failed: {e}");
        }
        if let Some(m) = mouse {
            let _ = UnhookWindowsHookEx(m);
        }
    }
    // Dropping the state drops the job sender, which ends the worker thread.
    STATE.with(|s| s.borrow_mut().take());
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if u32::try_from(code) == Ok(HC_ACTION) && matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT owned by the system for the
        // duration of this call.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if info.flags.0 & LLKHF_INJECTED.0 == 0 {
            STATE.with(|s| {
                if let Ok(mut s) = s.try_borrow_mut()
                    && let Some(state) = s.as_mut()
                {
                    state.on_key(info);
                }
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if u32::try_from(code) == Ok(HC_ACTION)
        && matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)
    {
        // SAFETY: as above, for the mouse structure.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if info.flags & LLMHF_INJECTED == 0 {
            STATE.with(|s| {
                if let Ok(mut s) = s.try_borrow_mut()
                    && let Some(state) = s.as_mut()
                {
                    state.tracker.reset();
                }
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    let state = unsafe { GetAsyncKeyState(i32::from(vk.0)) };
    state < 0
}

enum Translated {
    Chars(String),
    DeadKey,
    None,
}

impl HookState {
    /// Runs inside the hook callback: must stay fast (no I/O, no blocking, no window messages).
    fn on_key(&mut self, info: &KBDLLHOOKSTRUCT) {
        if !self.tracker.begin() {
            return;
        }

        let vk = VIRTUAL_KEY(info.vkCode as u16);
        if vk == VK_CAPITAL {
            self.caps_lock = !self.caps_lock;
            return;
        }
        if matches!(
            vk,
            VK_SHIFT
                | VK_LSHIFT
                | VK_RSHIFT
                | VK_CONTROL
                | VK_LCONTROL
                | VK_RCONTROL
                | VK_MENU
                | VK_LMENU
                | VK_RMENU
                | VK_LWIN
                | VK_RWIN
                | VK_NUMLOCK
                | VK_SCROLL
        ) {
            return;
        }

        let hwnd = unsafe { GetForegroundWindow() }.0 as isize;
        if !self.tracker.enter(hwnd, foreground) {
            return;
        }

        let ctrl = key_down(VK_CONTROL);
        let alt = key_down(VK_MENU) || info.flags.0 & LLKHF_ALTDOWN.0 != 0;
        let win = key_down(VK_LWIN) || key_down(VK_RWIN);
        // AltGr arrives as right Alt plus a synthetic left Ctrl: that is typing, not a chord.
        let alt_gr = ctrl && key_down(VK_RMENU);
        if win || (!alt_gr && (ctrl || alt)) {
            self.tracker.reset();
            return;
        }

        let inputs: Vec<Input> = match vk {
            VK_RETURN => vec![Input::Enter],
            VK_TAB => vec![Input::Tab],
            VK_BACK => vec![Input::Backspace],
            VK_ESCAPE | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_DELETE
            | VK_INSERT => vec![Input::Reset],
            _ => match self.translate(info) {
                Translated::Chars(s) => s.chars().map(Input::Char).collect(),
                Translated::DeadKey => return,
                Translated::None => vec![Input::Reset],
            },
        };
        for input in inputs {
            self.tracker.feed(input);
        }
    }

    fn translate(&self, info: &KBDLLHOOKSTRUCT) -> Translated {
        let mut state = [0u8; 256];
        for vk in [VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_CONTROL, VK_LCONTROL, VK_RCONTROL, VK_MENU, VK_LMENU, VK_RMENU] {
            if key_down(vk) {
                state[usize::from(vk.0)] = 0x80;
            }
        }
        if self.caps_lock {
            state[usize::from(VK_CAPITAL.0)] = 0x01;
        }
        let layout = unsafe { GetKeyboardLayout(self.tracker.foreground().thread_id) };
        let mut buf = [0u16; 8];
        let n = unsafe {
            ToUnicodeEx(info.vkCode, info.scanCode, &state, &mut buf, TOUNICODE_NO_STATE_CHANGE, Some(layout))
        };
        match n {
            n if n < 0 => Translated::DeadKey,
            0 => Translated::None,
            n => Translated::Chars(String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())])),
        }
    }
}

/// Lower-case file name with `.exe` appended when missing.
fn normalize_exe(name: &str) -> String {
    let name = name.trim().rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    if name.is_empty() || name.ends_with(".exe") { name } else { format!("{name}.exe") }
}

/// Whether two executable names or paths mean the same program (any case, `.exe` optional).
pub(super) fn same_app(a: &str, b: &str) -> bool {
    let a = normalize_exe(a);
    !a.is_empty() && a == normalize_exe(b)
}

// ---------------------------------------------------------------------------------------------
// Injection
// ---------------------------------------------------------------------------------------------

fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn unicode_input(unit: u16, up: bool) -> INPUT {
    let flags = if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

/// Key down + key up pairs for `count` presses of `vk`.
fn key_presses(vk: VIRTUAL_KEY, extended: bool, count: usize) -> Vec<INPUT> {
    let base = if extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
    let mut v = Vec::with_capacity(count * 2);
    for _ in 0..count {
        v.push(key_input(vk, base));
        v.push(key_input(vk, base | KEYEVENTF_KEYUP));
    }
    v
}

/// Down/up Unicode events for every UTF-16 unit of `text` (surrogate pairs become two units, which
/// applications reassemble).
pub(super) fn unicode_inputs(text: &str) -> Vec<INPUT> {
    let mut v = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        v.push(unicode_input(unit, false));
        v.push(unicode_input(unit, true));
    }
    v
}

/// Number of `INPUT`s per `SendInput` call.
const BATCH: usize = 64;

fn send(inputs: &[INPUT], key_delay: Duration) -> Result<(), String> {
    for chunk in inputs.chunks(BATCH) {
        let sent = unsafe { SendInput(chunk, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != chunk.len() {
            let err = windows::core::Error::from_thread();
            return Err(format!("SendInput sent {sent} of {} events: {err}", chunk.len()));
        }
        if !key_delay.is_zero() {
            std::thread::sleep(key_delay);
        }
    }
    Ok(())
}

fn send_delimiter(d: Delimiter, key_delay: Duration) -> Result<(), String> {
    match d {
        Delimiter::Enter => send(&key_presses(VK_RETURN, false, 1), key_delay),
        Delimiter::Tab => send(&key_presses(VK_TAB, false, 1), key_delay),
        Delimiter::Char(c) => send(&unicode_inputs(&c.to_string()), key_delay),
    }
}

/// Deletes `delete_chars` characters before the caret, inserts `rendered.text`, re-types
/// `restore_delimiter` and finally moves the caret left to `rendered.cursor`.
///
/// Blocking (sleeps for the configured delays); call from a worker thread.
pub(super) fn inject(
    rendered: &Rendered,
    delete_chars: usize,
    restore_delimiter: Option<Delimiter>,
    opts: &InjectOptions,
) -> Result<InsertMethod, String> {
    if delete_chars > 0 {
        send(&key_presses(VK_BACK, false, delete_chars), opts.key_delay)?;
    }
    let text = &rendered.text;
    let mut saved_clipboard: Option<Option<String>> = None;
    let method = if text.is_empty() {
        InsertMethod::Unicode
    } else if use_unicode(text, opts.unicode_limit) {
        send(&unicode_inputs(text), opts.key_delay)?;
        InsertMethod::Unicode
    } else {
        saved_clipboard = Some(clipboard_text());
        set_clipboard_text(&to_crlf(text), true)?;
        let ctrl_v = [
            key_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
            key_input(VK_V, KEYBD_EVENT_FLAGS(0)),
            key_input(VK_V, KEYEVENTF_KEYUP),
            key_input(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        send(&ctrl_v, opts.key_delay)?;
        InsertMethod::Clipboard
    };
    let mut result = Ok(method);
    if let Some(d) = restore_delimiter {
        result = result.and(send_delimiter(d, opts.key_delay).map(|()| method));
    }
    if result.is_ok()
        && let Some(cursor) = rendered.cursor
    {
        let total = text.chars().count();
        let left = total.saturating_sub(cursor) + usize::from(restore_delimiter.is_some());
        if left > 0 {
            result = send(&key_presses(VK_LEFT, true, left), opts.key_delay).map(|()| method);
        }
    }
    if let Some(previous) = saved_clipboard {
        std::thread::sleep(opts.clipboard_restore_delay);
        match previous {
            Some(text) => {
                if let Err(e) = set_clipboard_text(&text, true) {
                    log::warn!("snippets: could not restore the clipboard: {e}");
                }
            }
            None => log::debug!("snippets: previous clipboard had no text; leaving the pasted text in place"),
        }
    }
    result
}

/// Normalises line breaks to CRLF, which Windows applications expect in clipboard text.
pub(super) fn to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                out.push_str("\r\n");
                chars.next_if_eq(&'\n');
            }
            '\n' => out.push_str("\r\n"),
            c => out.push(c),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Clipboard (text only; the app's clipboard crate owns everything richer)
// ---------------------------------------------------------------------------------------------

struct ClipboardGuard;

impl ClipboardGuard {
    /// Opens the clipboard, retrying briefly while another process holds it.
    fn open() -> Result<Self, String> {
        let mut last = None;
        for _ in 0..20 {
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Self),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(format!("clipboard is busy: {}", last.map(|e| e.to_string()).unwrap_or_default()))
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// The clipboard's current text, if it holds any.
pub fn clipboard_text() -> Option<String> {
    let _guard = ClipboardGuard::open().ok()?;
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.ok()?;
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
    let global = HGLOBAL(handle.0);
    let ptr = unsafe { GlobalLock(global) } as *const u16;
    if ptr.is_null() {
        return None;
    }
    let units = unsafe { GlobalSize(global) } / 2;
    // SAFETY: the system allocated `units` u16s for this handle; it stays locked while we read.
    let slice = unsafe { std::slice::from_raw_parts(ptr, units) };
    let len = slice.iter().position(|&u| u == 0).unwrap_or(units);
    let text = String::from_utf16_lossy(&slice[..len]);
    let _ = unsafe { GlobalUnlock(global) };
    Some(text)
}

fn global_from_bytes(bytes: &[u8]) -> Result<HGLOBAL, String> {
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.map_err(|e| e.to_string())?;
    let ptr = unsafe { GlobalLock(global) } as *mut u8;
    if ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(global)) };
        return Err("GlobalLock failed".into());
    }
    // SAFETY: `global` has exactly `bytes.len()` bytes and is locked.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    let _ = unsafe { GlobalUnlock(global) };
    Ok(global)
}

fn put(format: u32, bytes: &[u8]) -> Result<(), String> {
    let global = global_from_bytes(bytes)?;
    if let Err(e) = unsafe { SetClipboardData(format, Some(HANDLE(global.0))) } {
        let _ = unsafe { GlobalFree(Some(global)) };
        return Err(format!("SetClipboardData failed: {e}"));
    }
    Ok(())
}

/// Replaces the clipboard with `text`. With `exclude_from_history`, the
/// `ExcludeClipboardContentFromMonitorProcessing` format is added so clipboard-history tools
/// (Windows' own and Sauron's) ignore the change.
pub fn set_clipboard_text(text: &str, exclude_from_history: bool) -> Result<(), String> {
    let _guard = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.map_err(|e| format!("EmptyClipboard failed: {e}"))?;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();
    put(CF_UNICODETEXT, &bytes)?;
    if exclude_from_history {
        let format = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        if format != 0 {
            // The format's presence is what matters; the payload is a DWORD by convention.
            let _ = put(format, &0u32.to_le_bytes());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_inputs_cover_surrogate_pairs() {
        let v = unicode_inputs("a😀é");
        // 1 + 2 + 1 UTF-16 units, down and up each.
        assert_eq!(v.len(), 8);
        let units: Vec<u16> = v.iter().step_by(2).map(|i| unsafe { i.Anonymous.ki.wScan }).collect();
        assert_eq!(units, "a😀é".encode_utf16().collect::<Vec<_>>());
        for (i, input) in v.iter().enumerate() {
            let ki = unsafe { input.Anonymous.ki };
            assert_eq!(ki.wVk, VIRTUAL_KEY(0));
            assert!(ki.dwFlags.0 & KEYEVENTF_UNICODE.0 != 0);
            assert_eq!(ki.dwFlags.0 & KEYEVENTF_KEYUP.0 != 0, i % 2 == 1);
        }
        assert!(unicode_inputs("").is_empty());
    }

    #[test]
    fn key_presses_alternate_down_and_up() {
        let v = key_presses(VK_LEFT, true, 3);
        assert_eq!(v.len(), 6);
        for (i, input) in v.iter().enumerate() {
            let ki = unsafe { input.Anonymous.ki };
            assert_eq!(ki.wVk, VK_LEFT);
            assert!(ki.dwFlags.0 & KEYEVENTF_EXTENDEDKEY.0 != 0);
            assert_eq!(ki.dwFlags.0 & KEYEVENTF_KEYUP.0 != 0, i % 2 == 1);
        }
        let v = key_presses(VK_BACK, false, 1);
        let ki = unsafe { v[0].Anonymous.ki };
        assert_eq!(ki.dwFlags.0 & KEYEVENTF_EXTENDEDKEY.0, 0);
        assert_ne!(ki.wScan, 0, "scan code filled in for applications that read it");
    }

    #[test]
    fn crlf_normalisation() {
        assert_eq!(to_crlf("a\nb"), "a\r\nb");
        assert_eq!(to_crlf("a\r\nb"), "a\r\nb");
        assert_eq!(to_crlf("a\rb"), "a\r\nb");
        assert_eq!(to_crlf("\n\n"), "\r\n\r\n");
        assert_eq!(to_crlf("plain"), "plain");
    }

    #[test]
    fn exe_normalisation() {
        assert_eq!(normalize_exe("1Password.exe"), "1password.exe");
        assert_eq!(normalize_exe("KeePass"), "keepass.exe");
        assert_eq!(normalize_exe(" C:\\Apps\\Bitwarden.EXE "), "bitwarden.exe");
        assert_eq!(normalize_exe(""), "");
        assert!(same_app("KeePass", "C:\\Apps\\keepass.exe"));
        assert!(!same_app("KeePass", "KeePassXC.exe"));
        assert!(!same_app("", ""));
    }

    #[test]
    fn foreground_query_is_safe_to_call() {
        // Read-only: no hooks, no input, no clipboard.
        let fg = foreground();
        assert!(fg.exe.is_empty() || fg.exe.contains('.') || !fg.exe.contains('\\'));
        let _ = current_process_elevated();
        assert_eq!(current_process_elevated(), current_process_elevated());
    }
}
