//! Spaces, macOS's virtual desktops.
//!
//! Apps can't switch, add or remove Spaces, so switching is done like the user would: by pressing
//! the shortcut from System Settings → Keyboard → Keyboard Shortcuts → Mission Control, ⌃← and
//! ⌃→ unless changed there. Adding and removing needs the mouse in Mission Control.

use sauron_mac::keys::{self, Mods};
use sauron_mac::permissions;

use super::dynamic::optional_function;
use super::spaces::Spaces;
use crate::{Direction, Error, MODIFIER_RELEASE_TIMEOUT, Result};

/// Found on every key event this crate posts (in `kCGEventSourceUserData`), so that event taps can
/// tell them from the user's. The same for all of Sauron.
pub const INJECTED_INPUT_MARKER: usize = keys::EVENT_MARK as usize;

optional_function! {
    /// `bool CGSIsSymbolicHotKeyEnabled(CGSSymbolicHotKey)`: private, as is the next one.
    is_hot_key_enabled = c"CGSIsSymbolicHotKeyEnabled" as unsafe extern "C" fn(i32) -> u8
}
optional_function! {
    /// `CGError CGSGetSymbolicHotKeyValue(CGSSymbolicHotKey, unichar *character, unichar *keyCode,
    /// CGSModifierFlags *modifiers)`. The last one is an enum; places for 64 bits fit any size.
    get_hot_key = c"CGSGetSymbolicHotKeyValue" as unsafe extern "C" fn(i32, *mut u64, *mut u64, *mut u64) -> i32
}

/// Switches to the previous or next Space, full-screen windows included, by pressing the user's
/// shortcut for it. Nothing happens at either end. Blocks up to [`MODIFIER_RELEASE_TIMEOUT`] while
/// the user holds modifier keys.
///
/// Needs Accessibility (`Error::PermissionNeeded`). `Error::Unsupported` when the shortcut is
/// turned off or contains the Globe key, which can't be pressed for the user: the keys would then
/// go to the app in front and do something else there.
pub fn switch_desktop(direction: Direction) -> Result<()> {
    if !permissions::accessibility() {
        return Err(Error::PermissionNeeded);
    }
    let (keycode, mods) = shortcut(direction, read_hot_key(direction))?;
    if !keys::wait_for_modifiers_up(MODIFIER_RELEASE_TIMEOUT) {
        log::debug!("modifier keys still held; switching desktops anyway");
    }
    Ok(keys::tap(keycode, mods)?)
}

const SHORTCUT_OFF: Error = Error::Unsupported(
    "Turn on “Move left a space” and “Move right a space” under System Settings → Keyboard → Keyboard Shortcuts → Mission Control",
);

const SHORTCUT_WITH_GLOBE: Error = Error::Unsupported(
    "Sauron can't press shortcuts with the Globe key. Choose others for “Move left a space” and “Move right a space” under System Settings → Keyboard → Keyboard Shortcuts → Mission Control",
);

/// Not possible on macOS: always `Error::Unsupported`.
pub fn new_desktop() -> Result<()> {
    Err(Error::Unsupported("macOS doesn't let apps add a desktop. Open Mission Control and click + at the top"))
}

/// Not possible on macOS: always `Error::Unsupported`.
pub fn close_desktop() -> Result<()> {
    Err(Error::Unsupported("macOS doesn't let apps close a desktop. Open Mission Control and click × on it"))
}

/// Number of Spaces on the display with the keyboard focus, and the zero-based index of the one
/// showing. Counts what [`switch_desktop`] steps through, so each full-screen window too. `None` if
/// macOS doesn't say.
pub fn desktops() -> Option<(usize, usize)> {
    Spaces::read()?.active_position()
}

/// A system-wide shortcut as set by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HotKey {
    enabled: bool,
    keycode: u16,
    /// `CGEventFlags`
    flags: u64,
}

/// The shortcut for a neighbouring Space. `None` if macOS doesn't say.
fn read_hot_key(direction: Direction) -> Option<HotKey> {
    let id = match direction {
        Direction::Left => 79,
        Direction::Right => 81,
    };
    let (is_enabled, get) = (is_hot_key_enabled()?, get_hot_key()?);
    let (mut character, mut keycode, mut flags) = (0u64, 0u64, 0u64);
    // SAFETY: the signatures are as declared above; the places are valid and large enough.
    let (enabled, status) =
        unsafe { (is_enabled(id) != 0, get(id, &raw mut character, &raw mut keycode, &raw mut flags)) };
    // All Macs are little-endian: smaller values are in the lower bits.
    (status == 0).then_some(HotKey { enabled, keycode: keycode as u16, flags })
}

