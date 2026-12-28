//! Tracking speed and pointer acceleration through the HID event system.
//!
//! Two properties are in play, both documented in the SDK (`IOKit/hid/IOHIDEventServiceKeys.h`)
//! and both what System Settings sets:
//!
//! * `HIDMouseAcceleration`: the tracking speed as a 16.16 fixed-point number, 0 to 3. A negative
//!   number turns acceleration off, and the speed with it. That was the only way before macOS 14.
//! * `HIDUseLinearScalingMouseAcceleration`: since macOS 14, 1 turns acceleration off and keeps
//!   the speed. It has to be a number; the pointer filter ignores a boolean.
//!
//! What to write is decided by pure functions on [`Live`]; reading, writing and checking that the
//! value was taken are at the end.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use objc2_core_foundation::{
    CFBoolean, CFNumber, CFPreferencesCopyAppValue, CFPreferencesSetValue, CFPreferencesSynchronize, CFRetained,
    CFString, CFType, kCFPreferencesAnyApplication, kCFPreferencesAnyHost, kCFPreferencesCurrentUser,
};
use objc2_io_kit::IOHIDEventSystemClient;

use super::MIN_SPEED;
use crate::{Error, Result};

/// 1.0 in 16.16 fixed point.
const ONE: i32 = 0x1_0000;

/// The tracking speeds behind 1..=20, in 1/65536. The notches of the slider in System Settings
/// (0, 0.125, 0.5, 0.6875, 0.875, 1, 1.5, 2, 2.5, 3) are all among them, so what the user chose
/// there survives being read and applied again.
const SCALES: [i32; 20] = {
    let thirty_seconds = [0, 4, 8, 12, 16, 19, 22, 25, 28, 32, 36, 40, 44, 48, 56, 64, 72, 80, 88, 96];
    let mut scales = [0; 20];
    let mut i = 0;
    while i < scales.len() {
        scales[i] = thirty_seconds[i] * (ONE / 32);
        i += 1;
    }
    scales
};

/// A new Mac's tracking speed.
const DEFAULT_SCALE: i32 = SCALES[6];

/// "Acceleration off" the old way.
const CLASSIC_OFF: i32 = -ONE;

fn scale_for(speed: u8) -> i32 {
    let index = usize::from(speed.saturating_sub(MIN_SPEED)).min(SCALES.len() - 1);
    SCALES[index]
}

/// The speed whose tracking speed is nearest; the slower of two equally near.
fn nearest_speed(scale: i32) -> u8 {
    let distance = |s: i32| (i64::from(s) - i64::from(scale)).abs();
    let index = (0..SCALES.len()).min_by_key(|&i| distance(SCALES[i])).unwrap_or(0);
    MIN_SPEED + index as u8
}

/// The macOS tracking speed (`com.apple.mouse.scaling`, 0.0 to 3.0) for a pointer speed; speeds
/// outside 1..=20 count as the nearest one inside.
pub fn speed_to_tracking(speed: u8) -> f64 {
    f64::from(scale_for(speed)) / f64::from(ONE)
}

/// The pointer speed (1..=20) nearest to a macOS tracking speed.
pub fn tracking_to_speed(tracking: f64) -> u8 {
    nearest_speed(to_fixed(tracking))
}

fn to_fixed(tracking: f64) -> i32 {
    // `as` saturates, and turns NaN into 0.
    (tracking * f64::from(ONE)).round() as i32
}

/// The two properties in force.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Live {
    /// `HIDMouseAcceleration`; negative for "off" the old way.
    scale: i32,
    /// `HIDUseLinearScalingMouseAcceleration`.
    linear: bool,
}

impl Live {
    fn accelerated(self) -> bool {
        self.scale >= 0 && !self.linear
    }

    /// The state in our terms. `unsaid` is the tracking speed to assume while the property says
    /// "off" in its place.
    fn profile(self, unsaid: i32) -> (u8, bool) {
        let scale = if self.scale < 0 { unsaid } else { self.scale };
        (nearest_speed(scale), self.accelerated())
    }

    /// With another speed, and acceleration on or off as before. Without the linear switch, a
    /// pointer without acceleration has no speed, so nothing changes then.
    fn with_scale(self, scale: i32, has_linear: bool) -> Live {
        if self.scale >= 0 {
            Live { scale, ..self }
        } else if has_linear {
            Live { scale, linear: true }
        } else {
            self
        }
    }

