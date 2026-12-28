//! Running applications: which ones, which is in front, and activating, hiding or quitting them.
//!
//! "Application" here means a process that macOS knows as one (it has a name, usually a bundle
//! and an icon). Command-line programs only appear in [`crate::process`].

use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSString, NSURL};

use crate::dynamic::optional_function;
use crate::process::{app_name_for_path, own_pid, same_app};
use crate::url::file_path;
use crate::{Error, Result, ax, permissions, process, window};

/// A running application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    /// Process id.
    pub pid: i32,
    /// The name in the user's language, as shown in the menu bar. For comparing and storing, use
    /// [`RunningApp::app_name`], which doesn't depend on the language.
    pub name: String,
    /// Bundle identifier, such as `com.apple.Safari`.
    pub bundle_id: Option<String>,
    /// Path of the `.app`.
    pub bundle_path: Option<PathBuf>,
    /// Path of the executable.
    pub executable_path: Option<PathBuf>,
    /// An ordinary app with a Dock icon and a menu bar, as opposed to menu-bar extras, background
    /// agents and helpers.
    pub is_regular: bool,
    /// Hidden with ⌘H or by [`hide_pid`].
    pub is_hidden: bool,
}

impl RunningApp {
    /// The name used across Sauron (see [`app_name_for_path`]).
    pub fn app_name(&self) -> String {
        self.executable_path
            .as_deref()
            .or(self.bundle_path.as_deref())
            .map(app_name_for_path)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.name.clone())
    }

    /// Whether `wanted`, something the user typed or picked, means this app: its name in either
    /// form, or its exact bundle identifier.
    pub fn is(&self, wanted: &str) -> bool {
        same_app(wanted, &self.app_name())
            || same_app(wanted, &self.name)
            || self.bundle_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(wanted.trim()))
    }

    fn from_ns(app: &NSRunningApplication) -> Self {
        let pid = app.processIdentifier();
        let path = |url: Option<Retained<NSURL>>| url.and_then(|u| file_path(&u));
        let executable_path = path(app.executableURL());
        let bundle_path = path(app.bundleURL());
        let name = app
            .localizedName()
            .map(|n| n.to_string())
            .filter(|n| !n.is_empty())
            .or_else(|| executable_path.as_deref().map(app_name_for_path))
            .unwrap_or_default();
        Self {
            pid,
            name,
            bundle_id: app.bundleIdentifier().map(|id| id.to_string()),
            bundle_path,
            executable_path,
            is_regular: app.activationPolicy() == NSApplicationActivationPolicy::Regular,
            is_hidden: app.isHidden(),
        }
    }
}

/// Every running application, background helpers included, in ascending pid order. Takes a
/// millisecond or two.
///
/// `NSWorkspace.runningApplications` only learns about launches while the main run loop runs, so
/// it goes stale in tools and tests and lags behind when the main thread is busy. This looks up
/// every process instead, which is always current.
pub fn running() -> Vec<RunningApp> {
    autoreleasepool(|_| process::pids().into_iter().filter_map(ns_app).map(|a| RunningApp::from_ns(&a)).collect())
}

/// The application with this process id. `None` when it ended or isn't an application.
pub fn by_pid(pid: i32) -> Option<RunningApp> {
    autoreleasepool(|_| ns_app(pid).map(|a| RunningApp::from_ns(&a)))
}

/// The running copies of an app, by bundle identifier (case doesn't matter).
pub fn by_bundle_id(bundle_id: &str) -> Vec<RunningApp> {
    running()
        .into_iter()
        .filter(|a| a.bundle_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(bundle_id)))
        .collect()
}

/// Turns a bundle identifier into the name Sauron uses, if macOS knows an app with it (running or
/// not): `com.tinyspeck.slackmacgap` becomes `Slack`. Anything else is returned unchanged, so a
/// list typed by the user can be passed through this once and then compared with [`same_app`].
pub fn resolve_name(name: &str) -> String {
    let trimmed = name.trim();
    if !process::is_bundle_id(trimmed) {
        return name.to_owned();
    }
    autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .URLForApplicationWithBundleIdentifier(&NSString::from_str(trimmed))
            .and_then(|url| file_path(&url))
            .map(|path| app_name_for_path(&path))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| name.to_owned())
    })
}

