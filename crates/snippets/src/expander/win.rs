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
    KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
};
use windows::core::{PWSTR, w};

use super::matcher::{Delimiter, Input, Matcher};
use super::{Job, Shared};
use crate::placeholders::Rendered;

const CF_UNICODETEXT: u32 = 13;
/// `ToUnicodeEx` flag: do not change the keyboard state (Windows 10 1607+), so dead keys keep working
/// in the target application.
const TOUNICODE_NO_STATE_CHANGE: u32 = 0x4;

// ---------------------------------------------------------------------------------------------
// Foreground window / process queries
// ---------------------------------------------------------------------------------------------

/// What we know about the foreground window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Foreground {
    /// The window handle as an integer (0 when there is none).
    pub hwnd: isize,
    /// Owning process id.
    pub pid: u32,
    /// Owning thread id (for the keyboard layout).
    pub thread_id: u32,
    /// Executable file name, e.g. `notepad.exe`; empty if it could not be read.
    pub exe: String,
    /// Whether the process runs elevated; `None` if that could not be determined.
    pub elevated: Option<bool>,
}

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

// ---------------------------------------------------------------------------------------------
// Hook thread
// ---------------------------------------------------------------------------------------------

struct HookState {
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    matcher: Matcher,
    store_generation: Option<u64>,
    config_generation: Option<u64>,
    disabled_apps: Vec<String>,
    foreground: Foreground,
    foreground_disabled: bool,
    caps_lock: bool,
    was_enabled: bool,
}

thread_local! {
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Body of the hook thread: installs the hooks, reports readiness, pumps messages until `WM_QUIT`,
/// then unhooks. `ready` receives the thread id on success or the `SetWindowsHookExW` error.
pub(super) fn hook_thread_main(
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    ready: Sender<Result<u32, windows::core::Error>>,
) {
    let module = unsafe { GetModuleHandleW(None) }.map(|m| HINSTANCE(m.0)).ok();
    let keyboard: HHOOK = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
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
        *s.borrow_mut() = Some(HookState {
            shared,
            jobs,
            matcher: Matcher::default(),
            store_generation: None,
            config_generation: None,
            disabled_apps: Vec::new(),
            foreground: Foreground::default(),
            foreground_disabled: false,
            caps_lock,
            was_enabled: false,
        });
    });
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));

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
                    state.matcher.reset();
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
        if !self.shared.enabled.load(std::sync::atomic::Ordering::Relaxed) {
            self.was_enabled = false;
            return;
        }
        if !self.was_enabled {
            self.was_enabled = true;
            self.matcher.reset();
        }
        self.refresh_config();
        self.refresh_keywords();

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
        if hwnd != self.foreground.hwnd {
            self.foreground = foreground();
            self.foreground_disabled = self.app_disabled(&self.foreground.exe);
            self.matcher.reset();
        }
        if self.foreground_disabled {
            return;
        }

        let ctrl = key_down(VK_CONTROL);
        let alt = key_down(VK_MENU) || info.flags.0 & LLKHF_ALTDOWN.0 != 0;
        let win = key_down(VK_LWIN) || key_down(VK_RWIN);
        // AltGr arrives as right Alt plus a synthetic left Ctrl: that is typing, not a chord.
        let alt_gr = ctrl && key_down(VK_RMENU);
        if win || (!alt_gr && (ctrl || alt)) {
            self.matcher.reset();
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
            if let Some(expansion) = self.matcher.feed(input) {
                let job = Job {
                    keyword: expansion.keyword,
                    delete_chars: expansion.delete_chars,
                    restore_delimiter: expansion.restore_delimiter,
                    hwnd: self.foreground.hwnd,
                };
                if self.jobs.send(job).is_err() {
                    log::warn!("snippets: expansion worker is gone");
                }
                self.matcher.reset();
            }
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
        let layout = unsafe { GetKeyboardLayout(self.foreground.thread_id) };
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

    fn refresh_config(&mut self) {
        let generation = self.shared.config_generation.load(std::sync::atomic::Ordering::Acquire);
        if self.config_generation == Some(generation) {
            return;
        }
        self.config_generation = Some(generation);
        let config = self.shared.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.matcher.set_config(config.matcher_config());
        self.disabled_apps = config.disabled_apps.iter().map(|a| normalize_exe(a)).collect();
        self.foreground_disabled = self.app_disabled(&self.foreground.exe);
    }

    fn refresh_keywords(&mut self) {
        let generation = self.shared.store.generation();
        if self.store_generation == Some(generation) {
            return;
        }
        self.store_generation = Some(generation);
        self.matcher.set_keywords(self.shared.store.keywords().into_iter().map(|(k, _)| k));
    }

    fn app_disabled(&self, exe: &str) -> bool {
        !exe.is_empty() && self.disabled_apps.iter().any(|d| *d == normalize_exe(exe))
    }
}

/// Lower-case file name with `.exe` appended when missing.
pub(super) fn normalize_exe(name: &str) -> String {
    let name = name.trim().rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    if name.is_empty() || name.ends_with(".exe") { name } else { format!("{name}.exe") }
}

// ---------------------------------------------------------------------------------------------
// Injection
// ---------------------------------------------------------------------------------------------

/// How the text was delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertMethod {
    /// `SendInput` with `KEYEVENTF_UNICODE` events, one per UTF-16 unit.
    Unicode,
    /// Set the clipboard and sent Ctrl+V, then restored the previous clipboard text.
    Clipboard,
}

/// Timing and routing knobs for text injection ([`paste_text`](super::paste_text) and the expander).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectOptions {
    /// Pause after each batch of keys so slow applications keep up.
    pub key_delay: Duration,
    /// Text with at least this many characters (or any line break / tab) goes through the clipboard.
    pub unicode_limit: usize,
    /// How long to wait after Ctrl+V before restoring the previous clipboard text.
    pub clipboard_restore_delay: Duration,
}

impl Default for InjectOptions {
    fn default() -> Self {
        Self {
            key_delay: Duration::from_millis(5),
            unicode_limit: 200,
            clipboard_restore_delay: Duration::from_millis(400),
        }
    }
}

/// True when `text` should be typed as Unicode key events rather than pasted.
pub fn use_unicode(text: &str, limit: usize) -> bool {
    !text.contains(['\n', '\r', '\t']) && text.chars().count() < limit
}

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
pub fn inject(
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
    fn unicode_routing() {
        assert!(use_unicode("short", 200));
        assert!(!use_unicode("two\nlines", 200));
        assert!(!use_unicode("tab\there", 200));
        assert!(!use_unicode("cr\rhere", 200));
        assert!(!use_unicode(&"x".repeat(200), 200));
        assert!(use_unicode(&"x".repeat(199), 200));
        assert!(use_unicode(&"😀".repeat(199), 200), "counts chars, not bytes or units");
        assert!(use_unicode("", 1));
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
    }

    #[test]
    fn foreground_query_is_safe_to_call() {
        // Read-only: no hooks, no input, no clipboard.
        let fg = foreground();
        assert!(fg.exe.is_empty() || fg.exe.contains('.') || !fg.exe.contains('\\'));
        let _ = current_process_elevated();
        assert_eq!(current_process_elevated(), current_process_elevated());
    }

    #[test]
    fn inject_options_default() {
        let o = InjectOptions::default();
        assert_eq!(o.unicode_limit, 200);
        assert_eq!(o.clipboard_restore_delay, Duration::from_millis(400));
    }
}