    /// With acceleration on or off and the speed as before; `unsaid` as in [`Live::profile`].
    fn with_acceleration(self, on: bool, unsaid: i32, has_linear: bool) -> Live {
        if on == self.accelerated() {
            self
        } else if on {
            Live { scale: if self.scale < 0 { unsaid } else { self.scale }, linear: false }
        } else if has_linear {
            Live { linear: true, ..self }
        } else {
            Live { scale: CLASSIC_OFF, ..self }
        }
    }
}

/// What has to be remembered between calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Memory {
    /// The state we put in force last. When it is another one now, somebody else changed it.
    last: Option<Live>,
    /// The latest state that wasn't ours, and how [`Live::profile`] saw it.
    own: Option<(Live, (u8, bool))>,
    /// The tracking speed that applies again once acceleration is back on, when the property
    /// can't hold it.
    unsaid: Option<i32>,
}

impl Memory {
    /// Speeds are rounded to 1..=20 when they are read. When the result of a change is what the
    /// user had before we came, give back exactly that instead of its rounded form.
    fn snap(&self, to: Live, unsaid: i32) -> Live {
        match self.own {
            Some((own, profile)) if to.profile(unsaid) == profile => own,
            _ => to,
        }
    }
}

static MEMORY: Mutex<Memory> = Mutex::new(Memory { last: None, own: None, unsaid: None });

fn memory() -> MutexGuard<'static, Memory> {
    MEMORY.lock().unwrap_or_else(|p| p.into_inner())
}

pub(super) fn pointer_speed() -> Result<u8> {
    let unsaid = memory().unsaid;
    Ok(Hid::open()?.live().profile(unsaid.unwrap_or_else(saved_or_default_scale)).0)
}

pub(super) fn acceleration() -> Result<bool> {
    Ok(Hid::open()?.live().accelerated())
}

/// The speed has been checked.
pub(super) fn set_pointer_speed(speed: u8, persist: bool) -> Result<()> {
    change(Setting::Scale(scale_for(speed)), persist)
}

pub(super) fn set_acceleration(on: bool, persist: bool) -> Result<()> {
    change(Setting::Acceleration(on), persist)
}

/// One change the caller asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Scale(i32),
    Acceleration(bool),
}

impl Memory {
    /// The state to go to from `live`. Pure apart from what it notes for the next time.
    /// `saved` is the tracking speed to assume when nothing is known about it.
    fn plan(&mut self, setting: Setting, live: Live, saved: i32, has_linear: bool) -> Live {
        if self.last != Some(live) {
            self.unsaid = None;
            self.own = Some((live, live.profile(saved)));
        }
        let unsaid = self.unsaid.unwrap_or(saved);
        let to = match setting {
            Setting::Scale(scale) => {
                self.unsaid = Some(scale);
                live.with_scale(scale, has_linear)
            }
            Setting::Acceleration(on) => live.with_acceleration(on, unsaid, has_linear),
        };
        let to = self.snap(to, self.unsaid.unwrap_or(saved));
        self.last = Some(to);
        to
    }
}

/// Reads the state, changes it, checks that the change was taken, and saves it if asked to.
fn change(setting: Setting, persist: bool) -> Result<()> {
    // Held throughout, so that two callers don't mix their halves of a profile.
    let mut memory = memory();
    let hid = Hid::open()?;
    let from = hid.live();
    let has_linear = has_linear_switch();
    let mut next = *memory;
    let to = next.plan(setting, from, saved_or_default_scale(), has_linear);
    hid.write(from, to)?;
    *memory = next;
    if persist { save(preferences_for(setting, from, to, has_linear)) } else { Ok(()) }
}

/// What to write to the preferences: the setting asked for, and the other one only if it had to
/// change with it. A change for this session alone must not slip in.
fn preferences_for(setting: Setting, from: Live, to: Live, has_linear: bool) -> (Option<i32>, Option<bool>) {
    let scale = matches!(setting, Setting::Scale(_)) || to.scale != from.scale;
    let linear = has_linear && (matches!(setting, Setting::Acceleration(_)) || to.linear != from.linear);
    (scale.then_some(to.scale), linear.then_some(to.linear))
}

/// The tracking speed to assume while the property says "off" in its place.
fn saved_or_default_scale() -> i32 {
    saved_scale().filter(|&s| s >= 0).unwrap_or(DEFAULT_SCALE)
}

/// Whether this macOS knows `HIDUseLinearScalingMouseAcceleration` (macOS 14, which introduced
/// the "Pointer acceleration" switch).
fn has_linear_switch() -> bool {
    static KNOWN: OnceLock<bool> = OnceLock::new();
    *KNOWN.get_or_init(|| macos_major().is_none_or(|major| major >= 14))
}

