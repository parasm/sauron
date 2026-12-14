//! Pointer speed and "Enhance pointer precision" (mouse acceleration).
//!
//! Everything here is a `SystemParametersInfoW` call and returns in well under a
//! millisecond, except that setters broadcast `WM_SETTINGCHANGE` (`SPIF_SENDCHANGE`), which
//! can take a few milliseconds while every top-level window processes it.
//!
//! ## What gamers want
//! * **Hardware DPI cannot be changed from Windows.** The sensor's DPI is a property of the
//!   mouse and is set only by the vendor's software (or on-mouse buttons). Windows only
//!   scales the counts it receives.
//! * **1:1 raw input** is the Windows speed notch **6/11**, i.e. [`set_pointer_speed`]`(10)`
//!   (speeds are 1..=20 in the API; the Settings slider shows 11 notches: 2, 4, 6, 8, 10,
//!   12, 14, 16, 18, 20 and the odd values in between), **with acceleration off**. At that
//!   setting one count from the mouse moves the cursor exactly one pixel, and games that read
//!   the cursor (instead of raw input) behave like games that do. [`MouseProfile::RAW_INPUT`]
//!   is exactly that profile.
//! * Changes without `persist` last until log-off; with `persist` they are written to the
//!   user profile (`HKCU\Control Panel\Mouse`) like the Settings app does.

use core::ffi::c_void;

use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETMOUSE, SPI_GETMOUSESPEED, SPI_SETMOUSE, SPI_SETMOUSESPEED, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

use crate::{Error, Result};

/// Slowest pointer speed accepted by Windows.
pub const MIN_SPEED: u8 = 1;
/// Fastest pointer speed accepted by Windows.
pub const MAX_SPEED: u8 = 20;
/// The Windows default, and the 1:1 ("6/11") notch.
pub const DEFAULT_SPEED: u8 = 10;

/// `SPI_SETMOUSE` thresholds for "Enhance pointer precision" **on** (the Windows defaults).
pub const ACCELERATION_ON: [u32; 3] = [6, 10, 1];
/// `SPI_SETMOUSE` thresholds for "Enhance pointer precision" **off**.
pub const ACCELERATION_OFF: [u32; 3] = [0, 0, 0];

/// The `SPI_SETMOUSE` parameter block for the given acceleration state.
pub fn acceleration_params(on: bool) -> [u32; 3] {
    if on { ACCELERATION_ON } else { ACCELERATION_OFF }
}

/// Interprets an `SPI_GETMOUSE` parameter block: acceleration is on when the third value
/// (`MouseSpeed`, the "acceleration level") is non-zero.
pub fn acceleration_from_params(params: &[u32; 3]) -> bool {
    params[2] != 0
}

fn update_flags(persist: bool) -> SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS {
    if persist { SPIF_SENDCHANGE | SPIF_UPDATEINIFILE } else { SPIF_SENDCHANGE }
}

/// Current pointer speed, 1..=20 (`SPI_GETMOUSESPEED`).
pub fn pointer_speed() -> Result<u8> {
    let mut speed: u32 = 0;
    unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSESPEED,
            0,
            Some(&mut speed as *mut u32 as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;
    }
    u8::try_from(speed).map_err(|_| Error::OutOfRange("Windows reported a pointer speed outside 1..=20"))
}

/// Sets the pointer speed (1..=20, `SPI_SETMOUSESPEED`) for this session; `persist` also
/// writes it to the user profile. `Err(OutOfRange)` for 0 or > 20 without touching anything.
pub fn set_pointer_speed(speed: u8, persist: bool) -> Result<()> {
    if !(MIN_SPEED..=MAX_SPEED).contains(&speed) {
        return Err(Error::OutOfRange("pointer speed must be 1..=20"));
    }
    // SPI_SETMOUSESPEED takes the value itself in pvParam, not a pointer to it.
    let value: *mut c_void = std::ptr::without_provenance_mut(speed as usize);
    unsafe { SystemParametersInfoW(SPI_SETMOUSESPEED, 0, Some(value), update_flags(persist))? };
    Ok(())
}

