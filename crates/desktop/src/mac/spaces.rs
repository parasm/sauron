//! Which Spaces there are and which windows are on them.
//!
//! macOS has no public API for this. The window server's own functions have been the same since
//! OS X 10.7, and every window switcher for the Mac relies on them. They only answer questions;
//! nothing here changes a Space. When one is missing or answers something unexpected, the result
//! is `None` and callers do without: windows on other Spaces aren't listed then.
//!
//! What the answers mean for a window that can't be seen (checked with windows in each state):
//!
//! | window                                         | its Spaces               |
//! |------------------------------------------------|--------------------------|
//! | on another Space                               | that one, not showing    |
//! | minimized, or of a hidden app                  | the one it was on        |
//! | taken off the screen by its app, for later use | the one it was on        |
//! | closed, a tab in the background, never shown   | none                     |

use std::ptr::NonNull;

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, ConcreteType};

use super::dynamic::optional_function;

optional_function! {
    /// `CGSConnectionID CGSMainConnectionID(void)`: this process's connection to the window server.
    main_connection = c"CGSMainConnectionID" as unsafe extern "C" fn() -> i32
}
optional_function! {
    /// `CGSSpaceID CGSGetActiveSpace(CGSConnectionID)`
    get_active_space = c"CGSGetActiveSpace" as unsafe extern "C" fn(i32) -> u64
}
optional_function! {
    /// `CFArrayRef CGSCopyManagedDisplaySpaces(CGSConnectionID)`: one dictionary per display.
    copy_display_spaces = c"CGSCopyManagedDisplaySpaces" as unsafe extern "C" fn(i32) -> Option<NonNull<CFArray>>
}
optional_function! {
    /// `CFArrayRef CGSCopySpacesForWindows(CGSConnectionID, CGSSpaceMask, CFArrayRef windowIDs)`:
    /// the ids of the Spaces.
    copy_spaces_for_windows = c"CGSCopySpacesForWindows"
        as unsafe extern "C" fn(i32, i32, &CFArray) -> Option<NonNull<CFArray>>
}

/// `kCGSAllSpacesMask`: visible or not, and of every kind.
const ALL_SPACES: i32 = 7;

/// The `type` of a Space that belongs to a full-screen window (or two side by side).
const FULL_SCREEN: i64 = 4;

/// The Spaces of all displays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Spaces(Vec<DisplaySpaces>);

/// The Spaces of one display (of all displays together when "Displays have separate Spaces" is
/// turned off).
#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplaySpaces {
    /// The one showing.
    current: u64,
    /// In the order of Mission Control.
    all: Vec<Space>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Space {
    id: u64,
    full_screen: bool,
}

/// Where a window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// On a Space that is showing on some display.
    Here,
    /// Only on Spaces that aren't showing.
    Elsewhere,
    /// On none: not a window anybody could switch to.
    Nowhere,
    /// macOS didn't say.
    Unknown,
}

impl Spaces {
    pub(super) fn read() -> Option<Self> {
        let (connection, copy) = (main_connection()?, copy_display_spaces()?);
        // SAFETY: the signatures are as declared above. The result follows the Copy rule.
        let displays = unsafe { CFRetained::from_raw(copy(connection())?) };
        parse(&displays)
    }

    fn space(&self, id: u64) -> Option<&Space> {
        self.0.iter().flat_map(|d| &d.all).find(|s| s.id == id)
    }

    /// Where a window on the Spaces `on` ([`of_window`]) is.
    fn place(&self, on: &[u64]) -> Place {
        if on.is_empty() {
            Place::Nowhere
        } else if self.0.iter().any(|d| on.contains(&d.current)) {
            Place::Here
        } else {
            Place::Elsewhere
        }
    }

    /// Where the window with this `CGWindowID` is.
    pub(super) fn place_of(&self, window: u32) -> Place {
        of_window(window).map_or(Place::Unknown, |on| self.place(&on))
    }