fn macos_major() -> Option<u32> {
    let mut buffer = [0u8; 32];
    let mut length = buffer.len();
    // SAFETY: the name is NUL-terminated; at most `length` bytes are written to the buffer and
    // `length` is set to their number.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &raw mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    major_version(std::str::from_utf8(buffer.get(..length)?).ok()?)
}

fn major_version(version: &str) -> Option<u32> {
    version.trim_end_matches('\0').split('.').next()?.parse().ok()
}

// ---------------------------------------------------------------------------------------------
// The HID event system
// ---------------------------------------------------------------------------------------------

const TRACKING_SPEED: &str = "HIDMouseAcceleration";
const LINEAR: &str = "HIDUseLinearScalingMouseAcceleration";

/// A connection to the HID event system. Needs no permission: it can't see any events.
struct Hid(CFRetained<IOHIDEventSystemClient>);

impl Hid {
    fn open() -> Result<Self> {
        // The binding's constructor panics when the connection fails; this one doesn't.
        unsafe extern "C" {
            fn IOHIDEventSystemClientCreateSimpleClient(allocator: *const c_void) -> *mut IOHIDEventSystemClient;
        }
        // SAFETY: a null allocator means the default one. The result is null or a new reference,
        // which `CFRetained` takes over.
        let client = unsafe {
            NonNull::new(IOHIDEventSystemClientCreateSimpleClient(std::ptr::null())).map(|c| CFRetained::from_raw(c))
        };
        client.map(Self).ok_or(Error::Unsupported("macOS doesn't give access to the pointer settings"))
    }

    fn number(&self, key: &str) -> Option<i64> {
        let value = self.0.property(&CFString::from_str(key))?;
        match value.downcast::<CFNumber>() {
            Ok(number) => number.as_i64(),
            Err(value) => value.downcast::<CFBoolean>().ok().map(|b| i64::from(b.as_bool())),
        }
    }

    fn set_number(&self, key: &str, value: i32) -> bool {
        // SAFETY: both properties are numbers.
        unsafe { self.0.set_property(&CFString::from_str(key), &CFNumber::new_i32(value)) }
    }

    /// The state in force. An unset tracking speed is the one in the preferences, or the default.
    fn live(&self) -> Live {
        Live {
            scale: self
                .number(TRACKING_SPEED)
                .and_then(|n| i32::try_from(n).ok())
                .or_else(saved_scale)
                .unwrap_or(DEFAULT_SCALE),
            linear: self.number(LINEAR).is_some_and(|n| n != 0),
        }
    }

    /// Sets what differs between the two states.
    fn put(&self, from: Live, to: Live) -> bool {
        let mut accepted = true;
        // Whichever way it goes, acceleration is never on in between unless it is at one end.
        if to.linear && !from.linear {
            accepted &= self.set_number(LINEAR, 1);
        }
        if to.scale != from.scale {
            accepted &= self.set_number(TRACKING_SPEED, to.scale);
        }
        if from.linear && !to.linear {
            accepted &= self.set_number(LINEAR, 0);
        }
        accepted
    }

