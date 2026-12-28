//! The macOS layer of the expander: which application is in front, the permission, and the
//! clipboard. The event tap is in `tap.rs`, typing and pasting in `inject.rs`.
//!
//! Everything that needs neither a permission nor the user's own clipboard is unit-tested, with
//! keyboard events that are made but never posted, and private pasteboards. The rest (a real tap,
//! real typing) is covered by the `#[ignore]`d manual tests in the parent module.

mod inject;
mod tap;

use std::time::Duration;

use sauron_mac::app::RunningApp;
use sauron_mac::pasteboard::Pasteboard;
use sauron_mac::permissions::Pane;
use sauron_mac::{app, keys, permissions, process, window};

pub(super) use inject::inject;
pub(super) use process::same_app;
pub(super) use tap::{HookHandle, hook_thread_main};

use super::delivery::{InjectOptions, InsertMethod};
use super::tracker::Foreground;
use super::{ExpanderError, SkipReason};
use crate::placeholders::Rendered;

// ---------------------------------------------------------------------------------------------
// The application in front
// ---------------------------------------------------------------------------------------------

/// Queries the application in front and its window (one to two milliseconds; call sparingly).
pub fn foreground() -> Foreground {
    let Some(pid) = app::frontmost_pid() else { return Foreground::default() };
    let app = application(pid);
    Foreground { hwnd: window::front().unwrap_or(app.hwnd), ..app }
}

/// Only the application, without looking for its window: a few microseconds, so that the event tap
/// can do it.
fn application(pid: i32) -> Foreground {
    Foreground {
        hwnd: -(pid as isize),
        pid: u32::try_from(pid).unwrap_or(0),
        thread_id: 0,
        exe: process::get(pid).map(|p| p.name).unwrap_or_default(),
        elevated: None,
    }
}

/// Always false: elevation in the Windows sense doesn't exist on macOS, and which user an app
/// runs as doesn't keep Sauron from typing into it.
pub fn current_process_elevated() -> bool {
    false
}

/// Whether the application in `fg` is the one behind `hwnd`, where a keyword was typed. The tap
/// only notes applications: looking for the window would take a millisecond per keystroke, and a
/// click or shortcut that leads to another window resets the word anyway.
pub(super) fn is_target(hwnd: isize, fg: &Foreground) -> bool {
    hwnd != 0 && (hwnd == fg.hwnd || hwnd == -(fg.pid as isize))
}

/// Whether the application is in a list of names or bundle identifiers.
///
/// `None` when that can't be told right now. Entries that don't spell the name need macOS's record of
/// the running application, and for some milliseconds after this process has first dealt with the
/// Process Manager there may be none, for any application. (Seen on macOS 15.7 under load, for up to
/// 30 ms, however often one asks.) So this is no "no", and the caller should ask again later.
pub(super) fn app_listed(fg: &Foreground, names: &[String]) -> Option<bool> {
    let pid = i32::try_from(fg.pid).ok().filter(|&pid| pid > 0);
    listed(&fg.exe, names, || pid.and_then(app::by_pid), || pid.is_some_and(process::exists))
}

/// `record` and `running` are the questions about the system, answered by tests themselves.
fn listed(
    name: &str,
    names: &[String],
    record: impl FnOnce() -> Option<RunningApp>,
    running: impl FnOnce() -> bool,
) -> Option<bool> {
    if names.is_empty() {
        return Some(false);
    }
    if names.iter().any(|n| same_app(n, name)) {
        return Some(true);
    }
    // Identifiers that don't spell the name, and names in the user's language.
    match record() {
        Some(app) => Some(names.iter().any(|n| app.is(n))),
        None if running() => None,
        // It has ended meanwhile.
        None => Some(false),
    }
}

/// Why nothing may be typed into this application, if so.
pub(super) fn obstacle(_fg: &Foreground) -> Option<SkipReason> {
    keys::secure_input().then_some(SkipReason::SecureInput)
}

/// Whether an expansion may go on: the application behind `hwnd`, where the keyword was typed, is
/// still in front, and no password field is active. Takes microseconds.
pub(super) fn still_in_front(hwnd: isize) -> Result<(), SkipReason> {
    may_go_on(hwnd, app::frontmost_pid(), keys::secure_input())
}