/// The bundle identifier in the `Info.plist` of the app at `path` (or of the app containing it).
pub fn bundle_id_for_path(path: &Path) -> Option<String> {
    let bundle = process::bundle_path(path)?;
    autoreleasepool(|_| {
        let url = NSURL::from_directory_path(bundle)?;
        let bundle = objc2_foundation::NSBundle::bundleWithURL(&url)?;
        bundle.bundleIdentifier().map(|id| id.to_string())
    })
}

fn ns_app(pid: i32) -> Option<Retained<NSRunningApplication>> {
    if pid <= 0 {
        return None;
    }
    connect_to_process_manager();
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid).filter(|a| !a.isTerminated())
}

// ---------------------------------------------------------------------------------------------
// The app in front
// ---------------------------------------------------------------------------------------------

/// `ProcessSerialNumber` (<MacTypes.h>), the Process Manager's id for an application.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessSerialNumber {
    high: u32,
    low: u32,
}

optional_function! {
    /// `OSErr GetFrontProcess(ProcessSerialNumber *)`, deprecated but present in all versions.
    get_front_process = c"GetFrontProcess" as unsafe extern "C" fn(*mut ProcessSerialNumber) -> i16
}
optional_function! {
    /// `OSStatus GetProcessPID(const ProcessSerialNumber *, pid_t *)`
    get_process_pid = c"GetProcessPID" as unsafe extern "C" fn(*const ProcessSerialNumber, *mut i32) -> i32
}
optional_function! {
    /// `OSStatus GetProcessForPID(pid_t, ProcessSerialNumber *)`
    get_process_for_pid = c"GetProcessForPID" as unsafe extern "C" fn(i32, *mut ProcessSerialNumber) -> i32
}
optional_function! {
    /// `OSErr SetFrontProcessWithOptions(const ProcessSerialNumber *, OptionBits)`
    set_front_process = c"SetFrontProcessWithOptions" as unsafe extern "C" fn(*const ProcessSerialNumber, u32) -> i16
}

/// The process id of the application in front (the one owning the menu bar and receiving
/// keystrokes). Correct from any thread, whether or not the main run loop runs. No permission
/// needed.
///
/// `NSWorkspace.frontmostApplication` is not used first, because it is only updated by the main
/// run loop: watched from a thread in a program without one, it kept naming the old app after a
/// switch. The top window in the window list isn't reliable either (the app in front may have no
/// window, or an inactive app's window may be on top). The old Process Manager answers correctly
/// in all these cases and in microseconds, so it comes first; then follow, should Apple ever
/// remove it, Accessibility (if permitted), `NSWorkspace` and the top window's owner.
pub fn frontmost_pid() -> Option<i32> {
    front_from_process_manager()
        .or_else(front_from_accessibility)
        .or_else(|| {
            autoreleasepool(|_| {
                NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier()).filter(|&p| p > 0)
            })
        })
        .or_else(|| window::list(false).into_iter().find(|w| w.is_ordinary()).map(|w| w.pid))
}

/// While a process makes its first Process Manager call, `NSRunningApplication` can miss running
/// apps on other threads, for up to about 30 ms. So that call is made here, once, and everybody
/// waits for it.
fn connect_to_process_manager() {
    static FIRST_CALL: Once = Once::new();
    FIRST_CALL.call_once(|| {
        if let Some(front) = get_front_process() {
            let mut psn = ProcessSerialNumber::default();
            // SAFETY: only writes to the pointed-to value, which outlives the call.
            unsafe { front(&raw mut psn) };
        }
    });
}

