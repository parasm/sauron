//! Switch Windows: the set of windows Alt+Tab shows, most recently used first.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GA_ROOTOWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetLastActivePopup,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    IsZoomed, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::monitor::{Monitor, monitor_of, monitors};
use crate::sys::{DpiGuard, from_hwnd, virtual_desktop_manager, wide};

/// A top-level window as shown by Switch Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    /// `HWND` as an integer. Pass it back to [`crate::activate`], [`crate::apply_layout`] etc.
    pub hwnd: isize,
    /// Window title (never empty).
    pub title: String,
    /// Owning process. For Store/UWP apps this is the app's own process when it can be
    /// found, not `ApplicationFrameHost.exe`.
    pub process_id: u32,
    /// Full path of the executable, if the process could be opened.
    pub exe_path: Option<PathBuf>,
    /// File name of the executable, e.g. `Code.exe` (empty if unknown).
    pub exe_name: String,
    /// Friendly application name: the executable's `FileDescription` version string when
    /// present, else the executable's stem, else the window class.
    pub app_name: String,
    pub is_minimized: bool,
    pub is_maximized: bool,
    /// Index into [`crate::monitors`] of the display the window is on.
    pub monitor_index: usize,
    /// False for windows that live on another virtual desktop. Activating such a window
    /// switches to its desktop.
    pub on_current_desktop: bool,
}

/// Facts about one window, gathered by Win32 and judged by [`alt_tab_filter`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Candidate<'a> {
    pub visible: bool,
    /// `WS_EX_*` bits.
    pub ex_style: u32,
    /// `DWMWA_CLOAKED` value (0 = not cloaked).
    pub cloaked: u32,
    /// Result of [`alt_tab_root`] `== hwnd`.
    pub is_alt_tab_root: bool,
    pub has_title: bool,
    pub class: &'a str,
    /// `IsWindowOnCurrentVirtualDesktop`; `None` when it could not be asked.
    pub on_current_desktop: Option<bool>,
}

/// Shell windows that are visible, titled root owners but never appear in Alt+Tab.
const EXCLUDED_CLASSES: &[&str] = &[
    "Progman",                   // "Program Manager" (the desktop)
    "WorkerW",                   // desktop wallpaper hosts
    "Shell_TrayWnd",             // taskbar
    "Shell_SecondaryTrayWnd",    // taskbar on other monitors
    "Windows.UI.Core.CoreWindow", // bare UWP core windows (search, input experience)
];

/// The Alt+Tab filter as a pure decision. Returns `Some(on_current_desktop)` for windows to
/// list, `None` for windows to skip.
///
/// Rules, in order: must be visible; `WS_EX_TOOLWINDOW` is skipped unless `WS_EX_APPWINDOW`
/// is also set; must have a title; shell classes are skipped; must be the root of its owner
/// chain (see [`alt_tab_root`]); a cloaked window is kept only when it is cloaked *because*
/// it lives on another virtual desktop, i.e. the shell says it is not on the current one.
pub(crate) fn alt_tab_filter(c: &Candidate<'_>) -> Option<bool> {
    if !c.visible || !c.has_title || !c.is_alt_tab_root {
        return None;
    }
    if c.ex_style & WS_EX_TOOLWINDOW.0 != 0 && c.ex_style & WS_EX_APPWINDOW.0 == 0 {
        return None;
    }
    if EXCLUDED_CLASSES.contains(&c.class) {
        return None;
    }
    if c.cloaked != 0 {
        return match c.on_current_desktop {
            Some(false) => Some(false),
            _ => None,
        };
    }
    Some(true)
}