fn may_go_on(hwnd: isize, front: Option<i32>, secure_input: bool) -> Result<(), SkipReason> {
    if front.is_none_or(|pid| hwnd != -(pid as isize)) {
        Err(SkipReason::ForegroundChanged)
    } else if secure_input {
        Err(SkipReason::SecureInput)
    } else {
        Ok(())
    }
}

/// Inserts text into the application in front, for as long as that stays in front.
///
/// A password field is no obstacle, unlike for expansions: here the user has picked both the text and
/// the place, and the field may only become active again as its application returns to the front.
pub(super) fn paste(rendered: &Rendered, opts: &InjectOptions) -> Result<InsertMethod, String> {
    wait_for_shortcut_keys();
    let target = app::frontmost_pid();
    let still_ok = || match target {
        Some(_) if app::frontmost_pid() != target => Err(SkipReason::ForegroundChanged),
        _ => Ok(()),
    };
    inject(rendered, 0, None, opts, &still_ok).map_err(|reason| match reason {
        SkipReason::Failed(message) => message,
        reason => reason.to_string(),
    })
}

// ---------------------------------------------------------------------------------------------
// Permission
// ---------------------------------------------------------------------------------------------

/// Whether Sauron may listen to the keyboard and type. Never prompts.
pub(super) fn check_permission() -> Result<(), ExpanderError> {
    missing_permission(permissions::accessibility(), permissions::input_monitoring())
        .map_or(Ok(()), |pane| Err(ExpanderError::Permission(pane)))
}

