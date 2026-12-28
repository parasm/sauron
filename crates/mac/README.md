# sauron-mac

The macOS plumbing shared by Sauron's feature crates and the app: permissions, processes and
apps, windows (window server and Accessibility), synthetic keys, icons, pasteboards, Keychain,
AppleScript, displays and the main thread. What `windows-rs` calls are to the Windows side, this
crate is to the Mac side, but with a safe API: no `unsafe`, no Objective-C types in signatures.

Standalone crate (not a workspace member), macOS 13+. On other systems it compiles to an empty
crate, so depend on it under the macOS target only:

```toml
[target.'cfg(target_os = "macos")'.dependencies]
sauron-mac = { path = "../mac" }
```

```sh
cargo test -j 2                 # leaves the user's apps, clipboard, Keychain and settings alone
cargo test -j 2 -- --ignored    # writes one item to the login Keychain, minimises a test window
```

Conventions (window handles, app names, coordinates, wording) are those of `docs/MACOS.md`.

## API

```rust
pub use error::{Error, Result};         // Error: Clone + Debug + PartialEq + Eq + Display + std::error::Error
pub use rect::Rect;                     // also as window::Rect

pub enum Error {
    NotTrusted,                         // Accessibility missing; the message says where to allow it
    NotFound, NotSupported(&'static str), Timeout,
    Ax(i32), Os(i32 /* errno > 0, OSStatus < 0 */, &'static str), Script(String),
}
pub struct Rect { pub x: f64, pub y: f64, pub width: f64, pub height: f64 }   // points, origin top left
impl Rect {                             // Copy + Default + PartialEq, From/Into CGRect
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self;
    pub fn right(&self) -> f64;  pub fn bottom(&self) -> f64;  pub fn center(&self) -> (f64, f64);
    pub fn contains(&self, x: f64, y: f64) -> bool;
    pub fn overlap(&self, other: &Rect) -> f64;                                // shared area
    pub fn is_close_to(&self, other: &Rect, tolerance: f64) -> bool;
}

pub mod permissions {                   // only the prompt_… functions ever show a dialog
    pub fn accessibility() -> bool;     pub fn prompt_accessibility() -> bool;
    pub fn input_monitoring() -> bool;  pub fn prompt_input_monitoring() -> bool;
    pub fn screen_recording() -> bool;  pub fn prompt_screen_recording() -> bool;
    pub enum Automation { Allowed, Denied, WouldAsk, NotRunning, Unknown }
    pub fn automation(bundle_id: &str) -> Automation;                          // may this app be scripted? <= 0.5 s
    pub enum Pane { Accessibility, ScreenRecording, Automation, FilesAndFolders, InputMonitoring }
    impl Pane { pub fn settings_url(self) -> &'static str; }
    pub fn open_settings(pane: Pane) -> Result<()>;
}

pub mod process {
    pub fn app_name_for_path(path: &Path) -> String;                           // outermost .app, else file name
    pub fn bundle_path(path: &Path) -> Option<PathBuf>;                        // the outermost .app
    pub fn same_app(a: &str, b: &str) -> bool;                                 // case, .app/.exe, paths, bundle ids
    pub struct Process {
        pub pid: i32, pub ppid: i32, pub uid: u32, pub path: Option<PathBuf>, pub name: String,
        pub started: Option<SystemTime>, pub resident_bytes: u64, pub cpu_time: Duration,
    }
    pub fn list() -> Vec<Process>;                                             // ~3.5 ms for 500 processes
    pub fn get(pid: i32) -> Option<Process>;
    pub fn exists(pid: i32) -> bool;
    pub fn is_root(pid: i32) -> bool;
    pub fn terminate(pid: i32) -> Result<()>;                                  // SIGTERM; refuses pid <= 1 and us
    pub fn kill(pid: i32) -> Result<()>;                                       // SIGKILL; same
}

pub mod app {
    pub struct RunningApp {
        pub pid: i32, pub name: String /* localised */, pub bundle_id: Option<String>,
        pub bundle_path: Option<PathBuf>, pub executable_path: Option<PathBuf>,
        pub is_regular: bool, pub is_hidden: bool,
    }
    impl RunningApp {
        pub fn app_name(&self) -> String;                                      // the name to compare and store
        pub fn is(&self, wanted: &str) -> bool;                                // name or bundle id
    }
    pub fn running() -> Vec<RunningApp>;
    pub fn by_pid(pid: i32) -> Option<RunningApp>;
    pub fn by_bundle_id(bundle_id: &str) -> Vec<RunningApp>;
    pub fn resolve_name(name: &str) -> String;                                 // com.tinyspeck.slackmacgap -> Slack
    pub fn bundle_id_for_path(path: &Path) -> Option<String>;
    pub fn frontmost_pid() -> Option<i32>;
    pub fn activate_pid(pid: i32) -> Result<()>;                               // waits until it is in front
    pub fn quit_pid(pid: i32) -> Result<()>;                                   // polite; the app may refuse
    pub fn hide_pid(pid: i32) -> Result<()>;
}

pub mod window {                        // handle: CGWindowID, or -(pid) for an app without a window
    pub struct CgWindow {
        pub id: u32, pub pid: i32, pub owner: String, pub title: Option<String> /* Screen Recording */,
        pub layer: i32, pub bounds: Rect, pub on_screen: bool, pub alpha: f64,
    }
    impl CgWindow { pub fn handle(&self) -> isize; pub fn is_ordinary(&self) -> bool; }
    pub fn list(all_spaces: bool) -> Vec<CgWindow>;                            // front to back
    pub fn get(id: u32) -> Option<CgWindow>;
    pub fn front() -> Option<isize>;                                           // call before showing Sauron
    pub fn front_is_fullscreen() -> bool;
    pub fn front_fullscreen() -> Option<isize>;        // the window behind it
    pub fn fills_a_display(handle: isize) -> bool;     // also on another Space
    pub fn activate(handle: isize) -> Result<()>;
    pub fn pid_of(handle: isize) -> Option<i32>;
    pub fn exists(handle: isize) -> bool;
    pub fn is_own(handle: isize) -> bool;

    pub struct AxWindow;                // Clone, not Send: keep the handle instead
    impl AxWindow {                     // every request waits at most 0.5 s
        pub fn find(handle: isize) -> Result<AxWindow>;
        pub fn for_pid(pid: i32) -> Result<Vec<AxWindow>>;
        pub fn pid(&self) -> i32;                      pub fn id(&self) -> Option<u32>;
        pub fn title(&self) -> Result<String>;
        pub fn role(&self) -> Result<String>;          pub fn subrole(&self) -> Result<String>;
        pub fn frame(&self) -> Result<Rect>;           pub fn set_frame(&self, frame: Rect) -> Result<()>;
        pub fn is_minimized(&self) -> Result<bool>;    pub fn set_minimized(&self, minimized: bool) -> Result<()>;
        pub fn is_fullscreen(&self) -> Result<bool>;   pub fn set_fullscreen(&self, fullscreen: bool) -> Result<()>;
        pub fn is_resizable(&self) -> Result<bool>;    pub fn is_movable(&self) -> Result<bool>;
        pub fn zoom(&self) -> Result<()>;  pub fn close(&self) -> Result<()>;  pub fn raise(&self) -> Result<()>;
    }
}

pub mod selection {
    pub fn selected_text(handle: Option<isize>) -> Result<Option<String>>;     // None: nothing, or the app won't say
}

pub mod keys {                          // posting needs Accessibility; every event carries EVENT_MARK
    pub const EVENT_MARK: i64;
    pub const A: u16;  /* X C V RETURN TAB SPACE DELETE ESCAPE KEYPAD_ENTER HOME PAGE_UP FORWARD_DELETE
                          END PAGE_DOWN LEFT RIGHT DOWN UP */
    pub struct Mods: u8 { CMD, SHIFT, OPTION, CONTROL }                        // bitflags
    pub fn keycode_for_char(c: char) -> Option<u16>;                           // on the user's layout
    pub fn layout_id() -> Option<String>;
    pub fn modifiers_down() -> Mods;
    pub fn wait_for_modifiers_up(timeout: Duration) -> bool;
    pub fn secure_input() -> bool;                                             // a password field is active
    pub fn tap(keycode: u16, mods: Mods) -> Result<()>;
    pub fn tap_char(c: char, mods: Mods) -> Result<()>;                        // tap_char('v', Mods::CMD)
    pub fn presses(keycode: u16, n: usize, delay: Duration) -> Result<()>;
    pub fn backspaces(n: usize, delay: Duration) -> Result<()>;
    pub fn type_text(text: &str) -> Result<()>;
    pub fn type_text_paced(text: &str, delay: Duration) -> Result<()>;
    pub enum MediaKey { PlayPause, Next, Previous, VolumeUp, VolumeDown, Mute }
    pub fn tap_media_key(key: MediaKey) -> Result<()>;
}

pub mod image {
    pub type Rgba = (u32, u32, Vec<u8>);                                       // straight alpha, sRGB
    pub fn icon_for_path(path: &Path, px: u32) -> Option<Rgba>;                // exactly px x px
    pub fn icon_for_pid(pid: i32, px: u32) -> Option<Rgba>;
    pub fn icon_for_extension(extension: &str, px: u32) -> Option<Rgba>;
    pub fn icon_for_folder(px: u32) -> Option<Rgba>;
    pub fn decode(data: &[u8], max_pixels: usize) -> Option<Rgba>;             // PNG, TIFF, JPEG, HEIC, ...
}

pub mod pasteboard {
    pub const UTF8_TEXT: &str;  /* HTML RTF PNG TIFF FILE_URL URL CONCEALED TRANSIENT AUTO_GENERATED SOURCE */
    pub const SNAPSHOT_MAX_BYTES: usize;                                       // 64 MiB
    pub struct Pasteboard;              // Send + Sync
    impl Pasteboard {
        pub fn general() -> Self;       pub fn unique() -> Self;               // unique: private, for tests
        pub fn change_count(&self) -> i64;
        pub fn read_access(&self) -> ReadAccess;
        pub fn types(&self) -> Vec<String>;  pub fn has_type(&self, uti: &str) -> bool;
        pub fn read_text(&self) -> Option<String>;
        pub fn read_data(&self, uti: &str) -> Option<Vec<u8>>;
        pub fn read_file_urls(&self) -> Vec<PathBuf>;
        // Writing replaces the contents and returns the new change count.
        pub fn write(&self, items: &[(&str, Vec<u8>)]) -> Result<i64>;         // one item, several types
        pub fn write_all<S: AsRef<str>, I: AsRef<[(S, Vec<u8>)]>>(&self, items: &[I]) -> Result<i64>;
        pub fn write_file_urls(&self, paths: &[PathBuf]) -> Result<i64>;
        pub fn write_text(&self, text: &str, concealed: bool) -> Result<i64>;
        pub fn clear(&self) -> i64;
        pub fn snapshot(&self) -> Snapshot;  pub fn snapshot_up_to(&self, max_bytes: usize) -> Snapshot;
        pub fn restore(&self, snapshot: Snapshot) -> Result<i64>;
    }
    pub enum ReadAccess { Default, Asks, Allowed, Denied }
    impl Snapshot {                     // Clone + PartialEq; Debug shows sizes only
        pub fn items(&self) -> &[Vec<(String, Vec<u8>)>];
        pub fn is_empty(&self) -> bool;  pub fn is_complete(&self) -> bool;
    }
}

pub mod keychain {                      // generic passwords in the login keychain
    pub fn set(service: &str, account: &str, secret: &[u8]) -> Result<()>;
    pub fn get(service: &str, account: &str) -> Result<Option<Vec<u8>>>;
    pub fn delete(service: &str, account: &str) -> Result<()>;
}

pub mod script {
    pub const NOT_AUTHORIZED: &str;     // the Error::Script message when Automation was refused
    pub fn run_applescript(source: &str, timeout: Duration) -> Result<String>;
    pub fn quote(text: &str) -> String; // the only way to put text into a script
}

pub mod display {
    pub struct Display {
        pub id: u32, pub index: usize, pub frame: Rect, pub visible_frame: Rect,
        pub scale: f64, pub is_main: bool, pub name: String,
    }
    pub fn list() -> Vec<Display>;      // main display first
    pub fn at(x: f64, y: f64) -> Option<Display>;
    pub fn containing(rect: &Rect) -> Option<Display>;
    pub fn mouse_location() -> (f64, f64);
}

pub mod main_thread {
    pub fn is_main() -> bool;
    pub fn run_loop_running() -> bool;
    pub fn run_on_main(f: impl FnOnce() + Send + 'static);                     // returns at once
    pub fn call_on_main<R: Send + 'static>(timeout: Duration, f: impl FnOnce() -> R + Send + 'static) -> Option<R>;
}
```

