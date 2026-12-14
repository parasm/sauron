# sauron-desktop

Switch Windows, window management and virtual desktops for the Sauron launcher.
Windows 10 21H2+ / 11, per-user, no admin, no UI dependencies. Standalone crate
(not a workspace member); `windows = "0.62"` and `log` are the only dependencies.

```
cargo test   --manifest-path crates/desktop/Cargo.toml
cargo clippy --manifest-path crates/desktop/Cargo.toml --all-targets -- -D warnings
cargo doc    --manifest-path crates/desktop/Cargo.toml --no-deps --open
```

Window handles cross the API as `isize` (`HWND.0 as isize`) so the host need not share
the `windows` crate version. All rectangles are **physical pixels in virtual-screen
space** (negative on displays left of / above the primary one); `Rect` is half-open like a
Win32 `RECT`. Images are straight (unpremultiplied) RGBA `(width, height, Vec<u8>)`.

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
pub fn close(hwnd: isize) -> Result<()>;           // posts WM_CLOSE
pub fn minimize(hwnd: isize) -> Result<()>;
pub fn toggle_maximize(hwnd: isize) -> Result<()>; // Err(NotApplicable) without WS_MAXIMIZEBOX
```

`list_windows` returns what Alt+Tab shows: visible, titled, not `WS_EX_TOOLWINDOW`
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

// Pure geometry (unit-tested, no Win32):
pub fn target_rect(work_area: Rect, layout: Layout, gap_px: i32, current: Rect, ctx: &LayoutContext) -> Option<Rect>;
pub fn frame_insets(outer: Rect, visible: Rect) -> Insets;
pub fn outer_from_visible(visible: Rect, insets: Insets) -> Rect;
pub fn scale_gap(gap_logical: i32, dpi: u32) -> i32;
pub fn move_to_display(rect: Rect, from: Rect, to: Rect) -> Rect;
pub fn adjacent_display(count: usize, current: usize, forward: bool) -> Option<usize>;
pub fn display_for_rect(displays: &[Rect], r: Rect) -> Option<usize>;
pub fn reanchor(target: Rect, width: i32, height: i32, work: Rect) -> Rect;
```

`apply_layout` works on the window's display's *work area* (taskbar excluded). It
restores maximized/minimized windows first (`SW_RESTORE`), measures the invisible resize
borders (`GetWindowRect` vs `DWMWA_EXTENDED_FRAME_BOUNDS`, with the calling thread
temporarily Per-Monitor-V2 DPI aware so both are physical pixels) and offsets the
`SetWindowPos` call so the *visible* edges land exactly on the grid and gaps are exact. Gaps
are logical pixels scaled by the display's DPI. Thirds/fourths split along the long axis
(rows on portrait displays). After moving it re-measures and corrects once (frame changes
when crossing to a display with another DPI) and, if the window refuses the size
(min/max tracking size), re-anchors it to the same edge/centre at the size it accepted.

* **Cycling:** repeating `LeftHalf`/`RightHalf` on the same window within `CYCLE_WINDOW`
  (1.5 s), while the window has not moved, cycles ½ → ⅔ → ⅓ (`opts.cycle`).
* **Displays:** `NextDisplay`/`PreviousDisplay` map the window's relative position and
  size proportionally onto the next display in left-to-right order (wrapping);
  `Err(NotApplicable)` with one display.
* **Restore:** the first time Sauron moves a window it records the visible rect (and
  whether it was maximized); `Layout::Restore` returns there (re-maximizing if needed) and
  forgets the window. `Err(NothingToRestore)` otherwise. History is per process, in
  memory, keyed by HWND.
* `Maximize` fills the work area minus gaps; it is not the OS maximized state (use
  `toggle_maximize` for that).

### Virtual desktops

```rust
pub enum Direction { Left, Right }
pub fn switch_desktop(direction: Direction) -> Result<()>;  // Win+Ctrl+Left/Right
pub fn new_desktop() -> Result<()>;                         // Win+Ctrl+D
pub fn close_desktop() -> Result<()>;                       // Win+Ctrl+F4
pub fn desktops() -> Option<(usize /* count */, usize /* current index */)>;
pub const MODIFIER_RELEASE_TIMEOUT: Duration;  // 500 ms
pub const INJECTED_INPUT_MARKER: usize;        // dwExtraInfo on every key event we inject
```

Switching/creating/closing uses `SendInput` of the shell's own shortcuts: the only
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

## Integration notes

* **Capture the target first.** When the hotkey fires, call `foreground_window()` *before*
  showing Sauron's window and keep that HWND; layouts and `toggle_maximize` must target it,
  not Sauron. Pass Sauron's own HWND as `exclude` to `list_windows`.
* **Hide Sauron before acting.** Hide/minimize the launcher, then `activate`/`apply_layout`.
  `activate` relies on the caller being the foreground process (which the launcher is, right
  after the user pressed Enter), with `AttachThreadInput` and an Alt-tap as fallbacks.
* **Threads.** Everything is synchronous and thread-agnostic. `list_windows` and the icon
  fallback initialise COM (STA) on the calling thread if it is not already initialised, so
  calling them from the egui thread (already STA) is fine. Fetch icons lazily per visible
  row, off the UI thread if you like; `window_icon_rgba` can take up to 50 ms for a slow
  window and ~1 ms for a normal one.
* **Latency.** `list_windows` costs ~0.1 ms per listed window once application names are
  cached (first call adds ~1 ms per distinct executable for the version-info read).
  Measured on the dev machine: 8 windows, 8.5 ms cold, 0.8 ms warm (debug build).
* **Errors.** `Error::Win32` with access denied means an elevated window (UIPI); report
  "cannot move an elevated window". `Error::NotResponding` means the app is hung; offer
  `close` (posted, so it still works) or nothing.
* **Store/UWP icons.** `window_icon_rgba` yields the generic frame-host icon for UWP
  windows; prefer the AppsFolder icon from the launcher's app index (match on
  `exe_path`/AUMID) when available.
* **Rects for the UI.** `Monitor::dpi`/`scale()` convert physical to logical pixels if the UI
  wants to draw previews.

## Tests

`cargo test` runs 65 read-only tests: geometry (grids, exact gaps on many work areas incl.
negative coordinates and odd sizes, DPI gap scaling, cycling sequence and 1.5 s window,
display moves with 2–3 monitors, re-anchoring), the Alt+Tab filter and owner-chain walk
over synthetic trees, icon plane composition, registry GUID parsing, plus smoke tests that
enumerate windows/displays/desktops and print counts and timings only.

State-changing tests are `#[ignore]`d and launch their own Notepad window:

```
cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored layouts_on_notepad --nocapture
cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored activate_notepad
cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored desktop_round_trip   # switches desktops
```