/// What to press.
fn shortcut(direction: Direction, hot_key: Option<HotKey>) -> Result<(u16, Mods)> {
    /// The key code of a shortcut without a key.
    const NO_KEY: u16 = 0xFFFF;
    const FLAGS: [(u64, Mods); 4] =
        [(0x2_0000, Mods::SHIFT), (0x4_0000, Mods::CONTROL), (0x8_0000, Mods::OPTION), (0x10_0000, Mods::CMD)];
    /// The Globe (Fn) key, or a key that sets it by itself.
    const SECONDARY_FN: u64 = 0x80_0000;

    match hot_key {
        Some(key) if !key.enabled || key.keycode == NO_KEY => Err(SHORTCUT_OFF),
        // `sauron_mac` has no such modifier. Without it, Globe-J would type a J.
        Some(key) if key.flags & SECONDARY_FN != 0 && !is_function_key(key.keycode) => Err(SHORTCUT_WITH_GLOBE),
        Some(key) => {
            let mods =
                FLAGS.iter().filter(|(flag, _)| key.flags & flag != 0).fold(Mods::empty(), |all, (_, m)| all | *m);
            Ok((key.keycode, mods))
        }
        // The default.
        None => Ok((
            match direction {
                Direction::Left => keys::LEFT,
                Direction::Right => keys::RIGHT,
            },
            Mods::CONTROL,
        )),
    }
}

/// Whether pressing the key sets the flag of the Globe key by itself: arrows, navigation keys, Clear,
/// F1 to F19, and those for Mission Control, brightness and the like.
fn is_function_key(keycode: u16) -> bool {
    matches!(keycode, 64 | 71 | 79 | 80 | 96..=101 | 103 | 105..=107 | 109 | 111 | 113..=126)
        || matches!(keycode, 129..=131 | 144 | 145 | 160 | 176..=178)
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_graphics::{CGEvent, CGEventFlags};

    // Switching itself would change what is on the user's screen; nothing here posts a key.

    #[test]
    fn the_users_shortcut_or_the_default() {
        let press = |direction, hot_key| shortcut(direction, hot_key).unwrap();
        let default = HotKey { enabled: true, keycode: keys::LEFT, flags: 0x84_0000 };
        assert_eq!(press(Direction::Left, Some(default)), (keys::LEFT, Mods::CONTROL));
        assert_eq!(press(Direction::Left, None), (keys::LEFT, Mods::CONTROL));
        assert_eq!(press(Direction::Right, None), (keys::RIGHT, Mods::CONTROL));
        let custom = HotKey { keycode: 38, flags: 0x1A_0000, ..default };
        assert_eq!(press(Direction::Left, Some(custom)), (38, Mods::CMD | Mods::OPTION | Mods::SHIFT));
    }

    #[test]
    fn nothing_is_pressed_that_would_mean_something_else() {
        let reason = |keycode, flags, enabled| {
            shortcut(Direction::Left, Some(HotKey { enabled, keycode, flags })).unwrap_err().to_string()
        };
        assert_eq!(reason(keys::LEFT, 0x84_0000, false), SHORTCUT_OFF.to_string());
        assert_eq!(reason(0xFFFF, 0x84_0000, true), SHORTCUT_OFF.to_string());
        // Globe-J, with and without Control.
        for flags in [0x80_0000, 0x84_0000] {
            assert_eq!(reason(38, flags, true), SHORTCUT_WITH_GLOBE.to_string());
        }
        for message in [SHORTCUT_OFF, SHORTCUT_WITH_GLOBE].map(|e| e.to_string()) {
            assert!(message.contains("Move left a space") && message.contains("System Settings"), "{message}");
        }
    }

    /// Looks at events it creates and doesn't post.
    #[test]
    fn which_keys_set_the_flag_of_the_globe_key() {
        let sets_it = |keycode| {
            let event = CGEvent::new_keyboard_event(None, keycode, true).expect("an event");
            CGEvent::flags(Some(&event)).contains(CGEventFlags::MaskSecondaryFn)
        };
        const A: u16 = 0;
        if sets_it(A) {
            println!("somebody is holding the Globe key");
            return;
        }
        // Without the modifier keys, which are no shortcuts by themselves.
        for keycode in (0..=255).filter(|k| !(54..=63).contains(k)) {
            assert_eq!(is_function_key(keycode), sets_it(keycode), "key {keycode}");
        }
    }

    /// Read-only. Not required (there is a default), but worth knowing when a macOS version drops
    /// these.
    #[test]
    fn macos_still_tells_the_shortcut() {
        for direction in [Direction::Left, Direction::Right] {
            let key = read_hot_key(direction).expect("an answer");
            println!("{direction}: {key:?} -> {:?}", shortcut(direction, Some(key)));
        }
    }

    #[test]
    fn adding_and_closing_is_not_supported() {
        for r in [new_desktop(), close_desktop()] {
            let message = r.unwrap_err().to_string();
            assert!(message.contains("Mission Control"), "{message}");
        }
    }

    /// Read-only.
    #[test]
    fn smoke_desktops() {
        let (count, current) = desktops().expect("an answer");
        assert!(count >= 1 && current < count, "{count} desktops, current {current}");
        println!("{count} Space(s), current index {current}");
    }

    #[test]
    fn events_are_marked_like_all_of_sauron() {
        assert_eq!(INJECTED_INPUT_MARKER as i64, keys::EVENT_MARK);
    }

    /// Changes state: `cargo test --manifest-path crates/desktop/Cargo.toml -- --ignored desktop_round_trip --nocapture`
    /// Switches right and back left (no-op when there is only one Space). Needs Accessibility.
    #[test]
    #[ignore = "switches the user's Space"]
    fn desktop_round_trip() {
        let before = desktops();
        switch_desktop(Direction::Right).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        switch_desktop(Direction::Left).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert_eq!(desktops(), before);
    }
}
