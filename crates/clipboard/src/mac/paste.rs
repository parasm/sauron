//! Bringing the paste target to the front and pressing ⌘V, and the other things the history wants
//! to know about running apps. Behind a trait, so that tests never touch the user's apps.

use std::time::{Duration, Instant};

use sauron_mac::keys::{self, Mods};
use sauron_mac::{app, permissions, window};

use crate::{Error, Result};

/// How long to wait for the target to be in front, on top of what activating it takes.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(600);
/// How long to wait for the user to let go of the keys that chose the entry.
const MODIFIERS_TIMEOUT: Duration = Duration::from_secs(1);
/// An app that just came to the front needs a moment before its text field has the focus.
const SETTLE: Duration = Duration::from_millis(40);

/// A running app, as the exclusion list and [`crate::ClipEntry::source_app`] know it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct App {
    pub name: String,
    pub bundle_id: Option<String>,
}

/// The apps on the screen and the keyboard.
pub(crate) trait Desk: Send + Sync {
    /// The process in front.
    fn front(&self) -> Option<i32>;
    fn app(&self, pid: i32) -> Option<App>;
    /// The app name for a bundle identifier; the identifier itself if there is no such app.
    fn name_of(&self, bundle_id: &str) -> String;
    /// Whether Sauron may press keys in other apps.
    fn may_press_keys(&self) -> bool;
    /// The process behind a window handle, `None` when it is gone.
    fn owner(&self, handle: isize) -> Option<i32>;
    fn activate(&self, handle: isize) -> sauron_mac::Result<()>;
    fn wait_for_modifiers_up(&self, timeout: Duration) -> bool;
    fn press_cmd_v(&self) -> sauron_mac::Result<()>;
}

/// The real thing.
pub(crate) struct LiveDesk;

impl Desk for LiveDesk {
    fn front(&self) -> Option<i32> {
        app::frontmost_pid()
    }

    fn app(&self, pid: i32) -> Option<App> {
        app::by_pid(pid).map(|a| App { name: a.app_name(), bundle_id: a.bundle_id })
    }

    fn name_of(&self, bundle_id: &str) -> String {
        app::resolve_name(bundle_id)
    }

    fn may_press_keys(&self) -> bool {
        permissions::accessibility()
    }

    fn owner(&self, handle: isize) -> Option<i32> {
        window::pid_of(handle)
    }

    fn activate(&self, handle: isize) -> sauron_mac::Result<()> {
        window::activate(handle)
    }

    fn wait_for_modifiers_up(&self, timeout: Duration) -> bool {
        keys::wait_for_modifiers_up(timeout)
    }

    fn press_cmd_v(&self) -> sauron_mac::Result<()> {
        keys::tap_char('v', Mods::CMD)
    }
}

/// Activates `target`, or without one waits for Sauron itself to leave the front, and presses ⌘V.
///
/// Nothing is pressed when the right app doesn't get to the front: what was copied may be private,
/// and would end up in some other window (Sauron's search field, most likely).
pub(crate) fn paste_into(desk: &dyn Desk, target: Option<isize>) -> Result<()> {
    let owner = match target {
        Some(handle) => Some(desk.owner(handle).ok_or(Error::InvalidWindow)?),
        None => None,
    };
    let me = std::process::id() as i32;
    let in_front = || match (desk.front(), owner) {
        (Some(front), Some(owner)) => front == owner,
        (Some(front), None) => front != me,
        (None, _) => false,
    };
    let switching = !in_front();
    if let Some(handle) = target {
        // The outcome is checked below. This also picks the right one of the app's windows.
        if let Err(e) = desk.activate(handle) {
            log::debug!("clipboard: activating the paste target: {e}");
        }
    }
    // Keys that are still down after this don't matter: ⌘V says itself which modifiers it has.
    desk.wait_for_modifiers_up(MODIFIERS_TIMEOUT);
    let deadline = Instant::now() + FOCUS_TIMEOUT;
    while !in_front() {
        if Instant::now() >= deadline {
            return Err(Error::TargetNotInFront);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if switching {
        std::thread::sleep(SETTLE);
    }
    desk.press_cmd_v().map_err(Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::board::tests::{BROWSER, EDITOR, FakeDesk, GONE};

    fn me() -> i32 {
        std::process::id() as i32
    }

    /// A desk with Sauron in front.
    fn desk() -> FakeDesk {
        let desk = FakeDesk::default();
        desk.set_front(Some(me()));
        desk
    }

    #[test]
    fn activates_waits_and_presses() {
        let desk = desk();
        paste_into(&desk, Some(EDITOR as isize)).unwrap();
        assert_eq!(desk.log(), ["activate 501", "modifiers", "cmd-v to 501"]);
    }

    #[test]
    fn handles_of_apps_without_windows() {
        let desk = desk();
        paste_into(&desk, Some(-(EDITOR as isize))).unwrap();
        assert_eq!(desk.log(), ["activate -501", "modifiers", "cmd-v to 501"]);
    }

    #[test]
    fn never_pastes_into_the_wrong_app() {
        let desk = desk();
        desk.with(|s| s.activation_fails = true);
        assert!(matches!(paste_into(&desk, Some(EDITOR as isize)), Err(Error::TargetNotInFront)));
        desk.set_front(Some(BROWSER));
        assert!(matches!(paste_into(&desk, Some(EDITOR as isize)), Err(Error::TargetNotInFront)));
        assert!(!desk.log().iter().any(|l| l.starts_with("cmd-v")), "{:?}", desk.log());
        assert!(matches!(paste_into(&desk, Some(GONE as isize)), Err(Error::InvalidWindow)));
        // A refusal doesn't matter when the app is in front anyway.
        desk.set_front(Some(EDITOR));
        paste_into(&desk, Some(EDITOR as isize)).unwrap();
        assert_eq!(desk.log().last().unwrap(), "cmd-v to 501");
    }

    #[test]
    fn without_a_target_waits_for_sauron_to_leave() {
        let desk = desk();
        assert!(matches!(paste_into(&desk, None), Err(Error::TargetNotInFront)), "Sauron stays in front");
        desk.set_front(None);
        assert!(matches!(paste_into(&desk, None), Err(Error::TargetNotInFront)), "nothing is in front");
        desk.set_front(Some(me()));
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                desk.set_front(Some(BROWSER));
            });
            paste_into(&desk, None).unwrap();
        });
        assert_eq!(desk.log(), ["modifiers", "modifiers", "modifiers", "cmd-v to 502"]);
    }

    /// Read-only: looks at this process and the app in front.
    #[test]
    fn the_live_desk_answers() {
        assert_eq!(LiveDesk.owner(-(me() as isize)), Some(me()));
        assert_eq!(LiveDesk.owner(0), None);
        assert_eq!(LiveDesk.owner(-(GONE as isize)), None);
        assert_eq!(LiveDesk.app(-1), None);
        if let Some(app) = LiveDesk.front().and_then(|pid| LiveDesk.app(pid)) {
            assert!(!app.name.is_empty() && !app.name.contains('/'));
        }
        assert_eq!(LiveDesk.name_of("com.apple.finder"), "Finder");
        assert_eq!(LiveDesk.name_of("org.example.missing"), "org.example.missing");
    }
}
