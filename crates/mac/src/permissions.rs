//! Privacy permissions: checking them, asking for them, and opening the settings pane where the
//! user grants them.
//!
//! The checks never prompt and are cheap enough to make before every use. The `prompt_…`
//! functions make macOS show its own dialog and belong behind an explicit user action. A
//! permission can be granted or revoked while Sauron runs, so don't cache the answers for long.
//!
//! macOS ties permissions to the app's code signature: an ad-hoc signed build counts as a new app
//! after every change.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_application_services::{AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
use objc2_core_graphics::{
    CGPreflightListenEventAccess, CGPreflightScreenCaptureAccess, CGRequestListenEventAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_foundation::{NSString, NSURL};

use crate::{Error, Result};

/// Whether Sauron may use Accessibility: move and close other apps' windows, send keystrokes,
/// read the selection. Never prompts.
pub fn accessibility() -> bool {
    // SAFETY: no arguments, no preconditions.
    unsafe { AXIsProcessTrusted() }
}

/// Like [`accessibility`], but when the permission is missing macOS shows its dialog, which leads
/// to the settings pane, and lists Sauron there. Returns the state right now, so `false` the first
/// time: the user hasn't answered yet.
pub fn prompt_accessibility() -> bool {
    // SAFETY: a constant string exported by ApplicationServices.
    let key: &CFString = unsafe { kAXTrustedCheckOptionPrompt };
    let options = CFDictionary::<CFString, CFBoolean>::from_slices(&[key], &[CFBoolean::new(true)]);
    // SAFETY: the dictionary maps the documented key to a CFBoolean.
    unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) }
}

/// Whether Sauron may listen to keystrokes in other apps (an event tap). Accessibility includes
/// this permission. Never prompts.
pub fn input_monitoring() -> bool {
    CGPreflightListenEventAccess()
}

/// Asks for [`input_monitoring`]: shows the system dialog the first time, does nothing later.
pub fn prompt_input_monitoring() -> bool {
    CGRequestListenEventAccess()
}

/// Whether Sauron may record the screen, which is also what the titles in
/// [`crate::window::list`] need. Never prompts.
///
/// macOS answers for the running process: after granting the permission, the app must be
/// restarted.
pub fn screen_recording() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// Asks for [`screen_recording`]: shows the system dialog the first time, does nothing later.
pub fn prompt_screen_recording() -> bool {
    CGRequestScreenCaptureAccess()
}

/// What macOS would do if Sauron sent another app an AppleEvent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Automation {
    /// Go ahead.
    Allowed,
    /// The user said no; [`crate::script::run_applescript`] would fail.
    Denied,
    /// The user hasn't been asked: the first script would show the system's question.
    WouldAsk,
    /// macOS can only tell while the app is running.
    NotRunning,
    /// macOS didn't answer in time.
    Unknown,
}