/// Whether "Enhance pointer precision" is on (`SPI_GETMOUSE`).
pub fn acceleration() -> Result<bool> {
    let mut params = [0u32; 3];
    unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSE,
            0,
            Some(params.as_mut_ptr() as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;
    }
    Ok(acceleration_from_params(&params))
}

/// Turns "Enhance pointer precision" on (`[6, 10, 1]`) or off (`[0, 0, 0]`) via
/// `SPI_SETMOUSE`; `persist` also writes it to the user profile.
pub fn set_acceleration(on: bool, persist: bool) -> Result<()> {
    let mut params = acceleration_params(on);
    unsafe { SystemParametersInfoW(SPI_SETMOUSE, 0, Some(params.as_mut_ptr() as *mut c_void), update_flags(persist))? };
    Ok(())
}

/// Pointer speed + acceleration, captured and applied together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MouseProfile {
    /// Pointer speed 1..=20; 10 is the 1:1 notch.
    pub speed: u8,
    /// "Enhance pointer precision".
    pub acceleration: bool,
}

impl MouseProfile {
    /// Speed 10, acceleration off: one mouse count moves the cursor one pixel.
    pub const RAW_INPUT: MouseProfile = MouseProfile { speed: DEFAULT_SPEED, acceleration: false };
    /// What a fresh Windows install uses: speed 10, acceleration on.
    pub const WINDOWS_DEFAULT: MouseProfile = MouseProfile { speed: DEFAULT_SPEED, acceleration: true };

    /// Reads the current settings.
    pub fn capture() -> Result<Self> {
        Ok(Self { speed: pointer_speed()?, acceleration: acceleration()? })
    }

    /// Applies both settings (speed first). Validates the speed before changing anything.
    pub fn apply(&self, persist: bool) -> Result<()> {
        set_pointer_speed(self.speed, persist)?;
        set_acceleration(self.acceleration, persist)
    }

    /// True for the 1:1 profile (speed 10, no acceleration).
    pub fn is_raw_input(&self) -> bool {
        *self == Self::RAW_INPUT
    }
}

impl Default for MouseProfile {
    fn default() -> Self {
        Self::WINDOWS_DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acceleration_params_match_windows() {
        assert_eq!(acceleration_params(true), [6, 10, 1]);
        assert_eq!(acceleration_params(false), [0, 0, 0]);
        assert!(acceleration_from_params(&[6, 10, 1]));
        assert!(acceleration_from_params(&[0, 0, 2]));
        assert!(!acceleration_from_params(&[0, 0, 0]));
        assert!(!acceleration_from_params(&[6, 10, 0]));
    }

    #[test]
    fn profiles() {
        assert!(MouseProfile::RAW_INPUT.is_raw_input());
        assert!(!MouseProfile::WINDOWS_DEFAULT.is_raw_input());
        assert!(!MouseProfile { speed: 11, acceleration: false }.is_raw_input());
        assert_eq!(MouseProfile::default(), MouseProfile::WINDOWS_DEFAULT);
    }

    #[test]
    fn update_flags_persist() {
        assert_eq!(update_flags(false), SPIF_SENDCHANGE);
        assert_eq!(update_flags(true), SPIF_SENDCHANGE | SPIF_UPDATEINIFILE);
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
        let speed = pointer_speed().expect("SPI_GETMOUSESPEED");
        assert!((MIN_SPEED..=MAX_SPEED).contains(&speed), "speed {speed}");
        let accel = acceleration().expect("SPI_GETMOUSE");
        let profile = MouseProfile::capture().unwrap();
        assert_eq!(profile, MouseProfile { speed, acceleration: accel });
        println!("pointer speed {speed}, acceleration {accel}, raw-input profile: {}", profile.is_raw_input());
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
