# Sauron on macOS: how the port is built

Sauron started Windows-only. The macOS port keeps **one codebase and one feature set**: the Eye, the search, the
views and all portable logic are shared, and only the code that talks to the operating system exists twice.

Target: macOS 13+, Apple silicon and Intel, no admin rights. What is different or missing is listed at the end. For
using Sauron on a Mac, see "On a Mac" in the README.

## Rules

1. **Windows keeps working.** `scripts/check-windows.sh [crate…]` type-checks the Windows build from a Mac and must pass
   after every change. Windows behaviour, wording and defaults don't change.
2. **Public APIs stay the same** on both platforms: same function names, same types, same meaning. When a type can't be
   shared (e.g. an error wrapping `windows::core::Error`), only that variant is `#[cfg(windows)]` and macOS gets its own.
3. **Reuse before rewriting.** Move portable logic out of Windows-only files so both platforms compile and test it.
   Don't fork a file when only a few functions differ.
4. **Layout.** OS code sits in `win/` (or the existing `win.rs`, `winfs.rs`, …) and `mac/` (or `mac.rs`) next to each
   other, chosen with `#[cfg(windows)]` / `#[cfg(target_os = "macos")]`. Dependencies are target-specific too:
   `[target.'cfg(windows)'.dependencies.windows]`, `[target.'cfg(target_os = "macos")'.dependencies]`.
5. **Shared macOS plumbing lives in `crates/mac`** (`sauron-mac`): windows, activation, keystrokes, permissions, icons,
   Keychain, processes, AppleScript. Feature crates use it instead of declaring their own FFI.
6. Bindings: the `objc2` 0.6 family (`objc2-foundation`, `objc2-app-kit`, `objc2-core-foundation`,
   `objc2-core-graphics`, `objc2-application-services`, `objc2-io-kit`, `objc2-core-audio` … 0.3) and `libc`. No new
   `core-foundation`/`cocoa`-style crates. `winit` uses an older `objc2`; exchange raw pointers with it, not types.

## Shared conventions

**Window handles** are `isize`, as on Windows (`hwnd` in names and fields stays):

