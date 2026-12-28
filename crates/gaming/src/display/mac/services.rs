//! Backlight brightness through DisplayServices, the private framework behind the brightness keys.
//!
//! macOS has no public way to set a display's brightness. DisplayServices controls built-in panels
//! and Apple's own external displays. For any other display, or should a future macOS no longer
//! have it, the answer is [`Error::Unsupported`].

use std::collections::BTreeMap;
use std::ffi::{CStr, c_int, c_void};
use std::ptr::NonNull;
use std::sync::{Mutex, OnceLock, PoisonError};

use objc2_core_graphics::CGDisplayIsAsleep;

use crate::dynamic::library_symbol;
use crate::{Error, Result};

const FRAMEWORK: &CStr = c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices";

/// One step of the brightness keys. Level 0 of the framework switches the backlight off, and with
/// it the only way to see how to get it back on.
const DIMMEST: f32 = 1.0 / 16.0;

/// Levels below [`DIMMEST`] at which displays were found. The user chose them with the brightness
/// keys, so whoever read one before changing the brightness can put it back.
static FOUND_DARK: Mutex<FoundDark> = Mutex::new(FoundDark(BTreeMap::new()));

/// Display and level in percent, as reported to the caller → the exact value below [`DIMMEST`].
struct FoundDark(BTreeMap<(u32, u32), f32>);

impl FoundDark {
    fn note(&mut self, display: u32, value: f32) {
        if value < DIMMEST {
            self.0.insert((display, to_percent(value)), value.max(0.0));
        }
    }

    /// What to set for a level in percent: exactly what was found if the display was at this level,
    /// otherwise no less than [`DIMMEST`].
    fn fraction(&self, display: u32, level: u32) -> f32 {
        let found = self.0.get(&(display, level)).copied();
        found.unwrap_or_else(|| (level.min(100) as f32 / 100.0).max(DIMMEST))
    }
}

type CanChange = unsafe extern "C" fn(display: u32) -> bool;
type Get = unsafe extern "C" fn(display: u32, brightness: *mut f32) -> c_int;
type Set = unsafe extern "C" fn(display: u32, brightness: f32) -> c_int;

#[derive(Clone, Copy)]
struct Services {
    can_change: CanChange,
    get: Get,
    set: Set,
}

fn services() -> Option<&'static Services> {
    static SERVICES: OnceLock<Option<Services>> = OnceLock::new();
    SERVICES.get_or_init(load).as_ref()
}

fn load() -> Option<Services> {
    let can_change = library_symbol(FRAMEWORK, c"DisplayServicesCanChangeBrightness")?;
    let get = library_symbol(FRAMEWORK, c"DisplayServicesGetBrightness")?;
    let set = library_symbol(FRAMEWORK, c"DisplayServicesSetBrightness")?;
    // SAFETY: these are the functions' signatures; the library stays loaded.
    unsafe {
        Some(Services {
            can_change: std::mem::transmute::<NonNull<c_void>, CanChange>(can_change),
            get: std::mem::transmute::<NonNull<c_void>, Get>(get),
            set: std::mem::transmute::<NonNull<c_void>, Set>(set),
        })
    }
}

/// Whether the system can set this display's brightness.
pub(super) fn can_change(display: u32) -> bool {
    // SAFETY: takes any display number; false for unknown ones.
    services().is_some_and(|s| unsafe { (s.can_change)(display) })
}

fn for_display(display: u32) -> Result<&'static Services> {
    let services =
        services().ok_or(Error::Unsupported("this version of macOS has no brightness control Sauron can use"))?;
    if can_change(display) {
        Ok(services)
    } else {
        Err(Error::Unsupported(
            "macOS can't set this monitor's brightness; use its own buttons, or dim it with the tint",
        ))
    }
}

pub(super) fn brightness(display: u32) -> Result<u32> {
    let services = for_display(display)?;
    let mut value = f32::NAN;
    // SAFETY: `value` is writable for the duration of the call.
    let status = unsafe { (services.get)(display, &raw mut value) };
    if status != 0 || !value.is_finite() {
        return Err(Error::Unsupported("the display doesn't report its brightness"));
    }
    // What a display says while it sleeps need not be what the user chose.
    if !CGDisplayIsAsleep(display) {
        FOUND_DARK.lock().unwrap_or_else(PoisonError::into_inner).note(display, value);
    }
    Ok(to_percent(value))
}

/// The level is 0..=100. Below [`DIMMEST`] only a level that [`brightness`] found is set.
pub(super) fn set_brightness(display: u32, level: u32) -> Result<()> {
    let services = for_display(display)?;
    let value = FOUND_DARK.lock().unwrap_or_else(PoisonError::into_inner).fraction(display, level);
    // SAFETY: a plain call with a display number and a value between 0 and 1.
    let status = unsafe { (services.set)(display, value) };
    if status == 0 { Ok(()) } else { Err(Error::Unsupported("the display refused the brightness change")) }
}

fn to_percent(value: f32) -> u32 {
    (value.clamp(0.0, 1.0) * 100.0).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(to_percent(0.0), 0);
        assert_eq!(to_percent(0.4375), 44);
        assert_eq!(to_percent(1.0), 100);
        assert_eq!(to_percent(1.6), 100, "the extra range of XDR displays");
        let nothing = FoundDark(BTreeMap::new());
        assert_eq!(nothing.fraction(1, 100), 1.0);
        assert_eq!(nothing.fraction(1, 50), 0.5);
        assert_eq!(nothing.fraction(1, 0), DIMMEST, "never off");
        for level in 7..=100 {
            assert_eq!(to_percent(nothing.fraction(1, level)), level);
        }
    }

    /// Night mode reads the brightness, changes it, may read it again, and puts it back.
    #[test]
    fn a_dark_display_can_be_put_back() {
        for (found, level) in [(0.0, 0), (0.004, 0), (0.03, 3), (0.0601, 6)] {
            let mut dark = FoundDark(BTreeMap::new());
            dark.note(1, found);
            assert_eq!(to_percent(found), level);
            dark.note(1, 0.3);
            assert_eq!(dark.fraction(1, 30), 0.3);
            assert_eq!(dark.fraction(1, level), found, "exactly as it was");
            assert_eq!(dark.fraction(1, 1), DIMMEST, "not a level it was found at");
            assert_eq!(dark.fraction(2, level), DIMMEST, "another display");
        }
        let mut dark = FoundDark(BTreeMap::new());
        dark.note(1, 0.02);
        dark.note(1, -0.5);
        assert_eq!((dark.fraction(1, 2), dark.fraction(1, 0)), (0.02, 0.0), "each of them, within the range");
        dark.note(3, DIMMEST);
        dark.note(3, 1.0);
        assert!(dark.0.keys().all(|(display, _)| *display == 1), "nothing else to remember");
    }

    /// Read-only.
    #[test]
    fn unknown_displays_are_unsupported() {
        const NONE: u32 = u32::MAX;
        assert!(!can_change(NONE));
        assert!(matches!(brightness(NONE), Err(Error::Unsupported(_))));
        assert!(matches!(set_brightness(NONE, 50), Err(Error::Unsupported(_))));
    }
}