/// Accessibility includes listening. Should a Mac nevertheless say no to that, no tap may be
/// created: macOS would ask the user there and then, and remember the "no" of that moment until
/// Sauron is restarted.
fn missing_permission(accessibility: bool, input_monitoring: bool) -> Option<Pane> {
    match (accessibility, input_monitoring) {
        (false, _) => Some(Pane::Accessibility),
        (true, false) => Some(Pane::InputMonitoring),
        (true, true) => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Keyboard and clipboard
// ---------------------------------------------------------------------------------------------

/// Gives the user a moment to let go of the shortcut that started all this. Some apps look at the
/// keys held down rather than at the modifiers of the event.
fn wait_for_shortcut_keys() {
    if !keys::wait_for_modifiers_up(Duration::from_millis(500)) {
        log::debug!("snippets: a modifier key is still down; going ahead");
    }
}

/// The clipboard's current text, if it holds any.
pub fn clipboard_text() -> Option<String> {
    Pasteboard::general().read_text()
}

/// Replaces the clipboard with `text`. With `exclude_from_history`, the text is marked as concealed
/// and transient (<https://nspasteboard.org>) so clipboard managers, Sauron's included, ignore the
/// change, and it stays on this Mac (no Universal Clipboard).
pub fn set_clipboard_text(text: &str, exclude_from_history: bool) -> Result<(), String> {
    Pasteboard::general().write_text(text, exclude_from_history).map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn own_pid() -> i32 {
        i32::try_from(std::process::id()).unwrap()
    }

    #[test]
    fn foreground_query_is_safe_to_call() {
        // Read-only: no tap, no input, no clipboard.
        let fg = foreground();
        assert_eq!(fg.hwnd == 0, fg.pid == 0, "{fg:?}");
        assert!(!fg.exe.contains('/') && !fg.exe.ends_with(".app"), "a name, not a path: {}", fg.exe);
        assert_eq!((fg.thread_id, fg.elevated), (0, None));
        assert!(!current_process_elevated());
    }

    #[test]
    fn applications_are_known_by_name() {
        let own = application(own_pid());
        assert_eq!(own.hwnd, -(own_pid() as isize));
        assert!(own.exe.contains("sauron"), "{}", own.exe);
        assert_eq!(application(i32::MAX).exe, "", "gone already");
    }

    #[test]
    fn targets_are_applications() {
        let fg = Foreground { hwnd: 4711, pid: 99, ..Foreground::default() };
        assert!(is_target(-99, &fg), "the app, as the tap notes it");
        assert!(is_target(4711, &fg));
        assert!(!is_target(-98, &fg) && !is_target(99, &fg));
        // "Nothing is in front" is never a target, not even of itself.
        assert!(!is_target(0, &Foreground::default()));
    }

    #[test]
    fn expansions_go_on_only_in_the_same_place() {
        assert_eq!(may_go_on(-99, Some(99), false), Ok(()));
        assert_eq!(may_go_on(-99, Some(98), false), Err(SkipReason::ForegroundChanged));
        assert_eq!(may_go_on(-99, None, false), Err(SkipReason::ForegroundChanged));
        assert_eq!(may_go_on(0, None, false), Err(SkipReason::ForegroundChanged));
        assert_eq!(may_go_on(-99, Some(99), true), Err(SkipReason::SecureInput));
        // Read-only. No process has this id, so it can't be in front.
        assert_eq!(still_in_front(-(i32::MAX as isize)), Err(SkipReason::ForegroundChanged));
    }

    #[test]
    fn lists_take_names_and_identifiers() {
        let app = Foreground { exe: "Keychain Access".into(), ..Foreground::default() };
        let listed = |name: &str| app_listed(&app, &[name.to_owned()]) == Some(true);
        assert!(listed("keychain access") && listed("Keychain Access.app"));
        assert!(listed("/System/Applications/Utilities/Keychain Access.app"));
        assert_eq!(app_listed(&app, &["Keychain".into(), "".into()]), Some(false));
        assert_eq!(app_listed(&app, &[]), Some(false));
        assert_eq!(app_listed(&Foreground::default(), &["".into(), "Finder".into()]), Some(false));
    }

    /// The answer about an application that is certainly running. Waits for macOS where the tracker would
    /// wait for the next key: other tests make this process known to the Process Manager meanwhile.
    fn eventually(what: impl Fn() -> Option<bool>) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match what() {
                Some(answer) => return answer,
                None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                None => panic!("macOS doesn't know the Finder"),
            }
        }
    }

    #[test]
    fn running_applications_are_found_by_identifier() {
        // The Finder is always running. Its identifier in odd case is found through macOS's record of it.
        let finder = process::list().into_iter().find(|p| p.name == "Finder").expect("Finder");
        let finder = application(finder.pid);
        for name in ["finder", "com.apple.finder", "COM.APPLE.FINDER"] {
            assert!(eventually(|| app_listed(&finder, &[name.to_owned()])), "{name}");
        }
        assert!(!eventually(|| app_listed(&finder, &["com.apple.Safari".to_owned()])));
    }

    #[test]
    fn a_failed_lookup_is_not_an_answer() {
        let vault = || RunningApp {
            pid: 4711,
            name: "Tresor".into(),
            bundle_id: Some("com.example.xyz".into()),
            bundle_path: Some("/Applications/Vault.app".into()),
            executable_path: None,
            is_regular: true,
            is_hidden: false,
        };
        let names = ["com.example.xyz".to_owned()];
        assert_eq!(listed("Vault", &names, || Some(vault()), || true), Some(true));
        assert_eq!(listed("Vault", &names, || None, || true), None, "running, but macOS doesn't say what it is");
        assert_eq!(listed("Vault", &names, || None, || false), Some(false), "it has quit");
        // Without the record where the name is enough, or where there is no list.
        let unasked = || -> Option<RunningApp> { panic!("not needed") };
        assert_eq!(listed("Vault", &["vault".to_owned()], unasked, || true), Some(true));
        assert_eq!(listed("Vault", &[], unasked, || true), Some(false));
        assert_eq!(listed("Vault", &["Tresor".to_owned()], || Some(vault()), || true), Some(true), "as displayed");
        assert_eq!(listed("Vault", &["Safari".to_owned()], || Some(vault()), || true), Some(false));
    }

    #[test]
    fn missing_permissions_name_the_pane() {
        assert_eq!(missing_permission(false, false), Some(Pane::Accessibility));
        assert_eq!(missing_permission(false, true), Some(Pane::Accessibility));
        assert_eq!(missing_permission(true, false), Some(Pane::InputMonitoring));
        assert_eq!(missing_permission(true, true), None);
    }
}