/// The window Alt+Tab would list for `hwnd`'s owner chain (Raymond Chen's algorithm): start
/// at the root owner and follow `GetLastActivePopup` while the popups are invisible. `hwnd`
/// is listed iff this returns `hwnd`.
///
/// In effect an application is represented by its root owner: owned dialogs are never
/// listed (activating the owner brings them along), and a visible window whose owner is
/// hidden is not listed either (the "hidden owner" trick that also keeps it off the
/// taskbar). One deviation: if the walk ends on an invisible popup (a dialog that was
/// shown and then hidden), the canonical algorithm lists nothing for the whole chain; we
/// list the root owner instead so applications never vanish from the switcher.
pub(crate) fn alt_tab_root<H: Copy + PartialEq>(
    hwnd: H,
    root_owner: impl Fn(H) -> H,
    last_active_popup: impl Fn(H) -> H,
    visible: impl Fn(H) -> bool,
) -> H {
    let root = root_owner(hwnd);
    let mut walk = root;
    for _ in 0..64 {
        let next = last_active_popup(walk);
        if next == walk || visible(next) {
            break;
        }
        walk = next;
    }
    if visible(walk) { walk } else { root }
}

/// Lists the windows Alt+Tab would show, most recently used first (top-level z-order).
/// Windows on other virtual desktops are included with `on_current_desktop == false`.
///
/// `exclude` is a window to leave out, normally the caller's own. Takes a few milliseconds
/// for dozens of windows; application names are cached per executable, so the first call
/// is the slowest.
pub fn list_windows(exclude: Option<isize>) -> Vec<WindowInfo> {
    let _dpi = DpiGuard::per_monitor_v2();
    let handles = enum_top_level();
    let displays = monitors();
    let vdm = virtual_desktop_manager();
    let mut exe_by_pid: HashMap<u32, Option<PathBuf>> = HashMap::new();
    let mut out = Vec::with_capacity(32);
    let mut class_buf = [0u16; 256];
    let mut title_buf: Vec<u16> = Vec::with_capacity(256);

    for hwnd in handles {
        if Some(from_hwnd(hwnd)) == exclude {
            continue;
        }
        unsafe {
            // Cheapest checks first; EnumWindows returns hundreds of invisible windows.
            if !IsWindowVisible(hwnd).as_bool() {
                continue;
            }
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if ex_style & WS_EX_TOOLWINDOW.0 != 0 && ex_style & WS_EX_APPWINDOW.0 == 0 {
                continue;
            }
            let title_len = GetWindowTextLengthW(hwnd);
            if title_len <= 0 {
                continue;
            }
            let class = {
                let n = GetClassNameW(hwnd, &mut class_buf).max(0) as usize;
                String::from_utf16_lossy(&class_buf[..n])
            };
            let cloaked = cloaked_state(hwnd);
            let on_current_desktop = if cloaked == 0 {
                Some(true)
            } else {
                vdm.as_ref().and_then(|v| v.IsWindowOnCurrentVirtualDesktop(hwnd).ok()).map(|b| b.as_bool())
            };
            let is_alt_tab_root = alt_tab_root(
                hwnd,
                |h| GetAncestor(h, GA_ROOTOWNER),
                |h| GetLastActivePopup(h),
                |h| IsWindowVisible(h).as_bool(),
            ) == hwnd;
            let candidate = Candidate {
                visible: true,
                ex_style,
                cloaked,
                is_alt_tab_root,
                has_title: true,
                class: &class,
                on_current_desktop,
            };
            let Some(on_current_desktop) = alt_tab_filter(&candidate) else { continue };

            title_buf.resize(title_len as usize + 1, 0);
            let n = GetWindowTextW(hwnd, &mut title_buf).max(0) as usize;
            let title = String::from_utf16_lossy(&title_buf[..n]);
            if title.trim().is_empty() {
                continue;
            }

            let process_id = window_process_id(hwnd, &class);
            let exe_path = exe_by_pid.entry(process_id).or_insert_with(|| process_exe_path(process_id)).clone();
            let exe_name = exe_path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
            let app_name = exe_path
                .as_deref()
                .map(app_name_for)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| class.clone());

            out.push(WindowInfo {
                hwnd: from_hwnd(hwnd),
                title,
                process_id,
                exe_path,
                exe_name: exe_name.unwrap_or_default(),
                app_name,
                is_minimized: IsIconic(hwnd).as_bool(),
                is_maximized: IsZoomed(hwnd).as_bool(),
                monitor_index: monitor_index_of(&displays, hwnd),
                on_current_desktop,
            });
        }
    }
    out
}

