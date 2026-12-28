# sauron-desktop

Switch Windows, window management and virtual desktops for the Sauron launcher.
Windows 10 21H2+ / 11 and macOS 13+, per-user, no admin, no UI dependencies. Standalone crate
(not a workspace member). Dependencies: `log`; on Windows `windows = "0.62"`; on macOS
`sauron-mac`, `objc2-core-foundation` and `libc`.

```
cargo test   --manifest-path crates/desktop/Cargo.toml
cargo clippy --manifest-path crates/desktop/Cargo.toml --all-targets -- -D warnings
cargo doc    --manifest-path crates/desktop/Cargo.toml --no-deps --open
scripts/check-windows.sh desktop        # type-checks the Windows half from a Mac
```

The functions, their types and their meaning are the same on both systems:

| | Windows | macOS |
|---|---|---|
| Window handles (`isize`) | `HWND.0 as isize` | `CGWindowID`, or `-(process id)` for an app that is in front without a window |
| Coordinates | **physical pixels** in virtual-screen space | **points**, origin at the top left of the main display |
| `Monitor::dpi` | effective DPI | 96 × backing scale; for information only, points must not be scaled by it |
| Permission | none; elevated windows can't be moved | Accessibility, for whatever changes a window or presses keys |
| "Maximized" | a state of the window | fills the work area, or is in full screen |
| Virtual desktops | switch, create, close | Spaces: switch only |

Rects are negative on displays left of / above the primary one, and half-open like a Win32
`RECT`. Images are straight (unpremultiplied) RGBA `(width, height, Vec<u8>)`.

## Layout of the code

Shared, and tested on both systems: `geometry.rs` (pure), `layout.rs` (the layout engine: cycling,
gaps, restore history, re-anchoring), and the types in `monitor.rs`, `switcher.rs`, `vdesk.rs`.
`win/` and `mac/` hold the same set of functions for each system; the engine reaches windows
through its `Window` trait, which the tests implement with a pretend window.

## API

### Switch Windows

```rust
pub fn list_windows(exclude: Option<isize>) -> Vec<WindowInfo>;   // MRU first
pub struct WindowInfo {
    pub hwnd: isize, pub title: String, pub process_id: u32,
    pub exe_path: Option<PathBuf>, pub exe_name: String, pub app_name: String,
    pub is_minimized: bool, pub is_maximized: bool,
    pub monitor_index: usize, pub on_current_desktop: bool,
}
pub fn window_icon_rgba(hwnd: isize, size: u32) -> Option<RgbaImage>;  // RgbaImage = (u32, u32, Vec<u8>)
pub fn exe_icon_rgba(exe: &Path, size: u32) -> Option<RgbaImage>;

pub fn foreground_window() -> Option<isize>;
pub fn activate(hwnd: isize) -> Result<()>;        // restores if minimized; switches desktop if needed
pub fn close(hwnd: isize) -> Result<()>;           // WM_CLOSE / the close button
pub fn minimize(hwnd: isize) -> Result<()>;
pub fn toggle_maximize(hwnd: isize) -> Result<()>; // Err(NotApplicable) without WS_MAXIMIZEBOX / with a fixed size
```

**Windows.** `list_windows` returns what Alt+Tab shows: visible, titled, not `WS_EX_TOOLWINDOW`
(unless `WS_EX_APPWINDOW`), root of its owner chain (`GetAncestor(GA_ROOTOWNER)` +
`GetLastActivePopup` walk), not a shell window (`Progman`, `WorkerW`, taskbars). Cloaked
windows (`DWMWA_CLOAKED`) are skipped *unless* the documented
`IVirtualDesktopManager::IsWindowOnCurrentVirtualDesktop` says they live on another
desktop; those are included with `on_current_desktop == false`. Order is top-level
z-order, which is MRU order. `app_name` is the executable's `FileDescription` (cached per
exe for the life of the process), falling back to the exe stem. UWP windows hosted by
`ApplicationFrameHost` report the real app's process when its `CoreWindow` child is
present.

`window_icon_rgba` tries `WM_GETICON` (`ICON_BIG`, `ICON_SMALL2`; `SendMessageTimeoutW`
with `SMTO_ABORTIFHUNG`, 50 ms, never on a hung window), then the class icon
(`GCLP_HICON`/`GCLP_HICONSM`), then the exe's icon via the shell (`SHDefExtractIconW`,
`SHGetFileInfoW`). Icons smaller than `size` are re-fetched from their resource with
`CopyImage(LR_COPYFROMRESOURCE)`; larger ones are returned as is (check the dimensions
and downsample in the UI). Legacy mask-only icons and 32-bpp icons without alpha are
handled.

