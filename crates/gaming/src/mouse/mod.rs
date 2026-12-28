//! Pointer speed and pointer acceleration.
//!
//! The speed is 1..=20 on both systems, and acceleration is on or off; [`MouseProfile`] is the
//! two together.
//!
//! **Hardware DPI cannot be changed from here.** The sensor's DPI is a property of the mouse and
//! is set only by the vendor's software (or on-mouse buttons). The system only scales the counts
//! it receives.
//!
//! ## Windows
//! Everything is a `SystemParametersInfoW` call and returns in well under a millisecond, except
//! that setters broadcast `WM_SETTINGCHANGE` (`SPIF_SENDCHANGE`), which can take a few
//! milliseconds while every top-level window processes it.
//!
//! * **1:1 raw input** is the Windows speed notch **6/11**, i.e. [`set_pointer_speed`]`(10)`
//!   (speeds are 1..=20 in the API; the Settings slider shows 11 notches: 2, 4, 6, 8, 10,
//!   12, 14, 16, 18, 20 and the odd values in between), **with acceleration off**. At that
//!   setting one count from the mouse moves the cursor exactly one pixel, and games that read
//!   the cursor (instead of raw input) behave like games that do. [`MouseProfile::RAW_INPUT`]
//!   is exactly that profile.
//! * Changes without `persist` last until log-off; with `persist` they are written to the
//!   user profile (`HKCU\Control Panel\Mouse`) like the Settings app does.
//!
//! ## macOS
//! The settings are System Settings → Mouse → *Tracking speed* and *Advanced… → Pointer
//! acceleration*. The value in force is read from and written to the HID event system
//! (`IOHIDEventSystemClient`, about 1–3 ms per call), with the same properties System Settings
//! uses: `HIDMouseAcceleration` and `HIDUseLinearScalingMouseAcceleration`.
//!
//! * **The scale.** macOS calls the speed 0 to 3. Speeds 1..=20 are spread over that range so that
//!   each of the ten notches of the slider has a speed of its own (`speed_to_tracking`):
//!   1 is the slowest notch, 7 the default, 10 the sixth notch (1.0), 20 the fastest. Somebody's
//!   own value between two speeds is reported as the nearer one, and asking for that speed again
//!   brings back the exact value.
//! * **Acceleration off** means that the pointer moves in proportion to the mouse, scaled by the
//!   speed. That is what [`MouseProfile::RAW_INPUT`] asks for, but it is not one count per
//!   pixel: macOS always takes the mouse's resolution into account. macOS 13 has no such switch;
//!   there, the older way of a negative tracking speed is used, which ignores the speed.
//! * Only mice are affected. The trackpad has a tracking speed of its own, which isn't touched.
//! * Changes without `persist` last until log-out; with `persist` they are also written to the
//!   user's global preferences (`com.apple.mouse.scaling`, `com.apple.mouse.linear`), where
//!   macOS reads them at log-in.
//! * If macOS doesn't take a value, that is reported as [`Error::Unsupported`]; nothing is then
//!   written to the preferences.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
use mac as os;
#[cfg(windows)]
use win as os;

use crate::{Error, Result};

#[cfg(target_os = "macos")]
pub use mac::{speed_to_tracking, tracking_to_speed};
#[cfg(windows)]
pub use win::{ACCELERATION_OFF, ACCELERATION_ON, acceleration_from_params, acceleration_params};

/// Slowest pointer speed.
pub const MIN_SPEED: u8 = 1;
/// Fastest pointer speed.
pub const MAX_SPEED: u8 = 20;
/// The Windows default, and there the 1:1 ("6/11") notch. On macOS the middle of the slider.
pub const DEFAULT_SPEED: u8 = 10;

/// Current pointer speed, 1..=20 (Windows: `SPI_GETMOUSESPEED`; macOS: the tracking speed).
pub fn pointer_speed() -> Result<u8> {
    os::pointer_speed()
}

/// Sets the pointer speed (1..=20) for this session; `persist` also writes it to the user's
/// settings. `Err(OutOfRange)` for 0 or > 20 without touching anything.
pub fn set_pointer_speed(speed: u8, persist: bool) -> Result<()> {
    if !(MIN_SPEED..=MAX_SPEED).contains(&speed) {
        return Err(Error::OutOfRange("pointer speed must be 1..=20"));
    }
    os::set_pointer_speed(speed, persist)
}

/// Whether the pointer is accelerated (Windows: "Enhance pointer precision", `SPI_GETMOUSE`;
/// macOS: "Pointer acceleration").
pub fn acceleration() -> Result<bool> {
    os::acceleration()
}

/// Turns pointer acceleration on or off for this session; `persist` also writes it to the user's
/// settings.
pub fn set_acceleration(on: bool, persist: bool) -> Result<()> {
    os::set_acceleration(on, persist)
}

