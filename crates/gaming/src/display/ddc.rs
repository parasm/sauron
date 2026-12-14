//! DDC/CI brightness for external monitors via the dxva2 "physical monitor" API. Every call
//! is an I²C round trip to the monitor: 50–200 ms, sometimes more, and monitors or
//! adapters without DDC/CI support simply fail. **Worker thread.**

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR,
    PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::HMONITOR;

use crate::{Error, Result};

/// Maps a raw DDC value in `min..=max` to 0..=100.
pub fn scale_to_percent(min: u32, current: u32, max: u32) -> u32 {
    if max <= min {
        return 0;
    }
    let cur = current.clamp(min, max) - min;
    let span = max - min;
    ((cur as u64 * 100 + span as u64 / 2) / span as u64) as u32
}

/// Maps 0..=100 to the monitor's raw `min..=max` range.
pub fn percent_to_raw(min: u32, max: u32, percent: u32) -> u32 {
    if max <= min {
        return min;
    }
    let span = (max - min) as u64;
    min + ((percent.min(100) as u64 * span + 50) / 100) as u32
}

struct PhysicalMonitors(Vec<PHYSICAL_MONITOR>);

impl PhysicalMonitors {
    fn open(hmonitor: isize) -> Result<Self> {
        let hmon = HMONITOR(hmonitor as *mut _);
        let mut count = 0u32;
        unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count) }?;
        if count == 0 {
            return Err(Error::Unsupported("no physical monitors behind this display"));
        }
        let mut monitors: Vec<PHYSICAL_MONITOR> = (0..count).map(|_| PHYSICAL_MONITOR::default()).collect();
        unsafe { GetPhysicalMonitorsFromHMONITOR(hmon, &mut monitors) }?;
        Ok(Self(monitors))
    }

    fn first(&self) -> HANDLE {
        self.0[0].hPhysicalMonitor
    }
}

impl Drop for PhysicalMonitors {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyPhysicalMonitors(&self.0);
        }
    }
}

fn ddc_err(what: &'static str) -> Error {
    let e = windows::core::Error::from_thread();
    if e.code().is_ok() { Error::Unsupported(what) } else { Error::Win32(e) }
}

/// Current brightness in 0..=100 of the first physical monitor behind `hmonitor`.
pub(crate) fn brightness(hmonitor: isize) -> Result<u32> {
    let pm = PhysicalMonitors::open(hmonitor)?;
    let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
    if unsafe { GetMonitorBrightness(pm.first(), &mut min, &mut cur, &mut max) } == 0 {
        return Err(ddc_err("the monitor does not answer DDC/CI brightness requests"));
    }
    Ok(scale_to_percent(min, cur, max))
}

/// Sets the brightness (0..=100, scaled into the monitor's own range).
pub(crate) fn set_brightness(hmonitor: isize, percent: u32) -> Result<()> {
    let pm = PhysicalMonitors::open(hmonitor)?;
    let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
    if unsafe { GetMonitorBrightness(pm.first(), &mut min, &mut cur, &mut max) } == 0 {
        return Err(ddc_err("the monitor does not answer DDC/CI brightness requests"));
    }
    if unsafe { SetMonitorBrightness(pm.first(), percent_to_raw(min, max, percent)) } == 0 {
        return Err(ddc_err("the monitor refused the DDC/CI brightness change"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_scaling() {
        assert_eq!(scale_to_percent(0, 50, 100), 50);
        assert_eq!(scale_to_percent(0, 255, 255), 100);
        assert_eq!(scale_to_percent(0, 128, 255), 50);
        assert_eq!(scale_to_percent(10, 10, 20), 0);
        assert_eq!(scale_to_percent(10, 15, 20), 50);
        assert_eq!(scale_to_percent(0, 500, 100), 100, "clamped above max");
        assert_eq!(scale_to_percent(10, 5, 20), 0, "clamped below min");
        assert_eq!(scale_to_percent(5, 5, 5), 0, "degenerate range");
    }

    #[test]
    fn raw_scaling() {
        assert_eq!(percent_to_raw(0, 100, 50), 50);
        assert_eq!(percent_to_raw(0, 255, 100), 255);
        assert_eq!(percent_to_raw(0, 255, 0), 0);
        assert_eq!(percent_to_raw(0, 255, 50), 128);
        assert_eq!(percent_to_raw(10, 20, 50), 15);
        assert_eq!(percent_to_raw(0, 100, 250), 100, "clamped to 100 %");
        assert_eq!(percent_to_raw(7, 7, 50), 7, "degenerate range");
        for p in [0, 1, 33, 50, 99, 100] {
            assert_eq!(scale_to_percent(0, percent_to_raw(0, 100, p), 100), p);
        }
    }
}