unsafe extern "system" fn push_hwnd(hwnd: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the `Vec<HWND>` pointer passed by `enum_top_level`.
    unsafe { &mut *(lp.0 as *mut Vec<HWND>) }.push(hwnd);
    BOOL(1)
}

fn enum_top_level() -> Vec<HWND> {
    let mut v: Vec<HWND> = Vec::with_capacity(512);
    unsafe {
        let _ = EnumWindows(Some(push_hwnd), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn cloaked_state(hwnd: HWND) -> u32 {
    let mut cloaked = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
    }
    cloaked
}

fn monitor_index_of(displays: &[Monitor], hwnd: HWND) -> usize {
    monitor_of(displays, hwnd).map_or(0, |m| m.index)
}

/// Process that owns the window. Store/UWP windows are hosted by `ApplicationFrameHost`;
/// their real process owns the `Windows.UI.Core.CoreWindow` child.
pub(crate) fn window_process_id(hwnd: HWND, class: &str) -> u32 {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if class == "ApplicationFrameWindow" {
            let core = wide("Windows.UI.Core.CoreWindow");
            if let Ok(child) = FindWindowExW(Some(hwnd), None, PCWSTR(core.as_ptr()), PCWSTR::null())
                && !child.0.is_null()
            {
                let mut core_pid = 0u32;
                GetWindowThreadProcessId(child, Some(&mut core_pid));
                if core_pid != 0 {
                    return core_pid;
                }
            }
        }
        pid
    }
}

/// Window class name.
pub(crate) fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Full path of a process's executable (`PROCESS_QUERY_LIMITED_INFORMATION`, so it works
/// for most elevated processes too).
pub(crate) fn process_exe_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        ok.ok()?;
        (len > 0).then(|| PathBuf::from(OsString::from_wide(&buf[..len as usize])))
    }
}

/// Executable path of the window's process (UWP-aware).
pub(crate) fn window_exe_path(hwnd: HWND) -> Option<PathBuf> {
    let class = class_name(hwnd);
    process_exe_path(window_process_id(hwnd, &class))
}

fn app_name_cache() -> &'static Mutex<HashMap<PathBuf, String>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, String>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Friendly name for an executable: its `FileDescription`, else its stem. Cached per path
/// for the life of the process (version resources do not change while a program runs).
pub(crate) fn app_name_for(exe: &Path) -> String {
    if let Ok(cache) = app_name_cache().lock()
        && let Some(name) = cache.get(exe)
    {
        return name.clone();
    }
    let name = file_description(exe)
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
    if let Ok(mut cache) = app_name_cache().lock() {
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(exe.to_path_buf(), name.clone());
    }
    name
}