/// Pointer speed + acceleration, captured and applied together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MouseProfile {
    /// Pointer speed 1..=20; on Windows 10 is the 1:1 notch.
    pub speed: u8,
    /// Pointer acceleration ("Enhance pointer precision").
    pub acceleration: bool,
}

impl MouseProfile {
    /// Speed 10, acceleration off. On Windows one mouse count moves the cursor one pixel; on macOS
    /// the pointer follows the mouse in proportion.
    pub const RAW_INPUT: MouseProfile = MouseProfile { speed: DEFAULT_SPEED, acceleration: false };
    /// What a fresh Windows install uses: speed 10, acceleration on.
    pub const WINDOWS_DEFAULT: MouseProfile = MouseProfile { speed: DEFAULT_SPEED, acceleration: true };
    /// What a fresh Mac uses: the fourth notch of the tracking speed, acceleration on.
    pub const MACOS_DEFAULT: MouseProfile = MouseProfile { speed: 7, acceleration: true };

    /// Reads the current settings.
    pub fn capture() -> Result<Self> {
        Ok(Self { speed: pointer_speed()?, acceleration: acceleration()? })
    }

    /// Applies both settings (speed first). Validates the speed before changing anything.
    pub fn apply(&self, persist: bool) -> Result<()> {
        set_pointer_speed(self.speed, persist)?;
        set_acceleration(self.acceleration, persist)
    }

    /// True for [`MouseProfile::RAW_INPUT`] (speed 10, no acceleration).
    pub fn is_raw_input(&self) -> bool {
        *self == Self::RAW_INPUT
    }
}

impl Default for MouseProfile {
    /// The defaults of the system we run on.
    fn default() -> Self {
        if cfg!(windows) { Self::WINDOWS_DEFAULT } else { Self::MACOS_DEFAULT }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles() {
        assert!(MouseProfile::RAW_INPUT.is_raw_input());
        assert!(!MouseProfile::WINDOWS_DEFAULT.is_raw_input());
        assert!(!MouseProfile::MACOS_DEFAULT.is_raw_input());
        assert!(!MouseProfile { speed: 11, acceleration: false }.is_raw_input());
        #[cfg(windows)]
        assert_eq!(MouseProfile::default(), MouseProfile::WINDOWS_DEFAULT);
        #[cfg(target_os = "macos")]
        assert_eq!(MouseProfile::default(), MouseProfile::MACOS_DEFAULT);
    }

    /// Invalid speeds are rejected before any system call (safe to run on a live PC).
    #[test]
    fn invalid_speed_rejected_without_side_effects() {
        assert!(matches!(set_pointer_speed(0, false), Err(Error::OutOfRange(_))));
        assert!(matches!(set_pointer_speed(21, true), Err(Error::OutOfRange(_))));
        assert!(matches!(MouseProfile { speed: 0, acceleration: false }.apply(false), Err(Error::OutOfRange(_))));
    }

    /// Read-only smoke: values come back in range.
    #[test]
    fn smoke_read_current_settings() {
        let t = std::time::Instant::now();
        let speed = pointer_speed().expect("the pointer speed");
        assert!((MIN_SPEED..=MAX_SPEED).contains(&speed), "speed {speed}");
        let accel = acceleration().expect("the acceleration switch");
        let elapsed = t.elapsed();
        let profile = MouseProfile::capture().unwrap();
        assert_eq!(profile, MouseProfile { speed, acceleration: accel });
        let raw = profile.is_raw_input();
        println!("pointer speed {speed}, acceleration {accel}, raw-input profile: {raw}, read in {elapsed:?}");
    }

    /// Changes the pointer speed and acceleration for ~100 ms, then restores the previous
    /// values (session-only, nothing persisted). Run with:
    /// `cargo test --manifest-path crates/gaming/Cargo.toml -- --ignored mouse_set_and_restore --nocapture`
    #[test]
    #[ignore = "changes mouse settings briefly; run explicitly"]
    fn mouse_set_and_restore() {
        let original = MouseProfile::capture().unwrap();
        let other = MouseProfile {
            speed: if original.speed == DEFAULT_SPEED { DEFAULT_SPEED + 1 } else { DEFAULT_SPEED },
            acceleration: !original.acceleration,
        };
        let result = (|| -> Result<()> {
            other.apply(false)?;
            std::thread::sleep(std::time::Duration::from_millis(100));
            let now = MouseProfile::capture()?;
            assert_eq!(now, other, "settings did not take");
            Ok(())
        })();
        // Always restore, then check the restore.
        original.apply(false).expect("restore mouse profile");
        result.expect("set profile");
        assert_eq!(MouseProfile::capture().unwrap(), original);
        println!("mouse profile {original:?} -> {other:?} -> restored");
    }
}