    /// Goes from one state to the other and checks that it is in force. All or nothing: if it
    /// isn't, the old state is put back.
    fn write(&self, from: Live, to: Live) -> Result<()> {
        /// Setting is synchronous as far as we know; this is for the case that it isn't.
        const TRIES: u32 = 4;

        let accepted = self.put(from, to);
        for attempt in 0..TRIES {
            if accepted && self.live() == to {
                return Ok(());
            }
            if !accepted || attempt + 1 == TRIES {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.put(to, from);
        Err(Error::Unsupported("macOS didn't accept the pointer setting"))
    }
}

// ---------------------------------------------------------------------------------------------
// The user's preferences
// ---------------------------------------------------------------------------------------------

const SCALING_PREFERENCE: &str = "com.apple.mouse.scaling";
const LINEAR_PREFERENCE: &str = "com.apple.mouse.linear";

/// The tracking speed in the preferences; may be negative.
fn saved_scale() -> Option<i32> {
    // SAFETY: a constant string exported by CoreFoundation.
    let everywhere = unsafe { kCFPreferencesAnyApplication };
    let value = CFPreferencesCopyAppValue(&CFString::from_str(SCALING_PREFERENCE), everywhere)?;
    value.downcast_ref::<CFNumber>()?.as_f64().map(to_fixed)
}

/// Writes the tracking speed and the linear switch to the global preferences, as System Settings
/// does.
fn save((scale, linear): (Option<i32>, Option<bool>)) -> Result<()> {
    if let Some(scale) = scale {
        save_value(SCALING_PREFERENCE, &CFNumber::new_f64(f64::from(scale) / f64::from(ONE)));
    }
    if let Some(linear) = linear {
        save_value(LINEAR_PREFERENCE, CFBoolean::new(linear));
    }
    // SAFETY: constant strings exported by CoreFoundation.
    let written = unsafe {
        CFPreferencesSynchronize(kCFPreferencesAnyApplication, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
    };
    if written {
        Ok(())
    } else {
        Err(Error::Unsupported("the pointer settings could not be saved; they last until log-out"))
    }
}

fn save_value(key: &str, value: &CFType) {
    // SAFETY: numbers and booleans are property list types; the constants are exported by
    // CoreFoundation.
    unsafe {
        CFPreferencesSetValue(
            &CFString::from_str(key),
            Some(value),
            kCFPreferencesAnyApplication,
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::{DEFAULT_SPEED, MAX_SPEED, MouseProfile};

    const ON: Live = Live { scale: 2 * ONE, linear: false };
    const OFF: Live = Live { scale: 2 * ONE, linear: true };
    const OFF_CLASSIC: Live = Live { scale: CLASSIC_OFF, linear: false };

    #[test]
    fn every_speed_has_its_own_tracking_speed() {
        assert!(SCALES.windows(2).all(|w| w[0] < w[1]), "{SCALES:?}");
        assert_eq!(speed_to_tracking(MIN_SPEED), 0.0);
        assert_eq!(speed_to_tracking(DEFAULT_SPEED), 1.0);
        assert_eq!(speed_to_tracking(MAX_SPEED), 3.0);
        for speed in MIN_SPEED..=MAX_SPEED {
            assert_eq!(tracking_to_speed(speed_to_tracking(speed)), speed);
        }
        assert_eq!(speed_to_tracking(MouseProfile::MACOS_DEFAULT.speed), 0.6875);
        assert_eq!(scale_for(MouseProfile::MACOS_DEFAULT.speed), DEFAULT_SCALE);
        assert_eq!(speed_to_tracking(0), 0.0, "never out of bounds");
        assert_eq!(speed_to_tracking(u8::MAX), 3.0);
    }

    #[test]
    fn the_notches_of_the_slider_are_exact() {
        for notch in [0.0, 0.125, 0.5, 0.6875, 0.875, 1.0, 1.5, 2.0, 2.5, 3.0] {
            assert_eq!(speed_to_tracking(tracking_to_speed(notch)), notch);
        }
    }

    #[test]
    fn other_tracking_speeds_go_to_the_nearest() {
        assert_eq!(tracking_to_speed(0.7), 7);
        assert_eq!(tracking_to_speed(2.4), 18);
        assert_eq!(tracking_to_speed(9.0), MAX_SPEED);
        assert_eq!(tracking_to_speed(-1.0), MIN_SPEED);
        assert_eq!(tracking_to_speed(f64::NAN), MIN_SPEED);
        assert_eq!(tracking_to_speed(f64::INFINITY), MAX_SPEED);
        assert_eq!(tracking_to_speed(f64::NEG_INFINITY), MIN_SPEED);
    }

    #[test]
    fn changing_the_speed_leaves_acceleration_alone() {
        assert_eq!(ON.with_scale(ONE, true), Live { scale: ONE, linear: false });
        assert_eq!(OFF.with_scale(ONE, true), Live { scale: ONE, linear: true });
        assert_eq!(OFF_CLASSIC.with_scale(ONE, true), Live { scale: ONE, linear: true }, "off, but now with a speed");
        assert_eq!(OFF_CLASSIC.with_scale(ONE, false), OFF_CLASSIC, "a speed would turn acceleration on");
        assert_eq!(ON.with_scale(ONE, false), Live { scale: ONE, linear: false });
    }

    #[test]
    fn switching_acceleration_keeps_the_speed() {
        assert_eq!(ON.with_acceleration(false, ONE, true), OFF);
        assert_eq!(OFF.with_acceleration(true, ONE, true), ON);
        assert_eq!(ON.with_acceleration(true, ONE, true), ON);
        assert_eq!(OFF.with_acceleration(false, ONE, true), OFF);
        assert_eq!(OFF_CLASSIC.with_acceleration(false, ONE, true), OFF_CLASSIC, "already off");
        assert_eq!(OFF_CLASSIC.with_acceleration(true, ONE, true), Live { scale: ONE, linear: false });
        assert_eq!(ON.with_acceleration(false, ONE, false), OFF_CLASSIC, "macOS 13");
        assert_eq!(OFF_CLASSIC.with_acceleration(true, 2 * ONE, false), ON);
    }

    #[test]
    fn what_the_state_means() {
        assert_eq!(ON.profile(0), (16, true));
        assert_eq!(OFF.profile(0), (16, false));
        assert_eq!(OFF_CLASSIC.profile(ONE), (10, false), "the speed comes from elsewhere");
    }

    /// Applies a profile to a state instead of the real one.
    fn play(memory: &mut Memory, live: &mut Live, profile: MouseProfile, has_linear: bool) {
        for setting in [Setting::Scale(scale_for(profile.speed)), Setting::Acceleration(profile.acceleration)] {
            *live = memory.plan(setting, *live, DEFAULT_SCALE, has_linear);
        }
        assert_eq!(live.profile(memory.unsaid.unwrap()), (profile.speed, profile.acceleration), "{live:?}");
    }

    #[test]
    fn applying_a_profile_and_restoring_the_users_own_is_exact() {
        for has_linear in [true, false] {
            for own in [
                ON,
                Live { scale: to_fixed(2.4), linear: false },
                Live { scale: to_fixed(5.0), linear: false },
                Live { scale: DEFAULT_SCALE, linear: false },
                OFF_CLASSIC,
                Live { scale: to_fixed(-0.5), linear: false },
                Live { scale: to_fixed(1.1), linear: has_linear },
            ] {
                let (mut memory, mut live) = (Memory::default(), own);
                let (speed, acceleration) = own.profile(DEFAULT_SCALE);
                let before = MouseProfile { speed, acceleration };
                play(&mut memory, &mut live, MouseProfile::RAW_INPUT, has_linear);
                assert!(!live.accelerated());
                play(&mut memory, &mut live, MouseProfile { speed: 3, acceleration: true }, has_linear);
                assert_eq!(live, Live { scale: ONE / 4, linear: false });
                play(&mut memory, &mut live, before, has_linear);
                assert_eq!(live, own, "linear switch: {has_linear}");
            }
        }
    }

    #[test]
    fn a_change_by_the_user_in_between_becomes_their_own() {
        let (mut memory, mut live) = (Memory::default(), Live { scale: to_fixed(2.4), linear: false });
        play(&mut memory, &mut live, MouseProfile::RAW_INPUT, true);
        play(&mut memory, &mut live, MouseProfile { speed: 18, acceleration: true }, true);
        assert_eq!(live.scale, to_fixed(2.4), "back to what it was");
        // In System Settings, one notch that also reads as 18.
        live.scale = to_fixed(2.5);
        play(&mut memory, &mut live, MouseProfile::RAW_INPUT, true);
        play(&mut memory, &mut live, MouseProfile { speed: 18, acceleration: true }, true);
        assert_eq!(live.scale, to_fixed(2.5));
    }

    #[test]
    fn only_what_was_asked_for_is_saved() {
        let (speed, off) = (Setting::Scale(ONE), Setting::Acceleration(false));
        let slower = Live { scale: ONE, ..ON };
        assert_eq!(preferences_for(speed, ON, slower, true), (Some(ONE), None));
        assert_eq!(preferences_for(speed, slower, slower, true), (Some(ONE), None), "even when it is in force already");
        assert_eq!(preferences_for(off, ON, OFF, true), (None, Some(true)));
        assert_eq!(preferences_for(off, ON, OFF_CLASSIC, false), (Some(CLASSIC_OFF), None), "macOS 13");
        let now_with_a_speed = Live { scale: ONE, linear: true };
        assert_eq!(preferences_for(speed, OFF_CLASSIC, now_with_a_speed, true), (Some(ONE), Some(true)));
    }

    #[test]
    fn versions() {
        assert_eq!(major_version("15.7.9\0"), Some(15));
        assert_eq!(major_version("13.0"), Some(13));
        assert_eq!(major_version(""), None);
        assert!(macos_major().is_some_and(|v| v >= 13));
    }

    /// Read-only: the value in force is reported, and agrees with what the user chose.
    #[test]
    fn smoke_live_state() {
        let hid = Hid::open().expect("the HID event system");
        assert!(hid.number(TRACKING_SPEED).is_some(), "macOS reports the tracking speed");
        assert_eq!(hid.number("SauronHasNoSuchProperty"), None);
        println!("live {:?}, saved {:?}, linear switch: {}", hid.live(), saved_scale(), has_linear_switch());
    }
}