/// Whether Sauron may script the app with this bundle identifier (`com.apple.Music`). Never
/// prompts. Use it before anything that scripts another app without being asked to, such as
/// polling what is playing.
///
/// Waits at most about half a second. The system call behind it has been seen to hang for minutes
/// for some running apps, so it runs on a helper thread; while one is stuck, the answer for every
/// app is [`Automation::Unknown`].
pub fn automation(bundle_id: &str) -> Automation {
    static BUSY: AtomicBool = AtomicBool::new(false);

    if BUSY.swap(true, Ordering::AcqRel) {
        return Automation::Unknown;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let bundle_id = bundle_id.to_owned();
    let spawned = std::thread::Builder::new().name("sauron-automation-check".into()).spawn(move || {
        let status = apple_events::permission(&bundle_id);
        BUSY.store(false, Ordering::Release);
        let _ = tx.send(status);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::Release);
        return Automation::Unknown;
    }
    rx.recv_timeout(Duration::from_millis(500)).map_or(Automation::Unknown, automation_from_status)
}

fn automation_from_status(status: i32) -> Automation {
    match status {
        0 => Automation::Allowed,
        // errAEEventNotPermitted
        -1743 => Automation::Denied,
        // errAEEventWouldRequireUserConsent
        -1744 => Automation::WouldAsk,
        // procNotFound
        -600 => Automation::NotRunning,
        _ => Automation::Unknown,
    }
}

/// The three AppleEvent Manager functions the permission check needs (not in the `objc2` crates).
mod apple_events {
    use std::ffi::c_void;

    /// `AEDesc`. Its header packs structures to two bytes, so the size is 12, not 16.
    #[repr(C, packed(2))]
    struct AeDesc {
        descriptor_type: u32,
        data_handle: *mut c_void,
    }

    const _: () = assert!(size_of::<AeDesc>() == 12);

    /// `typeApplicationBundleID`
    const TYPE_BUNDLE_ID: u32 = u32::from_be_bytes(*b"bund");
    /// `typeWildCard`: any event class, any event.
    const ANY: u32 = u32::from_be_bytes(*b"****");

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn AECreateDesc(type_code: u32, data: *const c_void, size: isize, result: *mut AeDesc) -> i16;
        fn AEDisposeDesc(desc: *mut AeDesc) -> i16;
        fn AEDeterminePermissionToAutomateTarget(
            target: *const AeDesc,
            event_class: u32,
            event_id: u32,
            ask_user_if_needed: u8,
        ) -> i32;
    }

    /// The `OSStatus` for sending any event to the app. May block for a long time.
    pub(super) fn permission(bundle_id: &str) -> i32 {
        let mut target = AeDesc { descriptor_type: 0, data_handle: std::ptr::null_mut() };
        // SAFETY: AECreateDesc copies `size` bytes from the string and fills in `target`, which is
        // then valid until it is disposed of, exactly once.
        unsafe {
            let created =
                AECreateDesc(TYPE_BUNDLE_ID, bundle_id.as_ptr().cast(), bundle_id.len() as isize, &raw mut target);
            if created != 0 {
                return i32::from(created);
            }
            let status = AEDeterminePermissionToAutomateTarget(&raw const target, ANY, ANY, 0);
            AEDisposeDesc(&raw mut target);
            status
        }
    }
}

/// The panes under System Settings → Privacy & Security that Sauron sends people to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pane {
    /// Window layouts, keystrokes, the selection.
    Accessibility,
    /// Window titles.
    ScreenRecording,
    /// Controlling other apps with AppleScript.
    Automation,
    /// Searching Desktop, Documents and Downloads.
    FilesAndFolders,
    /// Listening to keystrokes.
    InputMonitoring,
}

impl Pane {
    /// The URL that opens this pane (macOS 13 and later).
    pub fn settings_url(self) -> &'static str {
        match self {
            Pane::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            Pane::ScreenRecording => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
            Pane::Automation => "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
            Pane::FilesAndFolders => "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders",
            Pane::InputMonitoring => "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
        }
    }
}

/// Opens System Settings at `pane`.
pub fn open_settings(pane: Pane) -> Result<()> {
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(pane.settings_url())).ok_or(Error::NotFound)?;
        if NSWorkspace::sharedWorkspace().openURL(&url) {
            Ok(())
        } else {
            Err(Error::NotSupported("System Settings could not be opened"))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const PANES: [Pane; 5] =
        [Pane::Accessibility, Pane::ScreenRecording, Pane::Automation, Pane::FilesAndFolders, Pane::InputMonitoring];

    #[test]
    fn checks_answer_without_prompting() {
        // The answers depend on who runs the tests; that they return at all is the point.
        let _ = (accessibility(), input_monitoring(), screen_recording());
        assert!(!accessibility() || input_monitoring(), "Accessibility includes listening");
    }

    #[test]
    fn settings_urls_are_valid_and_distinct() {
        let urls: std::collections::HashSet<_> = PANES.iter().map(|p| p.settings_url()).collect();
        assert_eq!(urls.len(), PANES.len());
        for url in urls {
            assert!(url.starts_with("x-apple.systempreferences:com.apple.preference.security?Privacy_"), "{url}");
            assert!(NSURL::URLWithString(&NSString::from_str(url)).is_some(), "{url}");
        }
    }

    #[test]
    fn automation_statuses() {
        assert_eq!(automation_from_status(0), Automation::Allowed);
        assert_eq!(automation_from_status(-1743), Automation::Denied);
        assert_eq!(automation_from_status(-1744), Automation::WouldAsk);
        assert_eq!(automation_from_status(-600), Automation::NotRunning);
        assert_eq!(automation_from_status(-50), Automation::Unknown);
    }

    #[test]
    fn automation_check_is_bounded() {
        // Doesn't prompt, and nothing is sent to anybody: no such app exists.
        let t = Instant::now();
        let answer = automation("dev.sauron.no-such-app");
        assert!(matches!(answer, Automation::NotRunning | Automation::Unknown), "{answer:?}");
        assert!(t.elapsed() < Duration::from_secs(3));
    }
}