## Threads

Everything can be called from any thread. Three things are really only known to the main thread
(the keyboard layout, `NSScreen`'s usable area, and Accessibility answers about our own windows);
the crate has the main thread asked and waits a fraction of a second. That works while the main
thread runs its event loop, as winit's does. Without one (tests, command-line tools) the US layout
and a computed usable area take over.

Blocking calls that don't belong on the UI thread: `window::activate`, `app::activate_pid`,
`AxWindow` (another app has to answer, up to 0.5 s per request), `script::run_applescript`,
`keychain`, reading a pasteboard (the app that copied may produce the data only then), typing.

## Permissions

| Permission       | Needed for                                                        | Without it |
|------------------|-------------------------------------------------------------------|------------|
| none             | lists of windows, apps and processes, front app, icons, pasteboard, displays, `quit_pid`, `hide_pid` | |
| Accessibility    | `AxWindow`, `selection`, posting keys, activating an app while Sauron is in the background | `Error::NotTrusted` |
| Screen Recording | titles in `CgWindow` (`AxWindow::title` works without)             | `title` is `None` |
| Automation       | `script` with other apps, once per app                            | `Error::Script(NOT_AUTHORIZED)` |
| Input Monitoring | nothing here; `permissions` reports it for the snippet expander   | |

## Where this uses something undocumented

Each is looked up at run time and has a fallback:

- `GetFrontProcess` (deprecated): the only call that named the right front app in all cases when
  watched from a program without a run loop. Then Accessibility, `NSWorkspace`, the top window.
- `_AXUIElementGetWindow`: ties an Accessibility window to its `CGWindowID`. Then: same frame and title.
- `_AXUIElementCreateWithRemoteToken`: finds windows on other Spaces. Then: `NotFound`.
- `CoreDockGetRect`: the Dock's place when `NSScreen` can't be asked. Then: the whole area below the menu bar.

## Limits

- macOS decides who may come to the front. Handing over while Sauron is in front is allowed; taking
  over from the background needs Accessibility.
- Windows can't be moved to another Space, and full-screen windows can't be moved at all.
- Apps may round or limit sizes, and AppKit itself takes a point off windows that touch the bottom
  edge. `set_frame` isn't an error then; read `frame` back.
- `type_text` presses Return for line breaks. Paste longer text.
- Tests never post events, activate other apps or prompt, so those paths are only exercised by hand.