- positive: a `CGWindowID`;
- negative: `-(pid)`, an app that is in front but has no ordinary window (Finder's desktop, a menu-bar app);
- `None`: nothing usable is in front.

`sauron_mac::window::front()` produces them and `sauron_mac::window::activate()` accepts both forms, so "paste into the
app you came from" works even when that app has no window.

**App names.** Where Windows uses `foo.exe`, macOS uses the name of the *outermost* `.app` bundle containing the
executable, without the extension (`Google Chrome`, for the browser and all its helpers), or the executable's file
name when there is no bundle (`node`). `sauron_mac::process::app_name_for_path` is the only implementation.
Comparisons go through `sauron_mac::process::same_app`, which ignores case and a trailing `.app` or `.exe`, and also
accepts a bundle identifier (`com.google.Chrome`).

**Coordinates** are global display points with the origin at the top left of the main display and y growing down
(what CoreGraphics and Accessibility use; AppKit's bottom-left rects are converted at the edge). `dpi` is
`96 × backing scale`.

**Data** lives in `~/Library/Application Support/Sauron`; `SAURON_DATA_DIR` overrides it for development, the way
`%APPDATA%` does on Windows.

**Synthetic input** carries `sauron_mac::keys::EVENT_MARK` in `kCGEventSourceUserData`, so the snippet expander never
reacts to Sauron's own keystrokes.

## Permissions

Nothing asks for a permission at startup. Features check first, work in a reduced way or return a clear error
("Allow Sauron under System Settings → Privacy & Security → Accessibility"), and only an explicit user action opens
the prompt.

| Permission | Needed for |
|---|---|
| Accessibility | window layouts, minimise/close, switching desktops, pasting into the previous app, snippet expansion, reading the selection, media keys; without it Switch Windows leaves out minimised windows |
| Screen Recording | window *titles* in Switch Windows (without it: app names; Accessibility also provides titles) |
| Automation | Now Playing details from Music and Spotify, Empty Trash, Restart / Shut Down / Log Out, dark mode |
| Files & Folders | file search in Desktop, Documents, Downloads, iCloud Drive and other cloud folders (`files.protected_folders`, unset until the user has decided); games on external and network disks (`gaming.games_on_all_disks`, off) |

`SauronApp::ask_for_accessibility` is the one place that opens the Accessibility prompt. Jobs and views report a missing
permission (`JobError::not_allowed`, `Outcome::NotAllowed`) and leave the asking to it.

Permissions belong to a code signature. An ad-hoc signed build has a new one every time, so `scripts/install.sh` clears
Sauron's own outdated entries, which would otherwise look switched on without working.

`scripts/package.sh` signs with the hardened runtime, so that other programs can't load code into Sauron and use its
permissions and saved keys. It needs `packaging/macos/Sauron.entitlements` to be allowed to ask about Automation.
Script commands and shell steps that Sauron starts act with Sauron's permissions, as they do in a terminal.

## The app itself

- **A menu bar app** (`LSUIElement`, activation policy *Accessory*; *Regular* with "Show in Dock"). Summoning makes
  Sauron the active app, which on macOS is the only way to get the keyboard. Hiding orders the window out and hides
  the app, and macOS gives the focus back to the app before; if another app has come to the front already, it stays.
  An app that is only without windows, not hidden, would be next in line when the app in front quits.
- **A hidden window gets no frames** from macOS, and the Eye handles its signals in frames. `platform::window::wake`
  brings it back invisibly first; hotkeys and the "reopen" event call it.
- **One instance per data folder**: a lock on `instance.lock`. A second launch, a click on the app and `sauron://` links
  reach the running one through Apple events and a distributed notification.
- **No App Nap** (`platform::stay_responsive`): the hotkey has to answer at once.
- **Work that waits for other apps** (moving a window, reading the selection) runs on worker threads, and the Eye
  stays until the outcome is known (`views::Job`). On Windows the same calls stay on the UI thread, which is the only
  one allowed to hand over the foreground.
- **Fonts**: San Francisco from `/System/Library/Fonts`. macOS has emoji only as pictures, which egui can't draw, so the
  Mac build bundles a one-colour emoji font. A test checks that every symbol in the interface has a glyph; add new ones
  to its list.
- **Login item**: a LaunchAgent, `~/Library/LaunchAgents/io.github.parasm.sauron.plist`.

## Safety while developing and testing

Development happens on somebody's real Mac. Automated tests (and anyone running commands) must never:

- lock, sleep, log out, restart or shut down the machine, empty the Trash, or toggle dark mode;
- quit, kill, move, resize, minimise or activate windows or apps they didn't start themselves;
- post keyboard, mouse or media-key events; change volume, brightness, gamma or pointer settings;
- read, change or log the real clipboard; write to the user's Keychain, login items, `LaunchAgents` or `defaults`;
- touch the user's documents or photos, or trigger a permission prompt;
- use the real `~/Library/Application Support/Sauron`.

So: the logic is pure and unit-tested, the OS edge is thin, and tests use temp folders, private pasteboards
(`NSPasteboard pasteboardWithUniqueName`) and child processes they spawned. Anything that must touch the live system is
`#[ignore]`d with a reason and says what it changes. Read-only queries (window list, process list, CPU use, app icons)
are fine.

To look at the app itself: `SAURON_DATA_DIR=/some/temp/folder cargo run -- --demo --snapshot out.png` uses no hotkeys, no
keyboard listener, no Keychain and an in-memory clipboard history.

## Different or missing on macOS

- **Global shortcuts** mean places on the keyboard, named after a US layout, in `config.toml` too. The interface shows
  what the user's own keyboard has there (`hotkey::display_keys`).
- **Now Playing** covers Spotify and Music. macOS keeps what is playing elsewhere (browsers, VLC) to itself since 15.4; the
  media keys still reach those players, if Accessibility is allowed. Spotify's cover art is only available from the internet, so its icon is shown.
- **Desktops** can't be added or removed. Switching presses the user's own shortcut for it, and says so when that
  is turned off in System Settings.
- **Ending programs** is always a request (as with ⌘Q, or `SIGTERM` for processes without an interface); nothing is
  killed. "Close Background Apps" leaves Apple's own apps, terminals and what was started from them alone.
- **Brightness** works for the built-in and Apple's own displays; no DDC/CI. Night Mode has no lower limit of
  50 % as on Windows; Sauron stops at 20 %. Night Shift can be opened, not switched.
- **Mouse profiles** set speed and acceleration of mice, not trackpads, until Sauron quits.
- **File search** leaves out `~/Library` except cloud folders, and shows packages (apps, photo libraries) as files.
- **Memory of other users' processes** is understated in Performance, since only root may see all of it.
- **Hibernate, run as administrator** and the Ubisoft and GOG launchers don't exist here.