**macOS.** The window server's list is the basis: windows on the ordinary layer, not transparent,
not tiny, of apps with a Dock icon, front to back; Sauron's own never. Then every app is asked
through Accessibility, all at the same time and for 250 ms at most, so one that hangs costs a
quarter of a second and is listed with what is known without it. Its answer decides:

| | the app lists it | the app answered, but doesn't list it | no permission, or no answer |
|---|---|---|---|
| on the screen | listed | left out: a sheet, pop-over or toolbar | listed |
| minimized | listed, `is_minimized` | | left out: looks like a window an app keeps for later |
| app hidden (⌘H) | listed | left out | listed |
| on another Space | | listed, `on_current_desktop == false` | listed, likewise |
| closed, background tab | | left out | left out |

Minimized windows and those of hidden apps follow the visible ones, those on other Spaces come
last. `title` is the app's answer, else the window server's (needs Screen Recording), else the app's
name; the title of a window on another Space only comes with Screen Recording. `app_name` is the
name in the menu bar, in the user's language; `exe_name` is the one to compare and store (`Google
Chrome`, see `docs/MACOS.md`). Icons are the app's, exactly `size`×`size`.

`toggle_maximize` doesn't press the green button, which means full screen in most apps. It fills the
work area, and brings the window back to where it was before; if Sauron doesn't know (macOS
doesn't), to a reasonable size in the middle. Windows with a largest size and terminals, which grow
by whole characters, can't fill it exactly. So a window also counts as enlarged as long as it is
where `toggle_maximize` or `Layout::Maximize` (gaps included) has put it; `is_maximized` only says
whether it fills the work area. A window in full screen leaves it.

### Window management

```rust
pub enum Layout { LeftHalf, RightHalf, TopHalf, BottomHalf, FirstThird, CenterThird, LastThird,
    FirstTwoThirds, LastTwoThirds, TopLeftQuarter, TopRightQuarter, BottomLeftQuarter,
    BottomRightQuarter, FirstFourth, SecondFourth, ThirdFourth, LastFourth, Maximize,
    AlmostMaximize, MaximizeHeight, MaximizeWidth, Center, ReasonableSize, Restore,
    NextDisplay, PreviousDisplay, MoveUp, MoveDown, MoveLeft, MoveRight }