    /// Whether the window is on the Space of a full-screen window.
    pub(super) fn is_on_full_screen_space(&self, window: u32) -> bool {
        of_window(window).unwrap_or_default().iter().any(|&id| self.space(id).is_some_and(|s| s.full_screen))
    }

    /// How many Spaces the display showing `active` has, and which one of them that is.
    fn position(&self, active: u64) -> Option<(usize, usize)> {
        let display = self.0.iter().find(|d| d.current == active)?;
        Some((display.all.len(), display.all.iter().position(|s| s.id == active)?))
    }

    /// [`Spaces::position`] of the Space with the keyboard focus.
    pub(super) fn active_position(&self) -> Option<(usize, usize)> {
        let (connection, active) = (main_connection()?, get_active_space()?);
        // SAFETY: the signatures are as declared above.
        self.position(unsafe { active(connection()) })
    }
}

/// The Spaces a window is on.
fn of_window(window: u32) -> Option<Vec<u64>> {
    let (connection, copy) = (main_connection()?, copy_spaces_for_windows()?);
    let ids = CFArray::from_retained_objects(&[CFNumber::new_i64(window.into())]);
    // SAFETY: the signatures are as declared above; the array holds window ids as CFNumbers. The
    // result follows the Copy rule.
    let spaces = unsafe { CFRetained::from_raw(copy(connection(), ALL_SPACES, ids.as_opaque())?) };
    Some(items::<CFNumber>(&spaces).iter().filter_map(|n| n.as_i64()).map(|id| id as u64).collect())
}

fn parse(displays: &CFArray) -> Option<Spaces> {
    let spaces: Vec<DisplaySpaces> = items::<CFDictionary>(displays).iter().filter_map(|d| parse_display(d)).collect();
    (!spaces.is_empty()).then_some(Spaces(spaces))
}

fn parse_display(display: &CFDictionary) -> Option<DisplaySpaces> {
    let current = parse_space(&*value::<CFDictionary>(display, "Current Space")?)?.id;
    let all = value::<CFArray>(display, "Spaces")?;
    Some(DisplaySpaces { current, all: items::<CFDictionary>(&all).iter().filter_map(|s| parse_space(s)).collect() })
}

fn parse_space(space: &CFDictionary) -> Option<Space> {
    let number = |key| value::<CFNumber>(space, key).and_then(|n| n.as_i64());
    Some(Space { id: number("id64")? as u64, full_screen: number("type") == Some(FULL_SCREEN) })
}

/// A dictionary's value for `key`, if it is a `T`.
fn value<T: ConcreteType>(dictionary: &CFDictionary, key: &'static str) -> Option<CFRetained<T>> {
    // SAFETY: the dictionaries hold CoreFoundation objects under CFString keys. Looking up a key
    // compares it with CFEqual, and the value's type is checked below.
    let dictionary = unsafe { dictionary.cast_unchecked::<CFString, CFType>() };
    dictionary.get(&CFString::from_static_str(key))?.downcast::<T>().ok()
}

