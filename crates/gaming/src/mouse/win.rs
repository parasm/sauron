//! Pointer speed and "Enhance pointer precision" through `SystemParametersInfoW`.

use core::ffi::c_void;

use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETMOUSE, SPI_GETMOUSESPEED, SPI_SETMOUSE, SPI_SETMOUSESPEED, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

use crate::{Error, Result};

/// `SPI_SETMOUSE` thresholds for "Enhance pointer precision" **on** (the Windows defaults).
pub const ACCELERATION_ON: [u32; 3] = [6, 10, 1];
/// `SPI_SETMOUSE` thresholds for "Enhance pointer precision" **off**.
pub const ACCELERATION_OFF: [u32; 3] = [0, 0, 0];

/// The `SPI_SETMOUSE` parameter block for the given acceleration state (Windows).
pub fn acceleration_params(on: bool) -> [u32; 3] {
    if on { ACCELERATION_ON } else { ACCELERATION_OFF }
}

/// Interprets an `SPI_GETMOUSE` parameter block (Windows): acceleration is on when the third
/// value (`MouseSpeed`, the "acceleration level") is non-zero.
pub fn acceleration_from_params(params: &[u32; 3]) -> bool {
    params[2] != 0
}

fn update_flags(persist: bool) -> SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS {
    if persist { SPIF_SENDCHANGE | SPIF_UPDATEINIFILE } else { SPIF_SENDCHANGE }
}

/// `SPI_GETMOUSESPEED`.
pub(super) fn pointer_speed() -> Result<u8> {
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

/// `SPI_SETMOUSESPEED`; the speed has been checked.
pub(super) fn set_pointer_speed(speed: u8, persist: bool) -> Result<()> {
    // SPI_SETMOUSESPEED takes the value itself in pvParam, not a pointer to it.
    let value: *mut c_void = std::ptr::without_provenance_mut(speed as usize);
    unsafe { SystemParametersInfoW(SPI_SETMOUSESPEED, 0, Some(value), update_flags(persist))? };
    Ok(())
}

/// `SPI_GETMOUSE`.
pub(super) fn acceleration() -> Result<bool> {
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

/// Turns "Enhance pointer precision" on (`[6, 10, 1]`) or off (`[0, 0, 0]`) via `SPI_SETMOUSE`.
pub(super) fn set_acceleration(on: bool, persist: bool) -> Result<()> {
    let mut params = acceleration_params(on);
    unsafe { SystemParametersInfoW(SPI_SETMOUSE, 0, Some(params.as_mut_ptr() as *mut c_void), update_flags(persist))? };
    Ok(())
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
    fn update_flags_persist() {
        assert_eq!(update_flags(false), SPIF_SENDCHANGE);
        assert_eq!(update_flags(true), SPIF_SENDCHANGE | SPIF_UPDATEINIFILE);
    }
}