/// `FileDescription` from the executable's version resource, trying the resource's own
/// translations first, then the usual US-English code pages.
fn file_description(exe: &Path) -> Option<String> {
    let path = wide(exe);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, size, data.as_mut_ptr() as *mut _).ok()?;

        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let mut translations: Vec<(u16, u16)> = Vec::with_capacity(4);
        let query = wide("\\VarFileInfo\\Translation");
        if VerQueryValueW(data.as_ptr() as *const _, PCWSTR(query.as_ptr()), &mut ptr, &mut len).as_bool() && len >= 4 {
            let words = std::slice::from_raw_parts(ptr as *const u16, (len / 2) as usize);
            translations.extend(words.as_chunks::<2>().0.iter().map(|c| (c[0], c[1])));
        }
        translations.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);

        for (lang, cp) in translations {
            let sub = wide(format!("\\StringFileInfo\\{lang:04X}{cp:04X}\\FileDescription"));
            ptr = std::ptr::null_mut();
            len = 0;
            if VerQueryValueW(data.as_ptr() as *const _, PCWSTR(sub.as_ptr()), &mut ptr, &mut len).as_bool()
                && !ptr.is_null()
                && len > 1
            {
                let chars = std::slice::from_raw_parts(ptr as *const u16, len as usize);
                let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
                let s = String::from_utf16_lossy(&chars[..end]).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const TOOL: u32 = WS_EX_TOOLWINDOW.0;
    const APP: u32 = WS_EX_APPWINDOW.0;

    fn ok() -> Candidate<'static> {
        Candidate {
            visible: true,
            ex_style: 0,
            cloaked: 0,
            is_alt_tab_root: true,
            has_title: true,
            class: "Chrome_WidgetWin_1",
            on_current_desktop: Some(true),
        }
    }

    #[test]
    fn filter_accepts_plain_window() {
        assert_eq!(alt_tab_filter(&ok()), Some(true));
    }

    #[test]
    fn filter_rejects_invisible_untitled_and_non_roots() {
        assert_eq!(alt_tab_filter(&Candidate { visible: false, ..ok() }), None);
        assert_eq!(alt_tab_filter(&Candidate { has_title: false, ..ok() }), None);
        assert_eq!(alt_tab_filter(&Candidate { is_alt_tab_root: false, ..ok() }), None);
    }

    #[test]
    fn filter_tool_windows_need_appwindow() {
        assert_eq!(alt_tab_filter(&Candidate { ex_style: TOOL, ..ok() }), None);
        assert_eq!(alt_tab_filter(&Candidate { ex_style: TOOL | APP, ..ok() }), Some(true));
        assert_eq!(alt_tab_filter(&Candidate { ex_style: APP, ..ok() }), Some(true));
    }

    #[test]
    fn filter_shell_classes() {
        for class in EXCLUDED_CLASSES {
            assert_eq!(alt_tab_filter(&Candidate { class, ..ok() }), None, "{class}");
        }
        assert_eq!(alt_tab_filter(&Candidate { class: "ApplicationFrameWindow", ..ok() }), Some(true));
    }

    #[test]
    fn filter_cloaked_windows_only_when_on_other_desktop() {
        let other = Candidate { cloaked: 2, on_current_desktop: Some(false), ..ok() };
        assert_eq!(alt_tab_filter(&other), Some(false), "shell-cloaked on another desktop");
        let here = Candidate { cloaked: 2, on_current_desktop: Some(true), ..ok() };
        assert_eq!(alt_tab_filter(&here), None, "cloaked but on this desktop = hidden UWP host");
        let unknown = Candidate { cloaked: 1, on_current_desktop: None, ..ok() };
        assert_eq!(alt_tab_filter(&unknown), None);
        let uncloaked_other = Candidate { cloaked: 0, on_current_desktop: Some(false), ..ok() };
        assert_eq!(alt_tab_filter(&uncloaked_other), Some(true), "uncloaked is always on the current desktop");
    }

    /// Synthetic owner tree: `owner[h]` is the owner of `h`, `popup[h]` is GetLastActivePopup.
    struct Tree {
        owner: HashMap<u32, u32>,
        popup: HashMap<u32, u32>,
        hidden: Vec<u32>,
    }

    impl Tree {
        fn root_owner(&self, mut h: u32) -> u32 {
            while let Some(&o) = self.owner.get(&h) {
                h = o;
            }
            h
        }
        fn lap(&self, h: u32) -> u32 {
            *self.popup.get(&h).unwrap_or(&h)
        }
        fn visible(&self, h: u32) -> bool {
            !self.hidden.contains(&h)
        }
        fn listed(&self, h: u32) -> bool {
            alt_tab_root(h, |x| self.root_owner(x), |x| self.lap(x), |x| self.visible(x)) == h
        }
    }

    #[test]
    fn owner_walk_plain_window() {
        let t = Tree { owner: HashMap::new(), popup: HashMap::new(), hidden: vec![] };
        assert!(t.listed(1));
    }

    #[test]
    fn owner_walk_visible_dialog_lists_owner_not_dialog() {
        // Main window 1 owns dialog 2, which is the last active popup.
        let t = Tree { owner: HashMap::from([(2, 1)]), popup: HashMap::from([(1, 2)]), hidden: vec![] };
        assert!(t.listed(1));
        assert!(!t.listed(2));
    }

    #[test]
    fn owner_walk_owned_window_without_popup_activity() {
        // 1 owns 2 but 1 itself was most recently active: only 1 listed.
        let t = Tree { owner: HashMap::from([(2, 1)]), popup: HashMap::new(), hidden: vec![] };
        assert!(t.listed(1));
        assert!(!t.listed(2));
    }

    #[test]
    fn owner_walk_through_hidden_popup_to_visible_dialog() {
        // 1 → hidden popup 2 → visible popup 3. The canonical walk stops at 2 (the window
        // whose popup is visible), but 2 is hidden, so Alt+Tab would show nothing for this
        // app; we list the root owner 1 instead.
        let t = Tree {
            owner: HashMap::from([(2, 1), (3, 2)]),
            popup: HashMap::from([(1, 2), (2, 3)]),
            hidden: vec![2],
        };
        assert!(t.listed(1));
        assert!(!t.listed(2));
        assert!(!t.listed(3));
        // Same chain with everything visible: the walk stops at once (1's popup is visible)
        // and the root is listed, exactly as the canonical algorithm says.
        let t = Tree { hidden: vec![], ..t };
        assert!(t.listed(1));
        assert!(!t.listed(2));
        assert!(!t.listed(3));
    }

    #[test]
    fn owner_walk_hidden_root_lists_nothing() {
        // The "hidden owner" trick: a visible window owned by a hidden one is kept out of
        // the taskbar and Alt+Tab, and so out of our list.
        let t = Tree { owner: HashMap::from([(2, 1)]), popup: HashMap::from([(1, 2)]), hidden: vec![1] };
        assert!(!t.listed(2));
        assert_eq!(alt_tab_root(2, |x| t.root_owner(x), |x| t.lap(x), |x| t.visible(x)), 1);
    }

    #[test]
    fn owner_walk_hidden_terminal_popup_falls_back_to_root() {
        // 1's last active popup 2 is hidden and owns nothing: canonical algorithm drops the
        // whole app; we keep the root.
        let t = Tree { owner: HashMap::from([(2, 1)]), popup: HashMap::from([(1, 2)]), hidden: vec![2] };
        assert!(t.listed(1));
        assert!(!t.listed(2));
    }

    #[test]
    fn owner_walk_deep_chain_and_cycles_terminate() {
        // Pathological: popup chain loops between hidden windows.
        let t = Tree {
            owner: HashMap::from([(2, 1), (3, 1)]),
            popup: HashMap::from([(1, 2), (2, 3), (3, 2)]),
            hidden: vec![2, 3],
        };
        assert!(t.listed(1));
        assert!(!t.listed(2) && !t.listed(3));
    }

    #[test]
    fn app_name_falls_back_to_stem_for_missing_file() {
        let p = Path::new(r"C:\definitely\missing\Weird-Tool.exe");
        assert_eq!(app_name_for(p), "Weird-Tool");
        assert_eq!(app_name_for(p), "Weird-Tool", "cached");
    }

    #[test]
    fn app_name_reads_file_description_of_a_system_exe() {
        let notepad = Path::new(r"C:\Windows\System32\notepad.exe");
        if !notepad.exists() {
            return;
        }
        let name = app_name_for(notepad);
        assert!(!name.is_empty());
        assert_ne!(name.to_lowercase(), "notepad.exe");
    }

    #[test]
    fn exe_path_of_current_process() {
        let p = process_exe_path(std::process::id()).expect("own process");
        assert!(p.is_absolute());
        assert_eq!(p.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref(), Some("exe"));
        assert_eq!(process_exe_path(0), None);
    }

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
        for w in &b {
            assert!(!w.title.is_empty());
            assert_ne!(w.hwnd, 0);
            assert!(!w.app_name.is_empty());
            if let Some(p) = &w.exe_path {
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