/// The array's items that are a `T`.
fn items<T: ConcreteType>(array: &CFArray) -> Vec<CFRetained<T>> {
    // SAFETY: the arrays hold CoreFoundation objects; each one's type is checked.
    let array = unsafe { array.cast_unchecked::<CFType>() };
    array.iter().filter_map(|item| item.downcast::<T>().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary(entries: &[(&'static str, &CFType)]) -> CFRetained<CFDictionary> {
        let keys: Vec<_> = entries.iter().map(|(k, _)| CFString::from_static_str(k)).collect();
        let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
        let values: Vec<&CFType> = entries.iter().map(|(_, v)| *v).collect();
        let typed = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        // SAFETY: only forgets the types.
        unsafe { CFRetained::cast_unchecked(typed) }
    }

    fn array(items: &[CFRetained<CFDictionary>]) -> CFRetained<CFArray> {
        // SAFETY: only forgets the type.
        unsafe { CFRetained::cast_unchecked(CFArray::from_retained_objects(items)) }
    }

    fn space(id: i64, kind: i64) -> CFRetained<CFDictionary> {
        let (id, kind) = (CFNumber::new_i64(id), CFNumber::new_i64(kind));
        dictionary(&[("id64", &id), ("ManagedSpaceID", &id), ("type", &kind)])
    }

    fn display(current: &CFDictionary, all: &[CFRetained<CFDictionary>]) -> CFRetained<CFDictionary> {
        let name = CFString::from_static_str("37D8832A-2D66-02CA-B9F7-8F30A301B230");
        dictionary(&[("Current Space", current), ("Display Identifier", &name), ("Spaces", &array(all))])
    }

    /// Two displays: three Spaces with the last in full screen, and two.
    fn example() -> Spaces {
        let first = display(&space(3, 0), &[space(1, 0), space(3, 0), space(40, 4)]);
        let second = display(&space(7, 0), &[space(7, 0), space(8, 0)]);
        parse(&array(&[first, second])).expect("well-formed")
    }

    #[test]
    fn parsing_the_window_servers_answer() {
        let user = |id| Space { id, full_screen: false };
        assert_eq!(
            example().0,
            [
                DisplaySpaces { current: 3, all: vec![user(1), user(3), Space { id: 40, full_screen: true }] },
                DisplaySpaces { current: 7, all: vec![user(7), user(8)] },
            ]
        );
    }

    #[test]
    fn odd_answers_are_not_believed() {
        assert_eq!(parse(&array(&[])), None);
        assert_eq!(parse(&array(&[dictionary(&[])])), None);
        let text = CFString::from_static_str("3");
        let wrong_types = dictionary(&[("Current Space", &text), ("Spaces", &text)]);
        let good = display(&space(1, 0), &[space(1, 0), dictionary(&[("id64", &text)])]);
        let parsed = parse(&array(&[wrong_types, good])).expect("the good one");
        assert_eq!(parsed.0.len(), 1);
        assert_eq!(parsed.0[0].all.len(), 1);
    }

    #[test]
    fn where_windows_are() {
        let spaces = example();
        assert_eq!(spaces.place(&[3]), Place::Here);
        assert_eq!(spaces.place(&[7]), Place::Here, "showing on the second display");
        assert_eq!(spaces.place(&[1, 3]), Place::Here, "on several Spaces");
        assert_eq!(spaces.place(&[1]), Place::Elsewhere);
        assert_eq!(spaces.place(&[40, 8]), Place::Elsewhere);
        assert_eq!(spaces.place(&[]), Place::Nowhere);
        assert!(spaces.space(40).is_some_and(|s| s.full_screen));
    }

    #[test]
    fn counting() {
        let spaces = example();
        assert_eq!(spaces.position(3), Some((3, 1)));
        assert_eq!(spaces.position(7), Some((2, 0)));
        assert_eq!(spaces.position(8), None, "exists, but isn't showing");
        assert_eq!(spaces.position(99), None);
    }

    /// Read-only. Not required (there are fallbacks), but worth knowing when a macOS version
    /// drops these.
    #[test]
    fn the_window_server_still_answers() {
        let spaces = Spaces::read().expect("the Spaces");
        let (count, current) = spaces.active_position().expect("the active Space");
        assert!(current < count);
        // Whatever is on the screen is on a Space that is showing. It may be closed by now.
        for w in sauron_mac::window::list(false).iter().filter(|w| w.is_ordinary()) {
            let place = spaces.place_of(w.id);
            if sauron_mac::window::get(w.id).is_some_and(|w| w.on_screen) && Spaces::read().as_ref() == Some(&spaces) {
                assert_eq!(place, Place::Here, "window {} of {}", w.id, w.owner);
            }
        }
        assert_eq!(spaces.place_of(u32::MAX), Place::Nowhere);
        assert!(!spaces.is_on_full_screen_space(u32::MAX));
    }
}