fn front_from_process_manager() -> Option<i32> {
    connect_to_process_manager();
    let (front, to_pid) = (get_front_process()?, get_process_pid()?);
    let mut psn = ProcessSerialNumber::default();
    let mut pid = 0;
    // SAFETY: both functions only write to the pointed-to values, which outlive the calls.
    unsafe {
        if front(&raw mut psn) != 0 || to_pid(&raw const psn, &raw mut pid) != 0 {
            return None;
        }
    }
    (pid > 0).then_some(pid)
}

fn front_from_accessibility() -> Option<i32> {
    if !permissions::accessibility() {
        return None;
    }
    ax::Element::system_wide().element(ax::FOCUSED_APPLICATION).ok()?.pid().ok()
}

// ---------------------------------------------------------------------------------------------
// Activating, hiding, quitting
// ---------------------------------------------------------------------------------------------

/// How long an app may take to come forward.
const ACTIVATION_TIMEOUT: Duration = Duration::from_millis(600);

/// Brings an application to the front, un-hiding it if necessary, and waits (at most about half a
/// second) until it is there. Only its main window comes forward, not all of them. Does nothing
/// when it already is in front.
///
/// Since macOS 14 an app can hand over the front freely, but not take it from another app. So
/// this is allowed while Sauron itself is in front, which is the case when the user picked
/// something in it. From the background it needs Accessibility; without that,
/// [`Error::NotTrusted`] is returned when macOS ignored the request.
pub fn activate_pid(pid: i32) -> Result<()> {
    if frontmost_pid() == Some(pid) {
        return Ok(());
    }
    autoreleasepool(|_| {
        let app = ns_app(pid).ok_or(Error::NotFound)?;
        if app.isHidden() {
            app.unhide();
        }
        let trusted = permissions::accessibility();
        // Each step is a different road to the same place; stop at the first that arrives.
        app.activateWithOptions(NSApplicationActivationOptions::empty());
        if trusted {
            // Works from the background too. Errors don't matter: arriving does.
            let _ = ax::Element::application(pid).set_bool(ax::FRONTMOST, true);
        }
        if wait_until_front(pid, ACTIVATION_TIMEOUT / 2) {
            return Ok(());
        }
        activate_with_process_manager(pid);
        if wait_until_front(pid, ACTIVATION_TIMEOUT / 2) {
            return Ok(());
        }
        Err(match (ns_app(pid).is_some(), trusted) {
            (false, _) => Error::NotFound,
            (true, false) => Error::NotTrusted,
            (true, true) => Error::Timeout,
        })
    })
}

fn activate_with_process_manager(pid: i32) {
    /// `kSetFrontProcessFrontWindowOnly`
    const FRONT_WINDOW_ONLY: u32 = 1;

    let (Some(lookup), Some(set_front)) = (get_process_for_pid(), set_front_process()) else { return };
    let mut psn = ProcessSerialNumber::default();
    // SAFETY: the first call fills in `psn`, the second only reads it.
    unsafe {
        if lookup(pid, &raw mut psn) == 0 {
            set_front(&raw const psn, FRONT_WINDOW_ONLY);
        }
    }
}