impl Layout { pub const ALL: [Layout; 30]; pub fn title(self) -> &'static str /* "Left Half" */;
              pub fn id(self) -> &'static str /* "left-half" */; pub fn from_id(&str) -> Option<Layout>; }

pub struct LayoutOptions { pub gap: i32 /* logical px */, pub cycle: bool }  // Default: 0, true
pub fn apply_layout(hwnd: isize, layout: Layout, opts: &LayoutOptions) -> Result<()>;
pub fn move_resize(hwnd: isize, visible: Rect) -> Result<()>;
pub fn window_bounds(hwnd: isize) -> Result<Bounds>;   // Bounds { outer, visible } + insets()
pub fn monitors() -> Vec<Monitor>;                     // left-to-right; rect, work_area, dpi, is_primary

// Pure geometry (unit-tested, no system calls):
pub fn target_rect(work_area: Rect, layout: Layout, gap_px: i32, current: Rect, ctx: &LayoutContext) -> Option<Rect>;
pub fn frame_insets(outer: Rect, visible: Rect) -> Insets;
pub fn outer_from_visible(visible: Rect, insets: Insets) -> Rect;
pub fn scale_gap(gap_logical: i32, dpi: u32) -> i32;   // dpi 96 on macOS, whatever Monitor::dpi says
pub fn move_to_display(rect: Rect, from: Rect, to: Rect) -> Rect;
pub fn adjacent_display(count: usize, current: usize, forward: bool) -> Option<usize>;
pub fn display_for_rect(displays: &[Rect], r: Rect) -> Option<usize>;
pub fn reanchor(target: Rect, width: i32, height: i32, work: Rect) -> Rect;
```

`apply_layout` works on the window's display's *work area* (without the taskbar, or menu bar and
Dock). It restores maximized/minimized windows first (`SW_RESTORE`), measures the invisible resize
borders (`GetWindowRect` vs `DWMWA_EXTENDED_FRAME_BOUNDS`, with the calling thread
temporarily Per-Monitor-V2 DPI aware so both are physical pixels) and offsets the
`SetWindowPos` call so the *visible* edges land exactly on the grid and gaps are exact. Gaps
are logical pixels scaled by the display's DPI. Thirds/fourths split along the long axis
(rows on portrait displays). After moving it re-measures and corrects once (frame changes
when crossing to a display with another DPI) and, if the window refuses the size
(min/max tracking size), re-anchors it to the same edge/centre at the size it accepted.

On macOS the same happens through Accessibility. There are no invisible borders, and gaps aren't
scaled, because points are logical pixels already. AppKit takes a point off windows that touch
the bottom edge of the screen.

* **Cycling:** repeating `LeftHalf`/`RightHalf` on the same window within `CYCLE_WINDOW`
  (1.5 s), while the window has not moved, cycles ½ → ⅔ → ⅓ (`opts.cycle`).
* **Displays:** `NextDisplay`/`PreviousDisplay` map the window's relative position and
  size proportionally onto the next display in left-to-right order (wrapping);
  `Err(NotApplicable)` with one display.
* **Restore:** the first time Sauron moves a window it records the visible rect (and
  whether it was maximized); `Layout::Restore` returns there (re-maximizing if needed) and
  then forgets the window. If that fails, say because the app is busy, it can be tried again.
  `Err(NothingToRestore)` for windows Sauron hasn't moved. History is per process, in memory,
  keyed by window handle.
* `Maximize` fills the work area minus gaps; it is not the OS maximized state (use
  `toggle_maximize` for that; on macOS, which has no such state, the two differ only in the gap).
* **Full screen (macOS)** plays the part of "maximized": the window leaves full screen first, the
  call waits until macOS has finished animating that (about a second, 2.5 s at most), and `Restore`
  returns to full screen.

### Virtual desktops

```rust
pub enum Direction { Left, Right }
pub fn switch_desktop(direction: Direction) -> Result<()>;  // Win+Ctrl+Left/Right; ⌃←/⌃→
pub fn new_desktop() -> Result<()>;                         // Win+Ctrl+D; Err(Unsupported) on macOS
pub fn close_desktop() -> Result<()>;                       // Win+Ctrl+F4; Err(Unsupported) on macOS
pub fn desktops() -> Option<(usize /* count */, usize /* current index */)>;
pub const MODIFIER_RELEASE_TIMEOUT: Duration;  // 500 ms
pub const INJECTED_INPUT_MARKER: usize;        // on every key event we inject: dwExtraInfo / kCGEventSourceUserData
```

**Windows.** Switching/creating/closing uses `SendInput` of the shell's own shortcuts: the only
documented way. Because these are usually invoked from a global hotkey, the user's own
modifier keys are probably still down; the call polls `GetAsyncKeyState` until all
modifiers are up (≤ `MODIFIER_RELEASE_TIMEOUT`), force-releases any still held, then taps
Win+Ctrl+key in one `SendInput` call. It may therefore block for up to ~0.5 s; call it off
the UI thread or accept the pause. A low-level keyboard hook in the host can recognise our
events by `dwExtraInfo == INJECTED_INPUT_MARKER`.

`desktops()` reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops`
(`VirtualDesktopIDs` = concatenated 16-byte GUIDs, `CurrentVirtualDesktop`) and Windows 10's
per-session `...\Explorer\SessionInfo\<session>\VirtualDesktops\CurrentVirtualDesktop`. No
list means one desktop.

**Moving windows between desktops is out of scope.** The documented
`IVirtualDesktopManager::MoveWindowToDesktop` only accepts windows of the calling process;
moving other apps' windows needs the undocumented `IVirtualDesktopManagerInternal`, whose
IID and vtable change between Windows builds and would break on updates.

**macOS** has no API for Spaces at all, so `switch_desktop` presses the user's shortcut from System
Settings → Keyboard → Keyboard Shortcuts → Mission Control, after the same wait for modifier keys.
If that shortcut is turned off, it returns an error that says where to turn it on, because the keys
would go to the app in front instead. The same goes for a shortcut that contains the Globe key, which
Sauron can't press (arrow and function keys work: they set its flag by themselves). Adding and closing Spaces only works with the mouse in Mission
Control. `desktops()` counts the Spaces of the display with the keyboard focus; each window in full
screen is one, as it is when switching.

### Errors

`InvalidWindow`, `NotResponding`, `ForegroundDenied`, `NothingToRestore`, `NotApplicable` and
`InputBlocked` exist on both systems. `Win32(windows::core::Error)` is Windows only. macOS has
`PermissionNeeded` ("Allow Sauron under System Settings → Privacy & Security → Accessibility"),
`Unsupported(&'static str)` with the reason, and `Mac(sauron_mac::Error)`. All messages are for the
user.

## Integration notes

* **Capture the target first.** When the hotkey fires, call `foreground_window()` *before*
  showing Sauron's window and keep that handle; layouts and `toggle_maximize` must target it,
  not Sauron. Pass Sauron's own HWND as `exclude` to `list_windows` (macOS leaves out all of
  Sauron's windows by itself).
* **Hide Sauron before acting.** Hide/minimize the launcher, then `activate`/`apply_layout`.
  `activate` relies on the caller being the foreground process (which the launcher is, right
  after the user pressed Enter), with `AttachThreadInput` and an Alt-tap as fallbacks. On macOS
  handing over the front works while Sauron still has it; from the background it needs Accessibility.
* **Threads.** Everything is synchronous and thread-agnostic.
  * *Windows:* `list_windows` and the icon fallback initialise COM (STA) on the calling thread if
    it is not already initialised, so calling them from the egui thread (already STA) is fine.
    Fetch icons lazily per visible row, off the UI thread if you like; `window_icon_rgba` can take
    up to 50 ms for a slow window and ~1 ms for a normal one.
  * *macOS:* `activate`, `close`, `minimize`, `toggle_maximize`, `apply_layout` and `move_resize`
    wait for the other app: a few milliseconds normally, 0.5 s per request if it hangs, and as long
    as the animation takes for windows that are minimized (0.6 s) or in full screen (about 1 s).
    Prefer a worker thread.
* **Latency.** Windows: `list_windows` costs ~0.1 ms per listed window once application names are
  cached (first call adds ~1 ms per distinct executable for the version-info read).
  Measured on the dev machine: 8 windows, 8.5 ms cold, 0.8 ms warm (debug build). macOS: 15 to 30 ms
  (107 windows known to the system, 5 listed, debug build, without Accessibility), nearly all of it
  the window server's; with Accessibility the slowest app's answer comes on top (250 ms at most). A
  layout takes 1 to 5 ms (measured on a window of the test's own).
* **Errors.** `Error::Win32` with access denied means an elevated window (UIPI); report
  "cannot move an elevated window". `Error::NotResponding` means the app is hung; offer
  `close` (posted on Windows, so it still works there) or nothing. On `Error::PermissionNeeded`
  offer to open System Settings (`sauron_mac::permissions`).
* **Store/UWP icons.** `window_icon_rgba` yields the generic frame-host icon for UWP
  windows; prefer the AppsFolder icon from the launcher's app index (match on
  `exe_path`/AUMID) when available.
* **Rects for the UI.** On Windows `Monitor::dpi`/`scale()` convert physical to logical pixels if
  the UI wants to draw previews; on macOS rects are logical already.

## Undocumented functions (macOS)

Which Space a window is on, how many there are, and which keys switch between them is only known to
private functions of the window server (`CGSCopySpacesForWindows`, `CGSCopyManagedDisplaySpaces`,
`CGSGetActiveSpace`, `CGSGetSymbolicHotKeyValue`, `CGSIsSymbolicHotKeyEnabled`). All of them only
read. They are looked up at run time; without them windows on other Spaces aren't listed,
`desktops()` is `None`, and `switch_desktop` presses ⌃← or ⌃→.

## Tests

`cargo test` changes nothing the user can see: geometry (grids, exact gaps on many work areas incl.
negative coordinates and odd sizes, DPI gap scaling, cycling sequence and 1.5 s window,
display moves with 2–3 monitors, re-anchoring), the layout engine on a pretend window, plus smoke
tests that enumerate windows/displays/desktops and print counts and timings only. On Windows also
the Alt+Tab filter and owner-chain walk over synthetic trees, icon plane composition and registry
GUID parsing; on macOS the rules for listing windows, apps that hang, and the window server's
answers about Spaces.

On macOS `tests/own_window.rs` also runs all layouts, cycling, restore, maximizing and closing on
real windows: its own, which need no permission and are invisible. Some have a smallest, largest or
fixed size, or grow in steps like a terminal.

State-changing tests are `#[ignore]`d. On Windows they launch their own Notepad window:

```
cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored layouts_on_notepad --nocapture
cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored activate_notepad
cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored desktop_round_trip   # switches desktops
```

On macOS:

```
cargo test --manifest-path crates/desktop/Cargo.toml --test own_window -- --ignored minimized    # shows in the Dock briefly
cargo test --manifest-path crates/desktop/Cargo.toml --test own_window -- --ignored full_screen  # takes over the screen for some seconds
cargo test --manifest-path crates/desktop/Cargo.toml --lib -- --ignored desktop_round_trip       # switches Spaces; needs Accessibility
```

`own_window` has a harness of its own. It takes `--skip`, `--exact` and `--list` like the usual one and
refuses options it doesn't know, so excluded tests really don't run.