fn wait_until_front(pid: i32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if frontmost_pid() == Some(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Asks an application to quit, as if the user had chosen Quit: it may offer to save, and it may
/// refuse. Returns once the request is on its way; watch [`crate::process::exists`] for the
/// outcome. Needs no permission.
pub fn quit_pid(pid: i32) -> Result<()> {
    if pid == own_pid() {
        return Err(Error::NotSupported("Sauron doesn't quit itself this way"));
    }
    autoreleasepool(|_| {
        let app = ns_app(pid).ok_or(Error::NotFound)?;
        if app.terminate() || ns_app(pid).is_none() {
            Ok(())
        } else {
            Err(Error::NotSupported("this application can't be asked to quit"))
        }
    })
}

/// Hides an application's windows, like ⌘H. Needs no permission.
pub fn hide_pid(pid: i32) -> Result<()> {
    autoreleasepool(|_| {
        let app = ns_app(pid).ok_or(Error::NotFound)?;
        if app.hide() || app.isHidden() { Ok(()) } else { Err(Error::NotSupported("this application can't be hidden")) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chrome() -> RunningApp {
        RunningApp {
            pid: 4711,
            name: "Google Chrome".into(),
            bundle_id: Some("com.google.Chrome".into()),
            bundle_path: Some("/Applications/Google Chrome.app".into()),
            executable_path: Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into()),
            is_regular: true,
            is_hidden: false,
        }
    }

    #[test]
    fn matching_what_the_user_typed() {
        let app = chrome();
        for wanted in ["google chrome", "Google Chrome.app", "com.google.Chrome", " COM.GOOGLE.CHROME "] {
            assert!(app.is(wanted), "{wanted}");
        }
        assert!(!app.is("Safari") && !app.is("") && !app.is("com.google.Chrome.canary"));

        // An identifier that says nothing about the name, and a name that depends on the language.
        let notes = RunningApp {
            name: "Notizen".into(),
            bundle_id: Some("com.example.slackmacgap".into()),
            bundle_path: Some("/System/Applications/Notes.app".into()),
            executable_path: None,
            ..chrome()
        };
        assert_eq!(notes.app_name(), "Notes");
        assert!(notes.is("Notes") && notes.is("notizen") && notes.is("com.example.slackmacgap"));
    }

    #[test]
    fn app_name_falls_back_to_the_display_name() {
        let bare = RunningApp { bundle_path: None, executable_path: None, ..chrome() };
        assert_eq!(bare.app_name(), "Google Chrome");
    }

    #[test]
    fn running_apps_include_the_finder() {
        let apps = running();
        let finder = apps.iter().find(|a| a.bundle_id.as_deref() == Some("com.apple.finder")).expect("Finder");
        assert!(finder.is_regular);
        assert_eq!(finder.app_name(), "Finder");
        assert_eq!(finder.bundle_path.as_deref(), Some(Path::new("/System/Library/CoreServices/Finder.app")));
        assert_eq!(by_pid(finder.pid).as_ref().map(|a| a.pid), Some(finder.pid));
        assert_eq!(by_bundle_id("COM.apple.finder").first().map(|a| a.pid), Some(finder.pid));
        assert!(apps.iter().any(|a| !a.is_regular), "background apps are listed too");
        assert!(apps.is_sorted_by_key(|a| a.pid));
    }

    #[test]
    fn the_front_app_is_an_application() {
        // Nothing may be in front for a moment while the user switches; otherwise it's a real app.
        if let Some(pid) = frontmost_pid() {
            assert!(pid > 0);
        }
        assert!(front_from_process_manager().is_some(), "GetFrontProcess still exists and answers");
    }

    #[test]
    fn identifiers_and_names() {
        assert_eq!(
            bundle_id_for_path(Path::new("/System/Applications/Calculator.app")).as_deref(),
            Some("com.apple.calculator")
        );
        assert_eq!(
            bundle_id_for_path(Path::new("/System/Applications/Calculator.app/Contents/MacOS/Calculator")).as_deref(),
            Some("com.apple.calculator")
        );
        assert_eq!(bundle_id_for_path(Path::new("/usr/bin/true")), None);
        assert_eq!(resolve_name("com.apple.calculator"), "Calculator");
        assert_eq!(resolve_name("Calculator"), "Calculator");
        assert_eq!(resolve_name("dev.sauron.no-such-app"), "dev.sauron.no-such-app");
    }

    #[test]
    fn missing_apps_are_not_found() {
        for pid in [0, -1, 1, i32::MAX] {
            assert_eq!(activate_pid(pid), Err(Error::NotFound), "{pid}");
            assert_eq!(quit_pid(pid), Err(Error::NotFound), "{pid}");
            assert_eq!(hide_pid(pid), Err(Error::NotFound), "{pid}");
            assert!(by_pid(pid).is_none());
        }
        assert!(matches!(quit_pid(own_pid()), Err(Error::NotSupported(_))));
    }
}
